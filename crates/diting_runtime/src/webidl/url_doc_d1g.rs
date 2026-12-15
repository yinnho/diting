//! Phase D1g: WHATWG URL face and document URL/encoding helpers.
//!
//! Replaces:
//! - `url_face.js`
//! - `domdocurl.js`

use v8::{
    self, FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute,
    ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{
    alloc_patch_slot, define_accessor, define_method_on, new_wm, read_patch_slot,
};

pub(crate) fn url_doc_d1g_external_refs() -> [RawCb; 27] {
    [
        cb_url_parse_op,
        cb_url_set_op,
        cb_url_resolve_op,
        cb_url_ctor,
        cb_url_href_get,
        cb_url_href_set,
        cb_url_part_get,
        cb_url_part_set,
        cb_url_search_set,
        cb_url_origin_get,
        cb_url_search_params_get,
        cb_url_internal_set,
        cb_url_refresh_sp,
        cb_url_update_search,
        cb_url_static_create_obj_url,
        cb_url_static_revoke_obj_url,
        cb_url_static_parse,
        cb_url_static_can_parse,
        cb_doc_encoding,
        cb_doc_is_utf8,
        cb_doc_content_type,
        cb_doc_base,
        cb_elem_href_url,
        cb_set_elem_href_part,
        cb_html_attr_name,
        cb_ud_d1g_u1,
        cb_ud_d1g_u2,
    ]
}

unsafe extern "C" fn cb_ud_d1g_u1(_info: *const FunctionCallbackInfo) {}
unsafe extern "C" fn cb_ud_d1g_u2(_info: *const FunctionCallbackInfo) {}

use super::v8_util::mark_native_val as mark_native;

// ============================================================================
// 1. url_face.js
// ============================================================================

fn url_parse_from_strs<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    url_s: Local<'_, v8::String>,
    base_s: Local<'_, v8::String>,
) -> Option<Local<'s, v8::Object>> {
    v8::tc_scope!(let tc, scope);
    let ops = get_prop(tc, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let raw = call_method(tc, ops, "op_url_parse", &[url_s.into(), base_s.into()]);
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    let raw_s = raw?.to_string(tc)?;
    let parsed = v8::json::parse(tc, raw_s);
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    let obj = Local::<v8::Object>::try_from(parsed?).ok()?;
    if get_prop(tc, obj, "ok").is_some_and(|v| v.boolean_value(tc)) {
        Some(obj)
    } else {
        None
    }
}

fn url_parse_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    url: Local<'_, v8::Value>,
    base: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let url_s = url.to_string(scope)?;
    let url_usv = v8_str(scope, &url_s.to_rust_string_lossy(scope));
    let base_usv = if base.is_undefined() {
        v8_str(scope, "")
    } else {
        let bs = base.to_string(scope)?;
        v8_str(scope, &bs.to_rust_string_lossy(scope))
    };
    url_parse_from_strs(scope, global, url_usv, base_usv)
}

fn url_set_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    href: Local<'_, v8::Value>,
    part: &str,
    value: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let href_s = href.to_string(scope)?;
    let part_s = v8_str(scope, part);
    let val_s = value.to_string(scope)?;
    let val_usv = v8_str(scope, &val_s.to_rust_string_lossy(scope));
    v8::tc_scope!(let tc, scope);
    let ops = get_prop(tc, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let raw = call_method(
        tc,
        ops,
        "op_url_set",
        &[href_s.into(), part_s.into(), val_usv.into()],
    );
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    let raw_s = raw?.to_string(tc)?;
    let parsed = v8::json::parse(tc, raw_s);
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    let obj = Local::<v8::Object>::try_from(parsed?).ok()?;
    if get_prop(tc, obj, "ok").is_some_and(|v| v.boolean_value(tc)) {
        Some(obj)
    } else {
        None
    }
}

fn url_resolve_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    href: Local<'_, v8::Value>,
    base: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let href_s = href.to_string(scope)?;
    let base_s = if base.is_undefined() {
        v8_str(scope, "")
    } else {
        base.to_string(scope)?
    };
    v8::tc_scope!(let tc, scope);
    let ops = get_prop(tc, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let res = call_method(tc, ops, "op_url_resolve", &[href_s.into(), base_s.into()]);
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    let r = res?;
    if r.boolean_value(tc) {
        Some(r)
    } else {
        None
    }
}

unsafe extern "C" fn cb_url_parse_op(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    match url_parse_op(scope, global, args.get(0), args.get(1)) {
        Some(obj) => rv.set(obj.into()),
        None => rv.set_null(),
    }
}

unsafe extern "C" fn cb_url_set_op(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let part = args
        .get(1)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    match url_set_op(scope, global, args.get(0), &part, args.get(2)) {
        Some(obj) => rv.set(obj.into()),
        None => rv.set_null(),
    }
}

unsafe extern "C" fn cb_url_resolve_op(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    match url_resolve_op(scope, global, args.get(0), args.get(1)) {
        Some(v) => rv.set(v),
        None => rv.set_null(),
    }
}

fn url_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    wm_slot: i32,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let wm = read_patch_slot(scope, global, wm_slot)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let v = wm_get(scope, wm, this.into())?;
    Local::<v8::Object>::try_from(v).ok()
}

fn url_set_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    wm_slot: i32,
    this: Local<'_, v8::Object>,
    c: Local<'_, v8::Object>,
) {
    if let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let st = v8::Object::new(scope);
        let nv = v8::null(scope);
        set_prop(scope, st, "c", c.into());
        set_prop(scope, st, "sp", nv.into());
        wm_set(scope, wm, this.into(), st.into());
    }
}

fn url_refresh_sp(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) {
    if let Some(sp_v) = get_prop(scope, st, "sp") {
        if let Ok(sp) = Local::<v8::Object>::try_from(sp_v) {
            if get_prop(scope, sp, "_setFromString").is_some_and(|v| v.is_function()) {
                if let Some(search) = get_prop(scope, st, "c")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|c| get_prop(scope, c, "search"))
                {
                    let _ = call_method(scope, sp, "_setFromString", &[search]);
                }
            }
        }
    }
}

fn url_apply_part(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    part: &str,
    val: Local<'_, v8::Value>,
) {
    if let Some(href) = get_prop(scope, st, "c")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "href"))
    {
        if let Some(new_c) = url_set_op(scope, global, href, part, val) {
            set_prop(scope, st, "c", new_c.into());
        }
    }
}

unsafe extern "C" fn cb_url_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Failed to construct 'URL': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to construct 'URL': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let url_arg = args.get(0);
    let Some(url_str) = super::convert::usv_string(scope, url_arg, "Failed to construct 'URL'")
    else {
        return;
    };
    let url_v = v8_str(scope, &url_str);
    let base_arg = args.get(1);
    let base_v = if base_arg.is_undefined() {
        v8_str(scope, "")
    } else {
        let Some(bs) = super::convert::usv_string(scope, base_arg, "Failed to construct 'URL'")
        else {
            return;
        };
        let bv = v8_str(scope, &bs);
        let emp = v8_str(scope, "");
        if url_parse_from_strs(scope, global, bv, emp).is_none() {
            throw_type_error(scope, "Failed to construct 'URL': Invalid base URL");
            return;
        }
        bv
    };
    let Some(c) = url_parse_from_strs(scope, global, url_v, base_v) else {
        throw_type_error(scope, "Failed to construct 'URL': Invalid URL");
        return;
    };
    let this = args.this();
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    url_set_state(scope, global, wm_slot, this, c);
    rv.set(this.into());
}

unsafe extern "C" fn cb_url_href_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = url_state(scope, global, wm_slot, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    if let Some(href) = get_prop(scope, st, "c")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "href"))
    {
        rv.set(href);
    }
}

unsafe extern "C" fn cb_url_href_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = url_state(scope, global, wm_slot, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let Some(href_str) = super::convert::usv_string(
        scope,
        args.get(0),
        "Failed to set the 'href' property on 'URL'",
    ) else {
        return;
    };
    let href_v = v8_str(scope, &href_str);
    let emp = v8_str(scope, "");
    let Some(new_c) = url_parse_from_strs(scope, global, href_v, emp) else {
        throw_type_error(
            scope,
            "Failed to set the 'href' property on 'URL': Invalid URL",
        );
        return;
    };
    set_prop(scope, st, "c", new_c.into());
    url_refresh_sp(scope, st);
}

const URL_RW_PARTS: [&str; 9] = [
    "protocol", "username", "password", "host", "hostname", "port", "pathname", "search", "hash",
];

// data = (wm_slot << 4) | idx
unsafe extern "C" fn cb_url_part_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let idx = (packed & 0xF) as usize;
    let wm_slot = packed >> 4;
    let Some(&prop) = URL_RW_PARTS.get(idx) else {
        return;
    };
    let Some(st) = url_state(scope, global, wm_slot, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    if let Some(v) = get_prop(scope, st, "c")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, prop))
    {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_url_part_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let idx = (packed & 0xF) as usize;
    let wm_slot = packed >> 4;
    let Some(&prop) = URL_RW_PARTS.get(idx) else {
        return;
    };
    let Some(st) = url_state(scope, global, wm_slot, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    url_apply_part(scope, global, st, prop, args.get(0));
}

unsafe extern "C" fn cb_url_search_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = url_state(scope, global, wm_slot, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    url_apply_part(scope, global, st, "search", args.get(0));
    url_refresh_sp(scope, st);
}

unsafe extern "C" fn cb_url_origin_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = url_state(scope, global, wm_slot, args.this()) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    if let Some(v) = get_prop(scope, st, "c")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "origin"))
    {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_url_search_params_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = url_state(scope, global, wm_slot, this) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    if let Some(existing) = get_prop(scope, st, "sp") {
        if existing.boolean_value(scope) {
            rv.set(existing);
            return;
        }
    }
    let search = get_prop(scope, st, "c")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "search"))
        .unwrap_or_else(|| v8_str(scope, "").into());
    if let Some(usp_ctor) = get_prop(scope, global, "URLSearchParams")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(sp) = usp_ctor.new_instance(scope, &[search]) {
            set_prop(scope, sp, "_url", this.into());
            set_prop(scope, st, "sp", sp.into());
            rv.set(sp.into());
        }
    }
}

unsafe extern "C" fn cb_url_internal_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = url_state(scope, global, wm_slot, args.this()) else {
        return;
    };
    let part = args
        .get(0)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    url_apply_part(scope, global, st, &part, args.get(1));
}

unsafe extern "C" fn cb_url_refresh_sp(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(st) = url_state(scope, global, wm_slot, args.this()) {
        url_refresh_sp(scope, st);
    }
}

unsafe extern "C" fn cb_url_update_search(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = url_state(scope, global, wm_slot, args.this()) else {
        return;
    };
    let qs_arg = args.get(0);
    let qs = if qs_arg.boolean_value(scope) {
        let s = qs_arg
            .to_string(scope)
            .map(|x| x.to_rust_string_lossy(scope))
            .unwrap_or_default();
        v8_str(scope, &format!("?{s}"))
    } else {
        v8_str(scope, "")
    };
    url_apply_part(scope, global, st, "search", qs.into());
}

unsafe extern "C" fn cb_url_static_create_obj_url(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let r = get_prop(scope, global, "Math")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|m| call_method(scope, m, "random", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let tag = format!("blob:null/fake-{:x}", r.to_bits());
    rv.set(v8_str(scope, &tag).into());
}

unsafe extern "C" fn cb_url_static_revoke_obj_url(_info: *const FunctionCallbackInfo) {}

// data = (wm_slot << 12) | proto_slot
unsafe extern "C" fn cb_url_static_parse(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'parse' on 'URL': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(c) = url_parse_op(scope, global, args.get(0), args.get(1)) else {
        rv.set_null();
        return;
    };
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let proto_slot = packed & 0xFFF;
    let wm_slot = packed >> 12;
    let u = v8::Object::new(scope);
    if let Some(proto) = read_patch_slot(scope, global, proto_slot) {
        let _ = u.set_prototype(scope, proto);
    }
    url_set_state(scope, global, wm_slot, u, c);
    rv.set(u.into());
}

unsafe extern "C" fn cb_url_static_can_parse(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'canParse' on 'URL': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let ok = url_parse_op(scope, global, args.get(0), args.get(1)).is_some();
    rv.set_bool(ok);
}

pub fn install_url_face(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(f) = make_native_fn(scope, cb_url_parse_op, "_urlParseOp", 2, None) {
        install_hidden_val(scope, global, "_urlParseOp", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_url_resolve_op, "_urlResolveOp", 2, None) {
        install_hidden_val(scope, global, "_urlResolveOp", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_url_set_op, "_urlSetOp", 3, None) {
        install_hidden_val(scope, global, "_urlSetOp", f.into());
    }

    let already_diting = get_prop(scope, global, "URL")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|u| {
            get_prop(scope, u, "prototype").is_some_and(|p| p.boolean_value(scope))
                && get_prop(scope, u, "__diting").is_some_and(|d| d.boolean_value(scope))
        });
    if already_diting {
        return;
    }

    let Some(wm) = new_wm(scope, global) else {
        return;
    };
    let wm_slot = alloc_patch_slot(scope, global, wm.into());
    let wm_smi = v8::Integer::new(scope, wm_slot);

    let Some(ctor) = make_ctor(scope, cb_url_ctor, "URL", 1, Some(wm_smi.into())) else {
        return;
    };
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    {
        let pk = v8_str(scope, "prototype");
        let _ = ctor.define_own_property(
            scope,
            pk.into(),
            proto.into(),
            PropertyAttribute::READ_ONLY
                | PropertyAttribute::DONT_ENUM
                | PropertyAttribute::DONT_DELETE,
        );
    }
    let proto_slot = alloc_patch_slot(scope, global, proto.into());

    // href
    {
        let g = make_native_fn(scope, cb_url_href_get, "get href", 0, Some(wm_smi.into()));
        let s = make_native_fn(scope, cb_url_href_set, "set href", 1, Some(wm_smi.into()));
        let k: Local<Name> = v8_str(scope, "href").into();
        define_accessor(scope, proto, k, g, s);
    }
    // protocol, username, password, host, hostname, port, pathname, search, hash
    for (idx, &prop) in URL_RW_PARTS.iter().enumerate() {
        let packed = (wm_slot << 4) | (idx as i32);
        let d = v8::Integer::new(scope, packed);
        let gn = format!("get {prop}");
        let sn = format!("set {prop}");
        let g = make_native_fn(scope, cb_url_part_get, &gn, 0, Some(d.into()));
        let s = if prop == "search" {
            make_native_fn(scope, cb_url_search_set, &sn, 1, Some(wm_smi.into()))
        } else {
            make_native_fn(scope, cb_url_part_set, &sn, 1, Some(d.into()))
        };
        let k: Local<Name> = v8_str(scope, prop).into();
        define_accessor(scope, proto, k, g, s);
    }
    // origin (read-only)
    {
        let g = make_native_fn(
            scope,
            cb_url_origin_get,
            "get origin",
            0,
            Some(wm_smi.into()),
        );
        let k: Local<Name> = v8_str(scope, "origin").into();
        define_accessor(scope, proto, k, g, None);
    }
    // searchParams (read-only)
    {
        let g = make_native_fn(
            scope,
            cb_url_search_params_get,
            "get searchParams",
            0,
            Some(wm_smi.into()),
        );
        let k: Local<Name> = v8_str(scope, "searchParams").into();
        define_accessor(scope, proto, k, g, None);
    }
    define_method_on(
        scope,
        proto,
        "_set",
        cb_url_internal_set,
        2,
        Some(wm_smi.into()),
    );
    define_method_on(
        scope,
        proto,
        "_refreshSP",
        cb_url_refresh_sp,
        0,
        Some(wm_smi.into()),
    );
    define_method_on(
        scope,
        proto,
        "_updateSearch",
        cb_url_update_search,
        1,
        Some(wm_smi.into()),
    );
    define_method_on(
        scope,
        proto,
        "toString",
        cb_url_href_get,
        0,
        Some(wm_smi.into()),
    );
    define_method_on(
        scope,
        proto,
        "toJSON",
        cb_url_href_get,
        0,
        Some(wm_smi.into()),
    );

    // Statics in Chrome SORDER: canParse, parse, createObjectURL, revokeObjectURL
    if let Some(f) = make_native_fn(scope, cb_url_static_can_parse, "canParse", 1, None) {
        set_prop(scope, ctor.into(), "canParse", f.into());
    }
    let parse_packed = (wm_slot << 12) | (proto_slot & 0xFFF);
    let parse_smi = v8::Integer::new(scope, parse_packed);
    if let Some(f) = make_native_fn(
        scope,
        cb_url_static_parse,
        "parse",
        1,
        Some(parse_smi.into()),
    ) {
        set_prop(scope, ctor.into(), "parse", f.into());
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_url_static_create_obj_url,
        "createObjectURL",
        1,
        None,
    ) {
        set_prop(scope, ctor.into(), "createObjectURL", f.into());
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_url_static_revoke_obj_url,
        "revokeObjectURL",
        1,
        None,
    ) {
        set_prop(scope, ctor.into(), "revokeObjectURL", f.into());
    }

    let tv = v8::Boolean::new(scope, true);
    let dk = v8_str(scope, "__diting");
    let _ = ctor.define_own_property(scope, dk.into(), tv.into(), PropertyAttribute::DONT_ENUM);
    mark_native(scope, global, ctor.into());
    set_prop(scope, global, "URL", ctor.into());
}

// ============================================================================
// 2. domdocurl.js
// ============================================================================

fn ensure_doc_encoding(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cache_slot: i32,
) -> (String, bool) {
    if let Some(cache) = read_patch_slot(scope, global, cache_slot)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(enc_v) = get_prop(scope, cache, "enc") {
            if !enc_v.is_undefined() {
                let enc = enc_v
                    .to_string(scope)
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_else(|| "UTF-8".to_string());
                let is_utf8 =
                    get_prop(scope, cache, "utf8").is_some_and(|v| v.boolean_value(scope));
                return (enc, is_utf8);
            }
        }
        let cmd = v8_str(scope, "document_encoding");
        let enc = call_global(scope, global, "_domParse", &[cmd.into()])
            .filter(|v| v.is_string())
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "UTF-8".to_string());
        let is_utf8 = enc.eq_ignore_ascii_case("utf-8");
        let enc_v = v8_str(scope, &enc);
        let u8_v = v8::Boolean::new(scope, is_utf8);
        set_prop(scope, cache, "enc", enc_v.into());
        set_prop(scope, cache, "utf8", u8_v.into());
        return (enc, is_utf8);
    }
    ("UTF-8".to_string(), true)
}

fn is_special_scheme(proto: &str) -> bool {
    let s = proto.strip_suffix(':').unwrap_or(proto);
    matches!(
        s.to_ascii_lowercase().as_str(),
        "http" | "https" | "ws" | "wss" | "ftp" | "file"
    )
}

fn doc_base_str(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> String {
    let c1 = v8_str(scope, "document_base_url");
    if let Some(v) = call_global(scope, global, "_domParse", &[c1.into()]) {
        if v.boolean_value(scope) {
            if let Some(s) = v.to_string(scope) {
                return s.to_rust_string_lossy(scope);
            }
        }
    }
    let c2 = v8_str(scope, "document_url");
    if let Some(v) = call_global(scope, global, "_domParse", &[c2.into()]) {
        if v.boolean_value(scope) {
            if let Some(s) = v.to_string(scope) {
                return s.to_rust_string_lossy(scope);
            }
        }
    }
    "about:blank".to_string()
}

fn apply_doc_query_encoding<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    enc: &str,
    u: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    let search = get_prop(scope, u, "search")
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if search.len() < 2 {
        return u;
    }
    let decoded = {
        v8::tc_scope!(let tc, scope);
        let q = v8_str(tc, &search[1..]);
        let r = call_global(tc, global, "decodeURIComponent", &[q.into()])
            .and_then(|v| v.to_string(tc))
            .map(|s| s.to_rust_string_lossy(tc));
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            r
        }
    };
    let Some(decoded) = decoded else {
        return u;
    };
    let proto = get_prop(scope, u, "protocol")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let special = is_special_scheme(&proto);
    let reencoded = {
        v8::tc_scope!(let tc, scope);
        let r = get_prop(tc, global, "_OPS")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|ops| {
                let dv = v8_str(tc, &decoded);
                let ev = v8_str(tc, enc);
                let sv = v8::Boolean::new(tc, special);
                call_method(
                    tc,
                    ops,
                    "op_url_encode_query",
                    &[dv.into(), ev.into(), sv.into()],
                )
            })
            .and_then(|v| v.to_string(tc))
            .map(|s| s.to_rust_string_lossy(tc));
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            r
        }
    };
    let Some(reencoded) = reencoded else {
        return u;
    };
    let new_search = format!("?{reencoded}");
    if new_search == search {
        return u;
    }
    let href = get_prop(scope, u, "href")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let (before_hash, frag) = match href.find('#') {
        Some(i) => (&href[..i], &href[i..]),
        None => (href.as_str(), ""),
    };
    let before_q = match before_hash.find('?') {
        Some(i) => &before_hash[..i],
        None => before_hash,
    };
    let new_href = format!("{before_q}{new_search}{frag}");
    let nh_v = v8_str(scope, &new_href);
    let ns_v = v8_str(scope, &new_search);
    set_prop(scope, u, "href", nh_v.into());
    set_prop(scope, u, "search", ns_v.into());
    u
}

fn elem_href_url<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cache_slot: i32,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let hk = v8_str(scope, "href");
    let raw = call_method(scope, el, "getAttribute", &[hk.into()])?;
    if raw.is_null_or_undefined() {
        return None;
    }
    let owner_doc = get_prop(scope, el, "ownerDocument")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .filter(|od| {
            get_prop(scope, global, "document").is_none_or(|md| !md.strict_equals((*od).into()))
        });
    let base = owner_doc
        .and_then(|od| {
            get_prop(scope, od, "_url")
                .or_else(|| get_prop(scope, od, "URL"))
                .filter(|v| v.is_string() && v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_else(|| doc_base_str(scope, global));
    let base_v = v8_str(scope, &base);
    let u = url_parse_op(scope, global, raw, base_v.into())?;
    let owner_enc = owner_doc
        .and_then(|od| get_prop(scope, od, "characterSet"))
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope));
    let (enc, is_utf8) = if let Some(oe) = owner_enc {
        let utf8 = oe.eq_ignore_ascii_case("utf-8");
        (oe, utf8)
    } else {
        ensure_doc_encoding(scope, global, cache_slot)
    };
    if !is_utf8 {
        Some(apply_doc_query_encoding(scope, global, &enc, u))
    } else {
        Some(u)
    }
}

unsafe extern "C" fn cb_doc_encoding(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let (enc, _) = ensure_doc_encoding(scope, global, slot);
    rv.set(v8_str(scope, &enc).into());
}

unsafe extern "C" fn cb_doc_is_utf8(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let (_, is_utf8) = ensure_doc_encoding(scope, global, slot);
    rv.set_bool(is_utf8);
}

unsafe extern "C" fn cb_doc_content_type(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(cache) =
        read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(ct_v) = get_prop(scope, cache, "ct") {
            if !ct_v.is_undefined() {
                rv.set(ct_v);
                return;
            }
        }
        let cmd = v8_str(scope, "document_content_type");
        let ct = call_global(scope, global, "_domParse", &[cmd.into()])
            .filter(|v| v.is_string())
            .unwrap_or_else(|| v8_str(scope, "").into());
        set_prop(scope, cache, "ct", ct);
        rv.set(ct);
        return;
    }
    rv.set(v8_str(scope, "").into());
}

unsafe extern "C" fn cb_doc_base(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let b = doc_base_str(scope, global);
    rv.set(v8_str(scope, &b).into());
}

unsafe extern "C" fn cb_elem_href_url(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set_null();
        return;
    };
    match elem_href_url(scope, global, slot, el) {
        Some(u) => rv.set(u.into()),
        None => rv.set_null(),
    }
}

unsafe extern "C" fn cb_set_elem_href_part(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let Some(u) = elem_href_url(scope, global, slot, el) else {
        return;
    };
    let Some(href) = get_prop(scope, u, "href") else {
        return;
    };
    let part = args
        .get(1)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if let Some(c) = url_set_op(scope, global, href, &part, args.get(2)) {
        if let Some(new_href) = get_prop(scope, c, "href") {
            let hk = v8_str(scope, "href");
            let _ = call_method(scope, el, "setAttribute", &[hk.into(), new_href]);
        }
    }
}

unsafe extern "C" fn cb_html_attr_name(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(ns) = args.get(1).to_string(scope) else {
        return;
    };
    let s = ns.to_rust_string_lossy(scope);
    if s.bytes().any(|b| b.is_ascii_uppercase()) {
        if let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) {
            let is_html = get_prop(scope, el, "namespaceURI")
                .and_then(|v| v.to_string(scope))
                .is_some_and(|u| u.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml");
            if is_html {
                rv.set(v8_str(scope, &s.to_ascii_lowercase()).into());
                return;
            }
        }
    }
    rv.set(ns.into());
}

pub fn install_domdocurl(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let cache = v8::Object::new(scope);
    let cache_slot = alloc_patch_slot(scope, global, cache.into());
    let cache_smi = v8::Integer::new(scope, cache_slot);

    let attr_memo = v8::Map::new(scope);
    install_hidden_val(scope, global, "_attrForMemo", attr_memo.into());

    if let Some(f) = make_native_fn(scope, cb_doc_base, "_anchorBase", 0, None) {
        install_hidden_val(scope, global, "_anchorBase", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_doc_base, "_docBase", 0, None) {
        install_hidden_val(scope, global, "_docBase", f.into());
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_doc_content_type,
        "_docContentType",
        0,
        Some(cache_smi.into()),
    ) {
        install_hidden_val(scope, global, "_docContentType", f.into());
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_doc_encoding,
        "_docEncoding",
        0,
        Some(cache_smi.into()),
    ) {
        install_hidden_val(scope, global, "_docEncoding", f.into());
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_doc_is_utf8,
        "_docIsUtf8",
        0,
        Some(cache_smi.into()),
    ) {
        install_hidden_val(scope, global, "_docIsUtf8", f.into());
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_elem_href_url,
        "_elemHrefURL",
        1,
        Some(cache_smi.into()),
    ) {
        install_hidden_val(scope, global, "_elemHrefURL", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_html_attr_name, "_htmlAttrName", 2, None) {
        install_hidden_val(scope, global, "_htmlAttrName", f.into());
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_set_elem_href_part,
        "_setElemHrefPart",
        3,
        Some(cache_smi.into()),
    ) {
        install_hidden_val(scope, global, "_setElemHrefPart", f.into());
    }
}
