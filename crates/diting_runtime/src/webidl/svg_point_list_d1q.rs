//! Phase D1q: Native `SVGPointList`, `SVGPolygonElement`/`SVGPolylineElement`
//! `.points` & `.animatedPoints`, and `SVGTransformList`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::{set_bool, set_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, new_weak_map, wm_get, wm_set, RawCb};
use super::svg_lists_d1q::{oor_list, parse_canonical_uint, reflect_get};
use super::svg_values_d1q::{
    check_svg_iface, el_get_attr, el_rm_attr, el_set_attr, fmt_num, get_num,
    install_svg_point_illegal_ctor, is_proto_in_chain, mk_svg_point, mk_svg_transform,
    new_with_proto, parse_svg_num, set_num, svg_bag_ensure, svg_bag_get, svg_dacc, svg_dmth,
    svg_point_store, svg_proto, svg_throw_dom, svg_throw_type, xf_apply_matrix_val, xf_read_state,
    xf_set_state,
};

pub(crate) fn svg_point_list_external_refs() -> [RawCb; 25] {
    [
        cb_pl_px_get,
        cb_pl_px_has,
        cb_pl_px_own_keys,
        cb_pl_px_gopd,
        cb_pl_len_get,
        cb_pl_append,
        cb_pl_clear,
        cb_pl_get_item,
        cb_pl_initialize,
        cb_pl_insert_before,
        cb_pl_remove_item,
        cb_pl_replace_item,
        cb_poly_points_get,
        cb_poly_anim_points_get,
        cb_tl_len_get,
        cb_tl_append,
        cb_tl_clear,
        cb_tl_consolidate,
        cb_tl_create_from_matrix,
        cb_tl_get_item,
        cb_tl_initialize,
        cb_tl_insert_before,
        cb_tl_remove_item,
        cb_tl_replace_item,
        cb_mk_svg_transform_list,
    ]
}

// ---------- SVGPointList (刀91) ---------------------------------------------

fn pl_wms<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(
    Local<'s, v8::Object>,
    Local<'s, v8::Object>,
    Local<'s, v8::Object>,
)> {
    let arr = get_prop(scope, global, "__diting_pl_wms")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let plst = arr
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let plelc = arr
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let store_wm = arr
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    Some((plst, plelc, store_wm))
}

fn pl_parse_stores<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    attr_opt: Option<&str>,
) -> Local<'s, v8::Array> {
    let Some(a) = attr_opt else {
        return v8::Array::new(scope, 0);
    };
    let mut vals = Vec::new();
    for tk in a
        .trim()
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|p| !p.is_empty())
    {
        let Some(v) = parse_svg_num(tk) else {
            return v8::Array::new(scope, 0);
        };
        vals.push(v);
    }
    let pairs = vals.len() / 2;
    let out = v8::Array::new(scope, pairs as i32);
    for p in 0..pairs {
        let st = v8::Object::new(scope);
        set_num(scope, st, "x", vals[p * 2]);
        set_num(scope, st, "y", vals[p * 2 + 1]);
        out.set_index(scope, p as u32, st.into());
    }
    out
}

fn pl_sync(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) {
    let Some((_, _, store_wm)) = pl_wms(scope, global) else {
        return;
    };
    let Some(el) = get_prop(scope, st, "el").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ak = v8_str(scope, "points");
    let raw_attr = call_method(scope, el, "getAttribute", &[ak.into()])
        .unwrap_or_else(|| v8::null(scope).into());
    let last_val = get_prop(scope, st, "last").unwrap_or_else(|| v8::undefined(scope).into());
    if raw_attr.strict_equals(last_val) {
        return;
    }
    if let Some(old_stores) =
        get_prop(scope, st, "stores").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let n = old_stores.length();
        let undef = v8::undefined(scope);
        for i in 0..n {
            if let Some(s) = old_stores.get_index(scope, i) {
                wm_set(scope, store_wm, s, undef.into());
            }
        }
    }
    let attr_str = if raw_attr.is_null_or_undefined() {
        None
    } else {
        raw_attr
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
    };
    let new_stores = pl_parse_stores(scope, attr_str.as_deref());
    let m = new_stores.length();
    for i in 0..m {
        if let Some(s) = new_stores.get_index(scope, i) {
            wm_set(scope, store_wm, s, st.into());
        }
    }
    set_prop(scope, st, "stores", new_stores.into());
    set_prop(scope, st, "last", raw_attr);
}

fn pl_commit(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) {
    let Some(el) = get_prop(scope, st, "el").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(stores) =
        get_prop(scope, st, "stores").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let n = stores.length();
    if n == 0 {
        el_rm_attr(scope, el, "points");
        let nl = v8::null(scope);
        set_prop(scope, st, "last", nl.into());
        return;
    }
    let mut parts = Vec::with_capacity(n as usize);
    for i in 0..n {
        if let Some(so) = stores
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let x = get_num(scope, so, "x").unwrap_or(0.0);
            let y = get_num(scope, so, "y").unwrap_or(0.0);
            parts.push(format!("{} {}", fmt_num(scope, x), fmt_num(scope, y)));
        }
    }
    let joined = parts.join(" ");
    el_set_attr(scope, el, "points", &joined);
    set_str(scope, st, "last", &joined);
}

pub(crate) fn pl_item_flush(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    store: Local<'_, v8::Object>,
) {
    let Some((_, _, store_wm)) = pl_wms(scope, global) else {
        return;
    };
    if let Some(st) = wm_get(scope, store_wm, store.into())
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        pl_sync(scope, global, st);
        pl_commit(scope, st);
    }
}

fn pl_mk<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    ro: bool,
) -> Option<Local<'s, v8::Value>> {
    let (plst, _, _) = pl_wms(scope, global)?;
    let st = v8::Object::new(scope);
    set_prop(scope, st, "el", el.into());
    set_bool(scope, st, "ro", ro);
    let empty = v8::Array::new(scope, 0);
    set_prop(scope, st, "stores", empty.into());
    let undef = v8::undefined(scope);
    set_prop(scope, st, "last", undef.into());

    let target = new_with_proto(scope, global, "SVGPointList");
    let handler = v8::Object::new(scope);
    for (tname, tcb) in [
        ("get", cb_pl_px_get as RawCb),
        ("has", cb_pl_px_has as RawCb),
        ("ownKeys", cb_pl_px_own_keys as RawCb),
        ("getOwnPropertyDescriptor", cb_pl_px_gopd as RawCb),
    ] {
        if let Some(tf) = v8::Function::builder_raw(tcb)
            .data(st.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            set_prop(scope, handler, tname, tf.into());
        }
    }
    let px = super::dispatch::new_platform_proxy(scope, target, handler)?;
    wm_set(scope, plst, px.into(), st.into());
    Some(px.into())
}

fn pl_st_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    self_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let (plst, _, _) = pl_wms(scope, global)?;
    let st = wm_get(scope, plst, self_val)
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if st.is_none() {
        svg_throw_type(scope, "Illegal invocation");
    }
    st
}

fn pl_arg_n(
    scope: &mut v8::PinScope<'_, '_>,
    args: &FunctionCallbackArguments<'_>,
    need: i32,
    method: &str,
) -> bool {
    if args.length() < need {
        svg_throw_type(
            scope,
            &format!(
                "Failed to execute '{method}' on 'SVGPointList': {need} argument{} required, but only {} present.",
                if need > 1 { "s" } else { "" },
                args.length()
            ),
        );
        return false;
    }
    true
}

fn pl_store_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    method: &str,
) -> Option<Local<'s, v8::Object>> {
    let (_, pt_proto) = svg_proto(scope, global, "SVGPoint")?;
    if !is_proto_in_chain(scope, val, pt_proto) {
        svg_throw_type(
            scope,
            &format!(
                "Failed to execute '{method}' on 'SVGPointList': parameter 1 is not of type 'SVGPoint'."
            ),
        );
        return None;
    }
    svg_point_store(scope, global, val)
}

fn pl_check_writable(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Object>,
    method: &str,
) -> bool {
    let ro = get_prop(scope, st, "ro")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if ro {
        svg_throw_dom(
            scope,
            &format!("Failed to execute '{method}' on 'SVGPointList': This object is read-only."),
            "NoModificationAllowedError",
        );
        return false;
    }
    true
}

fn pl_throw_oor(scope: &mut v8::PinScope<'_, '_>, idx: u32, len: u32, method: &str) {
    let eq = if idx == len { "or equal to " } else { "" };
    svg_throw_dom(
        scope,
        &format!(
            "Failed to execute '{method}' on 'SVGPointList': The index provided ({idx}) is greater than {eq}the maximum bound ({len})."
        ),
        "IndexSizeError",
    );
}

unsafe extern "C" fn cb_pl_px_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let receiver = args.get(2);
    let global = scope.get_current_context().global(scope);
    pl_sync(scope, global, st);
    if prop.is_string() {
        let s = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_canonical_uint(&s) {
            if let Some(stores) =
                get_prop(scope, st, "stores").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                if (idx as u32) < stores.length() {
                    let ro = get_prop(scope, st, "ro")
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                    let so = stores
                        .get_index(scope, idx as u32)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    rv.set(mk_svg_point(scope, global, so, ro).into());
                } else {
                    rv.set_undefined();
                }
                return;
            }
        }
    }
    if let Some(v) = reflect_get(scope, global, target, prop, receiver) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_pl_px_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    pl_sync(scope, global, st);
    if prop.is_string() {
        let s = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_canonical_uint(&s) {
            let len = get_prop(scope, st, "stores")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .map(|a| a.length() as usize)
                .unwrap_or(0);
            rv.set_bool(idx < len);
            return;
        }
    }
    rv.set_bool(target.has(scope, prop).unwrap_or(false));
}

unsafe extern "C" fn cb_pl_px_own_keys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    pl_sync(scope, global, st);
    let len = get_prop(scope, st, "stores")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .map(|a| a.length())
        .unwrap_or(0);
    let out = v8::Array::new(scope, len as i32);
    for i in 0..len {
        let k = v8_str(scope, &i.to_string());
        out.set_index(scope, i, k.into());
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_pl_px_gopd(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(st) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    pl_sync(scope, global, st);
    if prop.is_string() {
        let s = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_canonical_uint(&s) {
            if let Some(stores) =
                get_prop(scope, st, "stores").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                if (idx as u32) < stores.length() {
                    let ro = get_prop(scope, st, "ro")
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false);
                    let so = stores
                        .get_index(scope, idx as u32)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    let pt = mk_svg_point(scope, global, so, ro);
                    let d = v8::Object::new(scope);
                    set_prop(scope, d, "value", pt.into());
                    set_bool(scope, d, "writable", true);
                    set_bool(scope, d, "enumerable", true);
                    set_bool(scope, d, "configurable", true);
                    rv.set(d.into());
                } else {
                    rv.set_undefined();
                }
                return;
            }
        }
    }
    if let Ok(nm) = Local::<Name>::try_from(prop) {
        if let Some(d) = target.get_own_property_descriptor(scope, nm) {
            rv.set(d);
        }
    }
}

unsafe extern "C" fn cb_pl_len_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = pl_st_of(scope, global, args.this().into()) else {
        return;
    };
    pl_sync(scope, global, st);
    let len = get_prop(scope, st, "stores")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .map(|a| a.length())
        .unwrap_or(0);
    rv.set(v8::Integer::new_from_unsigned(scope, len).into());
}

unsafe extern "C" fn cb_pl_append(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = pl_st_of(scope, global, args.this().into()) else {
        return;
    };
    if !pl_arg_n(scope, &args, 1, "appendItem") {
        return;
    }
    let Some(store) = pl_store_of(scope, global, args.get(0), "appendItem") else {
        return;
    };
    if !pl_check_writable(scope, st, "appendItem") {
        return;
    }
    pl_sync(scope, global, st);
    let Some((_, _, store_wm)) = pl_wms(scope, global) else {
        return;
    };
    if let Some(stores) =
        get_prop(scope, st, "stores").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let len = stores.length();
        stores.set_index(scope, len, store.into());
        wm_set(scope, store_wm, store.into(), st.into());
        pl_commit(scope, st);
        rv.set(mk_svg_point(scope, global, Some(store), false).into());
    }
}

unsafe extern "C" fn cb_pl_clear(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = pl_st_of(scope, global, args.this().into()) else {
        return;
    };
    if !pl_check_writable(scope, st, "clear") {
        return;
    }
    pl_sync(scope, global, st);
    let Some((_, _, store_wm)) = pl_wms(scope, global) else {
        return;
    };
    if let Some(stores) =
        get_prop(scope, st, "stores").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let undef = v8::undefined(scope);
        for i in 0..stores.length() {
            if let Some(s) = stores.get_index(scope, i) {
                wm_set(scope, store_wm, s, undef.into());
            }
        }
    }
    let empty = v8::Array::new(scope, 0);
    set_prop(scope, st, "stores", empty.into());
    pl_commit(scope, st);
}

unsafe extern "C" fn cb_pl_get_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = pl_st_of(scope, global, args.this().into()) else {
        return;
    };
    if !pl_arg_n(scope, &args, 1, "getItem") {
        return;
    }
    pl_sync(scope, global, st);
    let Some(idx) = args.get(0).uint32_value(scope) else {
        return;
    };
    let Some(stores) =
        get_prop(scope, st, "stores").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let len = stores.length();
    if idx >= len {
        pl_throw_oor(scope, idx, len, "getItem");
        return;
    }
    let ro = get_prop(scope, st, "ro")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let so = stores
        .get_index(scope, idx)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    rv.set(mk_svg_point(scope, global, so, ro).into());
}

unsafe extern "C" fn cb_pl_initialize(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = pl_st_of(scope, global, args.this().into()) else {
        return;
    };
    if !pl_arg_n(scope, &args, 1, "initialize") {
        return;
    }
    let Some(store) = pl_store_of(scope, global, args.get(0), "initialize") else {
        return;
    };
    if !pl_check_writable(scope, st, "initialize") {
        return;
    }
    pl_sync(scope, global, st);
    let Some((_, _, store_wm)) = pl_wms(scope, global) else {
        return;
    };
    if let Some(old) =
        get_prop(scope, st, "stores").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let undef = v8::undefined(scope);
        for i in 0..old.length() {
            if let Some(s) = old.get_index(scope, i) {
                wm_set(scope, store_wm, s, undef.into());
            }
        }
    }
    let one = v8::Array::new(scope, 1);
    one.set_index(scope, 0, store.into());
    wm_set(scope, store_wm, store.into(), st.into());
    set_prop(scope, st, "stores", one.into());
    pl_commit(scope, st);
    rv.set(mk_svg_point(scope, global, Some(store), false).into());
}

unsafe extern "C" fn cb_pl_insert_before(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = pl_st_of(scope, global, args.this().into()) else {
        return;
    };
    if !pl_arg_n(scope, &args, 2, "insertItemBefore") {
        return;
    }
    let Some(store) = pl_store_of(scope, global, args.get(0), "insertItemBefore") else {
        return;
    };
    if !pl_check_writable(scope, st, "insertItemBefore") {
        return;
    }
    pl_sync(scope, global, st);
    let Some(raw_idx) = args.get(1).uint32_value(scope) else {
        return;
    };
    let Some((_, _, store_wm)) = pl_wms(scope, global) else {
        return;
    };
    let Some(old) =
        get_prop(scope, st, "stores").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let len = old.length();
    let idx = raw_idx.min(len);
    let next = v8::Array::new(scope, (len + 1) as i32);
    for i in 0..idx {
        if let Some(v) = old.get_index(scope, i) {
            next.set_index(scope, i, v);
        }
    }
    next.set_index(scope, idx, store.into());
    for i in idx..len {
        if let Some(v) = old.get_index(scope, i) {
            next.set_index(scope, i + 1, v);
        }
    }
    wm_set(scope, store_wm, store.into(), st.into());
    set_prop(scope, st, "stores", next.into());
    pl_commit(scope, st);
    rv.set(mk_svg_point(scope, global, Some(store), false).into());
}

unsafe extern "C" fn cb_pl_remove_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = pl_st_of(scope, global, args.this().into()) else {
        return;
    };
    if !pl_arg_n(scope, &args, 1, "removeItem") {
        return;
    }
    if !pl_check_writable(scope, st, "removeItem") {
        return;
    }
    pl_sync(scope, global, st);
    let Some(idx) = args.get(0).uint32_value(scope) else {
        return;
    };
    let Some((_, _, store_wm)) = pl_wms(scope, global) else {
        return;
    };
    let Some(old) =
        get_prop(scope, st, "stores").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let len = old.length();
    if idx >= len {
        pl_throw_oor(scope, idx, len, "removeItem");
        return;
    }
    let removed = old
        .get_index(scope, idx)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let next = v8::Array::new(scope, (len - 1) as i32);
    let mut out_i = 0u32;
    for i in 0..len {
        if i != idx {
            if let Some(v) = old.get_index(scope, i) {
                next.set_index(scope, out_i, v);
            }
            out_i += 1;
        }
    }
    if let Some(rm) = removed {
        let undef = v8::undefined(scope);
        wm_set(scope, store_wm, rm.into(), undef.into());
    }
    set_prop(scope, st, "stores", next.into());
    pl_commit(scope, st);
    rv.set(mk_svg_point(scope, global, removed, false).into());
}

unsafe extern "C" fn cb_pl_replace_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = pl_st_of(scope, global, args.this().into()) else {
        return;
    };
    if !pl_arg_n(scope, &args, 2, "replaceItem") {
        return;
    }
    let Some(store) = pl_store_of(scope, global, args.get(0), "replaceItem") else {
        return;
    };
    if !pl_check_writable(scope, st, "replaceItem") {
        return;
    }
    pl_sync(scope, global, st);
    let Some(idx) = args.get(1).uint32_value(scope) else {
        return;
    };
    let Some((_, _, store_wm)) = pl_wms(scope, global) else {
        return;
    };
    let Some(stores) =
        get_prop(scope, st, "stores").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let len = stores.length();
    if idx >= len {
        pl_throw_oor(scope, idx, len, "replaceItem");
        return;
    }
    if let Some(old_s) = stores.get_index(scope, idx) {
        let undef = v8::undefined(scope);
        wm_set(scope, store_wm, old_s, undef.into());
    }
    stores.set_index(scope, idx, store.into());
    wm_set(scope, store_wm, store.into(), st.into());
    pl_commit(scope, st);
    rv.set(mk_svg_point(scope, global, Some(store), false).into());
}

fn poly_points_impl(info: *const FunctionCallbackInfo, ro: bool) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let cn = args
        .data()
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let global = scope.get_current_context().global(scope);
    let Some(el) = check_svg_iface(scope, global, args.this().into(), &cn) else {
        return;
    };
    let Some((_, plelc, _)) = pl_wms(scope, global) else {
        return;
    };
    let cache = match wm_get(scope, plelc, el.into())
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(c) => c,
        None => {
            let c = v8::Object::new(scope);
            wm_set(scope, plelc, el.into(), c.into());
            c
        }
    };
    let slot = if ro { "anim" } else { "pts" };
    if let Some(hit) = get_prop(scope, cache, slot).filter(|v| !v.is_null_or_undefined()) {
        rv.set(hit);
        return;
    }
    if let Some(px) = pl_mk(scope, global, el, ro) {
        set_prop(scope, cache, slot, px);
        rv.set(px);
    }
}

unsafe extern "C" fn cb_poly_points_get(info: *const FunctionCallbackInfo) {
    poly_points_impl(info, false);
}

unsafe extern "C" fn cb_poly_anim_points_get(info: *const FunctionCallbackInfo) {
    poly_points_impl(info, true);
}

// ---------- SVGTransformList ------------------------------------------------

fn parse_transform_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    src: &str,
) -> Local<'s, v8::Array> {
    let mut items = Vec::new();
    let mut rest = src;
    while let Some(open) = rest.find('(') {
        let head = rest[..open].trim_end();
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find(')') else {
            break;
        };
        let body = &after_open[..close];
        rest = &after_open[close + 1..];
        let fn_name = head
            .rsplit_once(|c: char| !c.is_ascii_alphabetic())
            .map(|(_, w)| w)
            .unwrap_or(head);
        if !matches!(
            fn_name,
            "matrix" | "translate" | "scale" | "rotate" | "skewX" | "skewY"
        ) {
            continue;
        }
        let nums: Vec<f64> = body
            .trim()
            .split(|c: char| c.is_whitespace() || c == ',')
            .filter(|t| !t.is_empty())
            .map(|t| t.parse::<f64>().unwrap_or(f64::NAN))
            .collect();
        let nz = |i: usize| -> f64 {
            let v = nums.get(i).copied().unwrap_or(0.0);
            if v.is_nan() || v == 0.0 {
                0.0
            } else {
                v
            }
        };
        let t = mk_svg_transform(scope, global);
        match fn_name {
            "matrix" if nums.len() >= 6 => {
                xf_set_state(
                    scope,
                    global,
                    t.into(),
                    [nz(0), nz(1), nz(2), nz(3), nz(4), nz(5)],
                    1,
                    0.0,
                );
            }
            "translate" => {
                xf_set_state(
                    scope,
                    global,
                    t.into(),
                    [1.0, 0.0, 0.0, 1.0, nz(0), nz(1)],
                    2,
                    0.0,
                );
            }
            "scale" => {
                let sx = if nums.is_empty() { 1.0 } else { nz(0) };
                let sy = if nums.len() > 1 { nz(1) } else { sx };
                xf_set_state(
                    scope,
                    global,
                    t.into(),
                    [sx, 0.0, 0.0, sy, 0.0, 0.0],
                    3,
                    0.0,
                );
            }
            "rotate" => {
                let a = nz(0);
                let cx = nz(1);
                let cy = nz(2);
                let r = a * std::f64::consts::PI / 180.0;
                let (s, c) = r.sin_cos();
                xf_set_state(
                    scope,
                    global,
                    t.into(),
                    [c, s, -s, c, cx - c * cx + s * cy, cy - s * cx - c * cy],
                    4,
                    a,
                );
            }
            "skewX" => {
                let a = nz(0);
                let tn = (a * std::f64::consts::PI / 180.0).tan();
                xf_set_state(scope, global, t.into(), [1.0, 0.0, tn, 1.0, 0.0, 0.0], 5, a);
            }
            "skewY" => {
                let a = nz(0);
                let tn = (a * std::f64::consts::PI / 180.0).tan();
                xf_set_state(scope, global, t.into(), [1.0, tn, 0.0, 1.0, 0.0, 0.0], 6, a);
            }
            _ => {}
        }
        items.push(t);
    }
    let arr = v8::Array::new(scope, items.len() as i32);
    for (i, it) in items.into_iter().enumerate() {
        arr.set_index(scope, i as u32, it.into());
    }
    arr
}

fn ser_one_transform(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    t: Local<'_, v8::Value>,
) -> String {
    let (tt, m, ta) = xf_read_state(scope, global, t);
    match tt {
        2 => format!(
            "translate({},{})",
            fmt_num(scope, m[4]),
            fmt_num(scope, m[5])
        ),
        3 => format!("scale({},{})", fmt_num(scope, m[0]), fmt_num(scope, m[3])),
        4 => format!("rotate({})", fmt_num(scope, ta)),
        5 => format!("skewX({})", fmt_num(scope, ta)),
        6 => format!("skewY({})", fmt_num(scope, ta)),
        _ => format!(
            "matrix({},{},{},{},{},{})",
            fmt_num(scope, m[0]),
            fmt_num(scope, m[1]),
            fmt_num(scope, m[2]),
            fmt_num(scope, m[3]),
            fmt_num(scope, m[4]),
            fmt_num(scope, m[5])
        ),
    }
}

fn tl_items<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
) -> Local<'s, v8::Array> {
    let bag = svg_bag_ensure(scope, global, this_val);
    let cur = get_prop(scope, bag, "el")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|el| {
            let attr = get_prop(scope, bag, "attr")
                .and_then(|x| x.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            el_get_attr(scope, el, &attr)
        })
        .unwrap_or_default();
    let cur_v8 = v8_str(scope, &cur);
    let same = get_prop(scope, bag, "lastS")
        .map(|v| v.strict_equals(cur_v8.into()))
        .unwrap_or(false);
    if same {
        if let Some(arr) =
            get_prop(scope, bag, "arr").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            return arr;
        }
    }
    let arr = parse_transform_list(scope, global, &cur);
    set_prop(scope, bag, "arr", arr.into());
    set_prop(scope, bag, "lastS", cur_v8.into());
    arr
}

fn tl_sync_attr(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_val: Local<'_, v8::Value>,
) {
    let Some(bag) = svg_bag_get(scope, global, this_val) else {
        return;
    };
    let Some(el) = get_prop(scope, bag, "el")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let attr = get_prop(scope, bag, "attr")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if attr.is_empty() {
        return;
    }
    let arr_opt = get_prop(scope, bag, "arr").and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let mut parts = Vec::new();
    if let Some(arr) = arr_opt {
        for i in 0..arr.length() {
            if let Some(it) = arr.get_index(scope, i) {
                parts.push(ser_one_transform(scope, global, it));
            }
        }
    }
    let joined = parts.join(" ");
    el_set_attr(scope, el, &attr, &joined);
    let after = el_get_attr(scope, el, &attr).unwrap_or_default();
    set_str(scope, bag, "lastS", &after);
}

pub(crate) fn mk_svg_transform_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
    attr: &str,
) -> Local<'s, v8::Object> {
    let o = new_with_proto(scope, global, "SVGTransformList");
    let bag = svg_bag_ensure(scope, global, o.into());
    if let Some(e) = el {
        set_prop(scope, bag, "el", e.into());
    }
    set_str(scope, bag, "attr", attr);
    o
}

unsafe extern "C" fn cb_tl_len_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let a = tl_items(scope, global, args.this().into());
    rv.set(v8::Integer::new_from_unsigned(scope, a.length()).into());
}

unsafe extern "C" fn cb_tl_append(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        svg_throw_type(
            scope,
            "Failed to execute 'appendItem' on 'SVGTransformList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let t = args.get(0);
    let a = tl_items(scope, global, args.this().into());
    let len = a.length();
    a.set_index(scope, len, t);
    tl_sync_attr(scope, global, args.this().into());
    rv.set(t);
}

unsafe extern "C" fn cb_tl_clear(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    let empty = v8::Array::new(scope, 0);
    set_prop(scope, bag, "arr", empty.into());
    tl_sync_attr(scope, global, args.this().into());
}

unsafe extern "C" fn cb_tl_consolidate(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let a = tl_items(scope, global, args.this().into());
    let len = a.length();
    if len == 0 {
        rv.set_null();
        return;
    }
    let mut acc = [1.0f64, 0.0, 0.0, 1.0, 0.0, 0.0];
    for i in 0..len {
        if let Some(it) = a.get_index(scope, i) {
            let (_, n, _) = xf_read_state(scope, global, it);
            acc = [
                acc[0] * n[0] + acc[2] * n[1],
                acc[1] * n[0] + acc[3] * n[1],
                acc[0] * n[2] + acc[2] * n[3],
                acc[1] * n[2] + acc[3] * n[3],
                acc[0] * n[4] + acc[2] * n[5] + acc[4],
                acc[1] * n[4] + acc[3] * n[5] + acc[5],
            ];
        }
    }
    let t = mk_svg_transform(scope, global);
    xf_set_state(scope, global, t.into(), acc, 1, 0.0);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    let one = v8::Array::new(scope, 1);
    one.set_index(scope, 0, t.into());
    set_prop(scope, bag, "arr", one.into());
    tl_sync_attr(scope, global, args.this().into());
    rv.set(t.into());
}

unsafe extern "C" fn cb_tl_create_from_matrix(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        svg_throw_type(
            scope,
            "Failed to execute 'createSVGTransformFromMatrix' on 'SVGTransformList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let t = mk_svg_transform(scope, global);
    xf_apply_matrix_val(scope, global, t.into(), args.get(0));
    rv.set(t.into());
}

unsafe extern "C" fn cb_tl_get_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        svg_throw_type(
            scope,
            "Failed to execute 'getItem' on 'SVGTransformList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let Some(idx_u32) = args.get(0).uint32_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let a = tl_items(scope, global, args.this().into());
    if idx_u32 >= a.length() {
        oor_list(scope, "SVGTransformList", "getItem", &idx_u32.to_string());
        return;
    }
    if let Some(it) = a.get_index(scope, idx_u32) {
        rv.set(it);
    }
}

unsafe extern "C" fn cb_tl_initialize(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        svg_throw_type(
            scope,
            "Failed to execute 'initialize' on 'SVGTransformList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let t = args.get(0);
    let bag = svg_bag_ensure(scope, global, args.this().into());
    let one = v8::Array::new(scope, 1);
    one.set_index(scope, 0, t);
    set_prop(scope, bag, "arr", one.into());
    tl_sync_attr(scope, global, args.this().into());
    rv.set(t);
}

unsafe extern "C" fn cb_tl_insert_before(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 2 {
        svg_throw_type(
            scope,
            &format!(
                "Failed to execute 'insertItemBefore' on 'SVGTransformList': 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return;
    }
    let Some(idx_u32) = args.get(1).uint32_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let t = args.get(0);
    let old = tl_items(scope, global, args.this().into());
    let len = old.length();
    let at = idx_u32.min(len);
    let next = v8::Array::new(scope, (len + 1) as i32);
    for i in 0..at {
        if let Some(v) = old.get_index(scope, i) {
            next.set_index(scope, i, v);
        }
    }
    next.set_index(scope, at, t);
    for i in at..len {
        if let Some(v) = old.get_index(scope, i) {
            next.set_index(scope, i + 1, v);
        }
    }
    let bag = svg_bag_ensure(scope, global, args.this().into());
    set_prop(scope, bag, "arr", next.into());
    tl_sync_attr(scope, global, args.this().into());
    rv.set(t);
}

unsafe extern "C" fn cb_tl_remove_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        svg_throw_type(
            scope,
            "Failed to execute 'removeItem' on 'SVGTransformList': 1 argument required, but only 0 present.",
        );
        return;
    }
    let Some(idx_u32) = args.get(0).uint32_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let old = tl_items(scope, global, args.this().into());
    let len = old.length();
    if idx_u32 >= len {
        oor_list(
            scope,
            "SVGTransformList",
            "removeItem",
            &idx_u32.to_string(),
        );
        return;
    }
    let at = idx_u32;
    let gone = old.get_index(scope, at);
    let next = v8::Array::new(scope, (len - 1) as i32);
    let mut oi = 0u32;
    for i in 0..len {
        if i != at {
            if let Some(v) = old.get_index(scope, i) {
                next.set_index(scope, oi, v);
            }
            oi += 1;
        }
    }
    let bag = svg_bag_ensure(scope, global, args.this().into());
    set_prop(scope, bag, "arr", next.into());
    tl_sync_attr(scope, global, args.this().into());
    if let Some(g) = gone {
        rv.set(g);
    }
}

unsafe extern "C" fn cb_tl_replace_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 2 {
        svg_throw_type(
            scope,
            &format!(
                "Failed to execute 'replaceItem' on 'SVGTransformList': 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return;
    }
    let Some(idx_u32) = args.get(1).uint32_value(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let t = args.get(0);
    let arr = tl_items(scope, global, args.this().into());
    let len = arr.length();
    if idx_u32 >= len {
        oor_list(
            scope,
            "SVGTransformList",
            "replaceItem",
            &idx_u32.to_string(),
        );
        return;
    }
    arr.set_index(scope, idx_u32, t);
    tl_sync_attr(scope, global, args.this().into());
    rv.set(t);
}

unsafe extern "C" fn cb_mk_svg_transform_list(info: *const FunctionCallbackInfo) {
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
    rv.set(mk_svg_transform_list(scope, global, el, &attr).into());
}

pub(crate) fn install_svg_point_and_xf_lists(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let (Some(w0), Some(w1), Some(w2)) = (
        new_weak_map(scope, global),
        new_weak_map(scope, global),
        new_weak_map(scope, global),
    ) {
        let arr = v8::Array::new(scope, 3);
        arr.set_index(scope, 0, w0.into());
        arr.set_index(scope, 1, w1.into());
        arr.set_index(scope, 2, w2.into());
        install_hidden_val(scope, global, "__diting_pl_wms", arr.into());
    }

    if let Some((_, pl)) = svg_proto(scope, global, "SVGPointList") {
        svg_dacc(scope, pl, "length", cb_pl_len_get, None, None);
        svg_dacc(scope, pl, "numberOfItems", cb_pl_len_get, None, None);
        svg_dmth(scope, pl, "appendItem", 1, cb_pl_append, None);
        svg_dmth(scope, pl, "clear", 0, cb_pl_clear, None);
        svg_dmth(scope, pl, "getItem", 1, cb_pl_get_item, None);
        svg_dmth(scope, pl, "initialize", 1, cb_pl_initialize, None);
        svg_dmth(scope, pl, "insertItemBefore", 2, cb_pl_insert_before, None);
        svg_dmth(scope, pl, "removeItem", 1, cb_pl_remove_item, None);
        svg_dmth(scope, pl, "replaceItem", 2, cb_pl_replace_item, None);

        for cn in ["SVGPolygonElement", "SVGPolylineElement"] {
            if let Some((_, p)) = svg_proto(scope, global, cn) {
                let cns = v8_str(scope, cn);
                svg_dacc(
                    scope,
                    p,
                    "points",
                    cb_poly_points_get,
                    None,
                    Some(cns.into()),
                );
                svg_dacc(
                    scope,
                    p,
                    "animatedPoints",
                    cb_poly_anim_points_get,
                    None,
                    Some(cns.into()),
                );
            }
        }
    }

    install_svg_point_illegal_ctor(scope, global);

    if let Some((_, p)) = svg_proto(scope, global, "SVGTransformList") {
        svg_dacc(scope, p, "length", cb_tl_len_get, None, None);
        svg_dacc(scope, p, "numberOfItems", cb_tl_len_get, None, None);
        svg_dmth(scope, p, "appendItem", 1, cb_tl_append, None);
        svg_dmth(scope, p, "clear", 0, cb_tl_clear, None);
        svg_dmth(scope, p, "consolidate", 0, cb_tl_consolidate, None);
        svg_dmth(
            scope,
            p,
            "createSVGTransformFromMatrix",
            1,
            cb_tl_create_from_matrix,
            None,
        );
        svg_dmth(scope, p, "getItem", 1, cb_tl_get_item, None);
        svg_dmth(scope, p, "initialize", 1, cb_tl_initialize, None);
        svg_dmth(scope, p, "insertItemBefore", 2, cb_tl_insert_before, None);
        svg_dmth(scope, p, "removeItem", 1, cb_tl_remove_item, None);
        svg_dmth(scope, p, "replaceItem", 2, cb_tl_replace_item, None);
        if let Some(f) = make_native_fn(scope, cb_mk_svg_transform_list, "", 0, None) {
            install_hidden_val(scope, global, "__diting_svgTransformList", f.into());
        }
    }
}
