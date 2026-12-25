//! Native V8 `HTMLAllCollection` (`document.all`, HTML Living Standard §2.6.2.1).
//!
//! Backed by a real `v8::ObjectTemplate` marked undetectable via V8's own
//! `ObjectTemplate::MarkAsUndetectable()`, with native:
//! - Legacy caller (`document.all(nameOrIndex)` -> `SetCallAsFunctionHandler`),
//! - Indexed property interceptor (`document.all[i]`),
//! - Non-masking named property interceptor (`document.all.a`, `document.all[name]`),
//! - Direct `DomTree` traversal via `DirectDom` (never invoking user-overridable
//!   `document.getElementsByTagName` / `getElementById` / `getElementsByName`).
//!
//! Eliminates the snapshot-baked `%GetUndetectable()` / `--allow-natives-syntax`
//! hack that returned `null` for `document.all(name)` and `undefined` for
//! `document.all[name]` / `document.all[i]`.

use super::finalize_core::{get_own_desc, get_proto, is_configurable, obj_helpers, own_prop_names};
use super::finalize_window::{define_accessor, make_native_fn};
use crate::dom_direct::{is_html_all_named_tag, with_dom_tree_ref};
use crate::dom_wrapper::dom_node_nid;
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_fn, as_obj, istr, priv_call, priv_get, priv_get_arr, priv_get_obj, priv_set, webidl_cb,
};
use crate::webidl::dom::dom_wrap_sel::wrap_nid_fast;
use crate::webidl::dom::domcore_elem_query::{parser_map_idx, parser_script_filter};
use crate::webidl::fetch::blob_form::{call_method, get_prop};
use std::collections::HashSet;
use v8::{Local, MapFnTo, Name, PropertyAttribute};

const PRIV_DOC_ALL: &[u8] = b"diting#docAll";
const PRIV_ALL_DOC: &[u8] = b"diting#allDoc";
const PRIV_ALL_MEMBRANE: &[u8] = b"diting#allMemWorld";
const PRIV_DOC_ALL_ST: &[u8] = b"diting#s:doc_all_st";

unsafe extern "C" {
    #[cfg(not(target_env = "msvc"))]
    #[link_name = "_ZN2v814ObjectTemplate18MarkAsUndetectableEv"]
    fn v8_object_template_mark_as_undetectable(this: *const v8::ObjectTemplate);

    #[cfg(target_env = "msvc")]
    #[link_name = "?MarkAsUndetectable@ObjectTemplate@v8@@QEAAXXZ"]
    fn v8_object_template_mark_as_undetectable(this: *const v8::ObjectTemplate);
}

#[inline]
fn mark_template_undetectable(tmpl: Local<'_, v8::ObjectTemplate>) {
    // SAFETY: In rusty_v8 (`support.h::ptr_to_local`), `&*tmpl` is the exact
    // `v8::ObjectTemplate*` handle slot expected by `v8::ObjectTemplate::MarkAsUndetectable()`.
    unsafe {
        v8_object_template_mark_as_undetectable(&*tmpl);
    }
}

fn wrap_if_all_membrane<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    holder: Local<'_, v8::Object>,
    val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(pair) = priv_get_arr(scope, holder, PRIV_ALL_MEMBRANE) {
        return crate::webidl::core::world_membrane::wrap_for_world_pair_arr(
            scope, global, pair, val,
        );
    }
    val
}

/// Allocate a real native undetectable `HTMLAllCollection` instance bound to
/// `(owner_doc, real_all, [ms, w])` so CDP isolated worlds preserve V8's
/// `[[IsHTMLDDA]]` (`typeof document.all === "undefined"`, `Boolean(all) === false`,
/// callable `document.all(name)`) while membrane-wrapping every returned node
/// and isolating own expandos.
pub(crate) fn make_html_all_membrane_instance<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Value>,
    owner_doc: Local<'_, v8::Object>,
    real_all: Local<'_, v8::Object>,
    world_pair: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    let call_data = v8::Array::new_with_elements(scope, &[owner_doc.into(), world_pair.into()]);
    let obj = make_html_all_instance_inner(scope, proto, Some(owner_doc), Some(call_data.into()))?;
    priv_set(scope, obj, PRIV_ALL_MEMBRANE, world_pair.into());
    crate::webidl::core::dispatch::mark_membrane_object_backing(scope, obj, real_all);
    Some(obj)
}

fn parse_array_index_prop_name(s: &str) -> Option<u32> {
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    s.parse::<u32>().ok().filter(|&n| n < u32::MAX)
}

fn all_doc_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(o) = as_obj(this) {
        if let Some(doc) = priv_get_obj(scope, o, PRIV_ALL_DOC) {
            return Some(doc);
        }
    }
    let dk = istr(scope, b"document");
    as_obj(global.get(scope, dk.into())?)
}

enum DocAllSource {
    /// Main or child document backed directly by `DomTree` (either a Document
    /// node or an iframe/DOMParser `_root` Element node).
    TreeRoot(i32),
    /// Detached/empty iframe document whose `_root` is `null` (0 elements).
    Empty,
    /// Pure JS-only foreign mock document with no `DomTree` backing.
    Foreign,
}

fn direct_doc_source(scope: &mut v8::PinScope<'_, '_>, doc: Local<'_, v8::Object>) -> DocAllSource {
    if let Some(root_v) = get_prop(scope, doc, "_root").filter(|v| !v.is_undefined()) {
        if root_v.is_null() {
            return DocAllSource::Empty;
        }
        if let Some(root_obj) = as_obj(root_v) {
            if let Some(nid) = dom_node_nid(scope, root_obj).filter(|&n| n >= 0) {
                return DocAllSource::TreeRoot(nid);
            }
        }
        return DocAllSource::Foreign;
    }
    match dom_node_nid(scope, doc).filter(|&n| n >= 0) {
        Some(nid) => DocAllSource::TreeRoot(nid),
        None => DocAllSource::Foreign,
    }
}

fn filter_nids_by_parser_ceiling(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nids: Vec<i32>,
) -> Vec<i32> {
    let Some((ceil, map_v)) = parser_script_filter(scope, global) else {
        return nids;
    };
    nids.into_iter()
        .filter(|&nid| {
            let k: Local<v8::Value> = v8::Integer::new(scope, nid).into();
            !parser_map_idx(scope, map_v, k).is_some_and(|i| i > ceil)
        })
        .collect()
}

fn fallback_all_elements<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let gk = istr(scope, b"getElementsByTagName");
    let gfn = as_fn(doc.get(scope, gk.into())?)?;
    let star = istr(scope, b"*");
    let res = gfn.call(scope, doc.into(), &[star.into()])?;
    as_obj(res)
}

fn doc_all_count(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> u32 {
    match direct_doc_source(scope, doc) {
        DocAllSource::Empty => return 0,
        DocAllSource::TreeRoot(root_nid) => {
            if parser_script_filter(scope, global).is_some() {
                if let Some(nids) = with_dom_tree_ref(scope, |d| d.all_element_nids(root_nid)) {
                    return filter_nids_by_parser_ceiling(scope, global, nids).len() as u32;
                }
            } else if let Some(n) = with_dom_tree_ref(scope, |d| d.all_element_count(root_nid)) {
                return n;
            }
        }
        DocAllSource::Foreign => {}
    }
    if let Some(list) = fallback_all_elements(scope, doc) {
        let lk = istr(scope, b"length");
        if let Some(v) = list
            .get(scope, lk.into())
            .and_then(|v| v.uint32_value(scope))
        {
            return v;
        }
    }
    0
}

fn doc_all_at<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    idx: u32,
) -> Option<Local<'s, v8::Value>> {
    match direct_doc_source(scope, doc) {
        DocAllSource::Empty => return None,
        DocAllSource::TreeRoot(root_nid) => {
            let hit_nid = if parser_script_filter(scope, global).is_some() {
                let nids = with_dom_tree_ref(scope, |d| d.all_element_nids(root_nid))?;
                let filtered = filter_nids_by_parser_ceiling(scope, global, nids);
                filtered.get(idx as usize).copied()
            } else {
                with_dom_tree_ref(scope, |d| d.all_element_at(root_nid, idx)).flatten()
            };
            return hit_nid
                .map(|nid| wrap_nid_fast(scope, global, nid))
                .filter(|v| !v.is_null_or_undefined());
        }
        DocAllSource::Foreign => {}
    }
    let list = fallback_all_elements(scope, doc)?;
    let v = list.get_index(scope, idx)?;
    (!v.is_undefined()).then_some(v)
}

fn wrap_named_result<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    items: Vec<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    match items.len() {
        0 => None,
        1 => Some(items[0]),
        _ => {
            let arr = v8::Array::new(scope, items.len() as i32);
            for (i, v) in items.into_iter().enumerate() {
                arr.set_index(scope, i as u32, v);
            }
            priv_call(scope, global, b"diting#g:mkCollection", &[arr.into()])
        }
    }
}

fn doc_all_named<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    want: &str,
) -> Option<Local<'s, v8::Value>> {
    if want.is_empty() {
        return None;
    }
    match direct_doc_source(scope, doc) {
        DocAllSource::Empty => return None,
        DocAllSource::TreeRoot(root_nid) => {
            let raw_nids = with_dom_tree_ref(scope, |d| d.all_named_nids(root_nid, want))?;
            let nids = filter_nids_by_parser_ceiling(scope, global, raw_nids);
            let mut items = Vec::with_capacity(nids.len());
            for nid in nids {
                let w = wrap_nid_fast(scope, global, nid);
                if !w.is_null_or_undefined() {
                    items.push(w);
                }
            }
            return wrap_named_result(scope, global, items);
        }
        DocAllSource::Foreign => {}
    }
    // Foreign JS-backed document fallback (DOMParser / detached _root).
    let list = fallback_all_elements(scope, doc)?;
    let lk = istr(scope, b"length");
    let len = list
        .get(scope, lk.into())
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let idk = istr(scope, b"id");
    let nmk = istr(scope, b"name");
    let mut items = Vec::new();
    for i in 0..len {
        let Some(el_v) = list.get_index(scope, i) else {
            continue;
        };
        let Some(el) = as_obj(el_v) else {
            continue;
        };
        let id_hit = call_method(scope, el, "getAttribute", &[idk.into()])
            .filter(|v| v.is_string())
            .is_some_and(|v| v.to_rust_string_lossy(scope) == want);
        let name_hit = if id_hit {
            false
        } else {
            let local = get_prop(scope, el, "localName")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let is_html = get_prop(scope, el, "namespaceURI")
                .filter(|v| v.is_string())
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml");
            is_html
                && is_html_all_named_tag(&local)
                && call_method(scope, el, "getAttribute", &[nmk.into()])
                    .filter(|v| v.is_string())
                    .is_some_and(|v| v.to_rust_string_lossy(scope) == want)
        };
        if id_hit || name_hit {
            items.push(el_v);
        }
    }
    wrap_named_result(scope, global, items)
}

fn doc_all_supported_names(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) -> Vec<String> {
    match direct_doc_source(scope, doc) {
        DocAllSource::Empty => return Vec::new(),
        DocAllSource::TreeRoot(root_nid) => {
            if parser_script_filter(scope, global).is_none() {
                if let Some(names) = with_dom_tree_ref(scope, |d| d.all_supported_names(root_nid)) {
                    return names;
                }
            }
        }
        DocAllSource::Foreign => {}
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let len = doc_all_count(scope, global, doc);
    let idk = istr(scope, b"id");
    let nmk = istr(scope, b"name");
    for i in 0..len {
        let Some(el) = doc_all_at(scope, global, doc, i).and_then(as_obj) else {
            continue;
        };
        if let Some(id) = call_method(scope, el, "getAttribute", &[idk.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty())
        {
            if seen.insert(id.clone()) {
                out.push(id);
            }
        }
        let local = get_prop(scope, el, "localName")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let is_html = get_prop(scope, el, "namespaceURI")
            .filter(|v| v.is_string())
            .is_some_and(|v| v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml");
        if is_html && is_html_all_named_tag(&local) {
            if let Some(nm) = call_method(scope, el, "getAttribute", &[nmk.into()])
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
            {
                if seen.insert(nm.clone()) {
                    out.push(nm);
                }
            }
        }
    }
    out
}

fn eval_all_item<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    arg0: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    if arg0.is_undefined() {
        return None;
    }
    let name_s = arg0.to_string(scope)?;
    let s = name_s.to_rust_string_lossy(scope);
    if let Some(idx) = parse_array_index_prop_name(&s) {
        return doc_all_at(scope, global, doc, idx);
    }
    doc_all_named(scope, global, doc, &s)
}

fn all_call_cb(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<v8::Value>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, args, mut rv| {
        if args.length() < 1 || args.get(0).is_undefined() {
            rv.set_null();
            return;
        }
        let holder = args.this();
        let data = args.data();
        let arg0 = args.get(0);
        // Membrane-wrapped `document.all` passes `[owner_doc, world_pair]` in `data`.
        let (doc_data, mem_pair): (Option<Local<v8::Object>>, Option<Local<v8::Array>>) =
            if let Ok(arr) = Local::<v8::Array>::try_from(data) {
                let d = arr.get_index(scope, 0).and_then(as_obj);
                let p = arr
                    .get_index(scope, 1)
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok());
                (d, p)
            } else {
                (as_obj(data), None)
            };
        let realm_anchor = doc_data.unwrap_or(holder);
        let hit = with_all_holder_realm(scope, realm_anchor, |rscope, global| {
            let doc = doc_data.or_else(|| {
                let dk = istr(rscope, b"document");
                global.get(rscope, dk.into()).and_then(as_obj)
            });
            if let Some(doc) = doc {
                if let Some(hit) = eval_all_item(rscope, global, doc, arg0) {
                    let out = if let Some(pair) = mem_pair {
                        crate::webidl::core::world_membrane::wrap_for_world_pair_arr(
                            rscope, global, pair, hit,
                        )
                    } else {
                        hit
                    };
                    rv.set(out);
                    return true;
                }
            }
            false
        });
        if hit {
            return;
        }
        rv.set_null();
    });
}

#[inline]
fn with_all_holder_realm<R>(
    scope: &mut v8::PinScope<'_, '_>,
    holder: Local<'_, v8::Object>,
    f: impl for<'s> FnOnce(&mut v8::PinScope<'s, '_>, Local<'s, v8::Object>) -> R,
) -> R {
    let cur_ctx = scope.get_current_context();
    if let Some(owner_ctx) = holder.get_creation_context(scope) {
        if owner_ctx != cur_ctx {
            let cscope = &mut v8::ContextScope::new(scope, owner_ctx);
            let global = owner_ctx.global(cscope);
            return f(cscope, global);
        }
    }
    let global = cur_ctx.global(scope);
    f(scope, global)
}

fn all_idx_getter(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        with_all_holder_realm(scope, holder, |rscope, global| {
            let Some(doc) = all_doc_of(rscope, global, holder.into()) else {
                return v8::Intercepted::kNo;
            };
            if let Some(hit) = doc_all_at(rscope, global, doc, index) {
                rv.set(wrap_if_all_membrane(rscope, global, holder, hit));
                return v8::Intercepted::kYes;
            }
            v8::Intercepted::kNo
        })
    })
}

fn all_idx_query(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        with_all_holder_realm(scope, holder, |rscope, global| {
            let Some(doc) = all_doc_of(rscope, global, holder.into()) else {
                return v8::Intercepted::kNo;
            };
            if index < doc_all_count(rscope, global, doc) {
                // PropertyAttribute::READ_ONLY (writable=false, enumerable=true, configurable=true).
                rv.set_int32(1);
                return v8::Intercepted::kYes;
            }
            v8::Intercepted::kNo
        })
    })
}

fn all_idx_enumerator(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Array>,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let holder = args.holder();
        let len = with_all_holder_realm(scope, holder, |rscope, global| {
            all_doc_of(rscope, global, holder.into()).map(|doc| doc_all_count(rscope, global, doc))
        });
        let Some(len) = len else {
            return;
        };
        let out = v8::Array::new(scope, len as i32);
        for i in 0..len {
            let iv = v8::Integer::new_from_unsigned(scope, i);
            out.set_index(scope, i, iv.into());
        }
        rv.set(out);
    });
}

fn all_named_getter(
    scope: &mut v8::PinScope<'_, '_>,
    key: Local<'_, v8::Name>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let s = key.to_rust_string_lossy(scope);
        if s.is_empty() {
            return v8::Intercepted::kNo;
        }
        let holder = args.holder();
        with_all_holder_realm(scope, holder, |rscope, global| {
            let Some(doc) = all_doc_of(rscope, global, holder.into()) else {
                return v8::Intercepted::kNo;
            };
            if let Some(hit) = doc_all_named(rscope, global, doc, &s) {
                rv.set(wrap_if_all_membrane(rscope, global, holder, hit));
                return v8::Intercepted::kYes;
            }
            v8::Intercepted::kNo
        })
    })
}

fn all_named_query(
    scope: &mut v8::PinScope<'_, '_>,
    key: Local<'_, v8::Name>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let s = key.to_rust_string_lossy(scope);
        if s.is_empty() {
            return v8::Intercepted::kNo;
        }
        let holder = args.holder();
        with_all_holder_realm(scope, holder, |rscope, global| {
            let Some(doc) = all_doc_of(rscope, global, holder.into()) else {
                return v8::Intercepted::kNo;
            };
            let exists = match direct_doc_source(rscope, doc) {
                DocAllSource::Empty => false,
                DocAllSource::TreeRoot(root_nid) => {
                    let raw = with_dom_tree_ref(rscope, |d| d.all_named_nids(root_nid, &s))
                        .unwrap_or_default();
                    !filter_nids_by_parser_ceiling(rscope, global, raw).is_empty()
                }
                DocAllSource::Foreign => doc_all_named(rscope, global, doc, &s).is_some(),
            };
            if exists {
                // LegacyUnenumerableNamedProperties: READ_ONLY (1) | DONT_ENUM (2) = 3.
                rv.set_int32(3);
                return v8::Intercepted::kYes;
            }
            v8::Intercepted::kNo
        })
    })
}

fn all_named_enumerator(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Array>,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let holder = args.holder();
        let names = with_all_holder_realm(scope, holder, |rscope, global| {
            all_doc_of(rscope, global, holder.into())
                .map(|doc| doc_all_supported_names(rscope, global, doc))
        });
        let Some(names) = names else {
            return;
        };
        let out = v8::Array::new(scope, names.len() as i32);
        for (i, n) in names.into_iter().enumerate() {
            if let Some(ns) = v8::String::new(scope, &n) {
                out.set_index(scope, i as u32, ns.into());
            }
        }
        rv.set(out);
    });
}

pub(crate) fn html_all_external_refs() -> Vec<v8::ExternalReference> {
    vec![
        v8::ExternalReference {
            function: all_call_cb.map_fn_to(),
        },
        v8::ExternalReference {
            indexed_getter: all_idx_getter.map_fn_to(),
        },
        v8::ExternalReference {
            indexed_query: all_idx_query.map_fn_to(),
        },
        v8::ExternalReference {
            enumerator: all_idx_enumerator.map_fn_to(),
        },
        v8::ExternalReference {
            named_getter: all_named_getter.map_fn_to(),
        },
        v8::ExternalReference {
            named_query: all_named_query.map_fn_to(),
        },
        v8::ExternalReference {
            enumerator: all_named_enumerator.map_fn_to(),
        },
    ]
}

fn make_html_all_instance_inner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Value>,
    owner_doc: Option<Local<'_, v8::Object>>,
    call_data: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Object>> {
    let tmpl = v8::ObjectTemplate::new(scope);
    mark_template_undetectable(tmpl);
    tmpl.set_call_as_function_handler(all_call_cb, call_data);
    tmpl.set_indexed_property_handler(
        v8::IndexedPropertyHandlerConfiguration::new()
            .getter(all_idx_getter)
            .query(all_idx_query)
            .enumerator(all_idx_enumerator),
    );
    tmpl.set_named_property_handler(
        v8::NamedPropertyHandlerConfiguration::new()
            .getter(all_named_getter)
            .query(all_named_query)
            .enumerator(all_named_enumerator)
            .flags(
                v8::PropertyHandlerFlags::NON_MASKING
                    | v8::PropertyHandlerFlags::ONLY_INTERCEPT_STRINGS,
            ),
    );
    let obj = tmpl.new_instance(scope)?;
    let _ = obj.set_prototype(scope, proto);
    if let Some(doc) = owner_doc {
        priv_set(scope, obj, PRIV_ALL_DOC, doc.into());
    }
    Some(obj)
}

fn make_html_all_instance<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<'_, v8::Value>,
    owner_doc: Option<Local<'_, v8::Object>>,
) -> Option<Local<'s, v8::Object>> {
    make_html_all_instance_inner(scope, proto, owner_doc, owner_doc.map(Into::into))
}

webidl_cb!(pub(crate) fn cb_doc_all_get(scope, global, args, mut rv) -> Option<()> {
    let st = priv_get_arr(scope, global, PRIV_DOC_ALL_ST)?;
    let this = args.this();
    let dk = istr(scope, b"document");
    if global
        .get(scope, dk.into())
        .is_some_and(|d| d.strict_equals(this.into()))
    {
        rv_opt(&mut rv, st.get_index(scope, 0));
        return None;
    }
    if let Some(cached) = priv_get(scope, this, PRIV_DOC_ALL).filter(|v| !v.is_undefined()) {
        rv.set(cached);
        return None;
    }
    if let Some(proto) = st.get_index(scope, 1) {
        if let Some(new_all) = make_html_all_instance(scope, proto, Some(this)) {
            priv_set(scope, this, PRIV_DOC_ALL, new_all.into());
            rv.set(new_all.into());
            return None;
        }
    }
    rv_opt(&mut rv, st.get_index(scope, 0));
});

webidl_cb!(pub(crate) fn cb_all_length_get(scope, global, args, mut rv) {
    if let Some(doc) = all_doc_of(scope, global, args.this().into()) {
        rv.set_uint32(doc_all_count(scope, global, doc));
        return;
    }
    rv.set_int32(0);
});

webidl_cb!(pub(crate) fn cb_all_item(scope, args, mut rv) -> Option<()> {
    if args.length() < 1 || args.get(0).is_undefined() {
        rv.set_null();
        return None;
    }
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if let Some(doc) = all_doc_of(scope, global, this.into()) {
        if let Some(hit) = eval_all_item(scope, global, doc, args.get(0)) {
            rv.set(wrap_if_all_membrane(scope, global, this, hit));
            return None;
        }
    }
    rv.set_null();
});

webidl_cb!(pub(crate) fn cb_all_named_item(scope, args, mut rv) -> Option<()> {
    if args.length() < 1 {
        crate::webidl::core::convert::fail(
            scope,
            "1 argument required, but only 0 present.",
            Some("Failed to execute 'namedItem' on 'HTMLAllCollection'"),
        );
        return None;
    }
    let n_str = args.get(0).to_string(scope)?;
    let want = n_str.to_rust_string_lossy(scope);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if let Some(doc) = all_doc_of(scope, global, this.into()) {
        if let Some(hit) = doc_all_named(scope, global, doc, &want) {
            rv.set(wrap_if_all_membrane(scope, global, this, hit));
            return None;
        }
    }
    rv.set_null();
});

webidl_cb!(pub(crate) fn cb_install_all(scope, global, _args) -> Option<()> {
    let h = obj_helpers(scope, global)?;
    let (_, p) = get_proto(scope, global, "HTMLAllCollection")?;
    let u_obj = make_html_all_instance(scope, p.into(), None)?;
    let st = v8::Array::new(scope, 2);
    st.set_index(scope, 0, u_obj.into());
    st.set_index(scope, 1, p.into());
    priv_set(scope, global, PRIV_DOC_ALL_ST, st.into());

    if let Some(lg) = make_native_fn(scope, cb_all_length_get, "get length", 0, None) {
        let lk: Local<Name> = istr(scope, b"length").into();
        define_accessor(scope, &h, p, lk, Some(lg), None, true, true);
    }
    if let Some(item_fn) = make_native_fn(scope, cb_all_item, "item", 0, None) {
        let ik: Local<Name> = istr(scope, b"item").into();
        let _ = p.define_own_property(scope, ik, item_fn.into(), PropertyAttribute::NONE);
    }
    if let Some(ni_fn) = make_native_fn(scope, cb_all_named_item, "namedItem", 1, None) {
        let nk: Local<Name> = istr(scope, b"namedItem").into();
        let _ = p.define_own_property(scope, nk, ni_fn.into(), PropertyAttribute::NONE);
    }

    // constructor last.
    let ck: Local<Name> = istr(scope, b"constructor").into();
    if let Some(cd) = get_own_desc(scope, &h, p, ck) {
        if is_configurable(scope, cd) {
            v8::tc_scope!(let tc, scope);
            let _ = p.delete(tc, ck.into());
            let _ = h
                .def
                .call(tc, h.object.into(), &[p.into(), ck.into(), cd.into()]);
        }
    }

    if let Some((_, doc_p)) = get_proto(scope, global, "Document") {
        if let Some(ag) = make_native_fn(scope, cb_doc_all_get, "get all", 0, None) {
            let ak: Local<Name> = istr(scope, b"all").into();
            define_accessor(scope, &h, doc_p, ak, Some(ag), None, true, true);
            let nm = own_prop_names(scope, &h, doc_p);
            if let Some(si) = nm.iter().position(|n| n == "scrollingElement") {
                for n in &nm[si..] {
                    if n == "all" {
                        continue;
                    }
                    let tk: Local<Name> = v8::String::new(scope, n).unwrap().into();
                    if let Some(td) = get_own_desc(scope, &h, doc_p, tk) {
                        if is_configurable(scope, td) {
                            v8::tc_scope!(let tc, scope);
                            let _ = doc_p.delete(tc, tk.into());
                            let _ = h.def.call(
                                tc,
                                h.object.into(),
                                &[doc_p.into(), tk.into(), td.into()],
                            );
                        }
                    }
                }
            }
        }
    }
});
