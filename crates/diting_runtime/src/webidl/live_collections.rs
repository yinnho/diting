//! Live `NodeList` (`Node.childNodes`) and live `HTMLCollection`
//! (`ParentNode.children`, `getElementsByTagName`, `getElementsByTagNameNS`,
//! `getElementsByClassName`) backing helpers.

use v8::Local;

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::domcore_node_d2::{nid_val, ops_obj, wrap_elem, wrap_node};
use super::finalize_window::{make_native_fn, RawCb};
use super::value_families::object_create;
use crate::dom_host::with_dom_host_ref;
use crate::dom_wrapper::{
    cached_live_nl_alloc, dom_node_nid_and_brand, store_live_nl_alloc, wrapper_get_fast,
    DOM_BRAND_DOCUMENT,
};

/// Disjoint internal-field magic tag for native V8 `NodeList` instances
/// (4 internal fields: `[owner, NL_BRAND_MAGIC | kind, name, cache_arr]`).
const NL_BRAND_MAGIC: i32 = 0x2B00_0000;
const NL_BRAND_MAGIC_MASK: i32 = 0x3F00_0000;
const NL_KIND_CHILD_NODES: i32 = 0;
const NL_KIND_LABELS: i32 = 1;
const NL_KIND_BY_NAME: i32 = 2;

pub(crate) fn live_collections_external_refs() -> [RawCb; 7] {
    [
        cb_nl_proxy_get,
        cb_nl_proxy_has,
        cb_nl_proxy_ownkeys,
        cb_nl_proxy_gopd,
        cb_nl_proxy_set,
        cb_nl_proxy_defprop,
        cb_nl_proxy_delprop,
    ]
}

use super::v8_util::{
    as_arr, as_obj, priv_key, prop_arr, prop_i32, prop_obj, prop_str, prop_str_lossy, set_prop_str,
    webidl_cb,
};

use super::v8_util::parse_array_index;

pub(crate) fn is_html_document(scope: &mut v8::PinScope<'_, '_>, doc: Local<v8::Object>) -> bool {
    // DOM §4.5: only XML-typed documents (`text/xml`, `application/xml`,
    // `application/xhtml+xml`, `image/svg+xml`, any `+xml`) are non-HTML; a
    // `text/plain` navigation document is still an HTML document.
    let ct = get_prop(scope, doc, "_contentType")
        .filter(|v| v.is_string())
        .or_else(|| get_prop(scope, doc, "contentType").filter(|v| v.is_string()));
    match ct {
        Some(ct) => {
            let ct = ct.to_rust_string_lossy(scope).to_ascii_lowercase();
            !(ct == "text/xml" || ct == "application/xml" || ct.ends_with("+xml"))
        }
        None => true,
    }
}

fn owner_node_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if prop_i32(scope, owner, "nodeType") == Some(9) {
        return Some(owner);
    }
    prop_obj(scope, owner, "ownerDocument").or_else(|| prop_obj(scope, global, "document"))
}

/// Live children of any Node (DomTree-backed via `_nid`, or detached JS-backed).
pub(crate) fn live_children_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Value>> {
    let mut out = Vec::new();
    let (nid_i_opt, is_doc) = match dom_node_nid_and_brand(scope, owner) {
        Some((n, b)) => ((n >= 0).then_some(n), (b & DOM_BRAND_DOCUMENT) != 0),
        None => {
            let nid = nid_val(scope, owner);
            let is_d = prop_i32(scope, owner, "nodeType") == Some(9);
            (
                nid.is_number()
                    .then(|| nid.int32_value(scope))
                    .flatten()
                    .filter(|&n| n >= 0),
                is_d,
            )
        }
    };
    let has_js_root = is_doc && get_prop(scope, owner, "_root").is_some_and(|v| !v.is_undefined());
    if let Some(nid_i) = nid_i_opt.filter(|_| !has_js_root) {
        if let Some(ids) = with_dom_host_ref(scope, |h| h.child_nids(nid_i)) {
            out.reserve(ids.len());
            for cid in ids {
                if cid < 0 {
                    continue;
                }
                if let Some(hit) = wrapper_get_fast(scope, cid) {
                    out.push(hit.into());
                } else {
                    let id_v: Local<v8::Value> = v8::Integer::new(scope, cid).into();
                    let w = wrap_node(scope, global, id_v);
                    if w.boolean_value(scope) {
                        out.push(w);
                    }
                }
            }
            return out;
        }
        let nid_v: Local<v8::Value> = v8::Integer::new(scope, nid_i).into();
        if let Some(ids) = ops_obj(scope, global)
            .and_then(|ops| call_method(scope, ops, "op_child_nodes", &[nid_v]))
            .and_then(as_arr)
        {
            for i in 0..ids.length() {
                if let Some(id_v) = ids.get_index(scope, i) {
                    let w = wrap_node(scope, global, id_v);
                    if w.boolean_value(scope) {
                        out.push(w);
                    }
                }
            }
        }
        return out;
    }
    // Detached/JS-backed Document or Node (e.g. DOMParser document without _nid)
    if let Some(arr) = prop_arr(scope, owner, "_children") {
        for i in 0..arr.length() {
            if let Some(v) = arr.get_index(scope, i) {
                if !v.is_null_or_undefined() {
                    out.push(v);
                }
            }
        }
        return out;
    }
    if is_doc {
        if let Some(dt) = get_prop(scope, owner, "doctype").filter(|v| v.is_object()) {
            out.push(dt);
        }
        if let Some(de) = get_prop(scope, owner, "documentElement").filter(|v| v.is_object()) {
            out.push(de);
        }
    }
    out
}

fn nl_owner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pk = priv_key(scope, "diting#nl-owner");
    obj.get_private(scope, pk).and_then(as_obj)
}

fn nl_is_labels(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> bool {
    let kk = priv_key(scope, "diting#nl-kind");
    obj.get_private(scope, kk).is_some_and(|v| v.is_true())
}

fn nl_by_name(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>) -> Option<String> {
    let nk = priv_key(scope, "diting#nl-name");
    obj.get_private(scope, nk)
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
}

fn is_html_ns(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let raw = super::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
    get_prop(scope, raw, "namespaceURI")
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml")
}

fn live_nl_items<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Value>> {
    if let Some(want_name) = nl_by_name(scope, target) {
        let elems = collect_descendant_elements_sel(scope, global, owner, "[name]");
        let nk = v8_str(scope, "name");
        let mut out = Vec::new();
        for el in elems {
            if scope.is_execution_terminating() {
                return Vec::new();
            }
            if !is_html_ns(scope, el) {
                continue;
            }
            let matched = call_method(scope, el, "getAttribute", &[nk.into()])
                .filter(|v| v.is_string())
                .is_some_and(|v| v.to_rust_string_lossy(scope) == want_name);
            if matched {
                out.push(el.into());
            }
        }
        return out;
    }
    if nl_is_labels(scope, target) {
        super::html_controls_d1n::compute_ctrl_labels(scope, global, owner)
    } else {
        live_children_of(scope, global, owner)
    }
}

/// Combined mutation stamp `(dom_tree_epoch, js_mutation_epoch, parser_ceiling)`
/// for caching DomTree-backed live collections safely across O(N) iteration.
/// Returns `None` when the DomTree epoch op is unavailable (so caching degrades
/// safely to live recomputation).
pub(crate) fn live_cache_stamp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(f64, f64, i32)> {
    let dom_ep = if let Some(ep) = with_dom_host_ref(scope, |h| h.dom_mutation_epoch()) {
        ep as f64
    } else {
        let ops = ops_obj(scope, global)?;
        call_method(scope, ops, "op_dom_mutation_epoch", &[])
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())?
    };
    let js_ep = super::bootstrap_d2::current_mutation_epoch(scope, global);
    let ceil = prop_i32(scope, global, "__parserScriptCeiling").unwrap_or(-1);
    Some((dom_ep, js_ep, ceil))
}

pub(crate) fn read_cached_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    holder: Local<'_, v8::Object>,
    stamp: (f64, f64, i32),
) -> Option<Local<'s, v8::Array>> {
    let kd = priv_key(scope, "diting#lc-dom-ep");
    let kj = priv_key(scope, "diting#lc-js-ep");
    let kc = priv_key(scope, "diting#lc-ceil");
    let ka = priv_key(scope, "diting#lc-arr");
    let d = holder.get_private(scope, kd)?.number_value(scope)?;
    let j = holder.get_private(scope, kj)?.number_value(scope)?;
    let c = holder.get_private(scope, kc)?.int32_value(scope)?;
    if d == stamp.0 && j == stamp.1 && c == stamp.2 {
        holder.get_private(scope, ka).and_then(as_arr)
    } else {
        None
    }
}

pub(crate) fn store_cached_array(
    scope: &mut v8::PinScope<'_, '_>,
    holder: Local<'_, v8::Object>,
    stamp: (f64, f64, i32),
    arr: Local<'_, v8::Array>,
) {
    let kd = priv_key(scope, "diting#lc-dom-ep");
    let kj = priv_key(scope, "diting#lc-js-ep");
    let kc = priv_key(scope, "diting#lc-ceil");
    let ka = priv_key(scope, "diting#lc-arr");
    let vd = v8::Number::new(scope, stamp.0);
    let vj = v8::Number::new(scope, stamp.1);
    let vc = v8::Integer::new(scope, stamp.2);
    holder.set_private(scope, kd, vd.into());
    holder.set_private(scope, kj, vj.into());
    holder.set_private(scope, kc, vc.into());
    holder.set_private(scope, ka, arr.into());
}

fn live_nl_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    let can_cache = !nl_is_labels(scope, target) && nid_val(scope, owner).is_number();
    let stamp = if can_cache {
        live_cache_stamp(scope, global)
    } else {
        None
    };
    if let Some(st) = stamp {
        if let Some(arr) = read_cached_array(scope, target, st) {
            return arr;
        }
    }
    let items = live_nl_items(scope, global, target, owner);
    let arr = v8::Array::new(scope, items.len() as i32);
    for (i, v) in items.into_iter().enumerate() {
        arr.set_index(scope, i as u32, v);
    }
    if let Some(st) = stamp {
        store_cached_array(scope, target, st, arr);
    }
    arr
}

#[inline]
fn native_nl_parts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, i32)> {
    if obj.internal_field_count() != 4 {
        return None;
    }
    let raw_b = obj.get_internal_field(scope, 1)?;
    let val_b: Local<v8::Value> = raw_b.try_into().ok()?;
    if !val_b.is_int32() {
        return None;
    }
    let b = val_b.int32_value(scope)?;
    if (b & NL_BRAND_MAGIC_MASK) != NL_BRAND_MAGIC {
        return None;
    }
    let raw_o = obj.get_internal_field(scope, 0)?;
    let val_o: Local<v8::Value> = raw_o.try_into().ok()?;
    let owner = Local::<v8::Object>::try_from(val_o).ok()?;
    Some((owner, b & !NL_BRAND_MAGIC_MASK))
}

#[inline]
fn native_nl_read_cache<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    holder: Local<'_, v8::Object>,
    stamp: (f64, f64, i32),
) -> Option<Local<'s, v8::Array>> {
    let raw = holder.get_internal_field(scope, 3)?;
    let val: Local<v8::Value> = raw.try_into().ok()?;
    let cache = Local::<v8::Array>::try_from(val).ok()?;
    let d = cache.get_index(scope, 0)?.number_value(scope)?;
    let j = cache.get_index(scope, 1)?.number_value(scope)?;
    let c = cache.get_index(scope, 2)?.int32_value(scope)?;
    if d == stamp.0 && j == stamp.1 && c == stamp.2 {
        cache.get_index(scope, 3).and_then(as_arr)
    } else {
        None
    }
}

#[inline]
fn native_nl_store_cache(
    scope: &mut v8::PinScope<'_, '_>,
    holder: Local<'_, v8::Object>,
    stamp: (f64, f64, i32),
    arr: Local<'_, v8::Array>,
) {
    let cache = v8::Array::new(scope, 4);
    let vd = v8::Number::new(scope, stamp.0);
    let vj = v8::Number::new(scope, stamp.1);
    let vc = v8::Integer::new(scope, stamp.2);
    cache.set_index(scope, 0, vd.into());
    cache.set_index(scope, 1, vj.into());
    cache.set_index(scope, 2, vc.into());
    cache.set_index(scope, 3, arr.into());
    holder.set_internal_field(3, cache.into());
}

fn native_nl_items<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    holder: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    kind: i32,
) -> Vec<Local<'s, v8::Value>> {
    match kind {
        NL_KIND_BY_NAME => {
            let want_name = holder
                .get_internal_field(scope, 2)
                .and_then(|d| Local::<v8::Value>::try_from(d).ok())
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let elems = collect_descendant_elements_sel(scope, global, owner, "[name]");
            let nk = v8_str(scope, "name");
            let mut out = Vec::new();
            for el in elems {
                if scope.is_execution_terminating() {
                    return Vec::new();
                }
                if !is_html_ns(scope, el) {
                    continue;
                }
                let matched = call_method(scope, el, "getAttribute", &[nk.into()])
                    .filter(|v| v.is_string())
                    .is_some_and(|v| v.to_rust_string_lossy(scope) == want_name);
                if matched {
                    out.push(el.into());
                }
            }
            out
        }
        NL_KIND_LABELS => super::html_controls_d1n::compute_ctrl_labels(scope, global, owner),
        _ => live_children_of(scope, global, owner),
    }
}

fn native_nl_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    holder: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    kind: i32,
) -> Local<'s, v8::Array> {
    let can_cache = kind != NL_KIND_LABELS
        && (dom_node_nid_and_brand(scope, owner).is_some() || nid_val(scope, owner).is_number());
    let stamp = if can_cache {
        live_cache_stamp(scope, global)
    } else {
        None
    };
    if let Some(st) = stamp {
        if let Some(arr) = native_nl_read_cache(scope, holder, st) {
            return arr;
        }
    }
    let items = native_nl_items(scope, global, holder, owner, kind);
    let arr = v8::Array::new(scope, items.len() as i32);
    for (i, v) in items.into_iter().enumerate() {
        arr.set_index(scope, i as u32, v);
    }
    if let Some(st) = stamp {
        native_nl_store_cache(scope, holder, st, arr);
    }
    arr
}

#[inline]
fn native_child_nodes_len_fast(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
) -> Option<u32> {
    let (nid, brand) = dom_node_nid_and_brand(scope, owner)?;
    if nid < 0 {
        return None;
    }
    if (brand & DOM_BRAND_DOCUMENT) != 0
        && get_prop(scope, owner, "_root").is_some_and(|v| !v.is_undefined())
    {
        return None;
    }
    with_dom_host_ref(scope, |h| h.child_count(nid).max(0) as u32)
}

fn nl_native_alloc_cb(
    _scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
    let this = args.this();
    this.set_internal_field(0, args.get(0).into());
    this.set_internal_field(1, args.get(1).into());
    this.set_internal_field(2, args.get(2).into());
    this.set_internal_field(3, args.get(3).into());
}

fn nl_idx_getter(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    let holder = args.holder();
    let Some((owner, kind)) = native_nl_parts(scope, holder) else {
        return v8::Intercepted::kNo;
    };
    let global = scope.get_current_context().global(scope);
    let arr = native_nl_array(scope, global, holder, owner, kind);
    if index < arr.length() {
        if let Some(v) = arr.get_index(scope, index) {
            rv.set(v);
            return v8::Intercepted::kYes;
        }
    }
    v8::Intercepted::kNo
}

fn nl_idx_query(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    let holder = args.holder();
    let Some((owner, kind)) = native_nl_parts(scope, holder) else {
        return v8::Intercepted::kNo;
    };
    let len = if kind == NL_KIND_CHILD_NODES {
        native_child_nodes_len_fast(scope, owner).unwrap_or_else(|| {
            let global = scope.get_current_context().global(scope);
            native_nl_array(scope, global, holder, owner, kind).length()
        })
    } else {
        let global = scope.get_current_context().global(scope);
        native_nl_array(scope, global, holder, owner, kind).length()
    };
    if index < len {
        // PropertyAttribute::READ_ONLY (1): writable=false, enumerable=true, configurable=true.
        rv.set_int32(1);
        return v8::Intercepted::kYes;
    }
    v8::Intercepted::kNo
}

fn nl_idx_descriptor(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    let holder = args.holder();
    let Some((owner, kind)) = native_nl_parts(scope, holder) else {
        return v8::Intercepted::kNo;
    };
    let global = scope.get_current_context().global(scope);
    let arr = native_nl_array(scope, global, holder, owner, kind);
    if index < arr.length() {
        if let Some(val) = arr.get_index(scope, index) {
            let desc = v8::Object::new(scope);
            set_prop(scope, desc, "value", val);
            let f = v8::Boolean::new(scope, false);
            let t = v8::Boolean::new(scope, true);
            set_prop(scope, desc, "writable", f.into());
            set_prop(scope, desc, "enumerable", t.into());
            set_prop(scope, desc, "configurable", t.into());
            rv.set(desc.into());
            return v8::Intercepted::kYes;
        }
    }
    v8::Intercepted::kNo
}

fn nl_idx_enumerator(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Array>,
) {
    let holder = args.holder();
    let Some((owner, kind)) = native_nl_parts(scope, holder) else {
        return;
    };
    let len = if kind == NL_KIND_CHILD_NODES {
        native_child_nodes_len_fast(scope, owner).unwrap_or_else(|| {
            let global = scope.get_current_context().global(scope);
            native_nl_array(scope, global, holder, owner, kind).length()
        })
    } else {
        let global = scope.get_current_context().global(scope);
        native_nl_array(scope, global, holder, owner, kind).length()
    };
    let out = v8::Array::new(scope, len as i32);
    for i in 0..len {
        let idx_v = v8::Integer::new_from_unsigned(scope, i);
        out.set_index(scope, i, idx_v.into());
    }
    rv.set(out);
}

fn nl_idx_setter(
    scope: &mut v8::PinScope<'_, '_>,
    _index: u32,
    _value: Local<'_, v8::Value>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    if args.should_throw_on_error() {
        super::svg_values_d1q::svg_throw_type(
            scope,
            "Failed to set an indexed property on 'NodeList': Indexed property setter is not supported.",
        );
    } else {
        rv.set_bool(false);
    }
    v8::Intercepted::kYes
}

fn nl_idx_definer(
    scope: &mut v8::PinScope<'_, '_>,
    _index: u32,
    _desc: &v8::PropertyDescriptor,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    if args.should_throw_on_error() {
        super::svg_values_d1q::svg_throw_type(
            scope,
            "Failed to define an indexed property on 'NodeList': Indexed property setter is not supported.",
        );
    } else {
        rv.set_bool(false);
    }
    v8::Intercepted::kYes
}

fn nl_idx_deleter(
    scope: &mut v8::PinScope<'_, '_>,
    _index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    if args.should_throw_on_error() {
        super::svg_values_d1q::svg_throw_type(
            scope,
            "Failed to delete an indexed property on 'NodeList': Indexed property deleter is not supported.",
        );
    } else {
        rv.set_bool(false);
    }
    v8::Intercepted::kYes
}

/// Lazily build and cache the native 4-internal-field `NodeList` allocator
/// carrying V8's C++ `IndexedPropertyHandlerConfiguration`. Returns `None` when
/// no live `DomHost` is attached (e.g. snapshot bake), so callers fall back to
/// the snapshot-safe Proxy factory.
fn get_or_build_live_nl_alloc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Function>> {
    if let Some(cached) = cached_live_nl_alloc(scope) {
        return Some(cached);
    }
    with_dom_host_ref(scope, |_| ())?;
    let nl_proto = prop_obj(scope, global, "NodeList")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)?;
    let tmpl = v8::FunctionTemplate::builder(nl_native_alloc_cb).build(scope);
    let inst = tmpl.instance_template(scope);
    inst.set_internal_field_count(4);
    let cfg = v8::IndexedPropertyHandlerConfiguration::new()
        .getter(nl_idx_getter)
        .setter(nl_idx_setter)
        .query(nl_idx_query)
        .deleter(nl_idx_deleter)
        .enumerator(nl_idx_enumerator)
        .definer(nl_idx_definer)
        .descriptor(nl_idx_descriptor);
    inst.set_indexed_property_handler(cfg);
    let alloc_fn = tmpl.get_function(scope)?;
    let pk = super::v8_util::istr(scope, b"prototype");
    alloc_fn.set(scope, pk.into(), nl_proto.into());
    store_live_nl_alloc(scope, alloc_fn);
    Some(alloc_fn)
}

#[inline]
fn alloc_native_nl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    alloc_fn: Local<'_, v8::Function>,
    owner: Local<'_, v8::Object>,
    kind: i32,
    name: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let brand_v: Local<v8::Value> = v8::Integer::new(scope, NL_BRAND_MAGIC | kind).into();
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    alloc_fn
        .new_instance(scope, &[owner.into(), brand_v, name, undef])
        .map(Into::into)
}

pub(crate) fn live_nodelist_len(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> Option<u32> {
    if let Some((owner, kind)) = native_nl_parts(scope, this) {
        if kind == NL_KIND_CHILD_NODES {
            if let Some(len) = native_child_nodes_len_fast(scope, owner) {
                return Some(len);
            }
        }
        let global = scope.get_current_context().global(scope);
        return Some(native_nl_array(scope, global, this, owner, kind).length());
    }
    let owner = nl_owner(scope, this)?;
    let global = scope.get_current_context().global(scope);
    Some(live_nl_array(scope, global, this, owner).length())
}

fn reflect_call<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    method: &str,
    call_args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let refl = prop_obj(scope, global, "Reflect")?;
    call_method(scope, refl, method, call_args)
}

pub(crate) fn install_live_nodelist_handler(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let handler = v8::Object::new(scope);
    for (tname, cb, len) in [
        ("get", cb_nl_proxy_get as RawCb, 3),
        ("has", cb_nl_proxy_has as RawCb, 2),
        ("ownKeys", cb_nl_proxy_ownkeys as RawCb, 1),
        ("getOwnPropertyDescriptor", cb_nl_proxy_gopd as RawCb, 2),
        ("set", cb_nl_proxy_set as RawCb, 4),
        ("defineProperty", cb_nl_proxy_defprop as RawCb, 3),
        ("deleteProperty", cb_nl_proxy_delprop as RawCb, 2),
    ] {
        if let Some(f) = make_native_fn(scope, cb, tname, len, None) {
            set_prop(scope, handler, tname, f.into());
        }
    }
    let pk = priv_key(scope, "diting#nl-handler");
    global.set_private(scope, pk, handler.into());
}

/// Zero-`global` fast path for `Node.prototype.childNodes` once the realm's
/// native `NodeList` allocator is cached.
pub(crate) fn get_or_create_child_nodes_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let cache_k = priv_key(scope, "diting#child-nodes");
    if let Some(cached) = owner.get_private(scope, cache_k) {
        if cached.is_object() {
            return Some(cached);
        }
    }
    if let Some(alloc_fn) = cached_live_nl_alloc(scope) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        if let Some(nl) = alloc_native_nl(scope, alloc_fn, owner, NL_KIND_CHILD_NODES, undef) {
            owner.set_private(scope, cache_k, nl);
            return Some(nl);
        }
    }
    let global = scope.get_current_context().global(scope);
    get_or_create_child_nodes(scope, global, owner)
}

pub(crate) fn get_or_create_child_nodes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let cache_k = priv_key(scope, "diting#child-nodes");
    if let Some(cached) = owner.get_private(scope, cache_k) {
        if cached.is_object() {
            return Some(cached);
        }
    }
    if let Some(alloc_fn) = get_or_build_live_nl_alloc(scope, global) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        if let Some(nl) = alloc_native_nl(scope, alloc_fn, owner, NL_KIND_CHILD_NODES, undef) {
            owner.set_private(scope, cache_k, nl);
            return Some(nl);
        }
    }
    let nl_proto = prop_obj(scope, global, "NodeList")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)?;
    let handler_k = priv_key(scope, "diting#nl-handler");
    let handler = global.get_private(scope, handler_k).and_then(as_obj)?;
    let target = object_create(scope, nl_proto)?;
    let owner_k = priv_key(scope, "diting#nl-owner");
    target.set_private(scope, owner_k, owner.into());
    let proxy = super::dispatch::new_platform_proxy(scope, target, handler)?;
    let pv: Local<'s, v8::Value> = proxy.into();
    proxy.set_private(scope, owner_k, owner.into());
    owner.set_private(scope, cache_k, pv);
    Some(pv)
}

pub(crate) fn get_or_create_ctrl_labels<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let cache_k = priv_key(scope, "diting#ctrl-labels");
    if let Some(cached) = owner.get_private(scope, cache_k) {
        if cached.is_object() {
            return Some(cached);
        }
    }
    if let Some(alloc_fn) = get_or_build_live_nl_alloc(scope, global) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        if let Some(nl) = alloc_native_nl(scope, alloc_fn, owner, NL_KIND_LABELS, undef) {
            owner.set_private(scope, cache_k, nl);
            return Some(nl);
        }
    }
    let nl_proto = prop_obj(scope, global, "NodeList")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)?;
    let handler_k = priv_key(scope, "diting#nl-handler");
    let handler = global.get_private(scope, handler_k).and_then(as_obj)?;
    let target = object_create(scope, nl_proto)?;
    let owner_k = priv_key(scope, "diting#nl-owner");
    let kind_k = priv_key(scope, "diting#nl-kind");
    let tr = v8::Boolean::new(scope, true);
    target.set_private(scope, owner_k, owner.into());
    target.set_private(scope, kind_k, tr.into());
    let proxy = super::dispatch::new_platform_proxy(scope, target, handler)?;
    let pv: Local<'s, v8::Value> = proxy.into();
    proxy.set_private(scope, owner_k, owner.into());
    proxy.set_private(scope, kind_k, tr.into());
    owner.set_private(scope, cache_k, pv);
    Some(pv)
}

/// Live `NodeList` for `Document.prototype.getElementsByName(name)` (HTML §3.1.2).
pub(crate) fn make_live_elements_by_name<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    name: Local<'_, v8::String>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(alloc_fn) = get_or_build_live_nl_alloc(scope, global) {
        if let Some(nl) = alloc_native_nl(scope, alloc_fn, owner, NL_KIND_BY_NAME, name.into()) {
            return Some(nl);
        }
    }
    let nl_proto = prop_obj(scope, global, "NodeList")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)?;
    let handler_k = priv_key(scope, "diting#nl-handler");
    let handler = global.get_private(scope, handler_k).and_then(as_obj)?;
    let target = object_create(scope, nl_proto)?;
    let owner_k = priv_key(scope, "diting#nl-owner");
    let name_k = priv_key(scope, "diting#nl-name");
    target.set_private(scope, owner_k, owner.into());
    target.set_private(scope, name_k, name.into());
    let proxy = super::dispatch::new_platform_proxy(scope, target, handler)?;
    proxy.set_private(scope, owner_k, owner.into());
    proxy.set_private(scope, name_k, name.into());
    Some(proxy.into())
}

webidl_cb!(fn cb_nl_proxy_get(scope, args, mut rv) {
    let Some(target) = as_obj(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let receiver = args.get(2);
    let global = scope.get_current_context().global(scope);
    if prop.is_string() {
        let ps = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_array_index(&ps) {
            if let Some(owner) = nl_owner(scope, target) {
                let kids = live_nl_array(scope, global, target, owner);
                if idx < kids.length() {
                    if let Some(v) = kids.get_index(scope, idx) {
                        rv.set(v);
                        return;
                    }
                }
                rv.set_undefined();
                return;
            }
        }
        if ps == "length" {
            if let Some(owner) = nl_owner(scope, target) {
                let len = live_nl_array(scope, global, target, owner).length();
                rv.set(v8::Integer::new_from_unsigned(scope, len).into());
                return;
            }
        }
    }
    if let Some(v) = reflect_call(scope, global, "get", &[target.into(), prop, receiver]) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_nl_proxy_has(scope, args, mut rv) {
    let Some(target) = as_obj(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    if prop.is_string() {
        let ps = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_array_index(&ps) {
            if let Some(owner) = nl_owner(scope, target) {
                let len = live_nl_array(scope, global, target, owner).length();
                rv.set_bool(idx < len);
                return;
            }
        }
    }
    if let Some(v) = reflect_call(scope, global, "has", &[target.into(), prop]) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_nl_proxy_ownkeys(scope, args, mut rv) {
    let Some(target) = as_obj(args.get(0)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let out = v8::Array::new(scope, 0);
    let mut oi = 0u32;
    if let Some(owner) = nl_owner(scope, target) {
        let len = live_nl_array(scope, global, target, owner).length();
        for i in 0..len {
            let s = v8_str(scope, &i.to_string());
            out.set_index(scope, oi, s.into());
            oi += 1;
        }
    }
    if let Some(tkeys) = reflect_call(scope, global, "ownKeys", &[target.into()]).and_then(as_arr) {
        for i in 0..tkeys.length() {
            if let Some(k) = tkeys.get_index(scope, i) {
                if k.is_string() && parse_array_index(&k.to_rust_string_lossy(scope)).is_some() {
                    continue;
                }
                out.set_index(scope, oi, k);
                oi += 1;
            }
        }
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_nl_proxy_gopd(scope, args, mut rv) {
    let Some(target) = as_obj(args.get(0)) else {
        return;
    };
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    if prop.is_string() {
        let ps = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_array_index(&ps) {
            if let Some(owner) = nl_owner(scope, target) {
                let kids = live_nl_array(scope, global, target, owner);
                if idx < kids.length() {
                    if let Some(val) = kids.get_index(scope, idx) {
                        let desc = v8::Object::new(scope);
                        set_prop(scope, desc, "value", val);
                        let f = v8::Boolean::new(scope, false);
                        let t = v8::Boolean::new(scope, true);
                        set_prop(scope, desc, "writable", f.into());
                        set_prop(scope, desc, "enumerable", t.into());
                        set_prop(scope, desc, "configurable", t.into());
                        rv.set(desc.into());
                        return;
                    }
                }
                rv.set_undefined();
                return;
            }
        }
    }
    if let Some(v) = reflect_call(
        scope,
        global,
        "getOwnPropertyDescriptor",
        &[target.into(), prop],
    ) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_nl_proxy_set(scope, args, mut rv) {
    let prop = args.get(1);
    if prop.is_string() && parse_array_index(&prop.to_rust_string_lossy(scope)).is_some() {
        rv.set_bool(false);
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(v) = reflect_call(
        scope,
        global,
        "set",
        &[args.get(0), prop, args.get(2), args.get(3)],
    ) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_nl_proxy_defprop(scope, args, mut rv) {
    let prop = args.get(1);
    if prop.is_string() && parse_array_index(&prop.to_rust_string_lossy(scope)).is_some() {
        rv.set_bool(false);
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(v) = reflect_call(
        scope,
        global,
        "defineProperty",
        &[args.get(0), prop, args.get(2)],
    ) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_nl_proxy_delprop(scope, args, mut rv) {
    let prop = args.get(1);
    if prop.is_string() && parse_array_index(&prop.to_rust_string_lossy(scope)).is_some() {
        rv.set_bool(false);
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(v) = reflect_call(scope, global, "deleteProperty", &[args.get(0), prop]) {
        rv.set(v);
    }
});

// ============================================================================
// Live HTMLCollection queries (children, tagName, tagNameNS, className)
// ============================================================================

pub(crate) fn collect_descendant_elements_sel<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
    selector: &str,
) -> Vec<Local<'s, v8::Object>> {
    let nid = nid_val(scope, root);
    let mut out = Vec::new();
    let has_js_root = prop_i32(scope, root, "nodeType") == Some(9)
        && get_prop(scope, root, "_root").is_some_and(|v| !v.is_undefined());
    if nid.is_number() && !has_js_root {
        if let Some(ops) = ops_obj(scope, global) {
            let sel = v8_str(scope, selector);
            if let Some(raw_ids) =
                call_method(scope, ops, "op_query_selector_all", &[nid, sel.into()])
            {
                let raw_arr: Local<v8::Value> = if raw_ids.boolean_value(scope) {
                    raw_ids
                } else {
                    v8::Array::new(scope, 0).into()
                };
                let vis = call_global(scope, global, "_parserVisibleIds", &[raw_arr])
                    .and_then(as_arr)
                    .unwrap_or_else(|| v8::Array::new(scope, 0));
                for i in 0..vis.length() {
                    if scope.is_execution_terminating() {
                        return Vec::new();
                    }
                    if let Some(iv) = vis.get_index(scope, i) {
                        let w = wrap_elem(scope, global, iv);
                        if let Some(eo) = as_obj(w) {
                            out.push(eo);
                        }
                    }
                }
                return out;
            }
        }
    }
    // Fallback tree walk for detached/non-DomTree roots (e.g. DOMParser doc)
    let mut stack: Vec<Local<'s, v8::Object>> = Vec::new();
    let kids = live_children_of(scope, global, root);
    for v in kids.into_iter().rev() {
        if let Some(o) = as_obj(v) {
            stack.push(o);
        }
    }
    while let Some(cur) = stack.pop() {
        if scope.is_execution_terminating() {
            return Vec::new();
        }
        let raw_cur = super::dispatch::unwrap_platform_proxy(scope, cur).unwrap_or(cur);
        if prop_i32(scope, raw_cur, "nodeType") == Some(1) {
            out.push(cur);
            let sub = live_children_of(scope, global, raw_cur);
            for v in sub.into_iter().rev() {
                if let Some(o) = as_obj(v) {
                    stack.push(o);
                }
            }
        }
    }
    out
}

fn collect_descendant_elements<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    collect_descendant_elements_sel(scope, global, root, "*")
}

/// True for a simple all-lowercase ASCII tag name safe to pre-filter with a
/// CSS type selector (matches HTML elements and lowercase foreign elements
/// identically; uppercase/mixed-case queries like `createElementNS(..., "FOO")`
/// keep the exact full scan while still benefiting from the DOM-epoch cache).
fn is_simple_html_tag_selector(qn: &str) -> bool {
    let b = qn.as_bytes();
    !b.is_empty()
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// True for a simple ASCII CSS class identifier safe to pre-filter as `.tok`.
fn is_simple_css_class_token(tok: &str) -> bool {
    let b = tok.as_bytes();
    if b.is_empty() || b[0].is_ascii_digit() {
        return false;
    }
    if b[0] == b'-' && b.get(1).is_none_or(|c| c.is_ascii_digit() || *c == b'-') {
        return false;
    }
    b.iter()
        .all(|c| c.is_ascii_alphanumeric() || *c == b'-' || *c == b'_')
}

fn elem_qualified_name(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    let raw = super::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
    let ln = get_prop(scope, raw, "localName")
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let pfx = prop_str(scope, raw, "prefix").filter(|s| !s.is_empty());
    match pfx {
        Some(p) => format!("{p}:{ln}"),
        None => ln,
    }
}

fn split_ascii_ws(s: &str) -> Vec<&str> {
    s.split(['\t', '\n', '\x0C', '\r', ' '])
        .filter(|t| !t.is_empty())
        .collect()
}

pub(crate) fn eval_live_spec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Object>,
    spec: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let owner = prop_obj(scope, st, "owner")?;
    let global = scope.get_current_context().global(scope);
    let kind = get_prop(scope, spec, "kind")?.to_rust_string_lossy(scope);
    let cacheable = matches!(
        kind.as_str(),
        "children"
            | "tagName"
            | "tagNameNS"
            | "className"
            | "formElements"
            | "docForms"
            | "docImages"
            | "docLinks"
            | "docScripts"
    ) && nid_val(scope, owner).is_number();
    let stamp = if cacheable {
        live_cache_stamp(scope, global)
    } else {
        None
    };
    if let Some(s) = stamp {
        if let Some(cached) = read_cached_array(scope, st, s) {
            return Some(cached);
        }
    }
    let res = eval_live_spec_uncached(scope, global, owner, spec, &kind)?;
    if let Some(s) = stamp {
        if !scope.is_execution_terminating() {
            store_cached_array(scope, st, s, res);
        }
    }
    Some(res)
}

fn eval_live_spec_uncached<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'s, v8::Object>,
    spec: Local<'_, v8::Object>,
    kind: &str,
) -> Option<Local<'s, v8::Array>> {
    let out = v8::Array::new(scope, 0);
    let mut oi = 0u32;
    match kind {
        "selectOptions" => {
            for opt in super::html_controls_sel_d1n::eval_select_options(scope, owner) {
                out.set_index(scope, oi, opt.into());
                oi += 1;
            }
            Some(out)
        }
        "selectedOptions" => {
            for opt in super::html_controls_sel_d1n::eval_select_selected_options(scope, owner) {
                out.set_index(scope, oi, opt.into());
                oi += 1;
            }
            Some(out)
        }
        "formElements" => {
            let nl = super::htmlelem_form_iframe_d2::collect_form_associated_controls(
                scope,
                global,
                owner,
                "input, select, textarea, button, fieldset, output, object",
            );
            Some(nl)
        }
        "radioNodeList" => {
            let name = prop_str_lossy(scope, spec, "a0").unwrap_or_default();
            let nl = super::htmlelem_form_iframe_d2::collect_form_associated_controls(
                scope,
                global,
                owner,
                "input, select, textarea, button, fieldset, output, object",
            );
            let idk = v8_str(scope, "id");
            let nk = v8_str(scope, "name");
            for i in 0..nl.length() {
                let Some(el_v) = nl.get_index(scope, i) else {
                    continue;
                };
                let Some(el) = as_obj(el_v) else {
                    continue;
                };
                let id_match = el
                    .get(scope, idk.into())
                    .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == name);
                let name_match = call_method(scope, el, "getAttribute", &[nk.into()])
                    .is_some_and(|v| v.is_string() && v.to_rust_string_lossy(scope) == name);
                if id_match || name_match {
                    out.set_index(scope, oi, el_v);
                    oi += 1;
                }
            }
            Some(out)
        }
        "children" => {
            let nid = nid_val(scope, owner);
            if nid.is_number() {
                if let Some(ids) = ops_obj(scope, global)
                    .and_then(|ops| call_method(scope, ops, "op_element_children", &[nid]))
                    .and_then(as_arr)
                {
                    for i in 0..ids.length() {
                        if let Some(id_v) = ids.get_index(scope, i) {
                            let w = wrap_elem(scope, global, id_v);
                            if w.boolean_value(scope) {
                                out.set_index(scope, oi, w);
                                oi += 1;
                            }
                        }
                    }
                    return Some(out);
                }
            }
            for child in live_children_of(scope, global, owner) {
                if let Some(co) = as_obj(child) {
                    if prop_i32(scope, co, "nodeType") == Some(1) {
                        out.set_index(scope, oi, co.into());
                        oi += 1;
                    }
                }
            }
            Some(out)
        }
        "tagName" => {
            let qn = prop_str_lossy(scope, spec, "a0").unwrap_or_default();
            if qn == "*" {
                let elems = collect_descendant_elements(scope, global, owner);
                for el in elems {
                    out.set_index(scope, oi, el.into());
                    oi += 1;
                }
                return Some(out);
            }
            let is_html_doc = owner_node_doc(scope, global, owner)
                .map(|d| is_html_document(scope, d))
                .unwrap_or(true);
            let qn_ascii_lower = qn.to_ascii_lowercase();
            let elems = if is_html_doc && is_simple_html_tag_selector(&qn) {
                collect_descendant_elements_sel(scope, global, owner, &qn_ascii_lower)
            } else {
                collect_descendant_elements(scope, global, owner)
            };
            for el in elems {
                if scope.is_execution_terminating() {
                    return None;
                }
                let raw_el = super::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
                let ns = prop_str(scope, raw_el, "namespaceURI");
                let el_qn = elem_qualified_name(scope, raw_el);
                let matched =
                    if is_html_doc && ns.as_deref() == Some("http://www.w3.org/1999/xhtml") {
                        el_qn == qn_ascii_lower
                    } else {
                        el_qn == qn
                    };
                if matched {
                    out.set_index(scope, oi, el.into());
                    oi += 1;
                }
            }
            Some(out)
        }
        "tagNameNS" => {
            let ns_raw = get_prop(scope, spec, "a0");
            let want_ns: Option<String> = match ns_raw {
                Some(v) if !v.is_null_or_undefined() => {
                    let s = v.to_rust_string_lossy(scope);
                    if s.is_empty() {
                        None
                    } else {
                        Some(s)
                    }
                }
                _ => None,
            };
            let want_ln = prop_str_lossy(scope, spec, "a1").unwrap_or_default();
            let ns_wild = want_ns.as_deref() == Some("*");
            let ln_wild = want_ln == "*";
            let elems = collect_descendant_elements(scope, global, owner);
            for el in elems {
                if scope.is_execution_terminating() {
                    return None;
                }
                let el_ns = prop_str(scope, el, "namespaceURI").filter(|s| !s.is_empty());
                let ns_ok = ns_wild || el_ns == want_ns;
                if !ns_ok {
                    continue;
                }
                let ln_ok = ln_wild
                    || get_prop(scope, el, "localName")
                        .filter(|v| v.is_string())
                        .is_some_and(|v| v.to_rust_string_lossy(scope) == want_ln);
                if ln_ok {
                    out.set_index(scope, oi, el.into());
                    oi += 1;
                }
            }
            Some(out)
        }
        "className" => {
            let raw = prop_str_lossy(scope, spec, "a0").unwrap_or_default();
            let tokens = split_ascii_ws(&raw);
            if tokens.is_empty() {
                return Some(out);
            }
            let quirks = owner_node_doc(scope, global, owner)
                .and_then(|d| get_prop(scope, d, "compatMode"))
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "BackCompat");
            let elems = if !quirks && tokens.iter().all(|t| is_simple_css_class_token(t)) {
                let mut sel = String::new();
                for t in &tokens {
                    sel.push('.');
                    sel.push_str(t);
                }
                collect_descendant_elements_sel(scope, global, owner, &sel)
            } else {
                collect_descendant_elements(scope, global, owner)
            };
            let class_k = v8_str(scope, "class");
            for el in elems {
                if scope.is_execution_terminating() {
                    return None;
                }
                let cls_str = call_method(scope, el, "getAttribute", &[class_k.into()])
                    .filter(|v| !v.is_null_or_undefined())
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let el_tokens = split_ascii_ws(&cls_str);
                let matched = if quirks {
                    tokens
                        .iter()
                        .all(|t| el_tokens.iter().any(|et| et.eq_ignore_ascii_case(t)))
                } else {
                    tokens.iter().all(|t| el_tokens.contains(t))
                };
                if matched {
                    out.set_index(scope, oi, el.into());
                    oi += 1;
                }
            }
            Some(out)
        }
        "docForms" | "docImages" | "docScripts" => {
            let tag = match kind {
                "docForms" => "form",
                "docImages" => "img",
                _ => "script",
            };
            let elems = collect_descendant_elements_sel(scope, global, owner, tag);
            for el in elems {
                if scope.is_execution_terminating() {
                    return None;
                }
                let raw = super::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
                let ln = prop_str(scope, raw, "localName");
                if is_html_ns(scope, el) && ln.as_deref() == Some(tag) {
                    out.set_index(scope, oi, el.into());
                    oi += 1;
                }
            }
            Some(out)
        }
        "docLinks" => {
            let elems =
                collect_descendant_elements_sel(scope, global, owner, "a[href], area[href]");
            let hk = v8_str(scope, "href");
            for el in elems {
                if scope.is_execution_terminating() {
                    return None;
                }
                let raw = super::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
                let ln = prop_str(scope, raw, "localName");
                let has_href = call_method(scope, el, "hasAttribute", &[hk.into()])
                    .is_some_and(|v| v.boolean_value(scope));
                if is_html_ns(scope, el) && matches!(ln.as_deref(), Some("a" | "area")) && has_href
                {
                    out.set_index(scope, oi, el.into());
                    oi += 1;
                }
            }
            Some(out)
        }
        _ => None,
    }
}

pub(crate) fn make_live_html_collection<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    kind: &str,
    a0: Option<Local<'_, v8::Value>>,
    a1: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    let spec = v8::Object::new(scope);
    set_prop_str(scope, spec, "kind", kind);
    if let Some(v0) = a0 {
        set_prop(scope, spec, "a0", v0);
    }
    if let Some(v1) = a1 {
        set_prop(scope, spec, "a1", v1);
    }
    let empty = v8::Array::new(scope, 0);
    let hk = v8_str(scope, "html");
    call_global(
        scope,
        global,
        "__diting_mkCollection",
        &[empty.into(), hk.into(), owner.into(), spec.into()],
    )
}

pub(crate) fn get_or_create_live_children<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let cache_k = priv_key(scope, "diting#children");
    if let Some(cached) = owner.get_private(scope, cache_k) {
        if cached.is_object() {
            return Some(cached);
        }
    }
    let col = make_live_html_collection(scope, global, owner, "children", None, None)?;
    owner.set_private(scope, cache_k, col);
    Some(col)
}

pub(crate) fn get_or_create_doc_collection<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    kind: &str,
) -> Option<Local<'s, v8::Value>> {
    let key_name = match kind {
        "docForms" => "diting#doc-forms",
        "docImages" => "diting#doc-images",
        "docLinks" => "diting#doc-links",
        "docScripts" => "diting#doc-scripts",
        _ => return None,
    };
    let cache_k = priv_key(scope, key_name);
    if let Some(cached) = doc.get_private(scope, cache_k) {
        if cached.is_object() {
            return Some(cached);
        }
    }
    let col = make_live_html_collection(scope, global, doc, kind, None, None)?;
    doc.set_private(scope, cache_k, col);
    Some(col)
}
