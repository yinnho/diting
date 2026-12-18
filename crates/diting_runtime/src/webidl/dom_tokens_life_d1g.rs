//! Phase D1g: DOMTokenList + REFERRER_POLICIES and wrapper lifetime machinery.
//!
//! Replaces:
//! - `domtokenlist.js`
//! - `wrap_lifetime.js`

use std::collections::HashSet;
use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::blob_form_d1e::{call_method, define_to_string_tag_getter, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{
    alloc_patch_slot, define_accessor, define_method_on, new_wm, read_patch_slot,
};

pub(crate) fn dom_tokens_life_d1g_external_refs() -> [RawCb; 25] {
    [
        cb_dtl_ctor,
        cb_dtl_proxy_get,
        cb_dtl_proxy_has,
        cb_dtl_tokens,
        cb_dtl_write,
        cb_dtl_length_get,
        cb_dtl_value_get,
        cb_dtl_value_set,
        cb_dtl_item,
        cb_dtl_contains,
        cb_dtl_add,
        cb_dtl_remove,
        cb_dtl_toggle,
        cb_dtl_replace,
        cb_dtl_supports,
        cb_dtl_for_each,
        cb_dtl_values,
        cb_dtl_keys,
        cb_dtl_entries,
        cb_dtl_to_string,
        cb_cache_live,
        cb_wrap_fin_cb,
        cb_wrap_birth,
        cb_wrap_promote,
        cb_wrap_demote,
    ]
}

// ============================================================================
// 1. domtokenlist.js
// ============================================================================

const REFERRER_POLICIES: &[&str] = &[
    "",
    "no-referrer",
    "no-referrer-when-downgrade",
    "origin",
    "origin-when-cross-origin",
    "strict-origin",
    "strict-origin-when-cross-origin",
    "unsafe-url",
];

#[inline]
fn is_html_space(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n' | 0x0C | b'\r')
}

fn dtl_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    wm_slot: i32,
    this: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let raw = super::dispatch::unwrap_platform_proxy(scope, this)?;
    let wm = read_patch_slot(scope, global, wm_slot)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let v = wm_get(scope, wm, raw.into())?;
    Local::<v8::Object>::try_from(v).ok()
}

fn dtl_read_tokens(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) -> Vec<String> {
    let Some(el) = get_prop(scope, st, "el").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return Vec::new();
    };
    let Some(attr) = get_prop(scope, st, "attr") else {
        return Vec::new();
    };
    let raw = call_method(scope, el, "getAttribute", &[attr])
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if raw.is_empty() {
        return Vec::new();
    }
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && is_html_space(bytes[i]) {
            i += 1;
        }
        let start = i;
        while i < bytes.len() && !is_html_space(bytes[i]) {
            i += 1;
        }
        if start < i {
            let tok = raw[start..i].to_string();
            if seen.insert(tok.clone()) {
                out.push(tok);
            }
        }
    }
    out
}

fn dtl_write_tokens(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Object>,
    tokens: &[String],
) {
    if let (Some(el), Some(attr)) = (
        get_prop(scope, st, "el").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, st, "attr"),
    ) {
        let joined = tokens.join(" ");
        let jv = v8_str(scope, &joined);
        let _ = call_method(scope, el, "setAttribute", &[attr, jv.into()]);
    }
}

fn validate_token(scope: &mut v8::PinScope<'_, '_>, tok: &str) -> bool {
    if tok.is_empty() {
        throw_dom_exception(
            scope,
            "The token provided must not be empty.",
            "SyntaxError",
        );
        return false;
    }
    if tok.bytes().any(is_html_space) {
        throw_dom_exception(
            scope,
            "The token provided contains HTML space characters, which are not valid in tokens.",
            "InvalidCharacterError",
        );
        return false;
    }
    true
}

fn make_array_iter<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'s, v8::Array>,
) -> Local<'s, v8::Value> {
    let sym = v8::Symbol::get_iterator(scope);
    if let Some(f) = arr
        .get(scope, sym.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(it) = f.call(scope, arr.into(), &[]) {
            return it;
        }
    }
    arr.into()
}

unsafe extern "C" fn cb_dtl_proxy_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let key = args.get(1);
    let receiver = args.get(2);
    if let Ok(ks_v) = Local::<v8::String>::try_from(key) {
        let ks = ks_v.to_rust_string_lossy(scope);
        if let Some(idx) = super::v8_util::parse_array_index(&ks) {
            let iv = v8::Integer::new_from_unsigned(scope, idx);
            if let Some(res) = call_method(scope, target, "item", &[iv.into()]) {
                if res.is_null() {
                    rv.set_undefined();
                } else {
                    rv.set(res);
                }
            }
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    if let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(res) = call_method(scope, refl, "get", &[target.into(), key, receiver]) {
            rv.set(res);
        }
    }
}

unsafe extern "C" fn cb_dtl_proxy_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let key = args.get(1);
    if let Ok(ks_v) = Local::<v8::String>::try_from(key) {
        let ks = ks_v.to_rust_string_lossy(scope);
        if let Some(idx) = super::v8_util::parse_array_index(&ks) {
            let len = get_prop(scope, target, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            rv.set_bool(idx < len);
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    if let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(res) = call_method(scope, refl, "has", &[target.into(), key]) {
            rv.set(res);
        }
    }
}

// data = (wm_slot << 12) | handler_slot
unsafe extern "C" fn cb_dtl_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor DOMTokenList cannot be invoked without 'new'",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let handler_slot = packed & 0xFFF;
    let wm_slot = packed >> 12;

    let st = v8::Object::new(scope);
    set_prop(scope, st, "el", args.get(0));
    set_prop(scope, st, "attr", args.get(1));
    let sup = args.get(2);
    let sup_val: Local<'_, v8::Value> = if sup.boolean_value(scope) {
        sup
    } else {
        v8::null(scope).into()
    };
    set_prop(scope, st, "supported", sup_val);
    if let Some(wm) =
        read_patch_slot(scope, global, wm_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        wm_set(scope, wm, this.into(), st.into());
    }
    if let Some(handler) = read_patch_slot(scope, global, handler_slot)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(proxy) = super::dispatch::new_platform_proxy(scope, this, handler) {
            rv.set(proxy.into());
            return;
        }
    }
    rv.set(this.into());
}

unsafe extern "C" fn cb_dtl_tokens(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let toks = dtl_state(scope, global, wm_slot, args.this())
        .map(|st| dtl_read_tokens(scope, st))
        .unwrap_or_default();
    let vals: Vec<Local<'_, v8::Value>> = toks.iter().map(|t| v8_str(scope, t).into()).collect();
    rv.set(v8::Array::new_with_elements(scope, &vals).into());
}

unsafe extern "C" fn cb_dtl_write(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        return;
    };
    let Ok(arr) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let len = get_prop(scope, arr, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(65_536);
    let mut toks = Vec::with_capacity((len as usize).min(1_024));
    for i in 0..len {
        if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
            break;
        }
        if let Some(v) = arr.get_index(scope, i) {
            if let Some(s) = v.to_string(scope) {
                toks.push(s.to_rust_string_lossy(scope));
            }
        }
    }
    dtl_write_tokens(scope, st, &toks);
}

unsafe extern "C" fn cb_dtl_length_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let n = dtl_read_tokens(scope, st).len() as u32;
    rv.set_uint32(n);
}

unsafe extern "C" fn cb_dtl_value_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    if let (Some(el), Some(attr)) = (
        get_prop(scope, st, "el").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, st, "attr"),
    ) {
        let v = call_method(scope, el, "getAttribute", &[attr])
            .filter(|x| x.boolean_value(scope))
            .unwrap_or_else(|| v8_str(scope, "").into());
        rv.set(v);
        return;
    }
    rv.set(v8_str(scope, "").into());
}

unsafe extern "C" fn cb_dtl_value_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    if let (Some(el), Some(attr)) = (
        get_prop(scope, st, "el").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, st, "attr"),
    ) {
        if let Some(vs) = args.get(0).to_string(scope) {
            let _ = call_method(scope, el, "setAttribute", &[attr, vs.into()]);
        }
    }
}

unsafe extern "C" fn cb_dtl_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "DOMTokenList", "item") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let pre = "Failed to execute 'item' on 'DOMTokenList'";
    let Some(idx_f) = super::convert::unsigned_long(scope, args.get(0), pre) else {
        return;
    };
    let i = idx_f as usize;
    let toks = dtl_read_tokens(scope, st);
    if let Some(t) = toks.get(i) {
        rv.set(v8_str(scope, t).into());
        return;
    }
    rv.set_null();
}

unsafe extern "C" fn cb_dtl_contains(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "DOMTokenList", "contains")
    {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let Some(ts) = args.get(0).to_string(scope) else {
        return;
    };
    let tok = ts.to_rust_string_lossy(scope);
    let has = dtl_read_tokens(scope, st).iter().any(|t| t == &tok);
    rv.set_bool(has);
}

unsafe extern "C" fn cb_dtl_add(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let mut toks = dtl_read_tokens(scope, st);
    for i in 0..args.length() {
        let Some(s) = args.get(i).to_string(scope) else {
            return;
        };
        let tok = s.to_rust_string_lossy(scope);
        if !validate_token(scope, &tok) {
            return;
        }
        if !toks.contains(&tok) {
            toks.push(tok);
        }
    }
    dtl_write_tokens(scope, st, &toks);
}

unsafe extern "C" fn cb_dtl_remove(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let mut toks = dtl_read_tokens(scope, st);
    for i in 0..args.length() {
        let Some(s) = args.get(i).to_string(scope) else {
            return;
        };
        let tok = s.to_rust_string_lossy(scope);
        if !validate_token(scope, &tok) {
            return;
        }
        toks.retain(|x| x != &tok);
    }
    dtl_write_tokens(scope, st, &toks);
}

unsafe extern "C" fn cb_dtl_toggle(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "DOMTokenList", "toggle") {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let Some(s) = args.get(0).to_string(scope) else {
        return;
    };
    let tok = s.to_rust_string_lossy(scope);
    if !validate_token(scope, &tok) {
        return;
    }
    let mut toks = dtl_read_tokens(scope, st);
    let force_arg = args.get(1);
    let has = toks.contains(&tok);
    if has {
        if force_arg.is_boolean() && force_arg.boolean_value(scope) {
            rv.set_bool(true);
            return;
        }
        toks.retain(|x| x != &tok);
        dtl_write_tokens(scope, st, &toks);
        rv.set_bool(false);
        return;
    }
    if force_arg.is_boolean() && !force_arg.boolean_value(scope) {
        rv.set_bool(false);
        return;
    }
    toks.push(tok);
    dtl_write_tokens(scope, st, &toks);
    rv.set_bool(true);
}

unsafe extern "C" fn cb_dtl_replace(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 2, "DOMTokenList", "replace")
    {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = dtl_state(scope, global, wm_slot, args.this()) else {
        super::convert::illegal_invocation(scope);
        return;
    };
    let Some(sa) = args.get(0).to_string(scope) else {
        return;
    };
    let Some(sb) = args.get(1).to_string(scope) else {
        return;
    };
    let a = sa.to_rust_string_lossy(scope);
    let b = sb.to_rust_string_lossy(scope);
    if !validate_token(scope, &a) || !validate_token(scope, &b) {
        return;
    }
    let mut toks = dtl_read_tokens(scope, st);
    let Some(pos) = toks.iter().position(|x| x == &a) else {
        rv.set_bool(false);
        return;
    };
    if toks.contains(&b) && b != a {
        toks.remove(pos);
    } else {
        toks[pos] = b;
    }
    dtl_write_tokens(scope, st, &toks);
    rv.set_bool(true);
}

unsafe extern "C" fn cb_dtl_supports(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "DOMTokenList", "supports")
    {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let sup = dtl_state(scope, global, wm_slot, args.this())
        .and_then(|st| get_prop(scope, st, "supported"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let Some(sup_obj) = sup else {
        throw_type_error(scope, "DOMTokenList has no supported tokens.");
        return;
    };
    let Some(ts) = args.get(0).to_string(scope) else {
        return;
    };
    let lower = ts.to_rust_string_lossy(scope).to_ascii_lowercase();
    let lv = v8_str(scope, &lower);
    let ok = call_method(scope, sup_obj, "includes", &[lv.into()])
        .is_some_and(|v| v.boolean_value(scope));
    rv.set_bool(ok);
}

unsafe extern "C" fn cb_dtl_for_each(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let cb_v = args.get(0);
    let Ok(cb) = Local::<v8::Function>::try_from(cb_v) else {
        let s = cb_v
            .to_string(scope)
            .map(|x| x.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "undefined".to_string());
        throw_type_error(scope, &format!("{s} is not a function"));
        return;
    };
    let this = args.this();
    let this_arg = args.get(1);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let toks = dtl_state(scope, global, wm_slot, this)
        .map(|st| dtl_read_tokens(scope, st))
        .unwrap_or_default();
    for (i, tok) in toks.iter().enumerate() {
        let tv = v8_str(scope, tok);
        let iv = v8::Integer::new_from_unsigned(scope, i as u32);
        if cb
            .call(scope, this_arg, &[tv.into(), iv.into(), this.into()])
            .is_none()
        {
            return;
        }
    }
}

unsafe extern "C" fn cb_dtl_values(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let toks = dtl_state(scope, global, wm_slot, args.this())
        .map(|st| dtl_read_tokens(scope, st))
        .unwrap_or_default();
    let vals: Vec<Local<'_, v8::Value>> = toks.iter().map(|t| v8_str(scope, t).into()).collect();
    let arr = v8::Array::new_with_elements(scope, &vals);
    rv.set(make_array_iter(scope, arr));
}

unsafe extern "C" fn cb_dtl_keys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let n = dtl_state(scope, global, wm_slot, args.this())
        .map(|st| dtl_read_tokens(scope, st).len())
        .unwrap_or(0);
    let vals: Vec<Local<'_, v8::Value>> = (0..n)
        .map(|i| v8::Integer::new_from_unsigned(scope, i as u32).into())
        .collect();
    let arr = v8::Array::new_with_elements(scope, &vals);
    rv.set(make_array_iter(scope, arr));
}

unsafe extern "C" fn cb_dtl_entries(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let toks = dtl_state(scope, global, wm_slot, args.this())
        .map(|st| dtl_read_tokens(scope, st))
        .unwrap_or_default();
    let mut pairs: Vec<Local<'_, v8::Value>> = Vec::with_capacity(toks.len());
    for (i, tok) in toks.iter().enumerate() {
        let iv = v8::Integer::new_from_unsigned(scope, i as u32);
        let tv = v8_str(scope, tok);
        pairs.push(v8::Array::new_with_elements(scope, &[iv.into(), tv.into()]).into());
    }
    let arr = v8::Array::new_with_elements(scope, &pairs);
    rv.set(make_array_iter(scope, arr));
}

unsafe extern "C" fn cb_dtl_to_string(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(v) = get_prop(scope, args.this(), "value") {
        rv.set(v);
    }
}

pub fn install_domtokenlist(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let rp_vals: Vec<Local<'_, v8::Value>> = REFERRER_POLICIES
        .iter()
        .map(|s| v8_str(scope, s).into())
        .collect();
    let rp_arr = v8::Array::new_with_elements(scope, &rp_vals);
    install_hidden_val(scope, global, "REFERRER_POLICIES", rp_arr.into());

    let Some(wm) = new_wm(scope, global) else {
        return;
    };
    let wm_slot = alloc_patch_slot(scope, global, wm.into());
    let wm_smi = v8::Integer::new(scope, wm_slot);

    let handler = v8::Object::new(scope);
    if let Some(f) = make_native_fn(scope, cb_dtl_proxy_get, "get", 3, None) {
        set_prop(scope, handler, "get", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_dtl_proxy_has, "has", 2, None) {
        set_prop(scope, handler, "has", f.into());
    }
    let handler_slot = alloc_patch_slot(scope, global, handler.into());
    let packed = (wm_slot << 12) | (handler_slot & 0xFFF);
    let packed_smi = v8::Integer::new(scope, packed);

    let Some(ctor) = make_ctor(
        scope,
        cb_dtl_ctor,
        "DOMTokenList",
        3,
        Some(packed_smi.into()),
    ) else {
        return;
    };
    let proto = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();

    define_to_string_tag_getter(scope, global, proto, "DOMTokenList");
    define_method_on(
        scope,
        proto,
        "_tokens",
        cb_dtl_tokens,
        0,
        Some(wm_smi.into()),
    );
    define_method_on(scope, proto, "_write", cb_dtl_write, 1, Some(wm_smi.into()));
    {
        let g = make_native_fn(
            scope,
            cb_dtl_length_get,
            "get length",
            0,
            Some(wm_smi.into()),
        );
        let k: Local<Name> = v8_str(scope, "length").into();
        define_accessor(scope, proto, k, g, None);
    }
    {
        let g = make_native_fn(scope, cb_dtl_value_get, "get value", 0, Some(wm_smi.into()));
        let s = make_native_fn(scope, cb_dtl_value_set, "set value", 1, Some(wm_smi.into()));
        let k: Local<Name> = v8_str(scope, "value").into();
        define_accessor(scope, proto, k, g, s);
    }
    define_method_on(scope, proto, "item", cb_dtl_item, 1, Some(wm_smi.into()));
    define_method_on(
        scope,
        proto,
        "contains",
        cb_dtl_contains,
        1,
        Some(wm_smi.into()),
    );
    define_method_on(scope, proto, "add", cb_dtl_add, 0, Some(wm_smi.into()));
    define_method_on(
        scope,
        proto,
        "remove",
        cb_dtl_remove,
        0,
        Some(wm_smi.into()),
    );
    define_method_on(
        scope,
        proto,
        "toggle",
        cb_dtl_toggle,
        1,
        Some(wm_smi.into()),
    );
    define_method_on(
        scope,
        proto,
        "replace",
        cb_dtl_replace,
        2,
        Some(wm_smi.into()),
    );
    define_method_on(
        scope,
        proto,
        "supports",
        cb_dtl_supports,
        1,
        Some(wm_smi.into()),
    );
    super::finalize_ladders::mark_proto_self_arity_batch(
        scope,
        proto,
        "DOMTokenList",
        &[
            ("item", 1, false),
            ("contains", 1, false),
            ("toggle", 1, false),
            ("replace", 2, false),
            ("supports", 1, false),
        ],
    );
    if let Some(arr_proto) = get_prop(scope, global, "Array")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|a| get_prop(scope, a, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for mname in ["forEach", "values", "keys", "entries"] {
            if let Some(mfn) = get_prop(scope, arr_proto, mname) {
                let k = v8_str(scope, mname);
                let mut desc = v8::PropertyDescriptor::new_from_value_writable(mfn, true);
                desc.set_enumerable(true);
                desc.set_configurable(true);
                let _ = proto.define_property(scope, k.into(), &desc);
            }
        }
        if let Some(arr_values) = get_prop(scope, arr_proto, "values") {
            let sym = v8::Symbol::get_iterator(scope);
            let mut desc = v8::PropertyDescriptor::new_from_value_writable(arr_values, true);
            desc.set_enumerable(false);
            desc.set_configurable(true);
            let _ = proto.define_property(scope, sym.into(), &desc);
        }
    }
    define_method_on(scope, proto, "toString", cb_dtl_to_string, 0, None);
    set_prop(scope, global, "DOMTokenList", ctor.into());
}

// ============================================================================
// 2. wrap_lifetime.js
// ============================================================================

fn is_weak_ref(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> bool {
    if !val.is_object() {
        return false;
    }
    super::value_families::is_instance_of_global(scope, global, val, "WeakRef")
}

#[inline]
fn istr_lt<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: &[u8]) -> Local<'s, v8::String> {
    v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Internalized).unwrap()
}

#[inline]
fn wr_priv_keys<'s>(
    scope: &mut v8::PinScope<'s, '_>,
) -> (Local<'s, v8::Private>, Local<'s, v8::Private>) {
    let wr_k = istr_lt(scope, b"diting:wr");
    let is_k = istr_lt(scope, b"diting:iswr");
    (
        v8::Private::for_api(scope, Some(wr_k)),
        v8::Private::for_api(scope, Some(is_k)),
    )
}

fn cache_live_lookup<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let ck = istr_lt(scope, b"_cacheRef");
    let cache = global
        .get(scope, ck.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())?;
    let e = cache.get(scope, nid)?;
    if e.is_undefined() {
        return None;
    }
    let (_, is_wr_priv) = wr_priv_keys(scope);
    let is_wr = if let Ok(eo) = Local::<v8::Object>::try_from(e) {
        if !eo.is_proxy() && eo.has_private(scope, is_wr_priv).unwrap_or(false) {
            true
        } else {
            is_weak_ref(scope, global, e)
        }
    } else {
        false
    };
    if is_wr {
        if let Ok(wr) = Local::<v8::Object>::try_from(e) {
            if let Some(w) = call_method(scope, wr, "deref", &[]) {
                if !w.is_undefined() {
                    return Some(w);
                }
            }
        }
        let _ = cache.delete(scope, nid);
        return None;
    }
    Some(e)
}

unsafe extern "C" fn cb_cache_live(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    match cache_live_lookup(scope, global, args.get(0)) {
        Some(w) => rv.set(w),
        None => rv.set_null(),
    }
}

unsafe extern "C" fn cb_wrap_fin_cb(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    // On a SharedIsolate, V8 GC can deliver a closed context's
    // FinalizationRegistry task during a sibling context's foreground drain.
    // Check THIS context's own slot directly (never fall back to the isolate's
    // ActiveRealmSlot, which belongs to the sibling): once `teardown_context`
    // has cleared the slot / OpState, the DOM tree is already dropped.
    let current_ctx = scope.get_current_context();
    let realm_alive = current_ctx
        .get_slot::<crate::vm::RealmSlots>()
        .is_some_and(|r| r.op_state.borrow().is_some());
    if !realm_alive {
        return;
    }
    let global = current_ctx.global(scope);
    v8::tc_scope!(let tc, scope);
    let nid_v = args.get(0);
    if cache_live_lookup(tc, global, nid_v).is_some() {
        return;
    }
    let Some(ops) =
        get_prop(tc, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let mut root = nid_v.int32_value(tc).unwrap_or(-1);
    if root < 0 {
        return;
    }
    for _ in 0..100_000 {
        let rv = v8::Integer::new(tc, root);
        let p = call_method(tc, ops, "op_parent_node", &[rv.into()])
            .and_then(|v| v.int32_value(tc))
            .unwrap_or(-1);
        if p < 0 {
            break;
        }
        root = p;
    }
    let mut stack = vec![root];
    let mut seen: HashSet<i32> = HashSet::new();
    while let Some(n) = stack.pop() {
        if seen.contains(&n) || seen.len() > 200_000 {
            continue;
        }
        seen.insert(n);
        let nv = v8::Integer::new(tc, n);
        if cache_live_lookup(tc, global, nv.into()).is_some() {
            return;
        }
        let mut c = call_method(tc, ops, "op_first_child", &[nv.into()])
            .and_then(|v| v.int32_value(tc))
            .unwrap_or(-1);
        while c >= 0 {
            if c == n {
                break;
            }
            stack.push(c);
            let cv = v8::Integer::new(tc, c);
            c = call_method(tc, ops, "op_next_sibling", &[cv.into()])
                .and_then(|v| v.int32_value(tc))
                .unwrap_or(-1);
        }
    }
    let rv = v8::Integer::new(tc, root);
    let _ = call_method(tc, ops, "op_free_subtree", &[rv.into()]);
    if tc.has_caught() {
        tc.reset();
    }
}

unsafe extern "C" fn cb_wrap_birth(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let nid = args.get(0);
    let w = args.get(1);
    if let Some(cache) =
        get_prop(scope, global, "_cacheRef").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let _ = cache.set(scope, nid, w);
    }
    let fin_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(fin) =
        read_patch_slot(scope, global, fin_slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, fin, "register", &[w, nid, w]);
    }
    rv.set(w);
}

pub(crate) fn wrap_promote_scan(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    scan: Local<'_, v8::Object>,
    hint_node: Option<(i32, Local<'_, v8::Object>)>,
) {
    let ak = istr_lt(scope, b"a");
    let Some(arr) = scan
        .get(scope, ak.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let len = arr.length();
    if len == 0 {
        return;
    }
    let ck = istr_lt(scope, b"_cacheRef");
    let Some(cache) = global
        .get(scope, ck.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let (_, is_wr_priv) = wr_priv_keys(scope);
    if len == 1 {
        if let (Some((hnid, hobj)), Some(nid)) = (hint_node, arr.get_index(scope, 0)) {
            if nid.int32_value(scope) == Some(hnid) {
                if let Some(eo) = cache
                    .get(scope, nid)
                    .and_then(|e| Local::<v8::Object>::try_from(e).ok())
                {
                    if !eo.is_proxy() && eo.has_private(scope, is_wr_priv).unwrap_or(false) {
                        let _ = cache.set(scope, nid, hobj.into());
                        return;
                    }
                    if !eo.is_proxy() {
                        return;
                    }
                } else {
                    return;
                }
            }
        }
    }
    let dk = istr_lt(scope, b"deref");
    for i in 0..len {
        let Some(nid) = arr.get_index(scope, i) else {
            continue;
        };
        let Some(e) = cache.get(scope, nid) else {
            continue;
        };
        let Ok(eo) = Local::<v8::Object>::try_from(e) else {
            continue;
        };
        let is_wr = if !eo.is_proxy() && eo.has_private(scope, is_wr_priv).unwrap_or(false) {
            true
        } else {
            is_weak_ref(scope, global, e)
        };
        if is_wr {
            if let Some(dfn) = eo
                .get(scope, dk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(w) = dfn.call(scope, eo.into(), &[]) {
                    if !w.is_undefined() {
                        let _ = cache.set(scope, nid, w);
                    }
                }
            }
        }
    }
}

pub(crate) fn wrap_demote_scan(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    scan: Local<'_, v8::Object>,
) {
    let ak = istr_lt(scope, b"a");
    let Some(arr) = scan
        .get(scope, ak.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let len = arr.length();
    if len == 0 {
        return;
    }
    let ck = istr_lt(scope, b"_cacheRef");
    let Some(cache) = global
        .get(scope, ck.into())
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let (wr_priv, is_wr_priv) = wr_priv_keys(scope);
    let mut wr_ctor: Option<Local<v8::Function>> = None;
    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    for i in 0..len {
        let Some(nid) = arr.get_index(scope, i) else {
            continue;
        };
        let Some(e) = cache.get(scope, nid) else {
            continue;
        };
        let Ok(eo) = Local::<v8::Object>::try_from(e) else {
            continue;
        };
        if !eo.is_proxy() {
            if eo.has_private(scope, is_wr_priv).unwrap_or(false) {
                continue;
            }
            if let Some(cached_wr) = eo.get_private(scope, wr_priv).filter(|v| v.is_object()) {
                let _ = cache.set(scope, nid, cached_wr);
                continue;
            }
        } else if is_weak_ref(scope, global, e) {
            continue;
        }
        let ctor = match wr_ctor {
            Some(c) => c,
            None => {
                let wk = istr_lt(scope, b"WeakRef");
                let Some(c) = global
                    .get(scope, wk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                else {
                    return;
                };
                wr_ctor = Some(c);
                c
            }
        };
        if let Some(wr) = ctor.new_instance(scope, &[e]) {
            let _ = wr.set_private(scope, is_wr_priv, tv);
            if !eo.is_proxy() {
                let _ = eo.set_private(scope, wr_priv, wr.into());
            }
            let _ = cache.set(scope, nid, wr.into());
        }
    }
}

pub(crate) fn run_scan_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    kind: i32,
    a0: Local<'_, v8::Value>,
    a1: Local<'_, v8::Value>,
    batch: bool,
    hint_node: Option<(i32, Local<'_, v8::Object>)>,
) -> Option<Local<'s, v8::Value>> {
    let ok = istr_lt(scope, b"_OPS");
    let ops = global
        .get(scope, ok.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let op_bytes: &[u8] = match kind {
        0 => b"op_scan_append",
        1 => b"op_scan_insert_before",
        2 => b"op_scan_remove",
        3 => b"op_scan_subtree",
        _ => return None,
    };
    let fk = istr_lt(scope, op_bytes);
    let op_fn = ops
        .get(scope, fk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let scan_val = match kind {
        0 | 1 => {
            let b = v8::Boolean::new(scope, batch);
            op_fn.call(scope, ops.into(), &[a0, a1, b.into()])?
        }
        2 => {
            let b = v8::Boolean::new(scope, batch);
            op_fn.call(scope, ops.into(), &[a0, a1, b.into()])?
        }
        3 => op_fn.call(scope, ops.into(), &[a0])?,
        _ => return None,
    };
    if kind == 2 && scan_val.is_int32() && scan_val.int32_value(scope) == Some(-1) {
        return Some(scan_val);
    }
    if kind != 3 {
        super::bootstrap_d2::bump_mutation_epoch(scope, global);
    }
    if let Ok(scan_obj) = Local::<v8::Object>::try_from(scan_val) {
        match kind {
            0 | 1 => wrap_promote_scan(scope, global, scan_obj, hint_node),
            2 => wrap_demote_scan(scope, global, scan_obj),
            _ => {}
        }
        if kind != 3 {
            let sc_k = istr_lt(scope, b"sc");
            if let Some(sc_v) = scan_obj.get(scope, sc_k.into()).filter(|v| v.is_array()) {
                super::domcore_sub_d2::enqueue_slotchange_nids(scope, global, sc_v);
            }
        }
    }
    Some(scan_val)
}

unsafe extern "C" fn cb_wrap_promote(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(scan) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    wrap_promote_scan(scope, global, scan, None);
}

unsafe extern "C" fn cb_wrap_demote(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(scan) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    wrap_demote_scan(scope, global, scan);
}

pub fn install_wrap_lifetime(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let fin_val: Local<'_, v8::Value> = get_prop(scope, global, "FinalizationRegistry")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|ctor| {
            let cb = make_native_fn(scope, cb_wrap_fin_cb, "", 1, None)?;
            ctor.new_instance(scope, &[cb.into()]).map(|o| o.into())
        })
        .unwrap_or_else(|| v8::undefined(scope).into());
    let fin_slot = alloc_patch_slot(scope, global, fin_val);
    let fin_smi = v8::Integer::new(scope, fin_slot);

    if let Some(f) = make_native_fn(scope, cb_cache_live, "_cacheLive", 1, None) {
        install_hidden_val(scope, global, "_cacheLive", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_wrap_birth, "_wrapBirth", 2, Some(fin_smi.into())) {
        install_hidden_val(scope, global, "_wrapBirth", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_wrap_promote, "_wrapPromote", 1, None) {
        install_hidden_val(scope, global, "_wrapPromote", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_wrap_demote, "_wrapDemote", 1, None) {
        install_hidden_val(scope, global, "_wrapDemote", f.into());
    }
}
