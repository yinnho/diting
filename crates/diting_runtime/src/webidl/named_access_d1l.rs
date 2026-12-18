//! Phase D1l: Native Window & Document Named Property Access (#48 / #16):
//! WindowProperties gate Proxy (`__diting_namedHolder`), live multi-match
//! `HTMLCollection` Proxy, `_namedBoot`, `_namedDelta`.
//!
//! Replaces: `named_access.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::mk_fn;
use super::finalize_window::RawCb;
use super::tail_dom_canvas::alloc_patch_slot;

pub(crate) fn named_access_d1l_external_refs() -> [RawCb; 8] {
    [
        cb_gate_own_keys,
        cb_gate_gopd,
        cb_live_trap,
        cb_named_get,
        cb_named_set,
        cb_named_delta,
        cb_named_boot,
        cb_named_noop,
    ]
}

// Shared state slot layout (Array len 4):
// 0: _namedGetters Map (name -> installed getter fn)
// 1: _namedHolder Object (raw target under gate Proxy)
// 2: _docInstalled Set (names owned on document)
// 3: _namedPrimed Boolean

use super::v8_util::read_slot_arr as na_state;

fn named_query<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: Local<'s, v8::Value>,
    doc: bool,
) -> Option<Local<'s, v8::Object>> {
    let op = v8_str(scope, "named_lookup");
    let flag = v8_str(scope, if doc { "doc" } else { "" });
    v8::tc_scope!(let tc, scope);
    let r = call_global(tc, global, "_domParse", &[op.into(), name, flag.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let m = get_prop(tc, r, "m").and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    if m.length() > 0 {
        Some(r)
    } else {
        None
    }
}

fn named_unbox<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'s, v8::Object>,
    via: Option<Local<'_, v8::Value>>,
) -> Local<'s, v8::Value> {
    let is_name = via.is_some_and(|v| v.to_rust_string_lossy(scope) == "name");
    let is_iframe = is_name
        && get_prop(scope, el, "tagName")
            .is_some_and(|v| v.to_rust_string_lossy(scope) == "IFRAME");
    if is_iframe {
        v8::tc_scope!(let tc, scope);
        if let Some(w) = get_prop(tc, el, "contentWindow").filter(|v| v.boolean_value(tc)) {
            return w;
        }
    }
    el.into()
}

fn build_live_fresh<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: Local<'s, v8::Value>,
    doc: bool,
) -> Option<Local<'s, v8::Object>> {
    let els = v8::Array::new(scope, 0);
    let mut out_idx = 0u32;
    if let Some(r) = named_query(scope, global, name, doc) {
        if let Some(m) = get_prop(scope, r, "m").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            for i in 0..m.length() {
                if let Some(nid_v) = m.get_index(scope, i) {
                    let nid = nid_v.number_value(scope).unwrap_or(f64::NAN);
                    let nv = v8::Number::new(scope, nid);
                    if let Some(el) = call_global(scope, global, "_wrapEl", &[nv.into()])
                        .filter(|v| v.boolean_value(scope))
                    {
                        els.set_index(scope, out_idx, el);
                        out_idx += 1;
                    }
                }
            }
        }
    }
    call_global(scope, global, "__diting_mkCollection", &[els.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn named_live_collection<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: Local<'s, v8::Value>,
    doc: bool,
) -> Option<Local<'s, v8::Value>> {
    let target = build_live_fresh(scope, global, name, doc)?;
    let handler = v8::Object::new(scope);
    let db = v8::Boolean::new(scope, doc);
    for (trap, kind) in [
        ("get", 0i32),
        ("has", 1),
        ("ownKeys", 2),
        ("getOwnPropertyDescriptor", 3),
    ] {
        let ctx = v8::Array::new(scope, 3);
        let kv = v8::Integer::new(scope, kind);
        ctx.set_index(scope, 0, kv.into());
        ctx.set_index(scope, 1, name);
        ctx.set_index(scope, 2, db.into());
        let f = mk_fn(scope, cb_live_trap, trap, 2, ctx.into());
        set_prop(scope, handler, trap, f.into());
    }
    super::dispatch::new_platform_proxy(scope, target, handler).map(Into::into)
}

unsafe extern "C" fn cb_live_trap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let kind = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(name) = ctx.get_index(scope, 1) else {
        return;
    };
    let doc = ctx
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    let global = scope.get_current_context().global(scope);
    let Some(fresh) = build_live_fresh(scope, global, name, doc) else {
        return;
    };
    let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    match kind {
        // get(t, k)
        0 => {
            let k = args.get(1);
            if let Some(v) = call_method(scope, refl, "get", &[fresh.into(), k]) {
                let is_ctor = k.is_string() && k.to_rust_string_lossy(scope) == "constructor";
                if v.is_function() && !is_ctor {
                    if let Ok(fo) = Local::<v8::Object>::try_from(v) {
                        if let Some(bound) = call_method(scope, fo, "bind", &[fresh.into()]) {
                            rv.set(bound);
                            return;
                        }
                    }
                }
                rv.set(v);
            }
        }
        // has(t, k)
        1 => {
            if let Some(v) = call_method(scope, refl, "has", &[fresh.into(), args.get(1)]) {
                rv.set(v);
            }
        }
        // ownKeys()
        2 => {
            if let Some(v) = call_method(scope, refl, "ownKeys", &[fresh.into()]) {
                rv.set(v);
            }
        }
        // getOwnPropertyDescriptor(t, k)
        3 => {
            if let Some(v) = call_method(
                scope,
                refl,
                "getOwnPropertyDescriptor",
                &[fresh.into(), args.get(1)],
            ) {
                if let Ok(d) = Local::<v8::Object>::try_from(v) {
                    let tv = v8::Boolean::new(scope, true);
                    set_prop(scope, d, "configurable", tv.into());
                }
                rv.set(v);
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_gate_own_keys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(keys) = call_method(scope, refl, "ownKeys", &[args.get(0)])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let map = na_state(scope, global, slot)
        .and_then(|s| s.get_index(scope, 0))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok());
    let out = v8::Array::new(scope, 0);
    let mut oi = 0u32;
    for i in 0..keys.length() {
        if let Some(k) = keys.get_index(scope, i) {
            let skip = map.is_some_and(|m| m.has(scope, k).unwrap_or(false));
            if !skip {
                out.set_index(scope, oi, k);
                oi += 1;
            }
        }
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_gate_gopd(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let k = args.get(1);
    if let Some(m) = na_state(scope, global, slot)
        .and_then(|s| s.get_index(scope, 0))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        if m.has(scope, k).unwrap_or(false) {
            rv.set_undefined();
            return;
        }
    }
    if let Some(refl) =
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(d) = call_method(scope, refl, "getOwnPropertyDescriptor", &[args.get(0), k]) {
            rv.set(d);
        }
    }
}

unsafe extern "C" fn cb_named_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let name = args.data();
    let global = scope.get_current_context().global(scope);
    let Some(r) = named_query(scope, global, name, false) else {
        rv.set_undefined();
        return;
    };
    let Some(m) = get_prop(scope, r, "m").and_then(|v| Local::<v8::Array>::try_from(v).ok()) else {
        rv.set_undefined();
        return;
    };
    if m.length() == 1 {
        let nid = m
            .get_index(scope, 0)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(f64::NAN);
        let nv = v8::Number::new(scope, nid);
        let Some(el) = call_global(scope, global, "_wrapEl", &[nv.into()])
            .filter(|v| v.boolean_value(scope))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            rv.set_undefined();
            return;
        };
        let via = get_prop(scope, r, "via")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .and_then(|a| a.get_index(scope, 0));
        let out = named_unbox(scope, el, via);
        rv.set(out);
    } else if let Some(col) = named_live_collection(scope, global, name, false) {
        rv.set(col);
    }
}

unsafe extern "C" fn cb_named_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let name = args.data();
    let global = scope.get_current_context().global(scope);
    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let desc = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "value", args.get(0));
    set_prop(scope, desc, "writable", tv.into());
    set_prop(scope, desc, "configurable", tv.into());
    set_prop(scope, desc, "enumerable", tv.into());
    v8::tc_scope!(let tc, scope);
    let _ = call_method(
        tc,
        oc,
        "defineProperty",
        &[global.into(), name, desc.into()],
    );
}

fn named_install<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    name: Local<'s, v8::Value>,
) {
    let (Some(map), Some(holder), Some(oc)) = (
        st.get_index(scope, 0)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
        st.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let cur = map.get(scope, name).filter(|v| !v.is_undefined());
    let skip_desc = cur.is_none()
        && Local::<v8::Name>::try_from(name)
            .ok()
            .and_then(|k| holder.has_own_property(scope, k))
            == Some(false);
    if !skip_desc {
        let d = call_method(
            scope,
            oc,
            "getOwnPropertyDescriptor",
            &[holder.into(), name],
        )
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        if let (Some(c), Some(desc)) = (cur, d) {
            if get_prop(scope, desc, "get").is_some_and(|g| g.strict_equals(c)) {
                return;
            }
        }
        if let Some(desc) = d {
            let matches_cur = cur
                .is_some_and(|c| get_prop(scope, desc, "get").is_some_and(|g| g.strict_equals(c)));
            if !matches_cur {
                return;
            }
        }
    }
    let get = mk_fn(scope, cb_named_get, "", 0, name);
    let set = mk_fn(scope, cb_named_set, "", 1, name);
    let _ = map.set(scope, name, get.into());
    let desc = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "get", get.into());
    set_prop(scope, desc, "set", set.into());
    set_prop(scope, desc, "configurable", tv.into());
    set_prop(scope, desc, "enumerable", tv.into());
    v8::tc_scope!(let tc, scope);
    let _ = call_method(
        tc,
        oc,
        "defineProperty",
        &[holder.into(), name, desc.into()],
    );
    if tc.has_caught() {
        tc.reset();
        let _ = map.delete(tc, name);
    }
}

fn named_uninstall(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    name: Local<'_, v8::Value>,
) {
    let (Some(map), Some(holder)) = (
        st.get_index(scope, 0)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
        st.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    if !map.has(scope, name).unwrap_or(false) {
        return;
    }
    let _ = map.delete(scope, name);
    v8::tc_scope!(let tc, scope);
    let _ = holder.delete(tc, name);
}

fn doc_stamp_resolved<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    name: Local<'s, v8::Value>,
    m: Local<'_, v8::Array>,
    via: Option<Local<'_, v8::Array>>,
) {
    let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if get_prop(scope, doc, "nodeType").and_then(|v| v.int32_value(scope)) != Some(9) {
        return;
    }
    let Some(installed) = st
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    let ours = installed.has(scope, name).unwrap_or(false);
    if m.length() == 0 {
        if ours {
            let _ = installed.delete(scope, name);
            v8::tc_scope!(let tc, scope);
            let _ = doc.delete(tc, name);
        }
        return;
    }
    let value: Local<v8::Value> = if m.length() == 1 {
        let nid = m
            .get_index(scope, 0)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(f64::NAN);
        let nv = v8::Number::new(scope, nid);
        let Some(el) = call_global(scope, global, "_wrapEl", &[nv.into()])
            .filter(|v| v.boolean_value(scope))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        let v0 = via.and_then(|a| a.get_index(scope, 0));
        named_unbox(scope, el, v0)
    } else {
        let Some(col) = named_live_collection(scope, global, name, true) else {
            return;
        };
        col
    };
    if !ours {
        if let Ok(k) = Local::<v8::Name>::try_from(name) {
            if doc.has_own_property(scope, k).unwrap_or(false) {
                return;
            }
        }
    }
    if let Ok(name_k) = Local::<v8::Name>::try_from(name) {
        v8::tc_scope!(let tc, scope);
        let ok = doc.define_own_property(tc, name_k, value, v8::PropertyAttribute::NONE);
        if !tc.has_caught() && ok == Some(true) {
            let _ = installed.add(tc, name);
        }
    } else if let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let desc = v8::Object::new(scope);
        let tv = v8::Boolean::new(scope, true);
        set_prop(scope, desc, "value", value);
        set_prop(scope, desc, "writable", tv.into());
        set_prop(scope, desc, "enumerable", tv.into());
        set_prop(scope, desc, "configurable", tv.into());
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, oc, "defineProperty", &[doc.into(), name, desc.into()]);
        if !tc.has_caught() {
            let _ = installed.add(tc, name);
        }
    }
}

fn named_sync_batch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    names: Local<'_, v8::Array>,
) {
    let mut seen = std::collections::HashSet::new();
    let clean = v8::Array::new(scope, 0);
    let mut ci = 0u32;
    for i in 0..names.length() {
        let Some(nv) = names.get_index(scope, i) else {
            continue;
        };
        if !nv.boolean_value(scope) {
            continue;
        }
        let s = nv.to_rust_string_lossy(scope);
        if s.is_empty() || s.bytes().all(|b| b.is_ascii_digit()) || !seen.insert(s) {
            continue;
        }
        clean.set_index(scope, ci, nv);
        ci += 1;
    }
    if ci == 0 {
        return;
    }
    let Some(json_str) = v8::json::stringify(scope, clean.into()) else {
        return;
    };
    let Some(ops) = st
        .get_index(scope, 4)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(res) = call_method(scope, ops, "op_named_resolve_batch", &[json_str.into()])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let empty_arr = v8::Array::new(scope, 0);
    for i in 0..ci {
        let Some(name_v) = clean.get_index(scope, i) else {
            continue;
        };
        let Some(r) = res
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let w_len = r
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .map(|a| a.length())
            .unwrap_or(0);
        if w_len > 0 {
            named_install(scope, global, st, name_v);
        } else {
            named_uninstall(scope, st, name_v);
        }
        let d_m = r
            .get_index(scope, 2)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .unwrap_or(empty_arr);
        let d_via = r
            .get_index(scope, 3)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok());
        doc_stamp_resolved(scope, global, st, name_v, d_m, d_via);
    }
}

unsafe extern "C" fn cb_named_delta(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(nd) = Local::<v8::Array>::try_from(args.get(0)) else {
        return;
    };
    if nd.length() == 0 {
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if let Some(st) = na_state(scope, global, slot) {
        named_sync_batch(scope, global, st, nd);
    }
}

unsafe extern "C" fn cb_named_boot(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(st) = na_state(scope, global, slot) else {
        return;
    };
    if st
        .get_index(scope, 3)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if get_prop(scope, doc, "nodeType").and_then(|v| v.int32_value(scope)) != Some(9) {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    st.set_index(scope, 3, tv.into());
    v8::tc_scope!(let tc, scope);
    let op = v8_str(tc, "named_prime");
    let Some(r) = call_global(tc, global, "_domParse", &[op.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(w) = get_prop(tc, r, "w").and_then(|v| Local::<v8::Array>::try_from(v).ok()) else {
        return;
    };
    let all = v8::Array::new(tc, 0);
    let mut ai = 0u32;
    for i in 0..w.length() {
        if let Some(v) = w.get_index(tc, i) {
            all.set_index(tc, ai, v);
            ai += 1;
        }
    }
    if let Some(d) = get_prop(tc, r, "d").and_then(|v| Local::<v8::Array>::try_from(v).ok()) {
        for i in 0..d.length() {
            if let Some(v) = d.get_index(tc, i) {
                all.set_index(tc, ai, v);
                ai += 1;
            }
        }
    }
    named_sync_batch(tc, global, st, all);
}

unsafe extern "C" fn cb_named_noop(_: *const FunctionCallbackInfo) {}

pub fn install_named_access(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let state = v8::Array::new(scope, 5);
    let getters_map = v8::Map::new(scope);
    let doc_set = v8::Set::new(scope);
    let fv = v8::Boolean::new(scope, false);
    state.set_index(scope, 0, getters_map.into());
    state.set_index(scope, 1, global.into());
    state.set_index(scope, 2, doc_set.into());
    state.set_index(scope, 3, fv.into());
    if let Some(ops) = get_prop(scope, global, "Deno")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "core"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "ops"))
    {
        state.set_index(scope, 4, ops);
    }
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    // Park the WindowProperties gate Proxy under globalThis.
    if let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        v8::tc_scope!(let tc, scope);
        if let Some(p0) =
            call_method(tc, oc, "getPrototypeOf", &[global.into()]).filter(|v| v.boolean_value(tc))
        {
            if let Some(h) = call_method(tc, oc, "create", &[p0])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let handler = v8::Object::new(tc);
                let f_ok = mk_fn(tc, cb_gate_own_keys, "ownKeys", 1, slot_v);
                let f_gd = mk_fn(tc, cb_gate_gopd, "getOwnPropertyDescriptor", 2, slot_v);
                set_prop(tc, handler, "ownKeys", f_ok.into());
                set_prop(tc, handler, "getOwnPropertyDescriptor", f_gd.into());
                if let Some(gate) = v8::Proxy::new(tc, h, handler) {
                    let _ = call_method(tc, oc, "setPrototypeOf", &[global.into(), gate.into()]);
                    let desc = v8::Object::new(tc);
                    let tv = v8::Boolean::new(tc, true);
                    let fl = v8::Boolean::new(tc, false);
                    set_prop(tc, desc, "value", h.into());
                    set_prop(tc, desc, "writable", tv.into());
                    set_prop(tc, desc, "enumerable", fl.into());
                    set_prop(tc, desc, "configurable", tv.into());
                    let ks = v8_str(tc, "__diting_namedHolder");
                    let _ = call_method(
                        tc,
                        oc,
                        "defineProperty",
                        &[global.into(), ks.into(), desc.into()],
                    );
                    state.set_index(tc, 1, h.into());
                }
            }
        }
    }

    let f_boot = mk_fn(scope, cb_named_boot, "_namedBoot", 0, slot_v);
    let f_delta = mk_fn(scope, cb_named_delta, "_namedDelta", 1, slot_v);
    install_hidden_val(scope, global, "_namedBoot", f_boot.into());
    install_hidden_val(scope, global, "_namedDelta", f_delta.into());
}
