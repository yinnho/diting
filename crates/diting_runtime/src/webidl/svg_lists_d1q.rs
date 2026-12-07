//! Phase D1q: Native `SVGStringList`, `SVGLengthList`, and `SVGNumberList`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::{set_bool, set_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, wm_set, RawCb};
use super::svg_values_d1q::{
    el_get_attr, el_set_attr, fmt_num, mk_svg_length, mk_svg_number, new_with_proto, parse_svg_len,
    parse_svg_num, set_num, svg_bag_ensure, svg_dacc, svg_dmth, svg_proto, svg_throw_dom,
    svg_throw_type, usuf,
};

pub(crate) use super::svg_point_list_d1q::{mk_svg_transform_list, pl_item_flush};

pub(crate) fn svg_lists_external_refs() -> [RawCb; 24] {
    [
        cb_sl_len_get,
        cb_sl_append,
        cb_sl_clear,
        cb_sl_get_item,
        cb_sl_initialize,
        cb_sl_insert_before,
        cb_sl_remove_item,
        cb_sl_replace_item,
        cb_sl_px_get,
        cb_sl_px_has,
        cb_sl_px_own_keys,
        cb_sl_px_gopd,
        cb_mk_svg_string_list,
        cb_ll_len_get,
        cb_ll_append,
        cb_ll_clear,
        cb_ll_get_item,
        cb_ll_initialize,
        cb_ll_insert_before,
        cb_ll_remove_item,
        cb_ll_replace_item,
        cb_mk_svg_length_list,
        cb_nl_dispatch,
        cb_mk_svg_number_list,
    ]
}

pub(crate) fn parse_canonical_uint(s: &str) -> Option<usize> {
    if s == "0" {
        return Some(0);
    }
    let b = s.as_bytes();
    if b.is_empty() || b[0] <= b'0' || b[0] > b'9' || !b.iter().all(|c| c.is_ascii_digit()) {
        return None;
    }
    s.parse::<usize>().ok()
}

pub(crate) fn reflect_get<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    prop: Local<'_, v8::Value>,
    receiver: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let refl =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, refl, "get", &[target.into(), prop, receiver])
}

pub(crate) fn oor_list(scope: &mut v8::PinScope<'_, '_>, iface: &str, method: &str, i_str: &str) {
    svg_throw_dom(
        scope,
        &format!("Failed to execute '{method}' on '{iface}': The index provided ({i_str}) is out of range."),
        "IndexSizeError",
    );
}

// ---------- SVGStringList (刀77 Proxy) --------------------------------------

fn sl_read_toks(scope: &mut v8::PinScope<'_, '_>, bag: Local<'_, v8::Object>) -> Vec<String> {
    let attr = get_prop(scope, bag, "attr")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let cur = get_prop(scope, bag, "el")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|el| el_get_attr(scope, el, &attr))
        .unwrap_or_default();
    let cur_v8 = v8_str(scope, &cur);
    let same = get_prop(scope, bag, "lastS")
        .map(|v| v.strict_equals(cur_v8.into()))
        .unwrap_or(false);
    if same {
        if let Some(arr) =
            get_prop(scope, bag, "arr").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let mut out = Vec::with_capacity(arr.length() as usize);
            for i in 0..arr.length() {
                if let Some(s) = arr.get_index(scope, i).and_then(|v| v.to_string(scope)) {
                    out.push(s.to_rust_string_lossy(scope));
                }
            }
            return out;
        }
    }
    let toks: Vec<String> = if cur.is_empty() {
        Vec::new()
    } else if attr == "systemLanguage" {
        cur.split(',')
            .map(str::trim)
            .filter(|x| !x.is_empty())
            .map(String::from)
            .collect()
    } else {
        cur.split_whitespace()
            .filter(|x| !x.is_empty())
            .map(String::from)
            .collect()
    };
    let arr = v8::Array::new(scope, toks.len() as i32);
    for (i, tk) in toks.iter().enumerate() {
        let sv = v8_str(scope, tk);
        arr.set_index(scope, i as u32, sv.into());
    }
    set_prop(scope, bag, "arr", arr.into());
    set_prop(scope, bag, "lastS", cur_v8.into());
    toks
}

fn sl_write_toks(scope: &mut v8::PinScope<'_, '_>, bag: Local<'_, v8::Object>, toks: &[String]) {
    let arr = v8::Array::new(scope, toks.len() as i32);
    for (i, tk) in toks.iter().enumerate() {
        let sv = v8_str(scope, tk);
        arr.set_index(scope, i as u32, sv.into());
    }
    set_prop(scope, bag, "arr", arr.into());
    let attr = get_prop(scope, bag, "attr")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if let Some(el) = get_prop(scope, bag, "el")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if !attr.is_empty() {
            let sep = if attr == "systemLanguage" { ", " } else { " " };
            el_set_attr(scope, el, &attr, &toks.join(sep));
            let after = el_get_attr(scope, el, &attr).unwrap_or_default();
            set_str(scope, bag, "lastS", &after);
        }
    }
}

pub(crate) fn mk_svg_string_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
    attr: &str,
) -> Local<'s, v8::Value> {
    let target = new_with_proto(scope, global, "SVGStringList");
    let bag = svg_bag_ensure(scope, global, target.into());
    if let Some(e) = el {
        set_prop(scope, bag, "el", e.into());
    }
    set_str(scope, bag, "attr", attr);
    let handler = v8::Object::new(scope);
    for (tname, tcb) in [
        ("get", cb_sl_px_get as RawCb),
        ("has", cb_sl_px_has as RawCb),
        ("ownKeys", cb_sl_px_own_keys as RawCb),
        ("getOwnPropertyDescriptor", cb_sl_px_gopd as RawCb),
    ] {
        if let Some(tf) = v8::Function::builder_raw(tcb)
            .data(bag.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            set_prop(scope, handler, tname, tf.into());
        }
    }
    if let Some(px) = super::dispatch::new_platform_proxy(scope, target, handler) {
        if let Some(wm) = super::svg_values_d1q::svg_wm(scope, global) {
            wm_set(scope, wm, px.into(), bag.into());
        }
        return px.into();
    }
    target.into()
}

unsafe extern "C" fn cb_sl_len_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    let toks = sl_read_toks(scope, bag);
    rv.set(v8::Integer::new_from_unsigned(scope, toks.len() as u32).into());
}

unsafe extern "C" fn cb_sl_append(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        svg_throw_type(
            scope,
            "Failed to execute 'appendItem' on 'SVGStringList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let Some(sv_js) = args.get(0).to_string(scope) else {
        return;
    };
    let sv = sv_js.to_rust_string_lossy(scope);
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    let mut toks = sl_read_toks(scope, bag);
    toks.push(sv.clone());
    sl_write_toks(scope, bag, &toks);
    rv.set(v8_str(scope, &sv).into());
}

unsafe extern "C" fn cb_sl_clear(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    sl_write_toks(scope, bag, &[]);
}

unsafe extern "C" fn cb_sl_get_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    use super::svg_values_d1q::svg_throw_type;
    if args.length() < 1 {
        svg_throw_type(
            scope,
            "Failed to execute 'getItem' on 'SVGStringList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let Some(idx_u32) = args.get(0).uint32_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    let toks = sl_read_toks(scope, bag);
    if (idx_u32 as usize) >= toks.len() {
        let Some(s_js) = args.get(0).to_string(scope) else {
            return;
        };
        let s = s_js.to_rust_string_lossy(scope);
        oor_list(scope, "SVGStringList", "getItem", &s);
        return;
    }
    rv.set(v8_str(scope, &toks[idx_u32 as usize]).into());
}

unsafe extern "C" fn cb_sl_initialize(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        svg_throw_type(
            scope,
            "Failed to execute 'initialize' on 'SVGStringList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let Some(sv_js) = args.get(0).to_string(scope) else {
        return;
    };
    let sv = sv_js.to_rust_string_lossy(scope);
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    sl_write_toks(scope, bag, std::slice::from_ref(&sv));
    rv.set(v8_str(scope, &sv).into());
}

unsafe extern "C" fn cb_sl_insert_before(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    use super::svg_values_d1q::svg_throw_type;
    if args.length() < 2 {
        svg_throw_type(
            scope,
            "Failed to execute 'insertItemBefore' on 'SVGStringList': 2 arguments required.",
        );
        return;
    }
    let Some(sv_js) = args.get(0).to_string(scope) else {
        return;
    };
    let sv = sv_js.to_rust_string_lossy(scope);
    let Some(idx_u32) = args.get(1).uint32_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    let mut toks = sl_read_toks(scope, bag);
    let at = (idx_u32 as usize).min(toks.len());
    toks.insert(at, sv.clone());
    sl_write_toks(scope, bag, &toks);
    rv.set(v8_str(scope, &sv).into());
}

unsafe extern "C" fn cb_sl_remove_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    use super::svg_values_d1q::svg_throw_type;
    if args.length() < 1 {
        svg_throw_type(
            scope,
            "Failed to execute 'removeItem' on 'SVGStringList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let Some(idx_u32) = args.get(0).uint32_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    let mut toks = sl_read_toks(scope, bag);
    if (idx_u32 as usize) >= toks.len() {
        let Some(s_js) = args.get(0).to_string(scope) else {
            return;
        };
        let s = s_js.to_rust_string_lossy(scope);
        oor_list(scope, "SVGStringList", "removeItem", &s);
        return;
    }
    let gone = toks.remove(idx_u32 as usize);
    sl_write_toks(scope, bag, &toks);
    rv.set(v8_str(scope, &gone).into());
}

unsafe extern "C" fn cb_sl_replace_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    use super::svg_values_d1q::svg_throw_type;
    if args.length() < 2 {
        svg_throw_type(
            scope,
            "Failed to execute 'replaceItem' on 'SVGStringList': 2 arguments required.",
        );
        return;
    }
    let Some(sv_js) = args.get(0).to_string(scope) else {
        return;
    };
    let sv = sv_js.to_rust_string_lossy(scope);
    let Some(idx_u32) = args.get(1).uint32_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    let mut toks = sl_read_toks(scope, bag);
    if (idx_u32 as usize) >= toks.len() {
        let Some(s_js) = args.get(1).to_string(scope) else {
            return;
        };
        let s = s_js.to_rust_string_lossy(scope);
        oor_list(scope, "SVGStringList", "replaceItem", &s);
        return;
    }
    toks[idx_u32 as usize] = sv.clone();
    sl_write_toks(scope, bag, &toks);
    rv.set(v8_str(scope, &sv).into());
}

unsafe extern "C" fn cb_sl_px_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(bag) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let receiver = args.get(2);
    if prop.is_string() {
        let s = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_canonical_uint(&s) {
            let toks = sl_read_toks(scope, bag);
            if let Some(tk) = toks.get(idx) {
                rv.set(v8_str(scope, tk).into());
            } else {
                rv.set_undefined();
            }
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    if let Some(v) = reflect_get(scope, global, target, prop, receiver) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_sl_px_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(bag) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    if prop.is_string() {
        let s = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_canonical_uint(&s) {
            let toks = sl_read_toks(scope, bag);
            rv.set_bool(idx < toks.len());
            return;
        }
    }
    rv.set_bool(target.has(scope, prop).unwrap_or(false));
}

unsafe extern "C" fn cb_sl_px_own_keys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(bag) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let toks = sl_read_toks(scope, bag);
    let out = v8::Array::new(scope, toks.len() as i32);
    for i in 0..toks.len() {
        let k = v8_str(scope, &i.to_string());
        out.set_index(scope, i as u32, k.into());
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_sl_px_gopd(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(bag) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    if prop.is_string() {
        let s = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_canonical_uint(&s) {
            let toks = sl_read_toks(scope, bag);
            if let Some(tk) = toks.get(idx) {
                let d = v8::Object::new(scope);
                set_str(scope, d, "value", tk);
                set_bool(scope, d, "writable", false);
                set_bool(scope, d, "enumerable", true);
                set_bool(scope, d, "configurable", true);
                rv.set(d.into());
            } else {
                rv.set_undefined();
            }
            return;
        }
    }
    if let Ok(nm) = Local::<Name>::try_from(prop) {
        if let Some(d) = target.get_own_property_descriptor(scope, nm) {
            rv.set(d);
        }
    }
}

unsafe extern "C" fn cb_mk_svg_string_list(info: *const FunctionCallbackInfo) {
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
    rv.set(mk_svg_string_list(scope, global, el, &attr));
}

// ---------- SVGLengthList (刀64) --------------------------------------------

fn parse_len_list(s: &str) -> Vec<(f64, i32)> {
    let t = s.trim();
    if t.is_empty() {
        return Vec::new();
    }
    t.split(|c: char| c.is_whitespace() || c == ',')
        .filter(|tk| !tk.is_empty())
        .map(|tk| parse_svg_len(tk).unwrap_or((0.0, 1)))
        .collect()
}

pub(crate) fn len_list_toks(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    list_obj: Local<'_, v8::Object>,
) -> Vec<(f64, i32)> {
    let bag = svg_bag_ensure(scope, global, list_obj.into());
    let attr = get_prop(scope, bag, "attr")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let cur = get_prop(scope, bag, "el")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|el| el_get_attr(scope, el, &attr))
        .unwrap_or_default();
    let cur_v8 = v8_str(scope, &cur);
    let same = get_prop(scope, bag, "lastS")
        .map(|v| v.strict_equals(cur_v8.into()))
        .unwrap_or(false);
    if same {
        if let Some(ta) =
            get_prop(scope, bag, "tA").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let mut out = Vec::with_capacity(ta.length() as usize);
            for i in 0..ta.length() {
                if let Some(pair) = ta
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    let v0 = pair
                        .get_index(scope, 0)
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    let u0 = pair
                        .get_index(scope, 1)
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(1);
                    out.push((v0, u0));
                }
            }
            return out;
        }
    }
    let parsed = parse_len_list(&cur);
    ll_store_ta(scope, bag, &parsed);
    let nl = v8::null(scope);
    set_prop(scope, bag, "itA", nl.into());
    set_prop(scope, bag, "lastS", cur_v8.into());
    parsed
}

fn ll_store_ta(scope: &mut v8::PinScope<'_, '_>, bag: Local<'_, v8::Object>, toks: &[(f64, i32)]) {
    let ta = v8::Array::new(scope, toks.len() as i32);
    for (i, &(v, u)) in toks.iter().enumerate() {
        let p = v8::Array::new(scope, 2);
        let nv = v8::Number::new(scope, v);
        let nu = v8::Integer::new(scope, u);
        p.set_index(scope, 0, nv.into());
        p.set_index(scope, 1, nu.into());
        ta.set_index(scope, i as u32, p.into());
    }
    set_prop(scope, bag, "tA", ta.into());
}

fn ll_ser(scope: &mut v8::PinScope<'_, '_>, bag: Local<'_, v8::Object>, toks: &[(f64, i32)]) {
    ll_store_ta(scope, bag, toks);
    let nl = v8::null(scope);
    set_prop(scope, bag, "itA", nl.into());
    let attr = get_prop(scope, bag, "attr")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if let Some(el) = get_prop(scope, bag, "el")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if !attr.is_empty() {
            let parts: Vec<String> = toks
                .iter()
                .map(|&(v, u)| format!("{}{}", fmt_num(scope, v), usuf(u)))
                .collect();
            el_set_attr(scope, el, &attr, &parts.join(" "));
            let after = el_get_attr(scope, el, &attr).unwrap_or_default();
            set_str(scope, bag, "lastS", &after);
        }
    }
}

pub(crate) fn len_list_set_tok(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    list_obj: Local<'_, v8::Object>,
    idx: usize,
    s: &str,
) {
    let mut toks = len_list_toks(scope, global, list_obj);
    if idx < toks.len() {
        toks[idx] = parse_svg_len(s).unwrap_or((0.0, 1));
    }
    let bag = svg_bag_ensure(scope, global, list_obj.into());
    ll_ser(scope, bag, &toks);
}

fn ll_items<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    list_obj: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    let toks = len_list_toks(scope, global, list_obj);
    let bag = svg_bag_ensure(scope, global, list_obj.into());
    if let Some(ita) = get_prop(scope, bag, "itA")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if ita.length() as usize == toks.len() {
            return ita;
        }
    }
    let ita = v8::Array::new(scope, toks.len() as i32);
    for i in 0..toks.len() {
        let item = mk_svg_length(scope, global, None, "", false, None, false);
        let ibag = svg_bag_ensure(scope, global, item.into());
        set_prop(scope, ibag, "lstO", list_obj.into());
        set_num(scope, ibag, "lstI", i as f64);
        ita.set_index(scope, i as u32, item.into());
    }
    set_prop(scope, bag, "itA", ita.into());
    ita
}

fn ll_tok_of(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> Option<(f64, i32)> {
    let s = if let Ok(o) = Local::<v8::Object>::try_from(val) {
        if let Some(vas) = get_prop(scope, o, "valueAsString").filter(|v| v.is_string()) {
            vas.to_rust_string_lossy(scope)
        } else if let Some(vn) = get_prop(scope, o, "value").filter(|v| v.is_number()) {
            vn.to_string(scope)?.to_rust_string_lossy(scope)
        } else {
            val.to_string(scope)?.to_rust_string_lossy(scope)
        }
    } else {
        val.to_string(scope)?.to_rust_string_lossy(scope)
    };
    Some(parse_len_list(&s).into_iter().next().unwrap_or((0.0, 1)))
}

pub(crate) fn mk_svg_length_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
    attr: &str,
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, "SVGLengthList");
    let bag = svg_bag_ensure(scope, global, o.into());
    if let Some(e) = el {
        set_prop(scope, bag, "el", e.into());
    }
    set_str(scope, bag, "attr", attr);
    o
}

unsafe extern "C" fn cb_ll_len_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let toks = len_list_toks(scope, global, args.this());
    rv.set(v8::Integer::new_from_unsigned(scope, toks.len() as u32).into());
}

unsafe extern "C" fn cb_ll_append(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        svg_throw_type(
            scope,
            "Failed to execute 'appendItem' on 'SVGLengthList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(tk) = ll_tok_of(scope, args.get(0)) else {
        return;
    };
    let mut toks = len_list_toks(scope, global, args.this());
    toks.push(tk);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    ll_ser(scope, bag, &toks);
    let items = ll_items(scope, global, args.this());
    if let Some(last) = items.get_index(scope, items.length() - 1) {
        rv.set(last);
    }
}

unsafe extern "C" fn cb_ll_clear(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    ll_ser(scope, bag, &[]);
}

unsafe extern "C" fn cb_ll_get_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        svg_throw_type(
            scope,
            "Failed to execute 'getItem' on 'SVGLengthList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let Some(idx_u32) = args.get(0).uint32_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let items = ll_items(scope, global, args.this());
    if idx_u32 >= items.length() {
        oor_list(scope, "SVGLengthList", "getItem", &idx_u32.to_string());
        return;
    }
    if let Some(it) = items.get_index(scope, idx_u32) {
        rv.set(it);
    }
}

unsafe extern "C" fn cb_ll_initialize(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        svg_throw_type(
            scope,
            "Failed to execute 'initialize' on 'SVGLengthList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(tk) = ll_tok_of(scope, args.get(0)) else {
        return;
    };
    let bag = svg_bag_ensure(scope, global, args.this().into());
    ll_ser(scope, bag, &[tk]);
    let items = ll_items(scope, global, args.this());
    if let Some(first) = items.get_index(scope, 0) {
        rv.set(first);
    }
}

unsafe extern "C" fn cb_ll_insert_before(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 2 {
        svg_throw_type(
            scope,
            &format!(
                "Failed to execute 'insertItemBefore' on 'SVGLengthList': 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(tk) = ll_tok_of(scope, args.get(0)) else {
        return;
    };
    let Some(idx_u32) = args.get(1).uint32_value(scope) else {
        return;
    };
    let mut toks = len_list_toks(scope, global, args.this());
    let at = (idx_u32 as usize).min(toks.len());
    toks.insert(at, tk);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    ll_ser(scope, bag, &toks);
    let items = ll_items(scope, global, args.this());
    if let Some(it) = items.get_index(scope, at as u32) {
        rv.set(it);
    }
}

unsafe extern "C" fn cb_ll_remove_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        svg_throw_type(
            scope,
            "Failed to execute 'removeItem' on 'SVGLengthList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let Some(idx_u32) = args.get(0).uint32_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let mut toks = len_list_toks(scope, global, args.this());
    if (idx_u32 as usize) >= toks.len() {
        oor_list(scope, "SVGLengthList", "removeItem", &idx_u32.to_string());
        return;
    }
    let at = idx_u32 as usize;
    let gone = ll_items(scope, global, args.this()).get_index(scope, at as u32);
    toks.remove(at);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    ll_ser(scope, bag, &toks);
    if let Some(g) = gone {
        rv.set(g);
    }
}

unsafe extern "C" fn cb_ll_replace_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 2 {
        svg_throw_type(
            scope,
            &format!(
                "Failed to execute 'replaceItem' on 'SVGLengthList': 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(tk) = ll_tok_of(scope, args.get(0)) else {
        return;
    };
    let Some(idx_u32) = args.get(1).uint32_value(scope) else {
        return;
    };
    let mut toks = len_list_toks(scope, global, args.this());
    if (idx_u32 as usize) >= toks.len() {
        oor_list(scope, "SVGLengthList", "replaceItem", &idx_u32.to_string());
        return;
    }
    let at = idx_u32 as usize;
    toks[at] = tk;
    let bag = svg_bag_ensure(scope, global, args.this().into());
    ll_ser(scope, bag, &toks);
    let items = ll_items(scope, global, args.this());
    if let Some(it) = items.get_index(scope, at as u32) {
        rv.set(it);
    }
}

unsafe extern "C" fn cb_mk_svg_length_list(info: *const FunctionCallbackInfo) {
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
    rv.set(mk_svg_length_list(scope, global, el, &attr).into());
}

// ---------- SVGNumberList (刀64) --------------------------------------------

fn parse_num_list(s: &str) -> Vec<f64> {
    let t = s.trim();
    if t.is_empty() {
        return Vec::new();
    }
    t.split(|c: char| c.is_whitespace() || c == ',')
        .filter(|tk| !tk.is_empty())
        .map(|tk| parse_svg_num(tk).unwrap_or(0.0))
        .collect()
}

pub(crate) fn num_list_toks(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    list_obj: Local<'_, v8::Object>,
) -> Vec<f64> {
    let bag = svg_bag_ensure(scope, global, list_obj.into());
    let attr = get_prop(scope, bag, "attr")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let cur = get_prop(scope, bag, "el")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|el| el_get_attr(scope, el, &attr))
        .unwrap_or_default();
    let cur_v8 = v8_str(scope, &cur);
    let same = get_prop(scope, bag, "lastS")
        .map(|v| v.strict_equals(cur_v8.into()))
        .unwrap_or(false);
    if same {
        if let Some(ta) =
            get_prop(scope, bag, "tA").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let mut out = Vec::with_capacity(ta.length() as usize);
            for i in 0..ta.length() {
                out.push(
                    ta.get_index(scope, i)
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0),
                );
            }
            return out;
        }
    }
    let parsed = parse_num_list(&cur);
    let ta = v8::Array::new(scope, parsed.len() as i32);
    for (i, &n) in parsed.iter().enumerate() {
        let nv = v8::Number::new(scope, n);
        ta.set_index(scope, i as u32, nv.into());
    }
    set_prop(scope, bag, "tA", ta.into());
    let nl = v8::null(scope);
    set_prop(scope, bag, "itA", nl.into());
    set_prop(scope, bag, "lastS", cur_v8.into());
    parsed
}

fn nl_ser(scope: &mut v8::PinScope<'_, '_>, bag: Local<'_, v8::Object>, toks: &[f64]) {
    let ta = v8::Array::new(scope, toks.len() as i32);
    for (i, &n) in toks.iter().enumerate() {
        let nv = v8::Number::new(scope, n);
        ta.set_index(scope, i as u32, nv.into());
    }
    set_prop(scope, bag, "tA", ta.into());
    let nl = v8::null(scope);
    set_prop(scope, bag, "itA", nl.into());
    let attr = get_prop(scope, bag, "attr")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if let Some(el) = get_prop(scope, bag, "el")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if !attr.is_empty() {
            let parts: Vec<String> = toks.iter().map(|&n| fmt_num(scope, n)).collect();
            el_set_attr(scope, el, &attr, &parts.join(" "));
            let after = el_get_attr(scope, el, &attr).unwrap_or_default();
            set_str(scope, bag, "lastS", &after);
        }
    }
}

pub(crate) fn num_list_set_tok(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    list_obj: Local<'_, v8::Object>,
    idx: usize,
    v: f64,
) {
    let mut toks = num_list_toks(scope, global, list_obj);
    if idx < toks.len() {
        toks[idx] = v;
    }
    let bag = svg_bag_ensure(scope, global, list_obj.into());
    nl_ser(scope, bag, &toks);
}

fn nl_items<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    list_obj: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    let toks = num_list_toks(scope, global, list_obj);
    let bag = svg_bag_ensure(scope, global, list_obj.into());
    if let Some(ita) = get_prop(scope, bag, "itA")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        if ita.length() as usize == toks.len() {
            return ita;
        }
    }
    let ita = v8::Array::new(scope, toks.len() as i32);
    for i in 0..toks.len() {
        let item = mk_svg_number(scope, global);
        let ibag = svg_bag_ensure(scope, global, item.into());
        set_prop(scope, ibag, "lstO", list_obj.into());
        set_num(scope, ibag, "lstI", i as f64);
        ita.set_index(scope, i as u32, item.into());
    }
    set_prop(scope, bag, "itA", ita.into());
    ita
}

fn nl_val_of(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> Option<f64> {
    let n = if let Ok(o) = Local::<v8::Object>::try_from(val) {
        if let Some(vn) = get_prop(scope, o, "value").filter(|v| v.is_number()) {
            vn.number_value(scope)?
        } else {
            val.number_value(scope)?
        }
    } else {
        val.number_value(scope)?
    };
    Some(if n.is_nan() || n == 0.0 { 0.0 } else { n })
}

pub(crate) fn mk_svg_number_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
    attr: &str,
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, "SVGNumberList");
    let bag = svg_bag_ensure(scope, global, o.into());
    if let Some(e) = el {
        set_prop(scope, bag, "el", e.into());
    }
    set_str(scope, bag, "attr", attr);
    o
}

// Mode in data: 0=len, 1=append, 2=clear, 3=getItem, 4=init, 5=insert, 6=remove, 7=replace
unsafe extern "C" fn cb_nl_dispatch(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    match mode {
        0 => {
            let toks = num_list_toks(scope, global, this);
            rv.set(v8::Integer::new_from_unsigned(scope, toks.len() as u32).into());
        }
        1 => {
            if args.length() < 1 {
                svg_throw_type(
                    scope,
                    "Failed to execute 'appendItem' on 'SVGNumberList': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Some(nv) = nl_val_of(scope, args.get(0)) else {
                return;
            };
            let mut toks = num_list_toks(scope, global, this);
            toks.push(nv);
            let bag = svg_bag_ensure(scope, global, this.into());
            nl_ser(scope, bag, &toks);
            let items = nl_items(scope, global, this);
            if let Some(last) = items.get_index(scope, items.length() - 1) {
                rv.set(last);
            }
        }
        2 => {
            let bag = svg_bag_ensure(scope, global, this.into());
            nl_ser(scope, bag, &[]);
        }
        3 => {
            if args.length() < 1 {
                svg_throw_type(
                    scope,
                    "Failed to execute 'getItem' on 'SVGNumberList': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Some(idx_u32) = args.get(0).uint32_value(scope) else {
                return;
            };
            let items = nl_items(scope, global, this);
            if idx_u32 >= items.length() {
                oor_list(scope, "SVGNumberList", "getItem", &idx_u32.to_string());
                return;
            }
            if let Some(it) = items.get_index(scope, idx_u32) {
                rv.set(it);
            }
        }
        4 => {
            if args.length() < 1 {
                svg_throw_type(
                    scope,
                    "Failed to execute 'initialize' on 'SVGNumberList': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Some(nv) = nl_val_of(scope, args.get(0)) else {
                return;
            };
            let bag = svg_bag_ensure(scope, global, this.into());
            nl_ser(scope, bag, &[nv]);
            let items = nl_items(scope, global, this);
            if let Some(first) = items.get_index(scope, 0) {
                rv.set(first);
            }
        }
        5 => {
            if args.length() < 2 {
                svg_throw_type(
                    scope,
                    &format!(
                        "Failed to execute 'insertItemBefore' on 'SVGNumberList': 2 arguments required, but only {} present.",
                        args.length()
                    ),
                );
                return;
            }
            let Some(nv) = nl_val_of(scope, args.get(0)) else {
                return;
            };
            let Some(idx_u32) = args.get(1).uint32_value(scope) else {
                return;
            };
            let mut toks = num_list_toks(scope, global, this);
            let at = (idx_u32 as usize).min(toks.len());
            toks.insert(at, nv);
            let bag = svg_bag_ensure(scope, global, this.into());
            nl_ser(scope, bag, &toks);
            let items = nl_items(scope, global, this);
            if let Some(it) = items.get_index(scope, at as u32) {
                rv.set(it);
            }
        }
        6 => {
            if args.length() < 1 {
                svg_throw_type(
                    scope,
                    "Failed to execute 'removeItem' on 'SVGNumberList': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Some(idx_u32) = args.get(0).uint32_value(scope) else {
                return;
            };
            let mut toks = num_list_toks(scope, global, this);
            if (idx_u32 as usize) >= toks.len() {
                oor_list(scope, "SVGNumberList", "removeItem", &idx_u32.to_string());
                return;
            }
            let at = idx_u32 as usize;
            let gone = nl_items(scope, global, this).get_index(scope, at as u32);
            toks.remove(at);
            let bag = svg_bag_ensure(scope, global, this.into());
            nl_ser(scope, bag, &toks);
            if let Some(g) = gone {
                rv.set(g);
            }
        }
        _ => {
            if args.length() < 2 {
                svg_throw_type(
                    scope,
                    &format!(
                        "Failed to execute 'replaceItem' on 'SVGNumberList': 2 arguments required, but only {} present.",
                        args.length()
                    ),
                );
                return;
            }
            let Some(nv) = nl_val_of(scope, args.get(0)) else {
                return;
            };
            let Some(idx_u32) = args.get(1).uint32_value(scope) else {
                return;
            };
            let mut toks = num_list_toks(scope, global, this);
            if (idx_u32 as usize) >= toks.len() {
                oor_list(scope, "SVGNumberList", "replaceItem", &idx_u32.to_string());
                return;
            }
            let at = idx_u32 as usize;
            toks[at] = nv;
            let bag = svg_bag_ensure(scope, global, this.into());
            nl_ser(scope, bag, &toks);
            let items = nl_items(scope, global, this);
            if let Some(it) = items.get_index(scope, at as u32) {
                rv.set(it);
            }
        }
    }
}

unsafe extern "C" fn cb_mk_svg_number_list(info: *const FunctionCallbackInfo) {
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
    rv.set(mk_svg_number_list(scope, global, el, &attr).into());
}

pub(crate) fn install_svg_lists(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    super::svg_point_list_d1q::install_svg_point_and_xf_lists(scope, global);
    if let Some((_, p)) = svg_proto(scope, global, "SVGStringList") {
        svg_dacc(scope, p, "length", cb_sl_len_get, None, None);
        svg_dacc(scope, p, "numberOfItems", cb_sl_len_get, None, None);
        svg_dmth(scope, p, "appendItem", 1, cb_sl_append, None);
        svg_dmth(scope, p, "clear", 0, cb_sl_clear, None);
        svg_dmth(scope, p, "getItem", 1, cb_sl_get_item, None);
        svg_dmth(scope, p, "initialize", 1, cb_sl_initialize, None);
        svg_dmth(scope, p, "insertItemBefore", 2, cb_sl_insert_before, None);
        svg_dmth(scope, p, "removeItem", 1, cb_sl_remove_item, None);
        svg_dmth(scope, p, "replaceItem", 2, cb_sl_replace_item, None);
        if let Some(f) = make_native_fn(scope, cb_mk_svg_string_list, "", 0, None) {
            install_hidden_val(scope, global, "__diting_svgStringList", f.into());
        }
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGLengthList") {
        svg_dacc(scope, p, "length", cb_ll_len_get, None, None);
        svg_dacc(scope, p, "numberOfItems", cb_ll_len_get, None, None);
        svg_dmth(scope, p, "appendItem", 1, cb_ll_append, None);
        svg_dmth(scope, p, "clear", 0, cb_ll_clear, None);
        svg_dmth(scope, p, "getItem", 1, cb_ll_get_item, None);
        svg_dmth(scope, p, "initialize", 1, cb_ll_initialize, None);
        svg_dmth(scope, p, "insertItemBefore", 2, cb_ll_insert_before, None);
        svg_dmth(scope, p, "removeItem", 1, cb_ll_remove_item, None);
        svg_dmth(scope, p, "replaceItem", 2, cb_ll_replace_item, None);
        if let Some(f) = make_native_fn(scope, cb_mk_svg_length_list, "", 0, None) {
            install_hidden_val(scope, global, "__diting_svgLengthList", f.into());
        }
    }

    if let Some((_, p)) = svg_proto(scope, global, "SVGNumberList") {
        let m0 = v8::Integer::new(scope, 0);
        svg_dacc(scope, p, "length", cb_nl_dispatch, None, Some(m0.into()));
        svg_dacc(
            scope,
            p,
            "numberOfItems",
            cb_nl_dispatch,
            None,
            Some(m0.into()),
        );
        for (mname, arity, mode) in [
            ("appendItem", 1, 1),
            ("clear", 0, 2),
            ("getItem", 1, 3),
            ("initialize", 1, 4),
            ("insertItemBefore", 2, 5),
            ("removeItem", 1, 6),
            ("replaceItem", 2, 7),
        ] {
            let mv = v8::Integer::new(scope, mode);
            svg_dmth(scope, p, mname, arity, cb_nl_dispatch, Some(mv.into()));
        }
        if let Some(f) = make_native_fn(scope, cb_mk_svg_number_list, "", 0, None) {
            install_hidden_val(scope, global, "__diting_svgNumberList", f.into());
        }
    }
}
