//! Native WebIDL `Storage`, `StorageEvent`, `localStorage`, `sessionStorage` (Phase C3a).
//! Replaces `platform/gen/storage.gen.js` and `platform/storage.impl.js`.

use super::convert::{
    boolean, dom_string, fail, illegal_invocation, new_dom_exception, unsigned_long, usv_string,
};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::storage_partition_d1p::{
    check_win_storage_access, storage_backing_owner, storage_ctx_array, storage_notify,
    storage_used_bytes_excluding, win_storage_identity, StorageAccessErr,
};
use super::value_families::{
    build_iface, build_sub_iface, call_method, define_method_on, object_create,
    parse_optional_dict, reflect_construct, require_args, require_new, seal_iface,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

const STORAGE_QUOTA_BYTES: usize = 5 * 1024 * 1024;

pub(crate) fn storage_external_refs() -> [RawCb; 18] {
    [
        cb_storage_illegal_ctor,
        cb_storage_len_get,
        cb_storage_clear,
        cb_storage_get_item,
        cb_storage_key,
        cb_storage_remove_item,
        cb_storage_set_item,
        cb_storage_proxy_get,
        cb_storage_proxy_set,
        cb_storage_proxy_defprop,
        cb_storage_proxy_delprop,
        cb_storage_proxy_has,
        cb_storage_proxy_gopd,
        cb_storage_proxy_ownkeys,
        cb_storage_ev_ctor,
        cb_storage_ev_get,
        cb_storage_ev_init,
        cb_win_storage_get,
    ]
}

// ---------------------------------------------------------------------------
// Storage + StorageEvent + localStorage / sessionStorage
// ---------------------------------------------------------------------------

pub(super) fn storage_origin(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
) -> Option<String> {
    let lk = v8::String::new(scope, "location").unwrap();
    let loc = Local::<v8::Object>::try_from(global.get(scope, lk.into())?).ok()?;
    let ok = v8::String::new(scope, "origin").unwrap();
    let orig = loc.get(scope, ok.into())?.to_rust_string_lossy(scope);
    if orig.is_empty() || orig == "null" {
        None
    } else {
        Some(orig)
    }
}

fn storage_backing_parts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    backing: Local<'_, v8::Array>,
) -> Option<(bool, Local<'s, v8::Object>)> {
    let persistent = backing.get_index(scope, 0)?.boolean_value(scope);
    let fallback_data = Local::<v8::Object>::try_from(backing.get_index(scope, 1)?).ok()?;
    let global = scope.get_current_context().global(scope);
    let owner_win = storage_backing_owner(scope, backing);
    if let (Some((_, skey)), Some(ctx)) = (
        win_storage_identity(scope, global, owner_win),
        storage_ctx_array(scope, global),
    ) {
        let map_idx = if persistent { 2 } else { 3 };
        if let Some(areas_map) = ctx
            .get_index(scope, map_idx)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            let sk_v = v8::String::new(scope, &skey).unwrap();
            if let Some(existing) = areas_map
                .get(scope, sk_v.into())
                .filter(|v| !v.is_undefined())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                return Some((persistent, existing));
            }
            let fresh =
                v8::Object::with_prototype_and_properties(scope, v8::null(scope).into(), &[], &[]);
            let _ = areas_map.set(scope, sk_v.into(), fresh.into());
            return Some((persistent, fresh));
        }
    }
    Some((persistent, fallback_data))
}

fn storage_ensure_loaded(scope: &mut v8::PinScope<'_, '_>, backing: Local<v8::Array>) {
    let Some((persistent, data)) = storage_backing_parts(scope, backing) else {
        return;
    };
    if !persistent {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let owner_win = storage_backing_owner(scope, backing);
    v8::tc_scope!(let tc, scope);
    let Some((_, skey)) = win_storage_identity(tc, global, owner_win) else {
        return;
    };
    let ops_k = v8::String::new(tc, "_OPS").unwrap();
    let Some(ops) = global
        .get(tc, ops_k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let orig_v: Local<v8::Value> = v8::String::new(tc, &skey).unwrap().into();
    let cur_epoch = call_method(tc, ops, "op_storage_epoch", &[])
        .and_then(|v| v.number_value(tc))
        .unwrap_or(0.0);
    let epochs_map = storage_ctx_array(tc, global)
        .and_then(|ctx| ctx.get_index(tc, 5))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok());
    if cur_epoch > 0.0 {
        if let Some(em) = epochs_map {
            if em
                .get(tc, orig_v)
                .and_then(|v| v.number_value(tc))
                .is_some_and(|e| e == cur_epoch)
            {
                return;
            }
        }
    }
    let Some(raw) = call_method(tc, ops, "op_storage_read", &[orig_v]) else {
        return;
    };
    let Some(raw_s) = Local::<v8::String>::try_from(raw).ok() else {
        return;
    };
    let Some(parsed) = v8::json::parse(tc, raw_s) else {
        return;
    };
    let Ok(entries) = Local::<v8::Object>::try_from(parsed) else {
        return;
    };
    if let Some(old_keys) = data.get_own_property_names(tc, v8::GetPropertyNamesArgs::default()) {
        for i in 0..old_keys.length() {
            if let Some(k) = old_keys.get_index(tc, i).and_then(|v| v.to_string(tc)) {
                if !entries.has_own_property(tc, k.into()).unwrap_or(false) {
                    let _ = data.delete(tc, k.into());
                }
            }
        }
    }
    if let Some(new_keys) = entries.get_own_property_names(tc, v8::GetPropertyNamesArgs::default())
    {
        for i in 0..new_keys.length() {
            if let Some(k) = new_keys.get_index(tc, i) {
                if let Some(v) = entries.get(tc, k) {
                    let _ = data.set(tc, k, v);
                }
            }
        }
    }
    if cur_epoch > 0.0 {
        if let Some(em) = epochs_map {
            let ev = v8::Number::new(tc, cur_epoch);
            let _ = em.set(tc, orig_v, ev.into());
        }
    }
}

fn storage_flush(
    scope: &mut v8::PinScope<'_, '_>,
    backing: Local<'_, v8::Array>,
    persistent: bool,
    op: &str,
    key: Option<&str>,
    val: Option<&str>,
) {
    if !persistent {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let owner_win = storage_backing_owner(scope, backing);
    v8::tc_scope!(let tc, scope);
    let Some((_, skey)) = win_storage_identity(tc, global, owner_win) else {
        return;
    };
    let ops_k = v8::String::new(tc, "_OPS").unwrap();
    let Some(ops) = global
        .get(tc, ops_k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let payload = v8::Object::new(tc);
    let ok = v8::String::new(tc, "__diting_op").unwrap();
    let _ = payload.set(tc, ok.into(), v8::String::new(tc, op).unwrap().into());
    if let Some(k) = key {
        let kk = v8::String::new(tc, "key").unwrap();
        let _ = payload.set(tc, kk.into(), v8::String::new(tc, k).unwrap().into());
    }
    if let Some(v) = val {
        let vk = v8::String::new(tc, "value").unwrap();
        let _ = payload.set(tc, vk.into(), v8::String::new(tc, v).unwrap().into());
    }
    let Some(json) = v8::json::stringify(tc, payload.into()) else {
        return;
    };
    let orig_v: Local<v8::Value> = v8::String::new(tc, &skey).unwrap().into();
    if let Some(next_ep) = call_method(tc, ops, "op_storage_write", &[orig_v, json.into()])
        .and_then(|v| v.number_value(tc))
        .filter(|&n| n > 0.0)
    {
        if let Some(em) = storage_ctx_array(tc, global)
            .and_then(|ctx| ctx.get_index(tc, 5))
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            let ev = v8::Number::new(tc, next_ep);
            let _ = em.set(tc, orig_v, ev.into());
        }
    }
}

fn dom_v8_string<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    v: Local<'s, v8::Value>,
    ctx: &str,
) -> Option<Local<'s, v8::String>> {
    if v.is_symbol() {
        fail(
            scope,
            "Cannot convert a Symbol value to a string",
            Some(ctx),
        );
        return None;
    }
    v.to_string(scope)
}

fn storage_get_item_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    backing: Local<'_, v8::Array>,
    key: Local<'_, v8::String>,
) -> Local<'s, v8::Value> {
    storage_ensure_loaded(scope, backing);
    let Some((_, data)) = storage_backing_parts(scope, backing) else {
        return v8::null(scope).into();
    };
    if data.has_own_property(scope, key.into()).unwrap_or(false) {
        data.get(scope, key.into())
            .unwrap_or_else(|| v8::null(scope).into())
    } else {
        v8::null(scope).into()
    }
}

fn storage_set_item_inner(
    scope: &mut v8::PinScope<'_, '_>,
    backing: Local<v8::Array>,
    k: Local<v8::String>,
    v: Local<v8::String>,
) -> bool {
    storage_ensure_loaded(scope, backing);
    let Some((persistent, data)) = storage_backing_parts(scope, backing) else {
        return false;
    };
    let new_bytes = k.length().saturating_add(v.length()).saturating_mul(2);
    let used_other = storage_used_bytes_excluding(scope, data, k);
    let key = k.to_rust_string_lossy(scope);
    if used_other.saturating_add(new_bytes) > STORAGE_QUOTA_BYTES {
        let msg = format!(
            "Failed to execute 'setItem' on 'Storage': Setting the value of '{key}' exceeded the quota."
        );
        let exc = new_dom_exception(scope, &msg, "QuotaExceededError");
        scope.throw_exception(exc);
        return false;
    }
    let had = data.has_own_property(scope, k.into()).unwrap_or(false);
    let old_v = if had { data.get(scope, k.into()) } else { None };
    if had && old_v.is_some_and(|ov| ov.strict_equals(v.into())) {
        return true;
    }
    let old = old_v.map(|ov| ov.to_rust_string_lossy(scope));
    let val = v.to_rust_string_lossy(scope);
    let _ = data.set(scope, k.into(), v.into());
    storage_flush(scope, backing, persistent, "set", Some(&key), Some(&val));
    storage_notify(
        scope,
        backing,
        persistent,
        Some(&key),
        old.as_deref(),
        Some(&val),
    );
    true
}

fn storage_remove_item_inner(
    scope: &mut v8::PinScope<'_, '_>,
    backing: Local<v8::Array>,
    k: Local<v8::String>,
) {
    storage_ensure_loaded(scope, backing);
    let Some((persistent, data)) = storage_backing_parts(scope, backing) else {
        return;
    };
    if !data.has_own_property(scope, k.into()).unwrap_or(false) {
        return;
    }
    let key = k.to_rust_string_lossy(scope);
    let old = data
        .get(scope, k.into())
        .map(|v| v.to_rust_string_lossy(scope));
    let _ = data.delete(scope, k.into());
    storage_flush(scope, backing, persistent, "remove", Some(&key), None);
    storage_notify(scope, backing, persistent, Some(&key), old.as_deref(), None);
}

fn storage_clear_inner(scope: &mut v8::PinScope<'_, '_>, backing: Local<v8::Array>) {
    storage_ensure_loaded(scope, backing);
    let Some((persistent, data)) = storage_backing_parts(scope, backing) else {
        return;
    };
    let Some(keys) = data.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) else {
        return;
    };
    if keys.length() == 0 {
        return;
    }
    for i in 0..keys.length() {
        if let Some(k) = keys.get_index(scope, i) {
            let _ = data.delete(scope, k);
        }
    }
    storage_flush(scope, backing, persistent, "clear", None, None);
    storage_notify(scope, backing, persistent, None, None, None);
}

fn lookup_storage_backing<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data_slot: Local<'_, v8::Value>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let wm = Local::<v8::Object>::try_from(read_patch_slot(scope, data_slot)?).ok()?;
    Local::<v8::Array>::try_from(wm_get(scope, wm, this.into())?).ok()
}

unsafe extern "C" fn cb_storage_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let prefix = if args.is_construct_call() {
        "Failed to construct 'Storage'"
    } else {
        ""
    };
    fail(scope, "Illegal constructor", Some(prefix));
}

unsafe extern "C" fn cb_storage_len_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(backing) = lookup_storage_backing(scope, args.data(), args.this()) else {
        illegal_invocation(scope);
        return;
    };
    storage_ensure_loaded(scope, backing);
    let len = storage_backing_parts(scope, backing)
        .and_then(|(_, d)| d.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()))
        .map(|a| a.length())
        .unwrap_or(0);
    rv.set(v8::Integer::new_from_unsigned(scope, len).into());
}

unsafe extern "C" fn cb_storage_clear(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(backing) = lookup_storage_backing(scope, args.data(), args.this()) else {
        illegal_invocation(scope);
        return;
    };
    storage_clear_inner(scope, backing);
}

unsafe extern "C" fn cb_storage_get_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(backing) = lookup_storage_backing(scope, args.data(), args.this()) else {
        illegal_invocation(scope);
        return;
    };
    const CTX: &str = "Failed to execute 'getItem' on 'Storage'";
    if !require_args(scope, args.length(), 1, CTX) {
        return;
    }
    let Some(k) = dom_v8_string(scope, args.get(0), CTX) else {
        return;
    };
    rv.set(storage_get_item_inner(scope, backing, k));
}

unsafe extern "C" fn cb_storage_key(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(backing) = lookup_storage_backing(scope, args.data(), args.this()) else {
        illegal_invocation(scope);
        return;
    };
    const CTX: &str = "Failed to execute 'key' on 'Storage'";
    if !require_args(scope, args.length(), 1, CTX) {
        return;
    }
    let Some(idx_f) = unsigned_long(scope, args.get(0), CTX) else {
        return;
    };
    let idx = idx_f as u32;
    storage_ensure_loaded(scope, backing);
    if let Some((_, data)) = storage_backing_parts(scope, backing) {
        if let Some(keys) = data.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
        {
            if idx < keys.length() {
                if let Some(k) = keys.get_index(scope, idx).and_then(|v| v.to_string(scope)) {
                    rv.set(k.into());
                    return;
                }
            }
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_storage_remove_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(backing) = lookup_storage_backing(scope, args.data(), args.this()) else {
        illegal_invocation(scope);
        return;
    };
    const CTX: &str = "Failed to execute 'removeItem' on 'Storage'";
    if !require_args(scope, args.length(), 1, CTX) {
        return;
    }
    let Some(k) = dom_v8_string(scope, args.get(0), CTX) else {
        return;
    };
    storage_remove_item_inner(scope, backing, k);
}

unsafe extern "C" fn cb_storage_set_item(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(backing) = lookup_storage_backing(scope, args.data(), args.this()) else {
        illegal_invocation(scope);
        return;
    };
    const CTX: &str = "Failed to execute 'setItem' on 'Storage'";
    if !require_args(scope, args.length(), 2, CTX) {
        return;
    }
    let Some(k) = dom_v8_string(scope, args.get(0), CTX) else {
        return;
    };
    let Some(v) = dom_v8_string(scope, args.get(1), CTX) else {
        return;
    };
    let _ = storage_set_item_inner(scope, backing, k, v);
}

// --- Storage Proxy traps ---

use super::v8_util::reflect_call;

fn is_named_storage_prop(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<v8::Object>,
    prop: Local<v8::Value>,
) -> bool {
    prop.is_string() && !target.has(scope, prop).unwrap_or(false)
}

fn is_own_storage_prop(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<v8::Object>,
    prop: Local<v8::Value>,
) -> bool {
    Local::<v8::Name>::try_from(prop)
        .ok()
        .and_then(|n| target.has_own_property(scope, n))
        .unwrap_or(false)
}

fn proxy_backing_from_data<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    if let Ok(arr) = Local::<v8::Array>::try_from(data) {
        return Some(arr);
    }
    read_patch_slot(scope, data).and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

unsafe extern "C" fn cb_storage_proxy_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let receiver = args.get(2);
    if is_named_storage_prop(scope, target, prop) {
        if let (Some(backing), Ok(ks)) = (
            proxy_backing_from_data(scope, args.data()),
            Local::<v8::String>::try_from(prop),
        ) {
            let v = storage_get_item_inner(scope, backing, ks);
            if !v.is_null() {
                rv.set(v);
                return;
            }
        }
    }
    if let Some(res) = reflect_call(scope, "get", &[target.into(), prop, receiver]) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_storage_proxy_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let val = args.get(2);
    let receiver = args.get(3);
    if prop.is_string() && !is_own_storage_prop(scope, target, prop) {
        if let (Some(backing), Ok(ks)) = (
            proxy_backing_from_data(scope, args.data()),
            Local::<v8::String>::try_from(prop),
        ) {
            let k = ks.to_rust_string_lossy(scope);
            let pre = format!("Failed to set a named property '{k}' on 'Storage'");
            let Some(vs) = dom_v8_string(scope, val, &pre) else {
                return;
            };
            if storage_set_item_inner(scope, backing, ks, vs) {
                rv.set(v8::Boolean::new(scope, true).into());
            }
            return;
        }
    }
    if let Some(res) = reflect_call(scope, "set", &[target.into(), prop, val, receiver]) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_storage_proxy_defprop(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let desc = args.get(2);
    if prop.is_string() && !is_own_storage_prop(scope, target, prop) {
        if let Ok(d) = Local::<v8::Object>::try_from(desc) {
            let gk = v8::String::new(scope, "get").unwrap();
            let sk = v8::String::new(scope, "set").unwrap();
            if !d.has(scope, gk.into()).unwrap_or(false)
                && !d.has(scope, sk.into()).unwrap_or(false)
            {
                if let (Some(backing), Ok(ks)) = (
                    proxy_backing_from_data(scope, args.data()),
                    Local::<v8::String>::try_from(prop),
                ) {
                    let vk = v8::String::new(scope, "value").unwrap();
                    let val = d
                        .get(scope, vk.into())
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let k = ks.to_rust_string_lossy(scope);
                    let pre = format!("Failed to set a named property '{k}' on 'Storage'");
                    let Some(vs) = dom_v8_string(scope, val, &pre) else {
                        return;
                    };
                    if storage_set_item_inner(scope, backing, ks, vs) {
                        rv.set(v8::Boolean::new(scope, true).into());
                    }
                    return;
                }
            }
        }
    }
    if let Some(res) = reflect_call(scope, "defineProperty", &[target.into(), prop, desc]) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_storage_proxy_delprop(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    if prop.is_string() && !is_own_storage_prop(scope, target, prop) {
        if let (Some(backing), Ok(ks)) = (
            proxy_backing_from_data(scope, args.data()),
            Local::<v8::String>::try_from(prop),
        ) {
            storage_remove_item_inner(scope, backing, ks);
            rv.set(v8::Boolean::new(scope, true).into());
            return;
        }
    }
    if let Some(res) = reflect_call(scope, "deleteProperty", &[target.into(), prop]) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_storage_proxy_has(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let target = args.get(0);
    let prop = args.get(1);
    if reflect_call(scope, "has", &[target, prop])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    }
    if prop.is_string() {
        if let (Some(backing), Ok(ks)) = (
            proxy_backing_from_data(scope, args.data()),
            Local::<v8::String>::try_from(prop),
        ) {
            if !storage_get_item_inner(scope, backing, ks).is_null() {
                rv.set(v8::Boolean::new(scope, true).into());
                return;
            }
        }
    }
    rv.set(v8::Boolean::new(scope, false).into());
}

unsafe extern "C" fn cb_storage_proxy_gopd(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    if let Some(own) = reflect_call(scope, "getOwnPropertyDescriptor", &[target.into(), prop]) {
        if !own.is_undefined() {
            rv.set(own);
            return;
        }
    }
    if is_named_storage_prop(scope, target, prop) {
        if let (Some(backing), Ok(ks)) = (
            proxy_backing_from_data(scope, args.data()),
            Local::<v8::String>::try_from(prop),
        ) {
            let v = storage_get_item_inner(scope, backing, ks);
            if !v.is_null() {
                let d = v8::Object::new(scope);
                let t: Local<v8::Value> = v8::Boolean::new(scope, true).into();
                for (name, val) in [
                    ("value", v),
                    ("writable", t),
                    ("enumerable", t),
                    ("configurable", t),
                ] {
                    let nk = v8::String::new(scope, name).unwrap();
                    let _ = d.set(scope, nk.into(), val);
                }
                rv.set(d.into());
                return;
            }
        }
    }
    rv.set(v8::undefined(scope).into());
}

unsafe extern "C" fn cb_storage_proxy_ownkeys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Ok(target) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let set = v8::Set::new(scope);
    if let Some(backing) = proxy_backing_from_data(scope, args.data()) {
        storage_ensure_loaded(scope, backing);
        if let Some((_, data)) = storage_backing_parts(scope, backing) {
            if let Some(keys) =
                data.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
            {
                for i in 0..keys.length() {
                    if let Some(k) = keys.get_index(scope, i).and_then(|v| v.to_string(scope)) {
                        if is_named_storage_prop(scope, target, k.into()) {
                            let _ = set.add(scope, k.into());
                        }
                    }
                }
            }
        }
    }
    if let Some(own) = reflect_call(scope, "ownKeys", &[target.into()])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..own.length() {
            if let Some(k) = own.get_index(scope, i) {
                let _ = set.add(scope, k);
            }
        }
    }
    rv.set(set.as_array(scope).into());
}

// --- StorageEvent ---

fn is_storage_obj(
    scope: &mut v8::PinScope<'_, '_>,
    storage_wm: Local<v8::Object>,
    v: Local<v8::Value>,
) -> bool {
    (v.is_object() || v.is_function())
        && !v.is_null()
        && wm_get(scope, storage_wm, v).is_some_and(|x| !x.is_undefined())
}

unsafe extern "C" fn cb_storage_ev_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    const CTX: &str = "Failed to construct 'StorageEvent'";
    if !require_new(scope, &args, CTX) || !require_args(scope, args.length(), 1, CTX) {
        return;
    }
    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let (Some(ev_wm), Some(storage_wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let Some(type_s) = dom_string(scope, args.get(0), CTX) else {
        return;
    };
    let Some(opt) = parse_optional_dict(scope, args.get(1), "StorageEventInit", CTX) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let type_v: Local<v8::Value> = v8::String::new(scope, &type_s).unwrap().into();
    let init_v: Local<v8::Value> = opt
        .map(Into::into)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let Some(self_v) =
        reflect_construct(scope, global, "Event", &[type_v, init_v], args.new_target())
    else {
        return;
    };

    let null_v: Local<v8::Value> = v8::null(scope).into();
    let mut key_v = null_v;
    let mut new_v = null_v;
    let mut old_v = null_v;
    let mut area_v = null_v;
    let mut url_v: Local<v8::Value> = v8::String::empty(scope).into();

    if let Some(o) = opt {
        let rd =
            |f: &str| format!("{CTX}: Failed to read the '{f}' property from 'StorageEventInit'");
        // Lexicographic order: key, newValue, oldValue, storageArea, url
        for (fname, slot) in [
            ("key", &mut key_v),
            ("newValue", &mut new_v),
            ("oldValue", &mut old_v),
        ] {
            let k = v8::String::new(scope, fname).unwrap();
            let Some(raw) = o.get(scope, k.into()) else {
                return;
            };
            if !raw.is_null_or_undefined() {
                let Some(s) = dom_string(scope, raw, &rd(fname)) else {
                    return;
                };
                *slot = v8::String::new(scope, &s).unwrap().into();
            }
        }
        let ka = v8::String::new(scope, "storageArea").unwrap();
        let Some(raw_a) = o.get(scope, ka.into()) else {
            return;
        };
        if !raw_a.is_null_or_undefined() {
            if !is_storage_obj(scope, storage_wm, raw_a) {
                fail(
                    scope,
                    "Failed to convert value to 'Storage'.",
                    Some(&rd("storageArea")),
                );
                return;
            }
            area_v = raw_a;
        }
        let ku = v8::String::new(scope, "url").unwrap();
        let Some(raw_u) = o.get(scope, ku.into()) else {
            return;
        };
        if !raw_u.is_undefined() {
            let Some(s) = usv_string(scope, raw_u, &rd("url")) else {
                return;
            };
            url_v = v8::String::new(scope, &s).unwrap().into();
        }
    }

    // Stored in getter order: key, oldValue, newValue, url, storageArea
    let vals = v8::Array::new(scope, 5);
    vals.set_index(scope, 0, key_v);
    vals.set_index(scope, 1, old_v);
    vals.set_index(scope, 2, new_v);
    vals.set_index(scope, 3, url_v);
    vals.set_index(scope, 4, area_v);
    wm_set(scope, ev_wm, self_v, vals.into());
    rv.set(self_v);
}

unsafe extern "C" fn cb_storage_ev_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(ev_wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let Some(vals) =
        wm_get(scope, ev_wm, args.this().into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    if let Some(v) = vals.get_index(scope, idx) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_storage_ev_init(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let (Some(ev_wm), Some(storage_wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        illegal_invocation(scope);
        return;
    };
    let this = args.this();
    let Some(vals) =
        wm_get(scope, ev_wm, this.into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    const CTX: &str = "Failed to execute 'initStorageEvent' on 'StorageEvent'";
    if !require_args(scope, args.length(), 1, CTX) {
        return;
    }
    let Some(a0) = dom_string(scope, args.get(0), CTX) else {
        return;
    };
    let a1 = args.length() > 1 && !args.get(1).is_undefined() && boolean(scope, args.get(1));
    let a2 = args.length() > 2 && !args.get(2).is_undefined() && boolean(scope, args.get(2));
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let mut opt_str = |idx: i32| -> Option<Local<v8::Value>> {
        if args.length() <= idx || args.get(idx).is_null_or_undefined() {
            Some(null_v)
        } else {
            dom_string(scope, args.get(idx), CTX)
                .map(|s| v8::String::new(scope, &s).unwrap().into())
        }
    };
    let Some(a3) = opt_str(3) else { return };
    let Some(a4) = opt_str(4) else { return };
    let Some(a5) = opt_str(5) else { return };
    let a6: Local<v8::Value> = if args.length() <= 6 || args.get(6).is_undefined() {
        v8::String::empty(scope).into()
    } else {
        let Some(s) = usv_string(scope, args.get(6), CTX) else {
            return;
        };
        v8::String::new(scope, &s).unwrap().into()
    };
    let a7: Local<v8::Value> = if args.length() <= 7 || args.get(7).is_null_or_undefined() {
        null_v
    } else {
        let raw = args.get(7);
        if !is_storage_obj(scope, storage_wm, raw) {
            fail(scope, "parameter 8 is not of type 'Storage'.", Some(CTX));
            return;
        }
        raw
    };
    let t_v: Local<v8::Value> = v8::String::new(scope, &a0).unwrap().into();
    let b_v: Local<v8::Value> = v8::Boolean::new(scope, a1).into();
    let c_v: Local<v8::Value> = v8::Boolean::new(scope, a2).into();
    let _ = call_method(scope, this, "initEvent", &[t_v, b_v, c_v]);
    vals.set_index(scope, 0, a3);
    vals.set_index(scope, 1, a4);
    vals.set_index(scope, 2, a5);
    vals.set_index(scope, 3, a6);
    vals.set_index(scope, 4, a7);
}

fn create_storage_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    storage_wm: Local<'_, v8::Object>,
    persistent: bool,
    owner_win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let target = object_create(scope, proto)?;
    let data = v8::Object::with_prototype_and_properties(scope, v8::null(scope).into(), &[], &[]);
    let backing = v8::Array::new(scope, 3);
    backing.set_index(scope, 0, v8::Boolean::new(scope, persistent).into());
    backing.set_index(scope, 1, data.into());
    backing.set_index(scope, 2, owner_win.into());
    let hide_k = v8::String::new(scope, "__ditingWinSlotHide").unwrap();
    let post_snapshot = global
        .has_own_property(scope, hide_k.into())
        .unwrap_or(false);
    let trap_data: Local<v8::Value> = if post_snapshot {
        backing.into()
    } else {
        alloc_patch_slot(scope, global, backing.into())
    };

    let handler = v8::Object::new(scope);
    let traps: [(&str, RawCb, i32); 7] = [
        ("get", cb_storage_proxy_get, 3),
        ("set", cb_storage_proxy_set, 4),
        ("defineProperty", cb_storage_proxy_defprop, 3),
        ("deleteProperty", cb_storage_proxy_delprop, 2),
        ("has", cb_storage_proxy_has, 2),
        ("getOwnPropertyDescriptor", cb_storage_proxy_gopd, 2),
        ("ownKeys", cb_storage_proxy_ownkeys, 1),
    ];
    for (tname, cb, len) in traps {
        if let Some(f) = make_native_fn(scope, cb, tname, len, Some(trap_data)) {
            let k = v8::String::new(scope, tname).unwrap();
            let _ = handler.set(scope, k.into(), f.into());
        }
    }
    let proxy = super::dispatch::new_platform_proxy(scope, target, handler)?;
    let proxy_obj: Local<v8::Object> = proxy.into();
    wm_set(scope, storage_wm, proxy_obj.into(), backing.into());
    Some(proxy_obj)
}

unsafe extern "C" fn cb_win_storage_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let global = scope.get_current_context().global(scope);
    let persistent = args.data().boolean_value(scope);
    let prop_name = if persistent {
        "localStorage"
    } else {
        "sessionStorage"
    };

    let this_obj = args.this();
    let fe_k = v8::String::new(scope, "frameElement").unwrap();
    let win_k = v8::String::new(scope, "window").unwrap();
    let target_win = if this_obj.strict_equals(global.into())
        || this_obj
            .has_own_property(scope, fe_k.into())
            .unwrap_or(false)
        || this_obj
            .get(scope, win_k.into())
            .is_some_and(|w| w.strict_equals(this_obj.into()))
    {
        this_obj
    } else {
        illegal_invocation(scope);
        return;
    };

    if let Err(reason) = check_win_storage_access(scope, target_win) {
        let msg = match reason {
            StorageAccessErr::Sandboxed => format!(
                "Failed to read the '{prop_name}' property from 'Window': The document is sandboxed and lacks the 'allow-same-origin' flag."
            ),
            StorageAccessErr::OpaqueData => format!(
                "Failed to read the '{prop_name}' property from 'Window': Access is denied for this document."
            ),
        };
        let exc = new_dom_exception(scope, &msg, "SecurityError");
        scope.throw_exception(exc);
        return;
    }

    let Some(ctx) = storage_ctx_array(scope, global) else {
        return;
    };
    let (Some(sp), Some(storage_wm), Some(win_cache_wm)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 4)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };

    let cache_tag = win_storage_identity(scope, global, target_win)
        .map(|(_, sk)| sk)
        .unwrap_or_else(|| "about:blank".to_string());
    let cache_entry = match wm_get(scope, win_cache_wm, target_win.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        Some(arr) => arr,
        None => {
            let arr = v8::Array::new(scope, 4);
            wm_set(scope, win_cache_wm, target_win.into(), arr.into());
            arr
        }
    };
    let (tag_idx, proxy_idx) = if persistent {
        (0u32, 1u32)
    } else {
        (2u32, 3u32)
    };
    if let (Some(prev_tag), Some(prev_proxy)) = (
        cache_entry
            .get_index(scope, tag_idx)
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope)),
        cache_entry
            .get_index(scope, proxy_idx)
            .filter(|v| v.is_object() && !v.is_null()),
    ) {
        if prev_tag == cache_tag {
            rv.set(prev_proxy);
            return;
        }
    }

    if let Some(proxy) = create_storage_proxy(scope, global, sp, storage_wm, persistent, target_win)
    {
        let tag_v = v8::String::new(scope, &cache_tag).unwrap();
        cache_entry.set_index(scope, tag_idx, tag_v.into());
        cache_entry.set_index(scope, proxy_idx, proxy.into());
        rv.set(proxy.into());
    }
}

pub(super) fn install_window_storage_accessors(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    for (prop, persistent) in [("localStorage", true), ("sessionStorage", false)] {
        let pflag: Local<v8::Value> = v8::Boolean::new(scope, persistent).into();
        let gname = format!("get {prop}");
        if let Some(gf) = make_native_fn(scope, cb_win_storage_get, &gname, 0, Some(pflag)) {
            let kn: Local<Name> = v8::String::new(scope, prop).unwrap().into();
            define_accessor(scope, &h, win, kn, Some(gf), None, true, true);
        }
    }
}

pub fn install_storage_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    // --- Storage + StorageEvent + localStorage / sessionStorage ---
    if let (Some(storage_wm), Some(ev_wm), Some(win_cache_wm)) = (
        new_weak_map(scope, global),
        new_weak_map(scope, global),
        new_weak_map(scope, global),
    ) {
        let swm_slot = alloc_patch_slot(scope, global, storage_wm.into());
        if let Some((ctor_obj, sp)) =
            build_iface(scope, global, "Storage", 0, cb_storage_illegal_ctor, None)
        {
            if let Some(gf) =
                make_native_fn(scope, cb_storage_len_get, "get length", 0, Some(swm_slot))
            {
                let lk: Local<Name> = v8::String::new(scope, "length").unwrap().into();
                define_accessor(scope, &h, sp, lk, Some(gf), None, true, true);
            }
            define_method_on(scope, sp, "clear", 0, cb_storage_clear, Some(swm_slot));
            define_method_on(scope, sp, "getItem", 1, cb_storage_get_item, Some(swm_slot));
            define_method_on(scope, sp, "key", 1, cb_storage_key, Some(swm_slot));
            define_method_on(
                scope,
                sp,
                "removeItem",
                1,
                cb_storage_remove_item,
                Some(swm_slot),
            );
            define_method_on(scope, sp, "setItem", 2, cb_storage_set_item, Some(swm_slot));
            seal_iface(scope, ctor_obj, sp);

            let local_areas = v8::Map::new(scope);
            let sess_areas = v8::Map::new(scope);
            let local_epochs = v8::Map::new(scope);
            let ctx = v8::Array::new(scope, 6);
            ctx.set_index(scope, 0, sp.into());
            ctx.set_index(scope, 1, storage_wm.into());
            ctx.set_index(scope, 2, local_areas.into());
            ctx.set_index(scope, 3, sess_areas.into());
            ctx.set_index(scope, 4, win_cache_wm.into());
            ctx.set_index(scope, 5, local_epochs.into());
            install_hidden_val(scope, global, "__diting_storageCtx", ctx.into());

            install_window_storage_accessors(scope, global, global);
        }

        let ev_pair = v8::Array::new(scope, 2);
        ev_pair.set_index(scope, 0, ev_wm.into());
        ev_pair.set_index(scope, 1, storage_wm.into());
        let ev_pair_slot = alloc_patch_slot(scope, global, ev_pair.into());
        if let Some((ctor_obj, ep)) = build_sub_iface(
            scope,
            global,
            "StorageEvent",
            1,
            "Event",
            cb_storage_ev_ctor,
            Some(ev_pair_slot),
        ) {
            for (i, field) in ["key", "oldValue", "newValue", "url", "storageArea"]
                .iter()
                .enumerate()
            {
                let pair = v8::Array::new(scope, 2);
                pair.set_index(scope, 0, ev_wm.into());
                pair.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
                let slot = alloc_patch_slot(scope, global, pair.into());
                if let Some(gf) = make_native_fn(
                    scope,
                    cb_storage_ev_get,
                    &format!("get {field}"),
                    0,
                    Some(slot),
                ) {
                    let fk: Local<Name> = v8::String::new(scope, field).unwrap().into();
                    define_accessor(scope, &h, ep, fk, Some(gf), None, true, true);
                }
            }
            define_method_on(
                scope,
                ep,
                "initStorageEvent",
                1,
                cb_storage_ev_init,
                Some(ev_pair_slot),
            );
            seal_iface(scope, ctor_obj, ep);
        }
    }
}
