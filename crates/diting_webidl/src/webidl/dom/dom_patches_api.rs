//! Native WebIDL DOM/HTML/CSS patch modules (Phase C3c-1).
//!
//! Replaces 4 `platform/` modules:
//! - `platform/ce_attr.impl.js` (`__diting_ceCapture`, `__diting_ceAttrInvoke`)
//! - `platform/nodelevel.impl.js` (`Node.prototype` prototype-chain dispatchers)
//! - `platform/htmlifaces.impl.js` (20 `HTML*Element` mints + descriptor borrows)
//! - `platform/cssnames.impl.js` (750 Chrome 157 camelCase CSS property names)

pub(crate) mod nodelevel;

use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_map, as_obj, as_set, idx_fn, idx_set, istr, priv_get, priv_get_arr,
    priv_get_obj, priv_set, webidl_cb,
};
use crate::webidl::finalize::finalize_core::{get_own_desc, get_proto, obj_helpers};
use crate::webidl::finalize::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot};
use nodelevel::{
    cb_nodelevel_get, cb_nodelevel_method, cb_nodelevel_set, install_owner_docs_hook_and_nodelevel,
};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use v8::{Local, Name, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_ce_capture, cb_ce_attr_invoke, cb_nodelevel_get, cb_nodelevel_set, cb_nodelevel_method,
    cb_reflect_url_get, cb_reflect_url_set,
);

webidl_cb!(fn cb_reflect_url_get(scope, global, args, mut rv) {
    let attr = args.data().to_rust_string_lossy(scope);
    let Some(ak) = v8::String::new(scope, &attr) else {
        return;
    };
    let Some(raw) = crate::webidl::fetch::blob_form::call_method(
        scope,
        args.this(),
        "getAttribute",
        &[ak.into()],
    )
    .filter(|v| v.is_string())
    .map(|v| v.to_rust_string_lossy(scope)) else {
        rv.set(v8::String::empty(scope).into());
        return;
    };
    let base = crate::webidl::fetch::blob_form::get_prop(scope, args.this(), "baseURI")
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .or_else(|| {
            crate::webidl::core::v8_util::prop_obj(scope, global, "document")
                .and_then(|d| crate::webidl::fetch::blob_form::get_prop(scope, d, "baseURI"))
                .filter(|v| v.is_string() && v.boolean_value(scope))
        })
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let resolved = url::Url::parse(raw.trim())
        .ok()
        .or_else(|| url::Url::parse(&base).ok().and_then(|b| b.join(raw.trim()).ok()))
        .map(|u| u.to_string())
        .unwrap_or(raw);
    if let Some(s) = v8::String::new(scope, &resolved) {
        rv.set(s.into());
    }
});

webidl_cb!(fn cb_reflect_url_set(scope, args) {
    let attr = args.data().to_rust_string_lossy(scope);
    let Some(ak) = v8::String::new(scope, &attr) else {
        return;
    };
    let val = args.get(0).to_rust_string_lossy(scope);
    let Some(vv) = v8::String::new(scope, &val) else {
        return;
    };
    let _ = crate::webidl::fetch::blob_form::call_method(
        scope,
        args.this(),
        "setAttribute",
        &[ak.into(), vv.into()],
    );
});

// ---------------------------------------------------------------------------
// 1. Custom-element attribute reactions (ce_attr)
// ---------------------------------------------------------------------------

const PRIV_CE_PROTO_ENTRY: &[u8] = b"diting#ceProtoAttrEntry";
static ANY_WRITABLE_CE_PROTO_EVER: AtomicBool = AtomicBool::new(false);

fn ce_capture_into_map(
    scope: &mut v8::PinScope<'_, '_>,
    defs_map: Local<'_, v8::Map>,
    cls_v: Local<'_, v8::Value>,
) -> Option<Vec<String>> {
    let cls = as_obj(cls_v)?;
    let pk = istr(scope, b"prototype");
    let proto = cls.get(scope, pk.into()).and_then(as_obj)?;
    let ack = istr(scope, b"attributeChangedCallback");
    let acc = proto.get(scope, ack.into())?;
    if !acc.is_undefined() && !acc.is_function() {
        throw_type_error(
            scope,
            "Failed to execute 'define' on 'CustomElementRegistry': The \"attributeChangedCallback\" property of the provided constructor's prototype is not a function.",
        );
        return None;
    }

    let mut obs_vec = Vec::new();
    if !acc.is_undefined() {
        let oak = istr(scope, b"observedAttributes");
        let oa = cls.get(scope, oak.into())?;
        if !oa.is_undefined() {
            let items = crate::webidl::fetch::blob_form::collect_iterable(scope, oa)?;
            let obs_set = v8::Set::new(scope);
            obs_vec.reserve(items.len());
            for item in items {
                let s = item.to_string(scope)?;
                let _ = obs_set.add(scope, s.into());
                obs_vec.push(s.to_rust_string_lossy(scope));
            }
            if obs_set.size() > 0 {
                let entry = v8::Array::new(scope, 2);
                entry.set_index(scope, 0, acc);
                entry.set_index(scope, 1, obs_set.into());
                let _ = defs_map.set(scope, cls.into(), entry.into());
                if priv_get(scope, proto, PRIV_CE_PROTO_ENTRY).is_none() {
                    priv_set(scope, proto, PRIV_CE_PROTO_ENTRY, entry.into());
                }
                if cls
                    .get_property_attributes(scope, pk.into())
                    .is_none_or(|a| !a.is_read_only())
                {
                    ANY_WRITABLE_CE_PROTO_EVER.store(true, Ordering::Relaxed);
                }
            }
        }
    }
    Some(obs_vec)
}

/// Direct test entry point for standalone `ce_capture_into_map`.
#[cfg(test)]
pub(crate) fn ce_capture_direct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cls_v: Local<'_, v8::Value>,
) -> Option<Vec<String>> {
    let defs_map = priv_get(scope, global, b"diting#g:ceDefsMap").and_then(as_map)?;
    ce_capture_into_map(scope, defs_map, cls_v)
}

webidl_cb!(fn cb_ce_capture(scope, args, mut rv) -> Option<()> {
    let defs_map = read_patch_slot(scope, args.data()).and_then(as_map)?;
    let obs_vec = ce_capture_into_map(scope, defs_map, args.get(0))?;
    let out = v8::Array::new(scope, obs_vec.len() as i32);
    for (i, name) in obs_vec.iter().enumerate() {
        let s = v8::String::new(scope, name).unwrap_or_else(|| v8::String::empty(scope));
        out.set_index(scope, i as u32, s.into());
    }
    rv.set(out.into());
});

#[inline]
fn ce_el_is_upgraded_fast(scope: &mut v8::PinScope<'_, '_>, el_obj: Local<'_, v8::Object>) -> bool {
    crate::dom_wrapper::dom_node_nid_and_brand_fast(el_obj)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el_obj))
        .filter(|&n| n >= 0)
        .and_then(|nid_i| {
            crate::dom_wrapper::with_fast_realm(scope, |st| st.dom_core.borrow().ce_query(nid_i).0)
        })
        .unwrap_or(false)
}

#[cold]
#[inline(never)]
fn lookup_ce_proto_entry_slow<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    defs_map: Local<'_, v8::Map>,
    proto: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    if defs_map.size() == 0 {
        return None;
    }
    let kv = defs_map.as_array(scope);
    let pk = istr(scope, b"prototype");
    let mut i = 0;
    while i + 1 < kv.length() {
        let (Some(cls_v), Some(entry_v)) = (kv.get_index(scope, i), kv.get_index(scope, i + 1))
        else {
            i += 2;
            continue;
        };
        i += 2;
        if let Some(cls) = as_obj(cls_v)
            && let Some(cls_proto) = cls.get(scope, pk.into())
            && cls_proto.strict_equals(proto)
            && let Some(entry) = as_arr(entry_v)
        {
            return Some(entry);
        }
    }
    None
}

#[inline]
fn resolve_ce_attr_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto_v: Local<'_, v8::Value>,
    defs_map_opt: Option<Local<'_, v8::Map>>,
    global_opt: Option<Local<'_, v8::Object>>,
) -> Option<Local<'s, v8::Array>> {
    let proto_obj = as_obj(proto_v)?;
    if let Some(entry) = priv_get_arr(scope, proto_obj, PRIV_CE_PROTO_ENTRY) {
        return Some(entry);
    }
    if !ANY_WRITABLE_CE_PROTO_EVER.load(Ordering::Relaxed) {
        return None;
    }
    let defs_map = defs_map_opt.or_else(|| {
        let g = global_opt
            .map(|g| Local::new(scope, g))
            .unwrap_or_else(|| scope.get_current_context().global(scope));
        priv_get(scope, g, b"diting#g:ceDefsMap").and_then(as_map)
    })?;
    lookup_ce_proto_entry_slow(scope, defs_map, proto_v)
}

const CE_ATTR_NAME_CACHE_CAP: usize = 32;

/// Per-isolate cache of observed custom-element attribute names and common
/// short attribute values (`"true"`, `"false"`, `"0"`, `"1"`), eliminating
/// repeated `v8::String::NewFromOneByte` / `InternalizeString` calls on hot
/// `setAttribute` -> `attributeChangedCallback` invocations.
#[derive(Default)]
struct CeAttrStrCache {
    names: RefCell<Vec<(Box<str>, v8::Global<v8::String>)>>,
    common_vals: RefCell<[Option<v8::Global<v8::String>>; 4]>,
}

#[inline]
fn ce_attr_name_to_v8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    local: &str,
    name_v8: Option<Local<'s, v8::String>>,
) -> Local<'s, v8::Value> {
    if let Some(nv) = name_v8 {
        return nv.into();
    }
    if local.len() <= 32 && local.is_ascii() {
        if let Some(cache) = scope.get_slot::<CeAttrStrCache>() {
            let hit = {
                let list = cache.names.borrow();
                list.iter()
                    .find(|(k, _)| k.as_ref() == local)
                    .map(|(_, g)| Local::new(scope, g))
            };
            if let Some(s) = hit {
                return s.into();
            }
        }
        let s =
            v8::String::new_from_one_byte(scope, local.as_bytes(), v8::NewStringType::Internalized)
                .unwrap_or_else(|| v8::String::empty(scope));
        if crate::dom_wrapper::fast_ptrs_from_iso(scope).is_some() {
            let g = v8::Global::new(scope, s);
            if let Some(cache) = scope.get_slot::<CeAttrStrCache>() {
                let mut list = cache.names.borrow_mut();
                if list.len() < CE_ATTR_NAME_CACHE_CAP
                    && !list.iter().any(|(k, _)| k.as_ref() == local)
                {
                    list.push((Box::<str>::from(local), g));
                }
            } else {
                let cache = CeAttrStrCache::default();
                cache.names.borrow_mut().push((Box::<str>::from(local), g));
                scope.set_slot(cache);
            }
        }
        return s.into();
    }
    v8::String::new(scope, local)
        .map(Into::into)
        .unwrap_or_else(|| v8::String::empty(scope).into())
}

#[inline]
fn ce_common_val_slot(s: &str) -> Option<(usize, &'static [u8])> {
    match s {
        "true" => Some((0, b"true")),
        "false" => Some((1, b"false")),
        "0" => Some((2, b"0")),
        "1" => Some((3, b"1")),
        _ => None,
    }
}

#[inline]
fn ce_opt_str_to_v8_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Option<&str>,
    v8_hint: Option<Local<'s, v8::String>>,
) -> Local<'s, v8::Value> {
    if let Some(hv) = v8_hint {
        return hv.into();
    }
    match val {
        None => v8::null(scope).into(),
        Some("") => v8::String::empty(scope).into(),
        Some(s) => {
            if let Some((idx, bytes)) = ce_common_val_slot(s) {
                if let Some(cache) = scope.get_slot::<CeAttrStrCache>() {
                    let hit = {
                        let arr = cache.common_vals.borrow();
                        arr[idx].as_ref().map(|g| Local::new(scope, g))
                    };
                    if let Some(v) = hit {
                        return v.into();
                    }
                }
                let v = v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Normal)
                    .unwrap_or_else(|| v8::String::empty(scope));
                if crate::dom_wrapper::fast_ptrs_from_iso(scope).is_some() {
                    let g = v8::Global::new(scope, v);
                    if let Some(cache) = scope.get_slot::<CeAttrStrCache>() {
                        cache.common_vals.borrow_mut()[idx] = Some(g);
                    } else {
                        let cache = CeAttrStrCache::default();
                        cache.common_vals.borrow_mut()[idx] = Some(g);
                        scope.set_slot(cache);
                    }
                }
                return v.into();
            }
            if s.is_ascii() {
                v8::String::new_from_one_byte(scope, s.as_bytes(), v8::NewStringType::Normal)
                    .map(Into::into)
                    .unwrap_or_else(|| v8::String::empty(scope).into())
            } else {
                v8::String::new(scope, s)
                    .map(Into::into)
                    .unwrap_or_else(|| v8::String::empty(scope).into())
            }
        }
    }
}

/// Direct invocation of an already-resolved `attributeChangedCallback`,
/// reusing caller-owned V8 string handles (`name_v8`, `new_v8`) when available.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn call_ce_attr_cb_direct_v8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    el: Local<'s, v8::Object>,
    acc: Local<'s, v8::Function>,
    local: &str,
    old_val: Option<&str>,
    new_val: Option<&str>,
    ns: Option<&str>,
    name_v8: Option<Local<'s, v8::String>>,
    new_v8: Option<Local<'s, v8::String>>,
) {
    let name_v = ce_attr_name_to_v8(scope, local, name_v8);
    let new_v = ce_opt_str_to_v8_fast(scope, new_val, new_val.and(new_v8));
    let old_v = if old_val.is_some() && old_val == new_val && new_v8.is_some() {
        new_v
    } else {
        ce_opt_str_to_v8_fast(scope, old_val, None)
    };
    let ns_v: Local<v8::Value> = match ns {
        None | Some("") => v8::null(scope).into(),
        Some(s) => v8::String::new(scope, s)
            .map(Into::into)
            .unwrap_or_else(|| v8::String::empty(scope).into()),
    };
    v8::tc_scope!(let tc, scope);
    let _ = acc.call(tc, el.into(), &[name_v, old_v, new_v, ns_v]);
}

/// Direct invocation of an already-resolved `attributeChangedCallback`.
#[inline]
pub(crate) fn call_ce_attr_cb_direct(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    acc: Local<'_, v8::Function>,
    local: &str,
    old_val: Option<&str>,
    new_val: Option<&str>,
    ns: Option<&str>,
) {
    call_ce_attr_cb_direct_v8(
        scope,
        Local::new(scope, el),
        Local::new(scope, acc),
        local,
        old_val,
        new_val,
        ns,
        None,
        None,
    );
}

/// Direct O(1) Rust invocation of a custom element's `attributeChangedCallback`
/// with optional pre-unpacked `nid_hint` and caller-owned V8 string handles.
#[allow(clippy::too_many_arguments)]
pub(crate) fn invoke_ce_attr_changed_direct_v8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global_opt: Option<Local<'s, v8::Object>>,
    el: Local<'s, v8::Object>,
    nid_hint: Option<i32>,
    local: &str,
    old_val: Option<&str>,
    new_val: Option<&str>,
    ns: Option<&str>,
    known_upgraded: bool,
    name_v8: Option<Local<'s, v8::String>>,
    new_v8: Option<Local<'s, v8::String>>,
) {
    let (el_obj, nid_opt) = if let Some(nid_i) = nid_hint.filter(|&n| n >= 0) {
        (el, Some(nid_i))
    } else {
        let obj = if el.internal_field_count() == 0 && el.is_proxy() {
            let Some(u) = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el) else {
                return;
            };
            u
        } else {
            el
        };
        let nid = crate::dom_wrapper::dom_node_nid_and_brand_fast(obj)
            .map(|(n, _)| n)
            .or_else(|| crate::dom_wrapper::dom_node_nid(scope, obj))
            .filter(|&n| n >= 0);
        (obj, nid)
    };
    if let Some(nid_i) = nid_opt {
        use super::custom_elements::ce_registry_store::{
            CeAttrCallbackLookup, ce_lookup_attr_changed_cb,
        };
        match ce_lookup_attr_changed_cb(scope, nid_i, local, Some(el_obj), known_upgraded) {
            CeAttrCallbackLookup::Skip => return,
            CeAttrCallbackLookup::Call(acc) => {
                call_ce_attr_cb_direct_v8(
                    scope, el, acc, local, old_val, new_val, ns, name_v8, new_v8,
                );
                return;
            }
            CeAttrCallbackLookup::UnknownDef => {}
        }
    }
    if !known_upgraded && !ce_el_is_upgraded_fast(scope, el_obj) {
        return;
    }
    let Some(proto_v) = el_obj.get_prototype(scope) else {
        return;
    };
    let Some(entry) = resolve_ce_attr_entry(scope, proto_v, None, global_opt) else {
        return;
    };
    let (Some(acc), Some(obs_set)) = (idx_fn(scope, entry, 0), idx_set(scope, entry, 1)) else {
        return;
    };
    let name_v = ce_attr_name_to_v8(scope, local, name_v8);
    if !obs_set.has(scope, name_v).unwrap_or(false) {
        return;
    }
    let new_v = ce_opt_str_to_v8_fast(scope, new_val, new_val.and(new_v8));
    let old_v = if old_val.is_some() && old_val == new_val && new_v8.is_some() {
        new_v
    } else {
        ce_opt_str_to_v8_fast(scope, old_val, None)
    };
    let ns_v: Local<v8::Value> = match ns {
        None | Some("") => v8::null(scope).into(),
        Some(s) => v8::String::new(scope, s)
            .map(Into::into)
            .unwrap_or_else(|| v8::String::empty(scope).into()),
    };
    v8::tc_scope!(let tc, scope);
    let _ = acc.call(tc, el.into(), &[name_v, old_v, new_v, ns_v]);
}

/// Direct O(1) Rust invocation of a custom element's `attributeChangedCallback`.
/// Primary path reads pure-Rust [`super::custom_elements::ce_registry_store::CeRegistryStore`]
/// by `nid` (zero `get_prototype`, zero `PRIV_CE_PROTO_ENTRY`, zero `v8::Set::has`);
/// falls back to `PRIV_CE_PROTO_ENTRY` / `diting#g:ceDefsMap` only for unbacked
/// standalone `ce_capture_direct` objects.
#[allow(clippy::too_many_arguments)]
pub(crate) fn invoke_ce_attr_changed_direct(
    scope: &mut v8::PinScope<'_, '_>,
    global_opt: Option<Local<'_, v8::Object>>,
    el: Local<'_, v8::Object>,
    local: &str,
    old_val: Option<&str>,
    new_val: Option<&str>,
    ns: Option<&str>,
    known_upgraded: bool,
) {
    invoke_ce_attr_changed_direct_v8(
        scope,
        global_opt.map(|g| Local::new(scope, g)),
        Local::new(scope, el),
        None,
        local,
        old_val,
        new_val,
        ns,
        known_upgraded,
        None,
        None,
    );
}

webidl_cb!(fn cb_ce_attr_invoke(scope, args) -> Option<()> {
    let el = args.get(0);
    let raw_el = as_obj(el)?;
    let el_obj = if raw_el.internal_field_count() == 0 && raw_el.is_proxy() {
        crate::webidl::core::dispatch::unwrap_platform_proxy(scope, raw_el)?
    } else {
        raw_el
    };
    let name = args.get(1);
    let old_val = args.get(2);
    let new_val = args.get(3);
    let ns_raw = args.get(4);
    let ns_v: Local<v8::Value> = if ns_raw.is_null_or_undefined() {
        v8::null(scope).into()
    } else if let Ok(s) = Local::<v8::String>::try_from(ns_raw) {
        if s.length() == 0 {
            v8::null(scope).into()
        } else {
            s.into()
        }
    } else {
        let s = ns_raw.to_rust_string_lossy(scope);
        if s.is_empty() {
            v8::null(scope).into()
        } else {
            v8::String::new(scope, &s)
                .map(Into::into)
                .unwrap_or_else(|| v8::String::empty(scope).into())
        }
    };
    if let Some(nid_i) = crate::dom_wrapper::dom_node_nid_and_brand_fast(el_obj)
        .map(|(n, _)| n)
        .or_else(|| crate::dom_wrapper::dom_node_nid(scope, el_obj))
        .filter(|&n| n >= 0)
    {
        use super::custom_elements::ce_registry_store::{
            CeAttrCallbackLookup, ce_lookup_attr_changed_cb,
        };
        let mut buf = [0u8; 64];
        let owned;
        let local_s: &str = if let Ok(ns) = Local::<v8::String>::try_from(name)
            && let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, ns, &mut buf)
        {
            a
        } else {
            owned = name.to_rust_string_lossy(scope);
            &owned
        };
        match ce_lookup_attr_changed_cb(scope, nid_i, local_s, Some(el_obj), false) {
            CeAttrCallbackLookup::Skip => return None,
            CeAttrCallbackLookup::Call(acc) => {
                v8::tc_scope!(let tc, scope);
                let _ = acc.call(tc, el, &[name, old_val, new_val, ns_v]);
                return None;
            }
            CeAttrCallbackLookup::UnknownDef => {}
        }
    }
    let defs_map = read_patch_slot(scope, args.data()).and_then(as_map)?;
    if defs_map.size() == 0 {
        return None;
    }
    if !ce_el_is_upgraded_fast(scope, el_obj) {
        return None;
    }
    let proto_v = el_obj.get_prototype(scope)?;
    let entry = resolve_ce_attr_entry(scope, proto_v, Some(defs_map), None)?;
    let (Some(acc), Some(obs_set)) = (idx_fn(scope, entry, 0), idx_set(scope, entry, 1)) else {
        return None;
    };
    if !obs_set.has(scope, name).unwrap_or(false) {
        return None;
    }
    v8::tc_scope!(let tc, scope);
    let _ = acc.call(tc, el, &[name, old_val, new_val, ns_v]);
});

// ---------------------------------------------------------------------------
// 3. HTML element interfaces (htmlifaces)
// ---------------------------------------------------------------------------

const HTML_IFACE_DEFS: &[(&str, &[&str])] = &[
    ("HTMLAreaElement", &["area"]),
    ("HTMLBaseElement", &["base"]),
    ("HTMLDataElement", &["data"]),
    ("HTMLDListElement", &["dl"]),
    ("HTMLDirectoryElement", &["dir"]),
    ("HTMLEmbedElement", &["embed"]),
    ("HTMLFontElement", &["font"]),
    ("HTMLFrameElement", &["frame"]),
    ("HTMLMenuElement", &["menu"]),
    ("HTMLModElement", &["ins", "del"]),
    ("HTMLParamElement", &["param"]),
    ("HTMLQuoteElement", &["blockquote", "q"]),
    ("HTMLSourceElement", &["source"]),
    ("HTMLTimeElement", &["time"]),
    ("HTMLTitleElement", &["title"]),
    ("HTMLMapElement", &["map"]),
    ("HTMLMarqueeElement", &["marquee"]),
    ("HTMLMeterElement", &["meter"]),
    ("HTMLObjectElement", &["object"]),
    ("HTMLOutputElement", &["output"]),
    ("HTMLTrackElement", &["track"]),
];

// ---------------------------------------------------------------------------
// 4. Chrome 157 CSSStyleDeclaration 750 camelCase property names (cssnames)
// ---------------------------------------------------------------------------

#[rustfmt::skip]
const CSS_157_NAMES: &[&str] = &[
    "accentColor", "additiveSymbols", "alignContent", "alignItems", "alignSelf",
    "alignmentBaseline", "all", "anchorName", "anchorScope", "animation",
    "animationComposition", "animationDelay", "animationDirection", "animationDuration",
    "animationFillMode", "animationIterationCount", "animationName", "animationPlayState",
    "animationRange", "animationRangeEnd", "animationRangeStart", "animationTimeline",
    "animationTimingFunction", "animationTrigger", "appRegion", "appearance", "ascentOverride",
    "aspectRatio", "backdropFilter", "backfaceVisibility", "background", "backgroundAttachment",
    "backgroundBlendMode", "backgroundClip", "backgroundColor", "backgroundImage",
    "backgroundOrigin", "backgroundPosition", "backgroundPositionX", "backgroundPositionY",
    "backgroundRepeat", "backgroundSize", "basePalette", "baselineShift", "baselineSource",
    "blockSize", "border", "borderBlock", "borderBlockColor", "borderBlockEnd",
    "borderBlockEndColor", "borderBlockEndStyle", "borderBlockEndWidth", "borderBlockStart",
    "borderBlockStartColor", "borderBlockStartStyle", "borderBlockStartWidth",
    "borderBlockStyle", "borderBlockWidth", "borderBottom", "borderBottomColor",
    "borderBottomLeftRadius", "borderBottomRightRadius", "borderBottomStyle",
    "borderBottomWidth", "borderCollapse", "borderColor", "borderEndEndRadius",
    "borderEndStartRadius", "borderImage", "borderImageOutset", "borderImageRepeat",
    "borderImageSlice", "borderImageSource", "borderImageWidth", "borderInline",
    "borderInlineColor", "borderInlineEnd", "borderInlineEndColor", "borderInlineEndStyle",
    "borderInlineEndWidth", "borderInlineStart", "borderInlineStartColor",
    "borderInlineStartStyle", "borderInlineStartWidth", "borderInlineStyle",
    "borderInlineWidth", "borderLeft", "borderLeftColor", "borderLeftStyle", "borderLeftWidth",
    "borderRadius", "borderRight", "borderRightColor", "borderRightStyle", "borderRightWidth",
    "borderShape", "borderSpacing", "borderStartEndRadius", "borderStartStartRadius",
    "borderStyle", "borderTop", "borderTopColor", "borderTopLeftRadius", "borderTopRightRadius",
    "borderTopStyle", "borderTopWidth", "borderWidth", "bottom", "boxDecorationBreak",
    "boxShadow", "boxSizing", "breakAfter", "breakBefore", "breakInside", "bufferedRendering",
    "captionSide", "caretAnimation", "caretColor", "caretShape", "clear", "clip", "clipPath",
    "clipRule", "color", "colorInterpolation", "colorInterpolationFilters", "colorRendering",
    "colorScheme", "columnCount", "columnFill", "columnGap", "columnHeight", "columnRule",
    "columnRuleBreak", "columnRuleColor", "columnRuleInset", "columnRuleInsetCap",
    "columnRuleInsetCapEnd", "columnRuleInsetCapStart", "columnRuleInsetEnd",
    "columnRuleInsetJunction", "columnRuleInsetJunctionEnd", "columnRuleInsetJunctionStart",
    "columnRuleInsetStart", "columnRuleStyle", "columnRuleVisibilityItems", "columnRuleWidth",
    "columnSpan", "columnWidth", "columnWrap", "columns", "contain",
    "containIntrinsicBlockSize", "containIntrinsicHeight", "containIntrinsicInlineSize",
    "containIntrinsicSize", "containIntrinsicWidth", "container", "containerName",
    "containerType", "content", "contentVisibility", "cornerBlockEndShape",
    "cornerBlockStartShape", "cornerBottomLeftShape", "cornerBottomRightShape",
    "cornerBottomShape", "cornerEndEndShape", "cornerEndStartShape", "cornerInlineEndShape",
    "cornerInlineStartShape", "cornerLeftShape", "cornerRightShape", "cornerShape",
    "cornerStartEndShape", "cornerStartStartShape", "cornerTopLeftShape", "cornerTopRightShape",
    "cornerTopShape", "counterIncrement", "counterReset", "counterSet", "cursor", "cx", "cy",
    "d", "descentOverride", "direction", "display", "dominantBaseline", "dynamicRangeLimit",
    "emptyCells", "epubCaptionSide", "epubTextCombine", "epubTextEmphasis",
    "epubTextEmphasisColor", "epubTextEmphasisStyle", "epubTextOrientation",
    "epubTextTransform", "epubWordBreak", "epubWritingMode", "fallback", "fieldSizing", "fill",
    "fillOpacity", "fillRule", "filter", "flex", "flexBasis", "flexDirection", "flexFlow",
    "flexGrow", "flexLineCount", "flexShrink", "flexWrap", "float", "floodColor",
    "floodOpacity", "font", "fontDisplay", "fontFamily", "fontFeatureSettings", "fontKerning",
    "fontLanguageOverride", "fontOpticalSizing", "fontPalette", "fontSize", "fontSizeAdjust",
    "fontStretch", "fontStyle", "fontSynthesis", "fontSynthesisSmallCaps", "fontSynthesisStyle",
    "fontSynthesisWeight", "fontVariant", "fontVariantAlternates", "fontVariantCaps",
    "fontVariantEastAsian", "fontVariantEmoji", "fontVariantLigatures", "fontVariantNumeric",
    "fontVariantPosition", "fontVariationSettings", "fontWeight", "forcedColorAdjust",
    "frameSizing", "gap", "grid", "gridArea", "gridAutoColumns", "gridAutoFlow", "gridAutoRows",
    "gridColumn", "gridColumnEnd", "gridColumnGap", "gridColumnStart", "gridGap", "gridRow",
    "gridRowEnd", "gridRowGap", "gridRowStart", "gridTemplate", "gridTemplateAreas",
    "gridTemplateColumns", "gridTemplateRows", "height", "hyphenateCharacter",
    "hyphenateLimitChars", "hyphens", "imageOrientation", "imageRendering", "inherits",
    "initialLetter", "initialValue", "inlineSize", "inset", "insetBlock", "insetBlockEnd",
    "insetBlockStart", "insetInline", "insetInlineEnd", "insetInlineStart", "interactivity",
    "interestDelay", "interestDelayEnd", "interestDelayStart", "interpolateSize", "isolation",
    "justifyContent", "justifyItems", "justifySelf", "left", "letterSpacing", "lightingColor",
    "lineBreak", "lineGapOverride", "lineHeight", "listStyle", "listStyleImage",
    "listStylePosition", "listStyleType", "margin", "marginBlock", "marginBlockEnd",
    "marginBlockStart", "marginBottom", "marginInline", "marginInlineEnd", "marginInlineStart",
    "marginLeft", "marginRight", "marginTop", "marginTrim", "marker", "markerEnd", "markerMid",
    "markerStart", "mask", "maskClip", "maskComposite", "maskImage", "maskMode", "maskOrigin",
    "maskPosition", "maskRepeat", "maskSize", "maskType", "mathDepth", "mathShift", "mathStyle",
    "maxBlockSize", "maxHeight", "maxInlineSize", "maxWidth", "minBlockSize", "minHeight",
    "minInlineSize", "minWidth", "mixBlendMode", "navigation", "negative", "objectFit",
    "objectPosition", "objectViewBox", "offset", "offsetAnchor", "offsetDistance", "offsetPath",
    "offsetPosition", "offsetRotate", "opacity", "order", "orphans", "outline", "outlineColor",
    "outlineOffset", "outlineStyle", "outlineWidth", "overflow", "overflowAnchor",
    "overflowBlock", "overflowClipMargin", "overflowInline", "overflowWrap", "overflowX",
    "overflowY", "overlay", "overrideColors", "overscrollBehavior", "overscrollBehaviorBlock",
    "overscrollBehaviorInline", "overscrollBehaviorX", "overscrollBehaviorY", "pad", "padding",
    "paddingBlock", "paddingBlockEnd", "paddingBlockStart", "paddingBottom", "paddingInline",
    "paddingInlineEnd", "paddingInlineStart", "paddingLeft", "paddingRight", "paddingTop",
    "page", "pageBreakAfter", "pageBreakBefore", "pageBreakInside", "pageMarginSafety",
    "pageOrientation", "paintOrder", "perspective", "perspectiveOrigin", "placeContent",
    "placeItems", "placeSelf", "pointerEvents", "position", "positionAnchor", "positionArea",
    "positionTry", "positionTryFallbacks", "positionTryOrder", "positionVisibility", "prefix",
    "printColorAdjust", "quotes", "r", "range", "readingFlow", "readingOrder", "resize",
    "result", "right", "rotate", "rowGap", "rowRule", "rowRuleBreak", "rowRuleColor",
    "rowRuleInset", "rowRuleInsetCap", "rowRuleInsetCapEnd", "rowRuleInsetCapStart",
    "rowRuleInsetEnd", "rowRuleInsetJunction", "rowRuleInsetJunctionEnd",
    "rowRuleInsetJunctionStart", "rowRuleInsetStart", "rowRuleStyle", "rowRuleVisibilityItems",
    "rowRuleWidth", "rubyAlign", "rubyOverhang", "rubyPosition", "rule", "ruleBreak",
    "ruleColor", "ruleInset", "ruleInsetCap", "ruleInsetEnd", "ruleInsetJunction",
    "ruleInsetStart", "ruleOverlap", "ruleStyle", "ruleVisibilityItems", "ruleWidth", "rx",
    "ry", "scale", "scrollAxisLock", "scrollBehavior", "scrollInitialTarget", "scrollMargin",
    "scrollMarginBlock", "scrollMarginBlockEnd", "scrollMarginBlockStart", "scrollMarginBottom",
    "scrollMarginInline", "scrollMarginInlineEnd", "scrollMarginInlineStart",
    "scrollMarginLeft", "scrollMarginRight", "scrollMarginTop", "scrollMarkerGroup",
    "scrollPadding", "scrollPaddingBlock", "scrollPaddingBlockEnd", "scrollPaddingBlockStart",
    "scrollPaddingBottom", "scrollPaddingInline", "scrollPaddingInlineEnd",
    "scrollPaddingInlineStart", "scrollPaddingLeft", "scrollPaddingRight", "scrollPaddingTop",
    "scrollSnapAlign", "scrollSnapStop", "scrollSnapType", "scrollTargetGroup",
    "scrollTimeline", "scrollTimelineAxis", "scrollTimelineName", "scrollbarColor",
    "scrollbarGutter", "scrollbarWidth", "shapeImageThreshold", "shapeMargin", "shapeOutside",
    "shapeRendering", "size", "sizeAdjust", "speak", "speakAs", "src", "stopColor",
    "stopOpacity", "stroke", "strokeDasharray", "strokeDashoffset", "strokeLinecap",
    "strokeLinejoin", "strokeMiterlimit", "strokeOpacity", "strokeWidth", "suffix", "symbols",
    "syntax", "system", "tabSize", "tableLayout", "textAlign", "textAlignLast", "textAnchor",
    "textAutospace", "textBox", "textBoxEdge", "textBoxTrim", "textCombineUpright",
    "textDecoration", "textDecorationColor", "textDecorationInset", "textDecorationLine",
    "textDecorationSkipInk", "textDecorationStyle", "textDecorationThickness", "textEmphasis",
    "textEmphasisColor", "textEmphasisPosition", "textEmphasisStyle", "textFit", "textIndent",
    "textJustify", "textOrientation", "textOverflow", "textRendering", "textShadow",
    "textSizeAdjust", "textSpacingTrim", "textTransform", "textUnderlineOffset",
    "textUnderlinePosition", "textWrap", "textWrapMode", "textWrapStyle", "timelineScope",
    "timelineTrigger", "timelineTriggerActivationRange", "timelineTriggerActivationRangeEnd",
    "timelineTriggerActivationRangeStart", "timelineTriggerActiveRange",
    "timelineTriggerActiveRangeEnd", "timelineTriggerActiveRangeStart", "timelineTriggerName",
    "timelineTriggerSource", "top", "touchAction", "transform", "transformBox",
    "transformOrigin", "transformStyle", "transition", "transitionBehavior", "transitionDelay",
    "transitionDuration", "transitionProperty", "transitionTimingFunction", "translate",
    "triggerScope", "types", "unicodeBidi", "unicodeRange", "userSelect", "vectorEffect",
    "verticalAlign", "viewTimeline", "viewTimelineAxis", "viewTimelineInset",
    "viewTimelineName", "viewTransitionClass", "viewTransitionGroup", "viewTransitionName",
    "viewTransitionScope", "visibility", "webkitAlignContent", "webkitAlignItems",
    "webkitAlignSelf", "webkitAnimation", "webkitAnimationDelay", "webkitAnimationDirection",
    "webkitAnimationDuration", "webkitAnimationFillMode", "webkitAnimationIterationCount",
    "webkitAnimationName", "webkitAnimationPlayState", "webkitAnimationTimingFunction",
    "webkitAppRegion", "webkitAppearance", "webkitBackfaceVisibility", "webkitBackgroundClip",
    "webkitBackgroundOrigin", "webkitBackgroundSize", "webkitBorderAfter",
    "webkitBorderAfterColor", "webkitBorderAfterStyle", "webkitBorderAfterWidth",
    "webkitBorderBefore", "webkitBorderBeforeColor", "webkitBorderBeforeStyle",
    "webkitBorderBeforeWidth", "webkitBorderBottomLeftRadius", "webkitBorderBottomRightRadius",
    "webkitBorderEnd", "webkitBorderEndColor", "webkitBorderEndStyle", "webkitBorderEndWidth",
    "webkitBorderHorizontalSpacing", "webkitBorderImage", "webkitBorderRadius",
    "webkitBorderStart", "webkitBorderStartColor", "webkitBorderStartStyle",
    "webkitBorderStartWidth", "webkitBorderTopLeftRadius", "webkitBorderTopRightRadius",
    "webkitBorderVerticalSpacing", "webkitBoxAlign", "webkitBoxDecorationBreak",
    "webkitBoxDirection", "webkitBoxFlex", "webkitBoxOrdinalGroup", "webkitBoxOrient",
    "webkitBoxPack", "webkitBoxReflect", "webkitBoxShadow", "webkitBoxSizing", "webkitClipPath",
    "webkitColumnBreakAfter", "webkitColumnBreakBefore", "webkitColumnBreakInside",
    "webkitColumnCount", "webkitColumnGap", "webkitColumnRule", "webkitColumnRuleColor",
    "webkitColumnRuleStyle", "webkitColumnRuleWidth", "webkitColumnSpan", "webkitColumnWidth",
    "webkitColumns", "webkitFilter", "webkitFlex", "webkitFlexBasis", "webkitFlexDirection",
    "webkitFlexFlow", "webkitFlexGrow", "webkitFlexShrink", "webkitFlexWrap",
    "webkitFontFeatureSettings", "webkitFontSmoothing", "webkitHyphenateCharacter",
    "webkitJustifyContent", "webkitLineBreak", "webkitLineClamp", "webkitLocale",
    "webkitLogicalHeight", "webkitLogicalWidth", "webkitMarginAfter", "webkitMarginBefore",
    "webkitMarginEnd", "webkitMarginStart", "webkitMask", "webkitMaskBoxImage",
    "webkitMaskBoxImageOutset", "webkitMaskBoxImageRepeat", "webkitMaskBoxImageSlice",
    "webkitMaskBoxImageSource", "webkitMaskBoxImageWidth", "webkitMaskClip",
    "webkitMaskComposite", "webkitMaskImage", "webkitMaskOrigin", "webkitMaskPosition",
    "webkitMaskPositionX", "webkitMaskPositionY", "webkitMaskRepeat", "webkitMaskSize",
    "webkitMaxLogicalHeight", "webkitMaxLogicalWidth", "webkitMinLogicalHeight",
    "webkitMinLogicalWidth", "webkitOpacity", "webkitOrder", "webkitPaddingAfter",
    "webkitPaddingBefore", "webkitPaddingEnd", "webkitPaddingStart", "webkitPerspective",
    "webkitPerspectiveOrigin", "webkitPerspectiveOriginX", "webkitPerspectiveOriginY",
    "webkitPrintColorAdjust", "webkitRtlOrdering", "webkitRubyPosition",
    "webkitShapeImageThreshold", "webkitShapeMargin", "webkitShapeOutside",
    "webkitTapHighlightColor", "webkitTextCombine", "webkitTextDecorationsInEffect",
    "webkitTextEmphasis", "webkitTextEmphasisColor", "webkitTextEmphasisPosition",
    "webkitTextEmphasisStyle", "webkitTextFillColor", "webkitTextOrientation",
    "webkitTextSecurity", "webkitTextSizeAdjust", "webkitTextStroke", "webkitTextStrokeColor",
    "webkitTextStrokeWidth", "webkitTransform", "webkitTransformOrigin",
    "webkitTransformOriginX", "webkitTransformOriginY", "webkitTransformOriginZ",
    "webkitTransformStyle", "webkitTransition", "webkitTransitionDelay",
    "webkitTransitionDuration", "webkitTransitionProperty", "webkitTransitionTimingFunction",
    "webkitUserDrag", "webkitUserModify", "webkitUserSelect", "webkitWritingMode", "whiteSpace",
    "whiteSpaceCollapse", "widows", "width", "willChange", "windowDrag", "wordBreak",
    "wordSpacing", "wordWrap", "writingMode", "x", "y", "zIndex", "zoom",
];

// ---------------------------------------------------------------------------
// Top-level installer
// ---------------------------------------------------------------------------

pub fn install_dom_patches_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };

    // 1. ce_attr
    let defs_map = v8::Map::new(scope);
    priv_set(scope, global, b"diting#g:ceDefsMap", defs_map.into());
    let defs_slot = alloc_patch_slot(scope, global, defs_map.into());
    if let Some(f) = make_native_fn(scope, cb_ce_capture, "ceCapture", 1, Some(defs_slot)) {
        priv_set(scope, global, b"diting#g:ceCapture", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_ce_attr_invoke, "ceAttrInvoke", 5, Some(defs_slot)) {
        priv_set(scope, global, b"diting#g:ceAttrInvoke", f.into());
    }

    // 2. foreign-doc tracker hook & nodelevel
    install_owner_docs_hook_and_nodelevel(scope, global, &h);

    // 3. htmlifaces
    let hik = istr(scope, b"_htmlInterface");
    if let Some(hi_fn) = global.get(scope, hik.into()).and_then(as_fn) {
        for &(name, tags) in HTML_IFACE_DEFS {
            let nk = v8::String::new(scope, name).unwrap();
            if global
                .get(scope, nk.into())
                .is_some_and(|v| v.is_function())
            {
                continue;
            }
            let tag_arr = v8::Array::new(scope, tags.len() as i32);
            for (i, &t) in tags.iter().enumerate() {
                tag_arr.set_index(scope, i as u32, v8::String::new(scope, t).unwrap().into());
            }
            if let Some(ctor) = hi_fn.call(scope, global.into(), &[nk.into(), tag_arr.into()]) {
                let _ = global.define_own_property(
                    scope,
                    nk.into(),
                    ctor,
                    PropertyAttribute::DONT_ENUM,
                );
            }
        }
    }
    let copy_own = |sc: &mut v8::PinScope<'_, '_>,
                    dst_name: &str,
                    src_proto: Local<v8::Object>,
                    props: &[&str]| {
        let Some((_, dst_proto)) = get_proto(sc, global, dst_name) else {
            return;
        };
        let Some(hh) = obj_helpers(sc, global) else {
            return;
        };
        for &m in props {
            let mk: Local<Name> = v8::String::new(sc, m).unwrap().into();
            if dst_proto.has_own_property(sc, mk).unwrap_or(false) {
                continue;
            }
            if let Some(d) = get_own_desc(sc, &hh, src_proto, mk) {
                let _ = hh.def.call(
                    sc,
                    hh.object.into(),
                    &[dst_proto.into(), mk.into(), d.into()],
                );
            }
        }
    };
    if let Some((_, btn_proto)) = get_proto(scope, global, "HTMLButtonElement") {
        let cv_props = [
            "willValidate",
            "validity",
            "validationMessage",
            "checkValidity",
            "reportValidity",
            "setCustomValidity",
        ];
        for dst in [
            "HTMLObjectElement",
            "HTMLOutputElement",
            "HTMLFieldSetElement",
        ] {
            copy_own(scope, dst, btn_proto, &cv_props);
        }
        copy_own(scope, "HTMLObjectElement", btn_proto, &["form"]);
        copy_own(scope, "HTMLOutputElement", btn_proto, &["form", "labels"]);
        copy_own(scope, "HTMLMeterElement", btn_proto, &["labels"]);
    }
    if let Some((_, a_proto)) = get_proto(scope, global, "HTMLAnchorElement") {
        copy_own(
            scope,
            "HTMLAreaElement",
            a_proto,
            &[
                "href", "protocol", "username", "password", "host", "hostname", "port", "pathname",
                "search", "hash", "origin",
            ],
        );
    }
    if let Some((_, obj_proto)) = get_proto(scope, global, "HTMLObjectElement") {
        let obj_tag: Local<v8::Value> = v8::String::new(scope, "HTMLObjectElement").unwrap().into();
        crate::webidl::svg::svg_values::svg_dacc(
            scope,
            obj_proto,
            "contentDocument",
            crate::webidl::html::htmlelem_iframe::cb_iframe_content_doc_get,
            None,
            Some(obj_tag),
        );
        crate::webidl::svg::svg_values::svg_dacc(
            scope,
            obj_proto,
            "contentWindow",
            crate::webidl::html::htmlelem_iframe::cb_iframe_content_win_get,
            None,
            Some(obj_tag),
        );
    }
    for (iface, attr) in [("HTMLEmbedElement", "src"), ("HTMLObjectElement", "data")] {
        if let Some((_, proto)) = get_proto(scope, global, iface) {
            let av = v8::String::new(scope, attr).unwrap();
            let gname = format!("get {attr}");
            let sname = format!("set {attr}");
            if let (Some(gf), Some(sf)) = (
                make_native_fn(scope, cb_reflect_url_get, &gname, 0, Some(av.into())),
                make_native_fn(scope, cb_reflect_url_set, &sname, 1, Some(av.into())),
            ) {
                let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
                desc.set_enumerable(true);
                desc.set_configurable(true);
                let _ = proto.define_property(scope, av.into(), &desc);
            }
        }
    }

    // 4. cssnames
    if let Some(cn) = priv_get_obj(scope, global, b"diting#g:cssNames") {
        let lk = istr(scope, b"list");
        let sk = istr(scope, b"set");
        let list_opt = cn.get(scope, lk.into()).and_then(as_arr);
        let set_opt = cn.get(scope, sk.into()).and_then(as_set);
        if let (Some(list), Some(set)) = (list_opt, set_opt) {
            let len_k = istr(scope, b"length");
            let _ = list.set(scope, len_k.into(), v8::Integer::new(scope, 0).into());
            for (i, &n) in CSS_157_NAMES.iter().enumerate() {
                let ns: Local<v8::Value> = v8::String::new(scope, n).unwrap().into();
                list.set_index(scope, i as u32, ns);
                let _ = set.add(scope, ns);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diting_runtime::vm::Vm;

    #[test]
    fn ce_attr_direct_o1_proto_lookup_and_writable_proto_fallback() {
        let mut vm = Vm::new();
        let _realm = crate::attach_realm_state(&mut vm);
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let defs_map = v8::Map::new(scope);
            priv_set(scope, global, b"diting#g:ceDefsMap", defs_map.into());

            let src = v8::String::new(
                scope,
                r#"
                globalThis.__calls = [];
                class FastEl {
                    static get observedAttributes() { return ['data-x', 'title']; }
                    attributeChangedCallback(name, oldVal, newVal, ns) {
                        globalThis.__calls.push([name, oldVal, newVal, ns]);
                    }
                }
                function DynEl() {}
                DynEl.prototype.attributeChangedCallback = function(name, oldVal, newVal, ns) {
                    globalThis.__calls.push(['dyn:' + name, oldVal, newVal, ns]);
                };
                DynEl.observedAttributes = ['role'];
                globalThis.__FastEl = FastEl;
                globalThis.__fastInst = new FastEl();
                globalThis.__DynEl = DynEl;
                "#,
            )
            .unwrap();
            let script = v8::Script::compile(scope, src, None).unwrap();
            script.run(scope).unwrap();

            let fast_cls = global
                .get(scope, istr(scope, b"__FastEl").into())
                .unwrap();
            let obs = ce_capture_direct(scope, global, fast_cls).unwrap();
            assert_eq!(obs, vec!["data-x".to_string(), "title".to_string()]);
            // ES6 class `prototype` is non-writable, so fast O(1) private slot is installed directly.
            let fast_proto = as_obj(fast_cls)
                .unwrap()
                .get(scope, istr(scope, b"prototype").into())
                .and_then(as_obj)
                .unwrap();
            assert!(priv_get_arr(scope, fast_proto, PRIV_CE_PROTO_ENTRY).is_some());

            let inst = global
                .get(scope, istr(scope, b"__fastInst").into())
                .and_then(as_obj)
                .unwrap();
            // Observed attr fires with exact args; empty ns becomes null.
            invoke_ce_attr_changed_direct(
                scope,
                Some(global),
                inst,
                "data-x",
                None,
                Some("42"),
                Some(""),
                true,
            );
            // Non-observed attr is skipped.
            invoke_ce_attr_changed_direct(
                scope,
                Some(global),
                inst,
                "id",
                None,
                Some("ignored"),
                None,
                true,
            );
            // Observed attr with non-empty ns preserves ns.
            invoke_ce_attr_changed_direct(
                scope,
                Some(global),
                inst,
                "title",
                Some("old"),
                Some("new"),
                Some("urn:test"),
                true,
            );

            // Writable-prototype function constructor replaced after capture falls back cleanly.
            let dyn_cls = global
                .get(scope, istr(scope, b"__DynEl").into())
                .unwrap();
            let dyn_obs = ce_capture_direct(scope, global, dyn_cls).unwrap();
            assert_eq!(dyn_obs, vec!["role".to_string()]);
            assert!(ANY_WRITABLE_CE_PROTO_EVER.load(Ordering::Relaxed));
            let swap_src = v8::String::new(
                scope,
                r#"
                const freshProto = {};
                globalThis.__DynEl.prototype = freshProto;
                globalThis.__dynInst = Object.create(freshProto);
                "#,
            )
            .unwrap();
            v8::Script::compile(scope, swap_src, None)
                .unwrap()
                .run(scope)
                .unwrap();
            let dyn_inst = global
                .get(scope, istr(scope, b"__dynInst").into())
                .and_then(as_obj)
                .unwrap();
            invoke_ce_attr_changed_direct(
                scope,
                Some(global),
                dyn_inst,
                "role",
                None,
                Some("button"),
                None,
                true,
            );

            let check_src = v8::String::new(scope, "JSON.stringify(globalThis.__calls)").unwrap();
            let json = v8::Script::compile(scope, check_src, None)
                .unwrap()
                .run(scope)
                .unwrap()
                .to_rust_string_lossy(scope);
            assert_eq!(
                json,
                r#"[["data-x",null,"42",null],["title","old","new","urn:test"],["dyn:role",null,"button",null]]"#
            );
        });
    }
}
