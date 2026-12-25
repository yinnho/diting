//! Native Window & Document Named Property Access (#48 / #16):
//! WindowProperties gate Proxy (`__diting_namedHolder`), live multi-match
//! `HTMLCollection` Proxy, `_namedBoot`, `_namedDelta`.
//!
//! Replaces: `named_access.js`

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{priv_call, priv_set};
use v8::{self, Local};

use super::dom_shims_core::install_hidden_val;
use super::dom_wrap_sel::mk_fn;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::window::tail_dom_canvas::alloc_patch_slot;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_gate_get, cb_gate_has, cb_gate_set, cb_gate_gopd,
    cb_live_trap, cb_named_delta, cb_named_boot,
);

// Shared state slot layout (Array len 9):
// 0: unused (reserved)
// 1: _namedHolder Object (raw target under gate Proxy)
// 2: _docInstalled Set (names owned on document)
// 3: _namedPrimed Boolean
// 4: _OPS object
// 5: primordial Reflect object
// 6: primordial Reflect.get
// 7: primordial Reflect.set
// 8: primordial Reflect.getOwnPropertyDescriptor

use crate::dom_core::with_dom_core_and_tree;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_bool, idx_fn, idx_i32, idx_obj, idx_set, prop_fn, prop_i32, prop_obj,
    read_slot_arr as na_state, set_prop_bool, webidl_cb,
};

fn named_query(
    scope: &mut v8::PinScope<'_, '_>,
    name: Local<'_, v8::Value>,
    doc: bool,
) -> Vec<(i32, bool)> {
    let name_s = name.to_rust_string_lossy(scope);
    with_dom_core_and_tree(scope, |c, dom| c.named_lookup_ex(dom, &name_s, doc)).unwrap_or_default()
}

fn named_unbox<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'s, v8::Object>,
    is_name: bool,
) -> Local<'s, v8::Value> {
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
    for (nid, _) in named_query(scope, name, doc) {
        let nv = v8::Integer::new(scope, nid);
        if let Some(el) =
            crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, nv.into())
                .map::<Local<v8::Value>, _>(Into::into)
                .filter(|v| v.boolean_value(scope))
        {
            els.set_index(scope, out_idx, el);
            out_idx += 1;
        }
    }
    priv_call(scope, global, b"diting#g:mkCollection", &[els.into()]).and_then(as_obj)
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
    crate::webidl::core::dispatch::new_platform_proxy(scope, target, handler).map(Into::into)
}

webidl_cb!(fn cb_live_trap(scope, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let kind = idx_i32(scope, ctx, 0).unwrap_or(0);
    let name = ctx.get_index(scope, 1)?;
    let doc = idx_bool(scope, ctx, 2);
    let global = scope.get_current_context().global(scope);
    let fresh = build_live_fresh(scope, global, name, doc)?;
    let refl = prop_obj(scope, global, "Reflect")?;
    match kind {
        // get(t, k)
        0 => {
            let k = args.get(1);
            if let Some(v) = call_method(scope, refl, "get", &[fresh.into(), k]) {
                let is_ctor = k.is_string() && k.to_rust_string_lossy(scope) == "constructor";
                if v.is_function() && !is_ctor {
                    if let Some(fo) = as_obj(v) {
                        if let Some(bound) = call_method(scope, fo, "bind", &[fresh.into()]) {
                            rv.set(bound);
                            return None;
                        }
                    }
                }
                rv.set(v);
            }
        }
        // has(t, k)
        1 => {
            rv_opt(&mut rv, call_method(scope, refl, "has", &[fresh.into(), args.get(1)]));
        }
        // ownKeys()
        2 => {
            rv_opt(&mut rv, call_method(scope, refl, "ownKeys", &[fresh.into()]));
        }
        // getOwnPropertyDescriptor(t, k)
        3 => {
            if let Some(v) = call_method(
                scope,
                refl,
                "getOwnPropertyDescriptor",
                &[fresh.into(), args.get(1)],
            ) {
                if let Some(d) = as_obj(v) {
                    set_prop_bool(scope, d, "configurable", true);
                }
                rv.set(v);
            }
        }
        _ => {}
    }
});

#[inline]
fn is_valid_window_named_key(s: &str) -> bool {
    !s.is_empty() && !s.bytes().all(|b| b.is_ascii_digit())
}

fn call_primordial_reflect<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    fn_idx: u32,
    fallback_name: &str,
    call_args: &[Local<'s, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    if let Some(st) = na_state(scope, global, slot) {
        if let (Some(refl), Some(f)) = (idx_obj(scope, st, 5), idx_fn(scope, st, fn_idx)) {
            return f.call(scope, refl.into(), call_args);
        }
    }
    prop_obj(scope, global, "Reflect")
        .and_then(|refl| call_method(scope, refl, fallback_name, call_args))
}

fn resolve_window_named_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    prop: Local<'s, v8::Value>,
    name_s: &str,
) -> Option<Local<'s, v8::Value>> {
    if !is_valid_window_named_key(name_s) {
        return None;
    }
    let matches = with_dom_core_and_tree(scope, |c, dom| c.named_lookup_ex(dom, name_s, false))
        .unwrap_or_default();
    if matches.is_empty() {
        return None;
    }
    if matches.len() == 1 {
        let (nid, is_name) = matches[0];
        let nv = v8::Integer::new(scope, nid);
        let el = crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, nv.into())
            .map::<Local<v8::Value>, _>(Into::into)
            .filter(|v| v.boolean_value(scope))
            .and_then(as_obj)?;
        Some(named_unbox(scope, el, is_name))
    } else {
        named_live_collection(scope, global, prop, false)
    }
}

// Lazy `WindowProperties` Proxy `get` trap: resolves prototype properties
// first (`Window.prototype` -> `EventTarget.prototype` -> `Object.prototype`)
// and only queries the DOM named-property index on miss — eliminating eager
// per-ID `Object.defineProperty` installs during page navigation.
webidl_cb!(fn cb_gate_get(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    let receiver = args.get(2);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if !prop.is_string() || target.has(scope, prop).unwrap_or(false) {
        if let Some(v) =
            call_primordial_reflect(scope, global, slot, 6, "get", &[target.into(), prop, receiver])
        {
            rv.set(v);
        } else {
            rv_opt(&mut rv, target.get(scope, prop));
        }
        return None;
    }
    let name_s = prop.to_rust_string_lossy(scope);
    if let Some(v) = resolve_window_named_val(scope, global, prop, &name_s) {
        rv.set(v);
    } else {
        rv.set_undefined();
    }
});

// Lazy `WindowProperties` Proxy `has` trap (`'id' in window` and bare global
// identifier lookup).
webidl_cb!(fn cb_gate_has(scope, args, mut rv) {
    let Some(target) = as_obj(args.get(0)) else {
        rv.set_bool(false);
        return;
    };
    let prop = args.get(1);
    if target.has(scope, prop).unwrap_or(false) {
        rv.set_bool(true);
        return;
    }
    if prop.is_string() {
        let name_s = prop.to_rust_string_lossy(scope);
        if is_valid_window_named_key(&name_s) {
            let found =
                with_dom_core_and_tree(scope, |c, dom| !c.named_lookup_ex(dom, &name_s, false).is_empty())
                    .unwrap_or(false);
            rv.set_bool(found);
            return;
        }
    }
    rv.set_bool(false);
});

// Lazy `WindowProperties` Proxy `set` trap: forwards to primordial `Reflect.set`,
// which invokes inherited setters if present or defines an own data property on
// `receiver` (`window`) to shadow the named element — immune to `delete window.Reflect`.
webidl_cb!(fn cb_gate_set(scope, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if let Some(v) = call_primordial_reflect(
        scope,
        global,
        slot,
        7,
        "set",
        &[args.get(0), args.get(1), args.get(2), args.get(3)],
    ) {
        rv.set_bool(v.boolean_value(scope));
        return;
    }
    // Native fallback if `Reflect` was somehow unavailable at bootstrap.
    if let (Some(recv), Ok(prop_k)) = (as_obj(args.get(3)), Local::<v8::Name>::try_from(args.get(1))) {
        let ok = recv
            .define_own_property(scope, prop_k, args.get(2), v8::PropertyAttribute::NONE)
            .unwrap_or(false);
        rv.set_bool(ok);
    } else {
        rv.set_bool(false);
    }
});

// Lazy `WindowProperties` Proxy `getOwnPropertyDescriptor` trap: reflects
// own target descriptors first, then synthesizes a configurable data descriptor
// for live DOM named properties.
webidl_cb!(fn cb_gate_gopd(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if let Some(own_desc) = call_primordial_reflect(
        scope,
        global,
        slot,
        8,
        "getOwnPropertyDescriptor",
        &[target.into(), prop],
    ) {
        if !own_desc.is_undefined() {
            rv.set(own_desc);
            return None;
        }
    }
    if prop.is_string() && !target.has(scope, prop).unwrap_or(false) {
        let name_s = prop.to_rust_string_lossy(scope);
        if let Some(val) = resolve_window_named_val(scope, global, prop, &name_s) {
            let desc = v8::Object::new(scope);
            set_prop(scope, desc, "value", val);
            set_prop_bool(scope, desc, "writable", true);
            set_prop_bool(scope, desc, "enumerable", false);
            set_prop_bool(scope, desc, "configurable", true);
            rv.set(desc.into());
            return None;
        }
    }
    rv.set_undefined();
});

fn doc_stamp_resolved<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    name: Local<'s, v8::Value>,
    matches: &[(i32, bool)],
) {
    let Some(doc) = prop_obj(scope, global, "document") else {
        return;
    };
    if prop_i32(scope, doc, "nodeType") != Some(9) {
        return;
    }
    let Some(installed) = idx_set(scope, st, 2) else {
        return;
    };
    let ours = installed.has(scope, name).unwrap_or(false);
    if matches.is_empty() {
        if ours {
            let _ = installed.delete(scope, name);
            v8::tc_scope!(let tc, scope);
            let _ = doc.delete(tc, name);
        }
        return;
    }
    let value: Local<v8::Value> = if matches.len() == 1 {
        let (nid, is_name) = matches[0];
        let nv = v8::Integer::new(scope, nid);
        let Some(el) = crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, nv.into())
            .map::<Local<v8::Value>, _>(Into::into)
            .filter(|v| v.boolean_value(scope))
            .and_then(as_obj)
        else {
            return;
        };
        named_unbox(scope, el, is_name)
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
    } else if let Some(oc) = prop_obj(scope, global, "Object") {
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
    let mut clean_vals: Vec<Local<'_, v8::Value>> = Vec::new();
    let mut clean_names: Vec<String> = Vec::new();
    for i in 0..names.length() {
        let Some(nv) = names.get_index(scope, i) else {
            continue;
        };
        if !nv.boolean_value(scope) {
            continue;
        }
        let s = nv.to_rust_string_lossy(scope);
        if s.is_empty() || s.bytes().all(|b| b.is_ascii_digit()) || !seen.insert(s.clone()) {
            continue;
        }
        clean_vals.push(nv);
        clean_names.push(s);
    }
    if clean_names.is_empty() {
        return;
    }
    let Some(res) =
        with_dom_core_and_tree(scope, |c, dom| c.named_resolve_batch(dom, &clean_names))
    else {
        return;
    };
    let installed = idx_set(scope, st, 2);
    for (name_v, item) in clean_vals.into_iter().zip(res) {
        // Window named access resolves lazily through the WindowProperties gate
        // Proxy (`cb_gate_get`/`cb_gate_has`/`cb_gate_set`), so only document
        // named properties (`<form>`/`<img>`/`<iframe>`/`<embed>`/`<object>`)
        // need own-property stamping on `document`.
        if !item.doc_matches.is_empty()
            || installed
                .as_ref()
                .is_some_and(|set| set.has(scope, name_v).unwrap_or(false))
        {
            doc_stamp_resolved(scope, global, st, name_v, &item.doc_matches);
        }
    }
}

webidl_cb!(fn cb_named_delta(scope, args) -> Option<()> {
    let nd = as_arr(args.get(0))?;
    if nd.length() == 0 {
        return None;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if let Some(st) = na_state(scope, global, slot) {
        named_sync_batch(scope, global, st, nd);
    }
});

webidl_cb!(fn cb_named_boot(scope, args) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let st = na_state(scope, global, slot)?;
    if idx_bool(scope, st, 3) {
        return None;
    }
    let doc = prop_obj(scope, global, "document")?;
    if prop_i32(scope, doc, "nodeType") != Some(9) {
        return None;
    }
    let tv = v8::Boolean::new(scope, true);
    st.set_index(scope, 3, tv.into());
    v8::tc_scope!(let tc, scope);
    let d = with_dom_core_and_tree(tc, |c, dom| c.named_prime_document(dom))?;
    if d.is_empty() {
        return None;
    }
    let all = v8::Array::new(tc, d.len() as i32);
    for (ai, name) in d.into_iter().enumerate() {
        let v = v8_str(tc, &name);
        all.set_index(tc, ai as u32, v.into());
    }
    named_sync_batch(tc, global, st, all);
});

pub fn install_named_access(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let state = v8::Array::new(scope, 9);
    let doc_set = v8::Set::new(scope);
    let fv = v8::Boolean::new(scope, false);
    state.set_index(scope, 0, v8::undefined(scope).into());
    state.set_index(scope, 1, global.into());
    state.set_index(scope, 2, doc_set.into());
    state.set_index(scope, 3, fv.into());
    if let Some(ops) = get_prop(scope, global, "_OPS") {
        state.set_index(scope, 4, ops);
    }
    if let Some(refl) = prop_obj(scope, global, "Reflect") {
        state.set_index(scope, 5, refl.into());
        for (idx, name) in [(6u32, "get"), (7, "set"), (8, "getOwnPropertyDescriptor")] {
            if let Some(f) = prop_fn(scope, refl, name) {
                state.set_index(scope, idx, f.into());
            }
        }
    }
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    // Park the lazy WindowProperties gate Proxy under globalThis.
    if let Some(oc) = prop_obj(scope, global, "Object") {
        v8::tc_scope!(let tc, scope);
        if let Some(p0) =
            call_method(tc, oc, "getPrototypeOf", &[global.into()]).filter(|v| v.boolean_value(tc))
        {
            if let Some(h) = call_method(tc, oc, "create", &[p0]).and_then(as_obj) {
                let handler = v8::Object::new(tc);
                let f_get = mk_fn(tc, cb_gate_get, "get", 3, slot_v);
                let f_has = mk_fn(tc, cb_gate_has, "has", 2, slot_v);
                let f_set = mk_fn(tc, cb_gate_set, "set", 4, slot_v);
                let f_gopd = mk_fn(tc, cb_gate_gopd, "getOwnPropertyDescriptor", 2, slot_v);
                set_prop(tc, handler, "get", f_get.into());
                set_prop(tc, handler, "has", f_has.into());
                set_prop(tc, handler, "set", f_set.into());
                set_prop(tc, handler, "getOwnPropertyDescriptor", f_gopd.into());
                if let Some(gate) = v8::Proxy::new(tc, h, handler) {
                    let _ = call_method(tc, oc, "setPrototypeOf", &[global.into(), gate.into()]);
                    priv_set(tc, global, b"diting#g:namedHolder", h.into());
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
