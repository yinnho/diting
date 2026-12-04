//! Native WebIDL `Storage`, `StorageEvent`, `localStorage`, `sessionStorage` (Phase C3a).
//! Replaces `platform/gen/storage.gen.js` and `platform/storage.impl.js`.

use super::convert::{boolean, dom_string, fail, illegal_invocation, unsigned_long, usv_string};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::value_families::{
    build_iface, build_sub_iface, call_method, define_method_on, object_create,
    parse_optional_dict, reflect_construct, require_args, require_new, seal_iface,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn storage_external_refs() -> [RawCb; 17] {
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
    ]
}

// ---------------------------------------------------------------------------
// Storage + StorageEvent + localStorage / sessionStorage
// ---------------------------------------------------------------------------

fn storage_origin(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) -> Option<String> {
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
    let data = Local::<v8::Object>::try_from(backing.get_index(scope, 1)?).ok()?;
    Some((persistent, data))
}

fn storage_ensure_loaded(scope: &mut v8::PinScope<'_, '_>, backing: Local<v8::Array>) {
    let Some((persistent, data)) = storage_backing_parts(scope, backing) else {
        return;
    };
    if !persistent {
        return;
    }
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    let Some(origin) = storage_origin(tc, global) else {
        return;
    };
    let ops_k = v8::String::new(tc, "_OPS").unwrap();
    let Some(ops) = global
        .get(tc, ops_k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let orig_v: Local<v8::Value> = v8::String::new(tc, &origin).unwrap().into();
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
}

fn storage_flush(
    scope: &mut v8::PinScope<'_, '_>,
    persistent: bool,
    op: &str,
    key: Option<&str>,
    val: Option<&str>,
) {
    if !persistent {
        return;
    }
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    let Some(origin) = storage_origin(tc, global) else {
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
    let orig_v: Local<v8::Value> = v8::String::new(tc, &origin).unwrap().into();
    let _ = call_method(tc, ops, "op_storage_write", &[orig_v, json.into()]);
}

fn storage_notify(
    scope: &mut v8::PinScope<'_, '_>,
    key: Option<&str>,
    old_val: Option<&str>,
    new_val: Option<&str>,
) {
    if let Some(k) = key {
        if k.starts_with("__diting_idb__") {
            return;
        }
    }
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    let area: Local<v8::Value> = {
        let lk = v8::String::new(tc, "localStorage").unwrap();
        global
            .get(tc, lk.into())
            .unwrap_or_else(|| v8::null(tc).into())
    };
    let url_str = {
        let lk = v8::String::new(tc, "location").unwrap();
        global
            .get(tc, lk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|loc| {
                let hk = v8::String::new(tc, "href").unwrap();
                loc.get(tc, hk.into())
            })
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(tc))
            .unwrap_or_default()
    };
    let init = v8::Object::new(tc);
    fn opt_s<'s>(sc: &mut v8::PinScope<'s, '_>, s: Option<&str>) -> Local<'s, v8::Value> {
        match s {
            Some(x) => v8::String::new(sc, x).unwrap().into(),
            None => v8::null(sc).into(),
        }
    }
    let k_val = opt_s(tc, key);
    let o_val = opt_s(tc, old_val);
    let n_val = opt_s(tc, new_val);
    let pairs: [(&str, Local<v8::Value>); 5] = [
        ("key", k_val),
        ("oldValue", o_val),
        ("newValue", n_val),
        ("url", v8::String::new(tc, &url_str).unwrap().into()),
        ("storageArea", area),
    ];
    for (k, v) in pairs {
        let ks = v8::String::new(tc, k).unwrap();
        let _ = init.set(tc, ks.into(), v);
    }

    let inc_k = v8::String::new(tc, "__diting_incumbentWindow").unwrap();
    let source: Local<v8::Value> = global
        .get(tc, inc_k.into())
        .filter(|v| v.boolean_value(tc))
        .unwrap_or_else(|| global.into());

    let sek = v8::String::new(tc, "StorageEvent").unwrap();
    let Some(se_ctor) = global
        .get(tc, sek.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let deliver = |sc: &mut v8::PinScope<'_, '_>, win_v: Local<v8::Value>| {
        if win_v.is_null_or_undefined() || win_v.strict_equals(source) {
            return;
        }
        let Ok(win) = Local::<v8::Object>::try_from(win_v) else {
            return;
        };
        v8::tc_scope!(let itc, sc);
        let st_s: Local<v8::Value> = v8::String::new(itc, "storage").unwrap().into();
        if let Some(ev) = se_ctor.new_instance(itc, &[st_s, init.into()]) {
            let _ = call_method(itc, win, "dispatchEvent", &[ev.into()]);
        }
    };
    deliver(tc, global.into());
    let dk = v8::String::new(tc, "document").unwrap();
    if let Some(doc) = global
        .get(tc, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let q: Local<v8::Value> = v8::String::new(tc, "iframe").unwrap().into();
        if let Some(frames_v) = call_method(tc, doc, "querySelectorAll", &[q]) {
            if let Ok(frames) = Local::<v8::Object>::try_from(frames_v) {
                let lk = v8::String::new(tc, "length").unwrap();
                let len = frames
                    .get(tc, lk.into())
                    .and_then(|v| v.uint32_value(tc))
                    .unwrap_or(0);
                let cwk = v8::String::new(tc, "contentWindow").unwrap();
                for i in 0..len {
                    if let Some(fr) = frames
                        .get_index(tc, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if let Some(cw) = fr.get(tc, cwk.into()) {
                            deliver(tc, cw);
                        }
                    }
                }
            }
        }
    }
}

fn storage_get_item_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    backing: Local<'_, v8::Array>,
    key: &str,
) -> Local<'s, v8::Value> {
    storage_ensure_loaded(scope, backing);
    let Some((_, data)) = storage_backing_parts(scope, backing) else {
        return v8::null(scope).into();
    };
    let k = v8::String::new(scope, key).unwrap();
    if data.has_own_property(scope, k.into()).unwrap_or(false) {
        data.get(scope, k.into())
            .unwrap_or_else(|| v8::null(scope).into())
    } else {
        v8::null(scope).into()
    }
}

fn storage_set_item_inner(
    scope: &mut v8::PinScope<'_, '_>,
    backing: Local<v8::Array>,
    key: &str,
    val: &str,
) {
    storage_ensure_loaded(scope, backing);
    let Some((persistent, data)) = storage_backing_parts(scope, backing) else {
        return;
    };
    let k = v8::String::new(scope, key).unwrap();
    let had = data.has_own_property(scope, k.into()).unwrap_or(false);
    let old = if had {
        data.get(scope, k.into())
            .map(|v| v.to_rust_string_lossy(scope))
    } else {
        None
    };
    if had && old.as_deref() == Some(val) {
        return;
    }
    let v = v8::String::new(scope, val).unwrap();
    let _ = data.set(scope, k.into(), v.into());
    storage_flush(scope, persistent, "set", Some(key), Some(val));
    if persistent {
        storage_notify(scope, Some(key), old.as_deref(), Some(val));
    }
}

fn storage_remove_item_inner(
    scope: &mut v8::PinScope<'_, '_>,
    backing: Local<v8::Array>,
    key: &str,
) {
    storage_ensure_loaded(scope, backing);
    let Some((persistent, data)) = storage_backing_parts(scope, backing) else {
        return;
    };
    let k = v8::String::new(scope, key).unwrap();
    if !data.has_own_property(scope, k.into()).unwrap_or(false) {
        return;
    }
    let old = data
        .get(scope, k.into())
        .map(|v| v.to_rust_string_lossy(scope));
    let _ = data.delete(scope, k.into());
    storage_flush(scope, persistent, "remove", Some(key), None);
    if persistent {
        storage_notify(scope, Some(key), old.as_deref(), None);
    }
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
    storage_flush(scope, persistent, "clear", None, None);
    if persistent {
        storage_notify(scope, None, None, None);
    }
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
    let Some(k) = dom_string(scope, args.get(0), CTX) else {
        return;
    };
    rv.set(storage_get_item_inner(scope, backing, &k));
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
    let Some(k) = dom_string(scope, args.get(0), CTX) else {
        return;
    };
    storage_remove_item_inner(scope, backing, &k);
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
    let Some(k) = dom_string(scope, args.get(0), CTX) else {
        return;
    };
    let Some(v) = dom_string(scope, args.get(1), CTX) else {
        return;
    };
    storage_set_item_inner(scope, backing, &k, &v);
}

// --- Storage Proxy traps ---

fn reflect_call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    method: &str,
    call_args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let rk = v8::String::new(scope, "Reflect").unwrap();
    let reflect = Local::<v8::Object>::try_from(global.get(scope, rk.into())?).ok()?;
    call_method(scope, reflect, method, call_args)
}

fn is_named_storage_prop(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<v8::Object>,
    prop: Local<v8::Value>,
) -> bool {
    prop.is_string() && !target.has(scope, prop).unwrap_or(false)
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
        if let Some(backing) =
            read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let k = prop.to_rust_string_lossy(scope);
            let v = storage_get_item_inner(scope, backing, &k);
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
    if is_named_storage_prop(scope, target, prop) {
        if let Some(backing) =
            read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let k = prop.to_rust_string_lossy(scope);
            let pre = format!("Failed to set a named property '{k}' on 'Storage'");
            let Some(vs) = dom_string(scope, val, &pre) else {
                return;
            };
            storage_set_item_inner(scope, backing, &k, &vs);
            rv.set(v8::Boolean::new(scope, true).into());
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
    if is_named_storage_prop(scope, target, prop) {
        if let Ok(d) = Local::<v8::Object>::try_from(desc) {
            let gk = v8::String::new(scope, "get").unwrap();
            let sk = v8::String::new(scope, "set").unwrap();
            if !d.has(scope, gk.into()).unwrap_or(false)
                && !d.has(scope, sk.into()).unwrap_or(false)
            {
                if let Some(backing) = read_patch_slot(scope, args.data())
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    let vk = v8::String::new(scope, "value").unwrap();
                    let val = d
                        .get(scope, vk.into())
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let k = prop.to_rust_string_lossy(scope);
                    let pre = format!("Failed to set a named property '{k}' on 'Storage'");
                    let Some(vs) = dom_string(scope, val, &pre) else {
                        return;
                    };
                    storage_set_item_inner(scope, backing, &k, &vs);
                    rv.set(v8::Boolean::new(scope, true).into());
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
    if is_named_storage_prop(scope, target, prop) {
        if let Some(backing) =
            read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let k = prop.to_rust_string_lossy(scope);
            storage_remove_item_inner(scope, backing, &k);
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
        if let Some(backing) =
            read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let k = prop.to_rust_string_lossy(scope);
            if !storage_get_item_inner(scope, backing, &k).is_null() {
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

    let target = args.get(0);
    let prop = args.get(1);
    if let Some(own) = reflect_call(scope, "getOwnPropertyDescriptor", &[target, prop]) {
        if !own.is_undefined() {
            rv.set(own);
            return;
        }
    }
    if prop.is_string() {
        if let Some(backing) =
            read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let k = prop.to_rust_string_lossy(scope);
            let v = storage_get_item_inner(scope, backing, &k);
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

    let target = args.get(0);
    let set = v8::Set::new(scope);
    if let Some(backing) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        storage_ensure_loaded(scope, backing);
        if let Some((_, data)) = storage_backing_parts(scope, backing) {
            if let Some(keys) =
                data.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
            {
                for i in 0..keys.length() {
                    if let Some(k) = keys.get_index(scope, i).and_then(|v| v.to_string(scope)) {
                        let _ = set.add(scope, k.into());
                    }
                }
            }
        }
    }
    if let Some(own) =
        reflect_call(scope, "ownKeys", &[target]).and_then(|v| Local::<v8::Array>::try_from(v).ok())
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
) -> Option<Local<'s, v8::Object>> {
    let target = object_create(scope, proto)?;
    let data = v8::Object::with_prototype_and_properties(scope, v8::null(scope).into(), &[], &[]);
    let backing = v8::Array::new(scope, 2);
    backing.set_index(scope, 0, v8::Boolean::new(scope, persistent).into());
    backing.set_index(scope, 1, data.into());
    let bslot = alloc_patch_slot(scope, global, backing.into());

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
        if let Some(f) = make_native_fn(scope, cb, tname, len, Some(bslot)) {
            let k = v8::String::new(scope, tname).unwrap();
            let _ = handler.set(scope, k.into(), f.into());
        }
    }
    let proxy = v8::Proxy::new(scope, target, handler)?;
    let proxy_obj: Local<v8::Object> = proxy.into();
    wm_set(scope, storage_wm, proxy_obj.into(), backing.into());
    Some(proxy_obj)
}

pub fn install_storage_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    // --- Storage + StorageEvent + localStorage / sessionStorage ---
    if let (Some(storage_wm), Some(ev_wm)) =
        (new_weak_map(scope, global), new_weak_map(scope, global))
    {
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

            if let Some(local_st) = create_storage_proxy(scope, global, sp, storage_wm, true) {
                let lk = v8::String::new(scope, "localStorage").unwrap();
                let _ = global.define_own_property(
                    scope,
                    lk.into(),
                    local_st.into(),
                    PropertyAttribute::NONE,
                );
            }
            if let Some(sess_st) = create_storage_proxy(scope, global, sp, storage_wm, false) {
                let sk = v8::String::new(scope, "sessionStorage").unwrap();
                let _ = global.define_own_property(
                    scope,
                    sk.into(),
                    sess_st.into(),
                    PropertyAttribute::NONE,
                );
            }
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
