//! Native WebIDL `HTMLCollection`, `HTMLOptionsCollection`, `HTMLFormControlsCollection`,
//! `RadioNodeList`, and `__diting_mkCollection` (Phase C3c-1).
//! Replaces `platform/collections.impl.js`.

use super::collections_static_nl::{
    cb_ctrl_named_item, cb_opt_add, cb_opt_len_set, cb_opt_remove, cb_opt_sel_get, cb_opt_sel_set,
    cb_radio_val_get, cb_radio_val_set, install_static_nodelist_hardening,
};
use crate::webidl::core::convert::{
    dom_string, fail, illegal_invocation, throw_type_error, unsigned_long,
};
use crate::webidl::core::v8_helpers::{priv_set_fn, rv_opt, set_istr};
use crate::webidl::core::v8_util::priv_get_arr;
use crate::webidl::core::value_families::{
    build_iface, build_sub_iface, call_method, define_method_on, object_create, require_args,
    seal_iface,
};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{RawCb, define_accessor, make_native_fn};
use v8::{Local, Name, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_coll_illegal_ctor, cb_coll_len_get, cb_coll_item, cb_coll_named_item, cb_opt_len_set,
    cb_opt_sel_get, cb_opt_sel_set, cb_opt_add, cb_opt_remove, cb_radio_val_get,
    cb_radio_val_set, cb_ctrl_named_item, cb_coll_proxy_get, cb_coll_proxy_has,
    cb_coll_proxy_ownkeys, cb_coll_proxy_gopd, cb_coll_proxy_set, cb_coll_proxy_defprop,
    cb_coll_proxy_delprop, cb_coll_make, cb_nl_len_fast, cb_nl_item_fast, cb_nl_make_fast,
);

const COLL_CTOR_NAMES: &[&str] = &[
    "HTMLCollection",
    "HTMLOptionsCollection",
    "RadioNodeList",
    "HTMLFormControlsCollection",
];

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

use crate::webidl::core::v8_util::{
    as_arr, as_map, as_obj, idx_obj, istr, parse_array_index, webidl_cb,
};

fn is_html_el(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> bool {
    let nk = istr(scope, b"namespaceURI");
    match el.get(scope, nk.into()) {
        Some(v) if v.is_undefined() => true,
        Some(v) => v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml",
        None => false,
    }
}

fn el_attr_name(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>) -> Option<String> {
    if !is_html_el(scope, el) {
        return None;
    }
    crate::webidl::svg::svg_values::el_get_attr(scope, el, "name")
}

pub(crate) fn lookup_single<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'_, v8::Array>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    if name.is_empty() {
        return None;
    }
    let idk = istr(scope, b"id");
    for i in 0..arr.length() {
        let Some(el_v) = arr.get_index(scope, i) else {
            continue;
        };
        let Some(el) = as_obj(el_v) else {
            continue;
        };
        if let Some(id_v) = el.get(scope, idk.into())
            && id_v.is_string()
            && id_v.to_rust_string_lossy(scope) == name
        {
            return Some(el_v);
        }
        if el_attr_name(scope, el).as_deref() == Some(name) {
            return Some(el_v);
        }
    }
    None
}

fn make_radio_list<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    owner: Option<Local<'_, v8::Value>>,
    name: &str,
    hits: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let cache_map = owner
        .and_then(as_obj)
        .and_then(|o| crate::webidl::core::dispatch::unwrap_platform_proxy(scope, o))
        .and_then(|raw_owner| {
            let pk_name = v8::String::new(scope, "diting:radio_list_cache")?;
            let pk = v8::Private::for_api(scope, Some(pk_name));
            if let Some(existing) = raw_owner.get_private(scope, pk).and_then(as_map) {
                return Some(existing);
            }
            let m = v8::Map::new(scope);
            raw_owner.set_private(scope, pk, m.into());
            Some(m)
        });
    let name_key = v8::String::new(scope, name);
    if let (Some(map), Some(nk)) = (cache_map, name_key)
        && let Some(cached) = map.get(scope, nk.into()).filter(|v| !v.is_undefined())
    {
        return Some(cached);
    }
    let rp = as_obj(ctx.get_index(scope, 4)?)?;
    let handler = as_obj(ctx.get_index(scope, 6)?)?;
    let o = object_create(scope, rp)?;
    let copy = v8::Array::new(scope, hits.len() as i32);
    for (i, &el) in hits.iter().enumerate() {
        copy.set_index(scope, i as u32, el);
    }
    let st = v8::Object::new(scope);
    let ak = istr(scope, b"arr");
    let kk = istr(scope, b"kind");
    let _ = st.set(scope, ak.into(), copy.into());
    let _ = st.set(scope, kk.into(), istr(scope, b"radio").into());
    if let Some(own) = owner.filter(|v| v.is_object()) {
        set_istr(scope, st, b"owner", own);
        let spec = v8::Object::new(scope);
        let sp_kk = istr(scope, b"kind");
        let sp_a0 = istr(scope, b"a0");
        let _ = spec.set(scope, sp_kk.into(), istr(scope, b"radioNodeList").into());
        let _ = spec.set(
            scope,
            sp_a0.into(),
            v8::String::new(scope, name).unwrap().into(),
        );
        set_istr(scope, st, b"liveSpec", spec.into());
    }
    priv_set(scope, o, PRIV_COLL_STORE, st.into());
    priv_set(scope, o, PRIV_COLL_RADIOS, copy.into());
    if let Some(p) = crate::webidl::core::dispatch::new_platform_proxy(scope, o, handler) {
        let pv: Local<v8::Value> = p.into();
        if let (Some(map), Some(nk)) = (cache_map, name_key) {
            let _ = map.set(scope, nk.into(), pv);
        }
        Some(pv)
    } else {
        Some(o.into())
    }
}

pub(crate) fn lookup_controls<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    owner: Option<Local<'_, v8::Value>>,
    arr: Local<'_, v8::Array>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    if name.is_empty() {
        return None;
    }
    let idk = istr(scope, b"id");
    let mut hits = Vec::new();
    for i in 0..arr.length() {
        let Some(el_v) = arr.get_index(scope, i) else {
            continue;
        };
        let Some(el) = as_obj(el_v) else {
            continue;
        };
        let id_match = el
            .get(scope, idk.into())
            .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == name);
        if id_match || el_attr_name(scope, el).as_deref() == Some(name) {
            hits.push(el_v);
        }
    }
    match hits.len() {
        0 => None,
        1 => Some(hits[0]),
        _ => make_radio_list(scope, ctx, owner, name, &hits),
    }
}

pub(crate) fn supported_names(
    scope: &mut v8::PinScope<'_, '_>,
    arr: Local<v8::Array>,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let idk = istr(scope, b"id");
    for i in 0..arr.length() {
        let Some(el) = idx_obj(scope, arr, i) else {
            continue;
        };
        if let Some(id_v) = el.get(scope, idk.into())
            && id_v.is_string()
        {
            let s = id_v.to_rust_string_lossy(scope);
            if !s.is_empty() && seen.insert(s.clone()) {
                out.push(s);
            }
        }
        if let Some(n) = el_attr_name(scope, el)
            && !n.is_empty()
            && seen.insert(n.clone())
        {
            out.push(n);
        }
    }
    out
}

use crate::webidl::core::v8_util::{priv_get_val_obj, priv_set, reflect_call};

const PRIV_COLL_STORE: &[u8] = b"diting#coll_store";
pub(crate) const PRIV_COLL_RADIOS: &[u8] = b"diting#coll_radios";

/// Shared ctx layout: `[unused, hp, op, fp, rp, unused, handler]`.
pub(crate) fn store_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _ctx: Local<'_, v8::Array>,
    key: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    priv_get_val_obj(scope, key, PRIV_COLL_STORE)
}

pub(crate) fn slot_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let spk = istr(scope, b"liveSpec");
    if let Some(spec) = st.get(scope, spk.into()).and_then(as_obj)
        && let Some(arr) = super::live_collections::eval_live_spec(scope, st, spec)
    {
        return Some(arr);
    }
    let lsk = istr(scope, b"liveSel");
    if let Some(sel) = st.get(scope, lsk.into()).filter(|v| v.is_string()) {
        let ok = istr(scope, b"owner");
        if let Some(owner) = st.get(scope, ok.into()).and_then(as_obj) {
            let global = scope.get_current_context().global(scope);
            let stamp = if super::domcore_node::nid_val(scope, owner).is_number() {
                super::live_collections::live_cache_stamp(scope, global)
            } else {
                None
            };
            if let Some(s) = stamp
                && let Some(cached) = super::live_collections::read_cached_array(scope, st, s)
            {
                return Some(cached);
            }
            if let Some(list) =
                call_method(scope, owner, "querySelectorAll", &[sel]).and_then(as_obj)
            {
                let lk = istr(scope, b"length");
                let len = list
                    .get(scope, lk.into())
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                let out = v8::Array::new(scope, len as i32);
                for i in 0..len {
                    if let Some(el) = list.get_index(scope, i) {
                        out.set_index(scope, i, el);
                    }
                }
                if let Some(s) = stamp {
                    super::live_collections::store_cached_array(scope, st, s, out);
                }
                return Some(out);
            }
        }
    }
    let k = istr(scope, b"arr");
    as_arr(st.get(scope, k.into())?)
}

fn slot_find<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    target: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let st = store_slot(scope, ctx, target.into())?;
    let arr = slot_arr(scope, st)?;
    let kk = istr(scope, b"kind");
    let is_controls = st
        .get(scope, kk.into())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "controls");
    if is_controls {
        let ok = istr(scope, b"owner");
        let owner = st.get(scope, ok.into());
        lookup_controls(scope, ctx, owner, arr, name)
    } else {
        lookup_single(scope, arr, name)
    }
}

// ---------------------------------------------------------------------------
// Callbacks: Constructors & Prototype Members
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_coll_illegal_ctor(scope, args) {
    let idx = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let name = COLL_CTOR_NAMES
        .get(idx)
        .copied()
        .unwrap_or("HTMLCollection");
    fail(
        scope,
        "Illegal constructor",
        Some(&format!("Failed to construct '{name}'")),
    );
});

pub(crate) const PRIV_COLL_CTX: &[u8] = b"diting#s:coll_ctx";

pub(crate) fn get_coll_ctx<'s>(scope: &mut v8::PinScope<'s, '_>) -> Option<Local<'s, v8::Array>> {
    let global = scope.get_current_context().global(scope);
    priv_get_arr(scope, global, PRIV_COLL_CTX)
}

webidl_cb!(fn cb_coll_len_get(scope, args, mut rv) {
    if let Some(len) = super::live_collections_native::native_hc_len(scope, args.this()) {
        rv.set_uint32(len);
        return;
    }
    let Some(ctx) = get_coll_ctx(scope) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    let spk = istr(scope, b"liveSpec");
    if let Some(spec) = st.get(scope, spk.into()).and_then(as_obj) {
        let kk = istr(scope, b"kind");
        if spec
            .get(scope, kk.into())
            .filter(|v| v.is_string())
            .is_some_and(|v| v.to_rust_string_lossy(scope) == "selectOptions")
        {
            let ok = istr(scope, b"owner");
            if let Some(nid) = st
                .get(scope, ok.into())
                .and_then(as_obj)
                .and_then(|o| crate::dom_wrapper::dom_node_nid(scope, o))
                && let Some(nids) = crate::dom_wrapper::with_fast_dom_tree(scope, |d| {
                    crate::webidl::html::html_select_bulk::select_option_nids_tree(d.tree(), nid)
                }) {
                    rv.set_uint32(nids.len() as u32);
                    return;
                }
        }
    }
    let len = slot_arr(scope, st).map(|a| a.length()).unwrap_or(0);
    rv.set_uint32(len);
});

webidl_cb!(fn cb_coll_item(scope, args, mut rv) {
    let this = args.this();
    const PRE: &str = "Failed to execute 'item' on 'HTMLCollection'";
    if super::live_collections_native::is_native_hc(scope, this) {
        if !require_args(scope, args.length(), 1, PRE) {
            return;
        }
        let Some(idx_f) = unsigned_long(scope, args.get(0), PRE) else {
            return;
        };
        if let Some(val) = super::live_collections_native::native_hc_item(scope, this, idx_f as u32)
        {
            rv.set(val);
        }
        return;
    }
    let Some(ctx) = get_coll_ctx(scope) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, this.into()) else {
        illegal_invocation(scope);
        return;
    };
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(idx_f) = unsigned_long(scope, args.get(0), PRE) else {
        return;
    };
    let idx = idx_f as u32;
    if let Some(arr) = slot_arr(scope, st)
        && idx < arr.length()
            && let Some(v) = arr.get_index(scope, idx)
                && !v.is_null_or_undefined() {
                    rv.set(v);
                    return;
                }
    rv.set_null();
});

webidl_cb!(fn cb_coll_named_item(scope, args, mut rv) {
    let this = args.this();
    const PRE: &str = "Failed to execute 'namedItem' on 'HTMLCollection'";
    if super::live_collections_native::is_native_hc(scope, this) {
        if !require_args(scope, args.length(), 1, PRE) {
            return;
        }
        let Some(name) = dom_string(scope, args.get(0), PRE) else {
            return;
        };
        if let Some(v) = super::live_collections_native::native_hc_named_item(scope, this, &name) {
            rv.set(v);
        }
        return;
    }
    let Some(ctx) = get_coll_ctx(scope) else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) = store_slot(scope, ctx, this.into()) else {
        illegal_invocation(scope);
        return;
    };
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let Some(name) = dom_string(scope, args.get(0), PRE) else {
        return;
    };
    let hit = slot_arr(scope, st).and_then(|a| lookup_single(scope, a, &name));
    rv.set(hit.unwrap_or_else(|| v8::null(scope).into()));
});

// ---------------------------------------------------------------------------
// Proxy Traps & Factory
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_coll_proxy_get(scope, args, mut rv) -> Option<()> {
    let t = as_obj(args.get(0))?;
    let k = args.get(1);
    let r = args.get(2);
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        if let Some(ctx) = get_coll_ctx(scope) {
            if ks == "length"
                && let Some(st) = store_slot(scope, ctx, t.into()) {
                    let kk = istr(scope, b"kind");
                    if st
                        .get(scope, kk.into())
                        .is_some_and(|v| v.to_rust_string_lossy(scope) == "radio")
                    {
                        let n = slot_arr(scope, st).map(|a| a.length()).unwrap_or(0);
                        rv.set_uint32(n);
                        return None;
                    }
                }
            if let Some(idx) = parse_array_index(&ks) {
                let v = store_slot(scope, ctx, t.into())
                    .and_then(|s| slot_arr(scope, s))
                    .and_then(|a| a.get_index(scope, idx))
                    .unwrap_or_else(|| v8::undefined(scope).into());
                rv.set(v);
                return None;
            }
            if !t.has(scope, k).unwrap_or(false)
                && let Some(hit) = slot_find(scope, ctx, t, &ks) {
                    rv.set(hit);
                    return None;
                }
        }
    }
    let recv = if r.is_undefined() { t.into() } else { r };
    rv_opt(&mut rv, reflect_call(scope, "get", &[t.into(), k, recv]));
});

webidl_cb!(fn cb_coll_proxy_has(scope, args, mut rv) -> Option<()> {
    let t = as_obj(args.get(0))?;
    let k = args.get(1);
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        if let Some(ctx) = get_coll_ctx(scope) {
            if let Some(idx) = parse_array_index(&ks) {
                let len = store_slot(scope, ctx, t.into())
                    .and_then(|s| slot_arr(scope, s))
                    .map(|a| a.length())
                    .unwrap_or(0);
                rv.set_bool(idx < len);
                return None;
            }
            if t.has(scope, k).unwrap_or(false) {
                rv.set_bool(true);
                return None;
            }
            let found = slot_find(scope, ctx, t, &ks).is_some();
            rv.set_bool(found);
            return None;
        }
    }
    rv_opt(&mut rv, reflect_call(scope, "has", &[t.into(), k]));
});

webidl_cb!(fn cb_coll_proxy_ownkeys(scope, args, mut rv) -> Option<()> {
    let t = as_obj(args.get(0))?;
    let out = v8::Array::new(scope, 0);
    let mut n = 0u32;
    if let Some(ctx) = get_coll_ctx(scope)
        && let Some(arr) = store_slot(scope, ctx, t.into()).and_then(|s| slot_arr(scope, s)) {
            for i in 0..arr.length() {
                out.set_index(
                    scope,
                    n,
                    v8::String::new(scope, &i.to_string()).unwrap().into(),
                );
                n += 1;
            }
            for name in supported_names(scope, arr) {
                out.set_index(scope, n, v8::String::new(scope, &name).unwrap().into());
                n += 1;
            }
        }
    if let Some(own) = reflect_call(scope, "ownKeys", &[t.into()]).and_then(as_arr) {
        for i in 0..own.length() {
            if let Some(k) = own.get_index(scope, i) {
                out.set_index(scope, n, k);
                n += 1;
            }
        }
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_coll_proxy_gopd(scope, args, mut rv) -> Option<()> {
    let t = as_obj(args.get(0))?;
    let k = args.get(1);
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        if let Some(ctx) = get_coll_ctx(scope) {
            if let Some(idx) = parse_array_index(&ks) {
                if let Some(arr) = store_slot(scope, ctx, t.into()).and_then(|s| slot_arr(scope, s))
                    && idx < arr.length()
                        && let Some(val) = arr.get_index(scope, idx) {
                            let d = v8::Object::new(scope);
                            let f: Local<v8::Value> = v8::Boolean::new(scope, false).into();
                            let tr: Local<v8::Value> = v8::Boolean::new(scope, true).into();
                            for (p, v) in [
                                ("value", val),
                                ("writable", f),
                                ("enumerable", tr),
                                ("configurable", tr),
                            ] {
                                let pk = v8::String::new(scope, p).unwrap();
                                let _ = d.set(scope, pk.into(), v);
                            }
                            rv.set(d.into());
                            return None;
                        }
                rv.set_undefined();
                return None;
            }
            if let Some(own) = reflect_call(scope, "getOwnPropertyDescriptor", &[t.into(), k])
                && !own.is_undefined() {
                    rv.set(own);
                    return None;
                }
            if let Some(val) = slot_find(scope, ctx, t, &ks) {
                let d = v8::Object::new(scope);
                let f: Local<v8::Value> = v8::Boolean::new(scope, false).into();
                let tr: Local<v8::Value> = v8::Boolean::new(scope, true).into();
                for (p, v) in [
                    ("value", val),
                    ("writable", f),
                    ("enumerable", f),
                    ("configurable", tr),
                ] {
                    let pk = v8::String::new(scope, p).unwrap();
                    let _ = d.set(scope, pk.into(), v);
                }
                rv.set(d.into());
                return None;
            }
            rv.set_undefined();
            return None;
        }
    }
    rv_opt(&mut rv, reflect_call(scope, "getOwnPropertyDescriptor", &[t.into(), k]));
});

webidl_cb!(fn cb_coll_proxy_set(scope, args, mut rv) -> Option<()> {
    let t = as_obj(args.get(0))?;
    let k = args.get(1);
    let v = args.get(2);
    let receiver = args.get(3);
    if let Some(ctx) = get_coll_ctx(scope) {
        let pk = istr(scope, b"proxy");
        let is_self = store_slot(scope, ctx, t.into())
            .and_then(|st| st.get(scope, pk.into()))
            .is_some_and(|p| p.strict_equals(receiver));
        if !is_self {
            rv_opt(&mut rv, reflect_call(scope, "set", &[t.into(), k, v, receiver]));
            return None;
        }
    }
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        if let Some(ctx) = get_coll_ctx(scope) {
            if let Some(idx) = parse_array_index(&ks) {
                let is_opts = t.get_prototype(scope).is_some_and(|proto| {
                    ctx.get_index(scope, 2).is_some_and(|p| {
                        crate::webidl::iframe::iframe_proto::proto_matches(scope, proto, p)
                    })
                });
                if is_opts
                    && let Some(st) = store_slot(scope, ctx, t.into()) {
                        let ok = istr(scope, b"owner");
                        if let Some(owner) = st.get(scope, ok.into()).and_then(as_obj) {
                            if v.is_null() {
                                if let Some(arr) = slot_arr(scope, st)
                                    && idx < arr.length()
                                        && let Some(el) = idx_obj(scope, arr, idx) {
                                            let _ = call_method(scope, el, "remove", &[]);
                                            let global = scope.get_current_context().global(scope);
                                            crate::webidl::html::html_controls_sel::select_ask_for_reset(
                                                scope, global, owner,
                                            );
                                        }
                                rv.set_bool(true);
                                return None;
                            }
                            if let Some(opt_obj) = as_obj(v) {
                                let lnk = istr(scope, b"localName");
                                let is_opt = opt_obj
                                    .get(scope, lnk.into())
                                    .map(|x| x.to_rust_string_lossy(scope))
                                    .as_deref()
                                    == Some("option");
                                if is_opt {
                                    // HTML §4.10.7: ignore indexed assignment >= 100,000 cap.
                                    if idx >= 100_000 {
                                        rv.set_bool(true);
                                        return None;
                                    }
                                    if let Some(arr) = slot_arr(scope, st) {
                                        let len = arr.length();
                                        if idx >= len {
                                            let doc = {
                                                let odk = istr(scope, b"ownerDocument");
                                                owner.get(scope, odk.into()).and_then(as_obj)
                                            };
                                            if let Some(d) = doc {
                                                let opt_tag = istr(scope, b"option");
                                                let pad = idx - len;
                                                for _ in 0..pad {
                                                    if let Some(blank) = call_method(
                                                        scope,
                                                        d,
                                                        "createElement",
                                                        &[opt_tag.into()],
                                                    ) {
                                                        let _ = call_method(
                                                            scope,
                                                            owner,
                                                            "appendChild",
                                                            &[blank],
                                                        );
                                                    }
                                                }
                                            }
                                            let _ = call_method(scope, owner, "appendChild", &[v]);
                                        } else if let Some(existing) = idx_obj(scope, arr, idx) {
                                            let pnk = istr(scope, b"parentNode");
                                            if let Some(parent) =
                                                existing.get(scope, pnk.into()).and_then(as_obj)
                                            {
                                                let _ = call_method(
                                                    scope,
                                                    parent,
                                                    "replaceChild",
                                                    &[v, existing.into()],
                                                );
                                            }
                                        }
                                        let global = scope.get_current_context().global(scope);
                                        crate::webidl::html::html_controls_sel::select_ask_for_reset(
                                            scope, global, owner,
                                        );
                                    }
                                    rv.set_bool(true);
                                    return None;
                                }
                            }
                        }
                    }
                rv.set_bool(false);
                return None;
            }
            if !t.has(scope, k).unwrap_or(false) && slot_find(scope, ctx, t, &ks).is_some() {
                rv.set_bool(false);
                return None;
            }
        }
    }
    rv_opt(&mut rv, reflect_call(scope, "set", &[t.into(), k, v, t.into()]));
});

webidl_cb!(fn cb_coll_proxy_defprop(scope, args, mut rv) -> Option<()> {
    let t = as_obj(args.get(0))?;
    let k = args.get(1);
    let d = args.get(2);
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        if parse_array_index(&ks).is_some() {
            let iface = get_coll_ctx(scope)
                .and_then(|ctx| {
                    let proto = t.get_prototype(scope)?;
                    if ctx
                        .get_index(scope, 1)
                        .is_some_and(|p| {
                            crate::webidl::iframe::iframe_proto::proto_matches(scope, proto, p)
                        })
                    {
                        Some("HTMLCollection")
                    } else if ctx
                        .get_index(scope, 2)
                        .is_some_and(|p| {
                            crate::webidl::iframe::iframe_proto::proto_matches(scope, proto, p)
                        })
                    {
                        Some("HTMLOptionsCollection")
                    } else {
                        Some("HTMLFormControlsCollection")
                    }
                })
                .unwrap_or("HTMLCollection");
            throw_type_error(
                scope,
                &format!(
                    "Failed to set an indexed property [{ks}] on '{iface}': Index property setter is not supported."
                ),
            );
            return None;
        }
        if let Some(ctx) = get_coll_ctx(scope)
            && let Ok(kn) = Local::<v8::Name>::try_from(k)
                && !t.has_own_property(scope, kn).unwrap_or(false)
                    && slot_find(scope, ctx, t, &ks).is_some()
                {
                    rv.set_bool(false);
                    return None;
                }
    }
    rv_opt(&mut rv, reflect_call(scope, "defineProperty", &[t.into(), k, d]));
});

webidl_cb!(fn cb_coll_proxy_delprop(scope, args, mut rv) -> Option<()> {
    let t = as_obj(args.get(0))?;
    let k = args.get(1);
    if k.is_string() {
        let ks = k.to_rust_string_lossy(scope);
        if let Some(idx) = parse_array_index(&ks) {
            let len = get_coll_ctx(scope)
                .and_then(|ctx| store_slot(scope, ctx, t.into()))
                .and_then(|s| slot_arr(scope, s))
                .map(|a| a.length())
                .unwrap_or(0);
            rv.set_bool(idx >= len);
            return None;
        }
        if let Some(ctx) = get_coll_ctx(scope)
            && let Ok(kn) = Local::<v8::Name>::try_from(k)
                && !t.has_own_property(scope, kn).unwrap_or(false)
                    && slot_find(scope, ctx, t, &ks).is_some()
                {
                    rv.set_bool(false);
                    return None;
                }
    }
    rv_opt(&mut rv, reflect_call(scope, "deleteProperty", &[t.into(), k]));
});

webidl_cb!(fn cb_coll_make(scope, args, mut rv) -> Option<()> {
    let ctx = get_coll_ctx(scope)?;
    let handler = idx_obj(scope, ctx, 6)?;
    let kind_s = if args.length() < 2 || args.get(1).is_null_or_undefined() {
        "collection".to_string()
    } else {
        args.get(1).to_rust_string_lossy(scope)
    };
    let proto_idx = match kind_s.as_str() {
        "options" => 2,
        "controls" => 3,
        _ => 1,
    };
    let proto = idx_obj(scope, ctx, proto_idx)?;
    let t = object_create(scope, proto)?;
    let items_copy = v8::Array::new(scope, 0);
    if let Some(items) = as_obj(args.get(0)) {
        let lk = istr(scope, b"length");
        let len = items
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        for i in 0..len {
            if let Some(el) = items.get_index(scope, i) {
                items_copy.set_index(scope, i, el);
            }
        }
    }
    let owner: Local<v8::Value> = if args.length() < 3 || args.get(2).is_null_or_undefined() {
        v8::null(scope).into()
    } else {
        args.get(2)
    };
    let st = v8::Object::new(scope);
    let ak = istr(scope, b"arr");
    let ok = istr(scope, b"owner");
    let kk = istr(scope, b"kind");
    let _ = st.set(scope, ak.into(), items_copy.into());
    let _ = st.set(scope, ok.into(), owner);
    let _ = st.set(
        scope,
        kk.into(),
        v8::String::new(scope, &kind_s).unwrap().into(),
    );
    if args.length() >= 4 {
        let a3 = args.get(3);
        if a3.is_string() {
            set_istr(scope, st, b"liveSel", a3);
        } else if a3.is_object() {
            set_istr(scope, st, b"liveSpec", a3);
        }
    }
    priv_set(scope, t, PRIV_COLL_STORE, st.into());
    if let Some(p) = crate::webidl::core::dispatch::new_platform_proxy(scope, t, handler) {
        let pv: Local<v8::Value> = p.into();
        set_istr(scope, st, b"proxy", pv);
        rv.set(pv);
    }
});

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

pub fn install_collections_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };

    // ctx = [unused, hp, op, fp, rp, unused, handler]
    let ctx = v8::Array::new(scope, 7);
    priv_set(scope, global, PRIV_COLL_CTX, ctx.into());

    // HTMLCollection
    let t0: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let Some((hc_ctor, hp)) = build_iface(
        scope,
        global,
        "HTMLCollection",
        0,
        cb_coll_illegal_ctor,
        Some(t0),
    ) else {
        return;
    };
    ctx.set_index(scope, 1, hp.into());
    if let Some(gf) = make_native_fn(scope, cb_coll_len_get, "get length", 0, None) {
        let lk: Local<Name> = istr(scope, b"length").into();
        define_accessor(scope, &h, hp, lk, Some(gf), None, true, true);
    }
    define_method_on(scope, hp, "item", 1, cb_coll_item, None);
    define_method_on(scope, hp, "namedItem", 1, cb_coll_named_item, None);
    let ak = istr(scope, b"Array");
    let pk = istr(scope, b"prototype");
    let vk = istr(scope, b"values");
    if let Some(arr_values) = global
        .get(scope, ak.into())
        .and_then(as_obj)
        .and_then(|a| a.get(scope, pk.into()))
        .and_then(as_obj)
        .and_then(|p| p.get(scope, vk.into()))
    {
        let sym: Local<Name> = v8::Symbol::get_iterator(scope).into();
        let _ = hp.define_own_property(scope, sym, arr_values, PropertyAttribute::DONT_ENUM);
    }
    seal_iface(scope, hc_ctor, hp);

    // HTMLOptionsCollection
    let t1: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    if let Some((oc_ctor, op)) = build_sub_iface(
        scope,
        global,
        "HTMLOptionsCollection",
        0,
        "HTMLCollection",
        cb_coll_illegal_ctor,
        Some(t1),
    ) {
        ctx.set_index(scope, 2, op.into());
        let lg = make_native_fn(scope, cb_coll_len_get, "get length", 0, None);
        let ls = make_native_fn(scope, cb_opt_len_set, "set length", 1, None);
        let lk: Local<Name> = istr(scope, b"length").into();
        define_accessor(scope, &h, op, lk, lg, ls, true, true);
        let sg = make_native_fn(scope, cb_opt_sel_get, "get selectedIndex", 0, None);
        let ss = make_native_fn(scope, cb_opt_sel_set, "set selectedIndex", 1, None);
        let sk: Local<Name> = istr(scope, b"selectedIndex").into();
        define_accessor(scope, &h, op, sk, sg, ss, true, true);
        define_method_on(scope, op, "add", 1, cb_opt_add, None);
        define_method_on(scope, op, "remove", 1, cb_opt_remove, None);
        seal_iface(scope, oc_ctor, op);
    }

    // RadioNodeList
    let t2: Local<v8::Value> = v8::Integer::new(scope, 2).into();
    if let Some((rc_ctor, rp)) = build_sub_iface(
        scope,
        global,
        "RadioNodeList",
        0,
        "NodeList",
        cb_coll_illegal_ctor,
        Some(t2),
    ) {
        ctx.set_index(scope, 4, rp.into());
        let vg = make_native_fn(scope, cb_radio_val_get, "get value", 0, None);
        let vs = make_native_fn(scope, cb_radio_val_set, "set value", 1, None);
        let vk: Local<Name> = istr(scope, b"value").into();
        define_accessor(scope, &h, rp, vk, vg, vs, true, true);
        seal_iface(scope, rc_ctor, rp);
    }

    // HTMLFormControlsCollection
    let t3: Local<v8::Value> = v8::Integer::new(scope, 3).into();
    if let Some((fc_ctor, fp)) = build_sub_iface(
        scope,
        global,
        "HTMLFormControlsCollection",
        0,
        "HTMLCollection",
        cb_coll_illegal_ctor,
        Some(t3),
    ) {
        ctx.set_index(scope, 3, fp.into());
        define_method_on(scope, fp, "namedItem", 1, cb_ctrl_named_item, None);
        seal_iface(scope, fc_ctor, fp);
    }

    // Shared proxy handler & __diting_mkCollection
    let handler = v8::Object::new(scope);
    for (tname, cb, len) in [
        ("get", cb_coll_proxy_get as RawCb, 3),
        ("has", cb_coll_proxy_has as RawCb, 2),
        ("ownKeys", cb_coll_proxy_ownkeys as RawCb, 1),
        ("getOwnPropertyDescriptor", cb_coll_proxy_gopd as RawCb, 2),
        ("set", cb_coll_proxy_set as RawCb, 4),
        ("defineProperty", cb_coll_proxy_defprop as RawCb, 3),
        ("deleteProperty", cb_coll_proxy_delprop as RawCb, 2),
    ] {
        if let Some(f) = make_native_fn(scope, cb, tname, len, None) {
            let k = v8::String::new(scope, tname).unwrap();
            let _ = handler.set(scope, k.into(), f.into());
        }
    }
    ctx.set_index(scope, 6, handler.into());

    priv_set_fn(
        scope,
        global,
        b"diting#g:mkCollection",
        "mkCollection",
        3,
        cb_coll_make,
    );
    install_static_nodelist_hardening(scope, global);
    install_fast_static_nodelist_accessors(scope, global, &h);
}

// ---------------------------------------------------------------------------
// Zero-LookupIterator native static NodeList (IndexedPropertyHandler + 2 slots)
// ---------------------------------------------------------------------------

const STATIC_NL_FIELDS: usize = 2;
const STATIC_NL_MAGIC: i32 = 0x3500_0000;
const STATIC_NL_MAGIC_MASK: i32 = 0x3F00_0000;
const STATIC_NL_LEN_MASK: i32 = 0x00FF_FFFF;
const PRIV_STATIC_NL_ALLOC_FN: &[u8] = b"diting#g:staticNlAllocFn";

#[inline]
fn read_static_nl_len_unchecked(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<u32> {
    let raw: Local<v8::Value> = obj.get_internal_field(scope, 1)?.try_into().ok()?;
    let tag = Local::<v8::Int32>::try_from(raw).ok()?.value();
    if (tag & STATIC_NL_MAGIC_MASK) != STATIC_NL_MAGIC {
        return None;
    }
    Some((tag & STATIC_NL_LEN_MASK) as u32)
}

#[inline]
fn read_static_nl_len(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> Option<u32> {
    if obj.internal_field_count() != STATIC_NL_FIELDS {
        return None;
    }
    read_static_nl_len_unchecked(scope, obj)
}

#[inline]
fn read_static_nl_items<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Array>, u32)> {
    let len = read_static_nl_len(scope, obj)?;
    let raw: Local<v8::Value> = obj.get_internal_field(scope, 0)?.try_into().ok()?;
    let arr = Local::<v8::Array>::try_from(raw).ok()?;
    Some((arr, len))
}

#[inline]
fn static_nl_idx_reject(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::PropertyCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<v8::Boolean>,
    msg: &str,
) -> v8::Intercepted {
    if args.should_throw_on_error() {
        throw_type_error(scope, msg);
    } else {
        rv.set_bool(false);
    }
    v8::Intercepted::kYes
}

fn static_nl_idx_getter(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some((items, len)) = read_static_nl_items(scope, holder) else {
            return v8::Intercepted::kNo;
        };
        if index < len
            && let Some(val) = items.get_index(scope, index)
        {
            rv.set(val);
            return v8::Intercepted::kYes;
        }
        v8::Intercepted::kNo
    })
}

fn static_nl_idx_query(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some(len) = read_static_nl_len(scope, holder) else {
            return v8::Intercepted::kNo;
        };
        if index < len {
            // PropertyAttribute::READ_ONLY (1): writable=false, enumerable=true, configurable=true.
            rv.set_int32(1);
            return v8::Intercepted::kYes;
        }
        v8::Intercepted::kNo
    })
}

fn static_nl_idx_descriptor(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some((items, len)) = read_static_nl_items(scope, holder) else {
            return v8::Intercepted::kNo;
        };
        if index < len
            && let Some(val) = items.get_index(scope, index)
        {
            let desc = v8::Object::new(scope);
            let f = v8::Boolean::new(scope, false);
            let t = v8::Boolean::new(scope, true);
            let vk = istr(scope, b"value");
            let wk = istr(scope, b"writable");
            let ek = istr(scope, b"enumerable");
            let ck = istr(scope, b"configurable");
            let _ = desc.set(scope, vk.into(), val);
            let _ = desc.set(scope, wk.into(), f.into());
            let _ = desc.set(scope, ek.into(), t.into());
            let _ = desc.set(scope, ck.into(), t.into());
            rv.set(desc.into());
            return v8::Intercepted::kYes;
        }
        v8::Intercepted::kNo
    })
}

fn static_nl_idx_enumerator(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Array>,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let holder = args.holder();
        let Some(len) = read_static_nl_len(scope, holder) else {
            return;
        };
        let out = if len == 0 {
            v8::Array::new(scope, 0)
        } else if len <= 16 {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let mut stack = [undef; 16];
            for (i, slot) in stack.iter_mut().take(len as usize).enumerate() {
                *slot = v8::Integer::new_from_unsigned(scope, i as u32).into();
            }
            v8::Array::new_with_elements(scope, &stack[..len as usize])
        } else {
            let mut vals: Vec<Local<v8::Value>> = Vec::with_capacity(len as usize);
            for i in 0..len {
                vals.push(v8::Integer::new_from_unsigned(scope, i).into());
            }
            v8::Array::new_with_elements(scope, &vals)
        };
        rv.set(out);
    });
}

fn static_nl_idx_setter(
    scope: &mut v8::PinScope<'_, '_>,
    _index: u32,
    _value: Local<'_, v8::Value>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        static_nl_idx_reject(
            scope,
            &args,
            &mut rv,
            "Failed to set an indexed property on 'NodeList': Indexed property setter is not supported.",
        )
    })
}

fn static_nl_idx_definer(
    scope: &mut v8::PinScope<'_, '_>,
    _index: u32,
    _desc: &v8::PropertyDescriptor,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        static_nl_idx_reject(
            scope,
            &args,
            &mut rv,
            "Failed to define an indexed property on 'NodeList': Indexed property setter is not supported.",
        )
    })
}

fn static_nl_idx_deleter(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some(len) = read_static_nl_len(scope, holder) else {
            return v8::Intercepted::kNo;
        };
        if index < len {
            return static_nl_idx_reject(
                scope,
                &args,
                &mut rv,
                "Failed to delete an indexed property on 'NodeList': Indexed property deleter is not supported.",
            );
        }
        v8::Intercepted::kNo
    })
}

fn static_nl_native_alloc_cb(
    _scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
}

fn get_or_build_static_nl_alloc_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    if let Some(f) = crate::webidl::core::v8_util::priv_get(scope, global, PRIV_STATIC_NL_ALLOC_FN)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        return Some(f);
    }
    if !crate::layout_host::has_layout_host(scope) {
        return None;
    }
    crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:mkCollection")?;
    let nl_proto = crate::dom_wrapper::get_priv_proto(scope, global, b"diting::nodeListProto")
        .or_else(|| {
            let nk = istr(scope, b"NodeList");
            let pk = istr(scope, b"prototype");
            global
                .get(scope, nk.into())
                .and_then(as_obj)
                .and_then(|c| c.get(scope, pk.into()))
                .and_then(as_obj)
        })?;
    let tmpl = v8::FunctionTemplate::builder(static_nl_native_alloc_cb).build(scope);
    let inst = tmpl.instance_template(scope);
    inst.set_internal_field_count(STATIC_NL_FIELDS);
    let cfg = v8::IndexedPropertyHandlerConfiguration::new()
        .getter(static_nl_idx_getter)
        .setter(static_nl_idx_setter)
        .query(static_nl_idx_query)
        .deleter(static_nl_idx_deleter)
        .enumerator(static_nl_idx_enumerator)
        .definer(static_nl_idx_definer)
        .descriptor(static_nl_idx_descriptor);
    inst.set_indexed_property_handler(cfg);
    let alloc_fn = tmpl.get_function(scope)?;
    let pk = istr(scope, b"prototype");
    alloc_fn.set(scope, pk.into(), nl_proto.into());
    priv_set(scope, global, PRIV_STATIC_NL_ALLOC_FN, alloc_fn.into());
    Some(alloc_fn)
}

/// Construct a zero-`LookupIterator` static `NodeList` backed by a native
/// 2-internal-field `IndexedPropertyHandler` instance (slot 0 = `items: Array`,
/// slot 1 = `STATIC_NL_MAGIC | len`). Returns `None` during snapshot bake or
/// before `collections_api` hardening so callers fall back cleanly.
pub(crate) fn try_build_static_nodelist_native<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    elems: &[Local<'s, v8::Value>],
) -> Option<Local<'s, v8::Object>> {
    let alloc_fn = get_or_build_static_nl_alloc_fn(scope, global)?;
    let nl_obj = alloc_fn.new_instance(scope, &[])?;
    let len = elems.len().min(1_000_000) as u32;
    let items_copy = v8::Array::new_with_elements(scope, &elems[..len as usize]);
    nl_obj.set_internal_field(0, items_copy.into());
    let tag = STATIC_NL_MAGIC | (len as i32);
    nl_obj.set_internal_field(1, v8::Integer::new(scope, tag).into());
    Some(nl_obj)
}

fn radio_list_arr_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let ctx = get_coll_ctx(scope)?;
    let st = store_slot(scope, ctx, this.into())?;
    let kk = istr(scope, b"kind");
    if st
        .get(scope, kk.into())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "radio")
    {
        slot_arr(scope, st)
    } else {
        None
    }
}

webidl_cb!(fn cb_nl_len_fast(scope, args, mut rv) {
    let this = args.this();
    match this.internal_field_count() {
        STATIC_NL_FIELDS => {
            if let Some(len) = read_static_nl_len_unchecked(scope, this) {
                rv.set_uint32(len);
                return;
            }
        }
        crate::dom_wrapper::NL_PACKED_FIELD_COUNT => {
            if let Some(len) = super::live_collections::live_nodelist_len_packed(scope, this) {
                rv.set_uint32(len);
                return;
            }
        }
        _ => {}
    }
    if this.is_proxy()
        && let Some(raw) = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, this)
        && let Some(len) = read_static_nl_len(scope, raw)
    {
        rv.set_uint32(len);
        return;
    }
    if let Some(len) = super::live_collections::live_nodelist_len(scope, this) {
        rv.set_uint32(len);
        return;
    }
    let len_pk = crate::webidl::core::v8_util::priv_key_bytes(scope, b"diting#static-nl-len");
    if let Some(v) = this.get_private(scope, len_pk)
        && v.is_uint32()
    {
        rv.set(v);
        return;
    }
    if let Some(arr) = radio_list_arr_fast(scope, this) {
        rv.set_uint32(arr.length());
        return;
    }
    illegal_invocation(scope);
});

webidl_cb!(fn cb_nl_item_fast(scope, args, mut rv) -> Option<()> {
    let this = args.this();
    const PRE: &str = "Failed to execute 'item' on 'NodeList'";
    let native_static = read_static_nl_items(scope, this).or_else(|| {
        this.is_proxy()
            .then(|| {
                crate::webidl::core::dispatch::unwrap_platform_proxy(scope, this)
                    .and_then(|raw| read_static_nl_items(scope, raw))
            })
            .flatten()
    });
    if let Some((items, len)) = native_static {
        if !require_args(scope, args.length(), 1, PRE) {
            return None;
        }
        let idx = unsigned_long(scope, args.get(0), PRE)? as u32;
        if idx < len
            && let Some(v) = items.get_index(scope, idx)
            && !v.is_null_or_undefined()
        {
            rv.set(v);
            return None;
        }
        rv.set_null();
        return None;
    }
    let is_live = super::live_collections::is_live_nodelist(scope, this);
    let items_pk = crate::webidl::core::v8_util::priv_key_bytes(scope, b"diting#static-nl-items");
    let items_opt = this.get_private(scope, items_pk).and_then(as_arr);
    let radio_opt = if !is_live && items_opt.is_none() {
        radio_list_arr_fast(scope, this)
    } else {
        None
    };
    if !is_live && items_opt.is_none() && radio_opt.is_none() {
        illegal_invocation(scope);
        return None;
    }
    if !require_args(scope, args.length(), 1, PRE) {
        return None;
    }
    let idx = unsigned_long(scope, args.get(0), PRE)? as u32;
    if let Some(items) = items_opt.or(radio_opt) {
        if idx < items.length()
            && let Some(v) = items.get_index(scope, idx)
            && !v.is_null_or_undefined()
        {
            rv.set(v);
            return None;
        }
        rv.set_null();
        return None;
    }
    if let Some(v) = this.get_index(scope, idx)
        && !v.is_null_or_undefined()
    {
        rv.set(v);
        return None;
    }
    rv.set_null();
});

webidl_cb!(fn cb_nl_make_fast(scope, global, args, mut rv) -> Option<()> {
    let mut len = 0u32;
    let els_opt = as_obj(args.get(0));
    if let Some(els) = els_opt {
        let lk = istr(scope, b"length");
        len = els
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0)
            .min(1_000_000);
    }
    if let Some(alloc_fn) = get_or_build_static_nl_alloc_fn(scope, global)
        && let Some(nl_obj) = alloc_fn.new_instance(scope, &[])
    {
        let items_copy = v8::Array::new(scope, len as i32);
        if let Some(els) = els_opt {
            for i in 0..len {
                if scope.is_execution_terminating() {
                    break;
                }
                if let Some(v) = els.get_index(scope, i) {
                    items_copy.set_index(scope, i, v);
                }
            }
        }
        nl_obj.set_internal_field(0, items_copy.into());
        let tag = STATIC_NL_MAGIC | (len as i32);
        nl_obj.set_internal_field(1, v8::Integer::new(scope, tag).into());
        rv.set(nl_obj.into());
        return None;
    }
    let nl = super::dom_shims_events::alloc_nodelist_obj(scope, global)?;
    let items_copy = v8::Array::new(scope, 0);
    if let Some(els) = els_opt {
        for i in 0..len {
            if scope.is_execution_terminating() {
                break;
            }
            if let Some(v) = els.get_index(scope, i) {
                items_copy.set_index(scope, i, v);
                if let Some(ik) = v8::String::new(scope, &i.to_string()) {
                    let _ = nl.define_own_property(scope, ik.into(), v, PropertyAttribute::READ_ONLY);
                }
            }
        }
    }
    let len_pk = crate::webidl::core::v8_util::priv_key_bytes(scope, b"diting#static-nl-len");
    let items_pk = crate::webidl::core::v8_util::priv_key_bytes(scope, b"diting#static-nl-items");
    let lenv = v8::Integer::new_from_unsigned(scope, len);
    let _ = nl.set_private(scope, len_pk, lenv.into());
    let _ = nl.set_private(scope, items_pk, items_copy.into());
    rv.set(nl.into());
});

fn install_fast_static_nodelist_accessors(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    h: &crate::webidl::finalize::finalize_core::ObjHelpers<'_>,
) {
    let nk = istr(scope, b"NodeList");
    let pk = istr(scope, b"prototype");
    if let Some(nlp) = global
        .get(scope, nk.into())
        .and_then(as_obj)
        .and_then(|c| c.get(scope, pk.into()))
        .and_then(as_obj)
    {
        if let Some(gf) = make_native_fn(scope, cb_nl_len_fast, "get length", 0, None) {
            let lk: Local<Name> = istr(scope, b"length").into();
            define_accessor(scope, h, nlp, lk, Some(gf), None, true, true);
        }
        define_method_on(scope, nlp, "item", 1, cb_nl_item_fast, None);
    }
    if let Some(mk) = make_native_fn(scope, cb_nl_make_fast, "_nodeList", 1, None) {
        let k: Local<Name> = istr(scope, b"_nodeList").into();
        let _ = global.define_own_property(scope, k, mk.into(), PropertyAttribute::DONT_ENUM);
        priv_set(scope, global, b"diting#g:mkNodeList", mk.into());
    }
}
