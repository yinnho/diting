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
    cb_live_trap, cb_doc_live_trap, cb_named_delta, cb_named_boot,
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
    as_arr, as_obj, idx_bool, idx_fn, idx_i32, idx_obj, idx_set, istr, priv_key_bytes, prop_fn,
    prop_i32, prop_obj, read_slot_arr as na_state, set_prop_bool, webidl_cb,
};

#[inline]
fn iget<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    key: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let k = istr(scope, key);
    obj.get(scope, k.into())
}

#[inline]
fn detached_doc_root_nid(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
) -> Option<i32> {
    if let Some(root_el) = iget(scope, doc, b"_root").and_then(as_obj)
        && let Some(rnid) = crate::dom_wrapper::dom_node_nid(scope, root_el).filter(|&n| n >= 0)
    {
        return Some(rnid);
    }
    crate::dom_wrapper::dom_node_nid(scope, doc).filter(|&n| n >= 0)
}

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
                if v.is_function() && !is_ctor
                    && let Some(fo) = as_obj(v)
                        && let Some(bound) = call_method(scope, fo, "bind", &[fresh.into()]) {
                            rv.set(bound);
                            return None;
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
    if let Some(st) = na_state(scope, global, slot)
        && let (Some(refl), Some(f)) = (idx_obj(scope, st, 5), idx_fn(scope, st, fn_idx))
    {
        return f.call(scope, refl.into(), call_args);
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
    )
        && !own_desc.is_undefined() {
            rv.set(own_desc);
            return None;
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
        // HTML §3.1.2: preserve HTMLCollection object identity for a given name
        // while multiple elements match across mutations/reorders.
        let col_map = {
            let pk_s = v8_str(scope, "diting#docNamedCols");
            let pk = v8::Private::for_api(scope, Some(pk_s));
            let raw_doc =
                crate::webidl::core::dispatch::unwrap_platform_proxy(scope, doc).unwrap_or(doc);
            match raw_doc
                .get_private(scope, pk)
                .and_then(|v| Local::<v8::Map>::try_from(v).ok())
            {
                Some(m) => m,
                None => {
                    let m = v8::Map::new(scope);
                    let _ = raw_doc.set_private(scope, pk, m.into());
                    m
                }
            }
        };
        if let Some(existing) = col_map.get(scope, name).filter(|v| !v.is_undefined()) {
            existing
        } else {
            let Some(col) = named_live_collection(scope, global, name, true) else {
                return;
            };
            let _ = col_map.set(scope, name, col);
            col
        }
    };
    if !ours
        && let Ok(k) = Local::<v8::Name>::try_from(name)
        && doc.has_own_property(scope, k).unwrap_or(false)
    {
        return;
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
        // HTML §3.1.2: Document named properties include integer-like strings (e.g. "42");
        // only Window excludes array-index names (handled by `is_valid_window_named_key`).
        if s.is_empty() || !seen.insert(s.clone()) {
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
    if !d.is_empty() {
        let all = v8::Array::new(tc, d.len() as i32);
        for (ai, name) in d.into_iter().enumerate() {
            let v = v8_str(tc, &name);
            all.set_index(tc, ai as u32, v.into());
        }
        named_sync_batch(tc, global, st, all);
    }
    sync_main_doc_numeric_named(tc, global, doc);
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
            && let Some(h) = call_method(tc, oc, "create", &[p0]).and_then(as_obj)
        {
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

    let f_boot = mk_fn(scope, cb_named_boot, "_namedBoot", 0, slot_v);
    let f_delta = mk_fn(scope, cb_named_delta, "_namedDelta", 1, slot_v);
    install_hidden_val(scope, global, "_namedBoot", f_boot.into());
    install_hidden_val(scope, global, "_namedDelta", f_delta.into());
}

// ---------------------------------------------------------------------------
// Detached / iframe HTMLDocument named property synchronization (HTML §3.1.2)
// ---------------------------------------------------------------------------

type NamedItemGroup<'s> = (String, Vec<(Local<'s, v8::Object>, bool)>);

#[inline]
pub(super) fn dom_node_is_doc_named_candidate(
    n: &diting_dom::tree::Node,
    numeric_only: bool,
) -> Option<(&'static str, bool)> {
    let name = n.as_element()?;
    if name.ns != diting_dom::diting_html5ever::ns!(html) {
        return None;
    }
    let tag: &str = name.local.as_ref();
    if !(3..=6).contains(&tag.len())
        || !matches!(tag, "embed" | "form" | "iframe" | "img" | "object")
    {
        return None;
    }
    let valid = |s: &str| !s.is_empty() && (!numeric_only || s.bytes().all(|b| b.is_ascii_digit()));
    let has_name = n.get_attribute("name").is_some_and(valid);
    let has_id =
        matches!(tag, "img" | "object" | "embed") && n.get_attribute("id").is_some_and(valid);
    if has_name || has_id {
        Some((if has_name { "name" } else { "id" }, has_name))
    } else {
        None
    }
}

#[inline]
fn elem_is_doc_named_tag(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el)
        .or_else(|| crate::dom_wrapper::dom_node_nid_and_brand(scope, el))
        .filter(|&(n, _)| n >= 0)
    else {
        return true;
    };
    if (brand & crate::dom_wrapper::DOM_BRAND_ELEMENT) == 0 {
        return false;
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        h.0.with_node(diting_dom::NodeId::new(nid as u32), |n| {
            n.as_element().is_some_and(|name| {
                name.ns == diting_dom::diting_html5ever::ns!(html)
                    && matches!(
                        name.local.as_ref(),
                        "embed" | "form" | "iframe" | "img" | "object"
                    )
            })
        })
        .unwrap_or(false)
    })
    .unwrap_or(false)
}

#[inline]
fn subtree_has_doc_named_candidate(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    numeric_only: bool,
) -> bool {
    let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(node)
        .or_else(|| crate::dom_wrapper::dom_node_nid_and_brand(scope, node))
        .filter(|&(n, _)| n >= 0)
    else {
        return true;
    };
    if (brand & (crate::dom_wrapper::DOM_BRAND_TEXT | crate::dom_wrapper::DOM_BRAND_COMMENT)) != 0 {
        return false;
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let view = h.0.read_view();
        let root = diting_dom::NodeId::new(nid as u32);
        let Some(rn) = view.get(root) else {
            return false;
        };
        if dom_node_is_doc_named_candidate(rn, numeric_only).is_some() {
            return true;
        }
        if rn.as_element().is_some_and(|name| {
            name.local.as_str() == "template" && name.ns == diting_dom::diting_html5ever::ns!(html)
        }) {
            return false;
        }
        let mut c = rn.last_child;
        if c.is_none() {
            return false;
        }
        let mut inline_stack = [diting_dom::NodeId::new(0); 64];
        let mut inline_len = 0usize;
        let mut overflow: Vec<diting_dom::NodeId> = Vec::new();
        while let Some(cid) = c {
            if inline_len < inline_stack.len() {
                inline_stack[inline_len] = cid;
                inline_len += 1;
            } else {
                overflow.push(cid);
            }
            c = view.get(cid).and_then(|cn| cn.prev_sibling);
        }
        let mut visited = 1usize;
        while let Some(cur) = if let Some(h_id) = overflow.pop() {
            Some(h_id)
        } else if inline_len > 0 {
            inline_len -= 1;
            Some(inline_stack[inline_len])
        } else {
            None
        } {
            visited += 1;
            if visited > 50_000 {
                return true;
            }
            let Some(n) = view.get(cur) else {
                continue;
            };
            if dom_node_is_doc_named_candidate(n, numeric_only).is_some() {
                return true;
            }
            let is_tpl = n.as_element().is_some_and(|name| {
                name.local.as_str() == "template"
                    && name.ns == diting_dom::diting_html5ever::ns!(html)
            });
            if !is_tpl {
                let mut kc = n.last_child;
                while let Some(cid) = kc {
                    if inline_len < inline_stack.len() {
                        inline_stack[inline_len] = cid;
                        inline_len += 1;
                    } else {
                        overflow.push(cid);
                    }
                    kc = view.get(cid).and_then(|cn| cn.prev_sibling);
                }
            }
        }
        false
    })
    .unwrap_or(false)
}

fn collect_doc_named_items_dom<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    filter_name: Option<&str>,
) -> Option<Vec<NamedItemGroup<'s>>> {
    let root_nid: Option<diting_dom::NodeId> = if let Some(main_doc) =
        iget(scope, global, b"document").and_then(as_obj)
        && main_doc.strict_equals(doc.into())
    {
        crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.0.document())
    } else {
        detached_doc_root_nid(scope, doc).map(|n| diting_dom::NodeId::new(n as u32))
    };
    let root_nid = root_nid?;
    let hits: Vec<(i32, String, bool)> = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        if !h.0.subtree_has_named_doc_item_candidates(root_nid) {
            return Vec::new();
        }
        let view = h.0.read_view();
        let mut out: Vec<(i32, String, bool)> = Vec::new();
        let mut stack: Vec<diting_dom::NodeId> = vec![root_nid];
        let mut visited = 0usize;
        while let Some(cur) = stack.pop() {
            visited += 1;
            if visited > 50_000 {
                break;
            }
            let Some(n) = view.get(cur) else {
                continue;
            };
            let mut skip_kids = false;
            if let Some(name) = n.as_element()
                && name.ns == diting_dom::diting_html5ever::ns!(html)
            {
                let tag: &str = name.local.as_ref();
                if tag == "template" {
                    skip_kids = true;
                } else if matches!(tag, "embed" | "form" | "iframe" | "img" | "object") {
                    let name_val = n.get_attribute("name").unwrap_or("");
                    let id_val = n.get_attribute("id").unwrap_or("");
                    let mut emit = |k: &str, is_name: bool| {
                        if k.is_empty() {
                            return;
                        }
                        if let Some(want) = filter_name
                            && k != want
                        {
                            return;
                        }
                        out.push((cur.raw() as i32, k.to_string(), is_name));
                    };
                    match tag {
                        "embed" | "form" | "iframe" => emit(name_val, true),
                        "img" => {
                            if !name_val.is_empty() {
                                emit(name_val, true);
                                if !id_val.is_empty() && id_val != name_val {
                                    emit(id_val, false);
                                }
                            }
                        }
                        "object" => {
                            emit(name_val, true);
                            if !id_val.is_empty() && id_val != name_val {
                                emit(id_val, false);
                            }
                        }
                        _ => {}
                    }
                }
            }
            if !skip_kids {
                let mut kc = n.last_child;
                while let Some(cid) = kc {
                    stack.push(cid);
                    kc = view.get(cid).and_then(|cn| cn.prev_sibling);
                }
            }
        }
        out
    })?;
    if hits.is_empty() {
        return Some(Vec::new());
    }
    let mut order: Vec<String> = Vec::new();
    let mut map: std::collections::HashMap<String, Vec<(Local<'s, v8::Object>, bool)>> =
        std::collections::HashMap::new();
    for (nid, key, is_name) in hits {
        let w = super::dom_wrap_sel::wrap_nid_fast(scope, global, nid);
        let Some(el) = as_obj(w) else {
            continue;
        };
        let entry = map.entry(key.clone()).or_insert_with(|| {
            order.push(key);
            Vec::new()
        });
        if !entry.iter().any(|(o, _)| o.strict_equals(el.into())) {
            entry.push((el, is_name));
        }
    }
    Some(
        order
            .into_iter()
            .filter_map(|k| map.remove(&k).map(|v| (k, v)))
            .collect(),
    )
}

fn collect_doc_named_items<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
    filter_name: Option<&str>,
) -> Vec<NamedItemGroup<'s>> {
    let global = scope.get_current_context().global(scope);
    if let Some(fast) = collect_doc_named_items_dom(scope, global, doc, filter_name) {
        return fast;
    }
    let mut order: Vec<String> = Vec::new();
    let mut map: std::collections::HashMap<String, Vec<(Local<'s, v8::Object>, bool)>> =
        std::collections::HashMap::new();
    let mut stack: Vec<Local<'s, v8::Object>> = Vec::new();
    let fck = v8_str(scope, "firstChild");
    let nsk = v8_str(scope, "nextSibling");
    let ntk = v8_str(scope, "nodeType");
    let lnk = v8_str(scope, "localName");
    let nsk_uri = v8_str(scope, "namespaceURI");
    let name_k = v8_str(scope, "name");
    let id_k = v8_str(scope, "id");

    // Push document's direct children in reverse order for pre-order DFS.
    let mut top_kids = Vec::new();
    let mut ch = doc.get(scope, fck.into()).and_then(as_obj);
    while let Some(c) = ch {
        top_kids.push(c);
        ch = c.get(scope, nsk.into()).and_then(as_obj);
    }
    for c in top_kids.into_iter().rev() {
        stack.push(c);
    }

    let mut visited = 0usize;
    while let Some(cur) = stack.pop() {
        visited += 1;
        if visited > 50_000 {
            break;
        }
        let nt = cur
            .get(scope, ntk.into())
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if nt != 1 {
            continue;
        }
        let is_html = cur.get(scope, nsk_uri.into()).is_none_or(|v| {
            v.is_null_or_undefined()
                || v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml"
        });
        let ln = cur
            .get(scope, lnk.into())
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();

        if is_html && matches!(ln.as_str(), "embed" | "form" | "iframe" | "img" | "object") {
            let mut push_match = |key: String, is_name: bool| {
                if key.is_empty() {
                    return;
                }
                if let Some(want) = filter_name
                    && key != want
                {
                    return;
                }
                let entry = map.entry(key.clone()).or_insert_with(|| {
                    order.push(key);
                    Vec::new()
                });
                if !entry.iter().any(|(o, _)| o.strict_equals(cur.into())) {
                    entry.push((cur, is_name));
                }
            };
            let attr_str = |sc: &mut v8::PinScope<'_, '_>, k: Local<'_, v8::String>| -> String {
                call_method(sc, cur, "getAttribute", &[k.into()])
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(sc))
                    .unwrap_or_default()
            };
            let name_val = attr_str(scope, name_k);
            let id_val = attr_str(scope, id_k);
            match ln.as_str() {
                "embed" | "form" | "iframe" => {
                    if !name_val.is_empty() {
                        push_match(name_val, true);
                    }
                }
                "img" => {
                    if !name_val.is_empty() {
                        push_match(name_val, true);
                        if !id_val.is_empty() {
                            push_match(id_val, false);
                        }
                    }
                }
                "object" => {
                    if !name_val.is_empty() {
                        push_match(name_val, true);
                    }
                    if !id_val.is_empty() {
                        push_match(id_val, false);
                    }
                }
                _ => {}
            }
        }

        // Do not descend into <template> contents (HTML §3.1.2).
        if is_html && ln == "template" {
            continue;
        }
        let mut kids = Vec::new();
        let mut c_opt = cur.get(scope, fck.into()).and_then(as_obj);
        while let Some(c) = c_opt {
            kids.push(c);
            c_opt = c.get(scope, nsk.into()).and_then(as_obj);
        }
        for c in kids.into_iter().rev() {
            stack.push(c);
        }
    }

    order
        .into_iter()
        .filter_map(|k| map.remove(&k).map(|v| (k, v)))
        .collect()
}

fn build_doc_live_fresh<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let found = collect_doc_named_items(scope, doc, Some(name));
    let els = v8::Array::new(scope, 0);
    let mut out_idx = 0u32;
    if let Some((_, list)) = found.into_iter().next() {
        for (el, _) in list {
            els.set_index(scope, out_idx, el.into());
            out_idx += 1;
        }
    }
    priv_call(scope, global, b"diting#g:mkCollection", &[els.into()]).and_then(as_obj)
}

fn doc_named_live_collection<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    name_v: Local<'_, v8::Value>,
    name_s: &str,
) -> Option<Local<'s, v8::Value>> {
    let target = build_doc_live_fresh(scope, global, doc, name_s)?;
    let handler = v8::Object::new(scope);
    for (trap, kind) in [
        ("get", 0i32),
        ("has", 1),
        ("ownKeys", 2),
        ("getOwnPropertyDescriptor", 3),
    ] {
        let ctx = v8::Array::new(scope, 3);
        let kv = v8::Integer::new(scope, kind);
        ctx.set_index(scope, 0, kv.into());
        ctx.set_index(scope, 1, doc.into());
        ctx.set_index(scope, 2, name_v);
        let f = mk_fn(scope, cb_doc_live_trap, trap, 2, ctx.into());
        set_prop(scope, handler, trap, f.into());
    }
    crate::webidl::core::dispatch::new_platform_proxy(scope, target, handler).map(Into::into)
}

webidl_cb!(fn cb_doc_live_trap(scope, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let kind = idx_i32(scope, ctx, 0).unwrap_or(0);
    let doc = idx_obj(scope, ctx, 1)?;
    let name_v = ctx.get_index(scope, 2)?;
    let name_s = name_v.to_rust_string_lossy(scope);
    let global = scope.get_current_context().global(scope);
    let fresh = build_doc_live_fresh(scope, global, doc, &name_s)?;
    let refl = prop_obj(scope, global, "Reflect")?;
    match kind {
        0 => {
            let k = args.get(1);
            if let Some(v) = call_method(scope, refl, "get", &[fresh.into(), k]) {
                let is_ctor = k.is_string() && k.to_rust_string_lossy(scope) == "constructor";
                if v.is_function()
                    && !is_ctor
                    && let Some(fo) = as_obj(v)
                    && let Some(bound) = call_method(scope, fo, "bind", &[fresh.into()])
                {
                    rv.set(bound);
                    return None;
                }
                rv.set(v);
            }
        }
        1 => {
            rv_opt(
                &mut rv,
                call_method(scope, refl, "has", &[fresh.into(), args.get(1)]),
            );
        }
        2 => {
            rv_opt(&mut rv, call_method(scope, refl, "ownKeys", &[fresh.into()]));
        }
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

/// Synchronize HTML Document named properties onto a non-main HTMLDocument
/// (e.g., `document.implementation.createHTMLDocument()` or a sandboxed
/// iframe's `contentDocument`).
pub(crate) fn sync_detached_doc_named_items(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) {
    let raw_doc = if doc.is_proxy() {
        crate::webidl::core::dispatch::unwrap_platform_proxy(scope, doc).unwrap_or(doc)
    } else {
        doc
    };
    let root_nid = detached_doc_root_nid(scope, doc);
    if let Some(rn) = root_nid
        && crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            !h.0.subtree_has_named_doc_item_candidates(diting_dom::NodeId::new(rn as u32))
        }) == Some(true)
    {
        let pk_set = priv_key_bytes(scope, b"diting#detDocNamedSet");
        if raw_doc
            .get_private(scope, pk_set)
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
            .is_none_or(|s| s.size() == 0)
        {
            return;
        }
    }
    let epochs = with_dom_core_and_tree(scope, |c, d| (d.mutation_epoch(), c.mutation_epoch()));
    let pk_cache = priv_key_bytes(scope, b"diting#detDocNamedCache");
    let cache_arr = raw_doc.get_private(scope, pk_cache).and_then(as_arr);
    if let (Some(rn), Some((dep, cep)), Some(ca)) = (root_nid, epochs, cache_arr) {
        let c0 = ca.get_index(scope, 0).and_then(|v| v.number_value(scope));
        let c1 = ca.get_index(scope, 1).and_then(|v| v.number_value(scope));
        let c2 = ca.get_index(scope, 2).and_then(|v| v.int32_value(scope));
        if c0 == Some(dep as f64) && c1 == Some(cep as f64) && c2 == Some(rn) {
            return;
        }
    }

    if iget(scope, doc, b"nodeType").and_then(|v| v.int32_value(scope)) != Some(9) {
        return;
    }
    if let Some(main_doc) = iget(scope, global, b"document").and_then(as_obj)
        && main_doc.strict_equals(doc.into())
    {
        return;
    }
    let html_ct = istr(scope, b"text/html");
    let is_html_doc = iget(scope, doc, b"contentType")
        .filter(|v| v.is_string())
        .is_none_or(|v| {
            v.strict_equals(html_ct.into()) || v.to_rust_string_lossy(scope) == "text/html"
        });
    if !is_html_doc {
        return;
    }

    let items = collect_doc_named_items(scope, doc, None);
    let pk_set = priv_key_bytes(scope, b"diting#detDocNamedSet");
    let existing_set = raw_doc
        .get_private(scope, pk_set)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok());
    let stamp_cache = |sc: &mut v8::PinScope<'_, '_>| {
        if let (Some(rn), Some((dep, cep))) = (root_nid, epochs) {
            let ca = cache_arr.unwrap_or_else(|| {
                let a = v8::Array::new(sc, 3);
                let _ = raw_doc.set_private(sc, pk_cache, a.into());
                a
            });
            let v0 = v8::Number::new(sc, dep as f64);
            let v1 = v8::Number::new(sc, cep as f64);
            let v2 = v8::Integer::new(sc, rn);
            ca.set_index(sc, 0, v0.into());
            ca.set_index(sc, 1, v1.into());
            ca.set_index(sc, 2, v2.into());
        }
    };
    if items.is_empty() && existing_set.is_none_or(|s| s.size() == 0) {
        stamp_cache(scope);
        return;
    }

    let pk_cols = priv_key_bytes(scope, b"diting#detDocNamedCols");
    let installed = match existing_set {
        Some(s) => s,
        None => {
            let s = v8::Set::new(scope);
            let _ = raw_doc.set_private(scope, pk_set, s.into());
            s
        }
    };
    let cols = match raw_doc
        .get_private(scope, pk_cols)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        Some(m) => m,
        None => {
            let m = v8::Map::new(scope);
            let _ = raw_doc.set_private(scope, pk_cols, m.into());
            m
        }
    };

    let mut next_names: std::collections::HashSet<String> =
        std::collections::HashSet::with_capacity(items.len());
    for (k, _) in &items {
        next_names.insert(k.clone());
    }

    // Remove stale own properties previously installed by us.
    let prev_arr = installed.as_array(scope);
    for i in 0..prev_arr.length() {
        if let Some(nv) = prev_arr.get_index(scope, i) {
            let s = nv.to_rust_string_lossy(scope);
            if !next_names.contains(&s) {
                let _ = installed.delete(scope, nv);
                v8::tc_scope!(let tc, scope);
                let _ = doc.delete(tc, nv);
            }
        }
    }

    // Stamp current matches in tree order.
    let mut has_iframe_named = false;
    let iframe_tag = istr(scope, b"IFRAME");
    for (name_s, list) in items {
        let name_v: Local<v8::Value> = v8_str(scope, &name_s).into();
        let ours = installed.has(scope, name_v).unwrap_or(false);
        if !ours
            && let Ok(k) = Local::<v8::Name>::try_from(name_v)
            && doc.has_own_property(scope, k).unwrap_or(false)
        {
            continue;
        }
        let val: Local<v8::Value> = if list.len() == 1 {
            let (el, is_name) = list[0];
            if is_name
                && iget(scope, el, b"tagName").is_some_and(|v| v.strict_equals(iframe_tag.into()))
            {
                has_iframe_named = true;
            }
            named_unbox(scope, el, is_name)
        } else if let Some(existing) = cols.get(scope, name_v).filter(|v| !v.is_undefined()) {
            existing
        } else if let Some(col) = doc_named_live_collection(scope, global, doc, name_v, &name_s) {
            let _ = cols.set(scope, name_v, col);
            col
        } else {
            continue;
        };
        if let Ok(name_k) = Local::<v8::Name>::try_from(name_v) {
            v8::tc_scope!(let tc, scope);
            let ok = doc.define_own_property(tc, name_k, val, v8::PropertyAttribute::NONE);
            if !tc.has_caught() && ok == Some(true) {
                let _ = installed.add(tc, name_v);
            }
        }
    }
    if !has_iframe_named {
        stamp_cache(scope);
    }
}

fn dom_has_numeric_doc_named_elem(scope: &mut v8::PinScope<'_, '_>) -> bool {
    crate::dom_direct::with_dom_tree_ref(scope, |h| {
        let view = h.0.read_view();
        let mut stack = vec![view.document()];
        let mut visited = 0usize;
        while let Some(nid) = stack.pop() {
            visited += 1;
            if visited > 200_000 {
                break;
            }
            let Some(n) = view.get(nid) else {
                continue;
            };
            if let Some(name) = n.as_element()
                && name.ns == diting_dom::diting_html5ever::ns!(html)
            {
                let tag: &str = name.local.as_ref();
                if matches!(tag, "embed" | "form" | "iframe" | "img" | "object") {
                    let is_num = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
                    if n.get_attribute("name").is_some_and(is_num)
                        || (matches!(tag, "img" | "object" | "embed")
                            && n.get_attribute("id").is_some_and(is_num))
                    {
                        return true;
                    }
                }
            }
            let mut kc = n.last_child;
            while let Some(cid) = kc {
                stack.push(cid);
                kc = view.get(cid).and_then(|cn| cn.prev_sibling);
            }
        }
        false
    })
    .unwrap_or(false)
}

fn sync_main_doc_numeric_named(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) {
    let raw_doc = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, doc).unwrap_or(doc);
    let pk_set_s = v8_str(scope, "diting#mainDocNumNamedSet");
    let pk_set = v8::Private::for_api(scope, Some(pk_set_s));
    let pk_cols_s = v8_str(scope, "diting#mainDocNumNamedCols");
    let pk_cols = v8::Private::for_api(scope, Some(pk_cols_s));
    let existing_set = raw_doc
        .get_private(scope, pk_set)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok());
    if existing_set.is_none() && !dom_has_numeric_doc_named_elem(scope) {
        return;
    }
    let groups: Vec<NamedItemGroup<'_>> = collect_doc_named_items(scope, doc, None)
        .into_iter()
        .filter(|(k, _)| !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()))
        .collect();
    if groups.is_empty() && existing_set.is_none() {
        return;
    }
    let installed = match existing_set {
        Some(s) => s,
        None => {
            let s = v8::Set::new(scope);
            let _ = raw_doc.set_private(scope, pk_set, s.into());
            s
        }
    };
    let cols = match raw_doc
        .get_private(scope, pk_cols)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        Some(m) => m,
        None => {
            let m = v8::Map::new(scope);
            let _ = raw_doc.set_private(scope, pk_cols, m.into());
            m
        }
    };
    let live_names: std::collections::HashSet<&str> =
        groups.iter().map(|(k, _)| k.as_str()).collect();
    let prev_arr = installed.as_array(scope);
    for i in 0..prev_arr.length() {
        if let Some(k) = prev_arr.get_index(scope, i) {
            let ks = k.to_rust_string_lossy(scope);
            if !live_names.contains(ks.as_str()) {
                let _ = installed.delete(scope, k);
                v8::tc_scope!(let tc, scope);
                let _ = doc.delete(tc, k);
            }
        }
    }
    for (name_s, list) in groups {
        let name_v: Local<v8::Value> = v8_str(scope, &name_s).into();
        let ours = installed.has(scope, name_v).unwrap_or(false);
        if !ours
            && let Ok(k) = Local::<v8::Name>::try_from(name_v)
            && doc.has_own_property(scope, k).unwrap_or(false)
        {
            continue;
        }
        let val: Local<v8::Value> = if list.len() == 1 {
            let (el, is_name) = list[0];
            named_unbox(scope, el, is_name)
        } else if let Some(existing) = cols.get(scope, name_v).filter(|v| !v.is_undefined()) {
            existing
        } else if let Some(col) = doc_named_live_collection(scope, global, doc, name_v, &name_s) {
            let _ = cols.set(scope, name_v, col);
            col
        } else {
            continue;
        };
        if let Ok(name_k) = Local::<v8::Name>::try_from(name_v) {
            v8::tc_scope!(let tc, scope);
            let ok = doc.define_own_property(tc, name_k, val, v8::PropertyAttribute::NONE);
            if !tc.has_caught() && ok == Some(true) {
                let _ = installed.add(tc, name_v);
            }
        }
    }
}

/// If any mutated node carries an HTML Document named-item candidate
/// (`<embed|form|iframe|img|object>` with `name`/`id`), sync the owning
/// non-main HTMLDocument's named items (or main document numeric-name items).
/// Leaf/non-candidate mutations return in O(1) without touching V8.
#[inline]
pub(crate) fn sync_node_non_main_doc_for_children(
    scope: &mut v8::PinScope<'_, '_>,
    parent: Local<'_, v8::Object>,
    mutated: &[Local<'_, v8::Object>],
) {
    if !mutated
        .iter()
        .any(|&m| subtree_has_doc_named_candidate(scope, m, false))
    {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(main_doc) = prop_obj(scope, global, "document") else {
        return;
    };
    let doc_opt = if prop_i32(scope, parent, "nodeType") == Some(9) {
        Some(parent)
    } else {
        prop_obj(scope, parent, "ownerDocument")
    };
    let Some(doc) = doc_opt else {
        return;
    };
    if main_doc.strict_equals(doc.into()) {
        let raw_doc = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, main_doc)
            .unwrap_or(main_doc);
        let pk_set_s = v8_str(scope, "diting#mainDocNumNamedSet");
        let pk_set = v8::Private::for_api(scope, Some(pk_set_s));
        let has_prev = raw_doc
            .get_private(scope, pk_set)
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
            .is_some_and(|s| s.size() > 0);
        if has_prev
            || mutated
                .iter()
                .any(|&m| subtree_has_doc_named_candidate(scope, m, true))
        {
            sync_main_doc_numeric_named(scope, global, main_doc);
        }
        return;
    }
    sync_detached_doc_named_items(scope, global, doc);
}

/// Unified post-attribute-mutation hook for `domcore_elem_attr.rs`:
/// - Invalidates ARIA element-reflection explicit refs on `aria-*` edits.
/// - Syncs non-main HTMLDocument named items on `name`/`id` edits ONLY for the
///   5 HTML named-item tags (`embed`, `form`, `iframe`, `img`, `object`).
#[inline]
pub(crate) fn on_elem_attr_mutated(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr_lower: &str,
) {
    if attr_lower.starts_with("aria-") {
        crate::webidl::html::html_aria_reflect::on_aria_content_attr_mutated(scope, el, attr_lower);
    } else if (attr_lower == "name" || attr_lower == "id") && elem_is_doc_named_tag(scope, el) {
        let global = scope.get_current_context().global(scope);
        let Some(main_doc) = prop_obj(scope, global, "document") else {
            return;
        };
        let Some(doc) = prop_obj(scope, el, "ownerDocument") else {
            return;
        };
        if main_doc.strict_equals(doc.into()) {
            let raw_doc = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, main_doc)
                .unwrap_or(main_doc);
            let pk_set_s = v8_str(scope, "diting#mainDocNumNamedSet");
            let pk_set = v8::Private::for_api(scope, Some(pk_set_s));
            let has_prev = raw_doc
                .get_private(scope, pk_set)
                .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                .is_some_and(|s| s.size() > 0);
            if has_prev || subtree_has_doc_named_candidate(scope, el, true) {
                sync_main_doc_numeric_named(scope, global, main_doc);
            }
        } else {
            sync_detached_doc_named_items(scope, global, doc);
        }
    }
}
