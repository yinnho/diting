//! Live `NodeList` (`Node.childNodes`) and live `HTMLCollection`
//! (`ParentNode.children`, `getElementsByTagName`, `getElementsByTagNameNS`,
//! `getElementsByClassName`) backing helpers.

use crate::webidl::core::v8_util::priv_call;
use v8::Local;

use super::domcore_node::{nid_val, wrap_elem, wrap_node};
use crate::dom_wrapper::{
    cached_child_nodes_priv, cached_live_nl_template, dom_node_nid_and_brand,
    store_live_nl_template, wrapper_get_fast, DOM_BRAND_DOCUMENT, DOM_PTR_TAG,
};
use crate::layout_host::has_layout_host;
use crate::webidl::core::value_families::object_create;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{make_native_fn, RawCb};

/// 48-bit aligned pointer packing in `InternalField(1)` of native 4-field `NodeList`
/// instances (`[owner, packed_aligned_ptr, name, cache_arr]`):
/// - bit `0`: `0` (aligned)
/// - bits `1..=31`: `owner_nid` (`u32`, valid when `NL_HAS_FAST_NID_BIT` is set)
/// - bits `32..=34`: `kind` (`0` = childNodes, `1` = labels, `2` = byName)
/// - bit `35`: `NL_HAS_FAST_NID_BIT` (1 iff childNodes on non-`_root` native DOM node)
/// - bits `45..=47`: `NL_PACKED_MAGIC` (`0b110`, disjoint from `DOM_PACKED_MAGIC`)
const NL_PACKED_MAGIC: usize = 0b110;
const NL_HAS_FAST_NID_BIT: usize = 1 << 35;
const NL_KIND_CHILD_NODES: i32 = 0;
const NL_KIND_LABELS: i32 = 1;
const NL_KIND_BY_NAME: i32 = 2;

#[inline(always)]
fn pack_nl_aligned(kind: i32, fast_owner_nid: Option<i32>) -> usize {
    let (has_nid, nid_bits) = match fast_owner_nid {
        Some(n) if n >= 0 => (NL_HAS_FAST_NID_BIT, ((n as u32) as usize) << 1),
        _ => (0, 0),
    };
    (NL_PACKED_MAGIC << 45) | has_nid | (((kind as usize) & 0x7) << 32) | nid_bits
}

/// Read the packed NodeList tag/owner-nid metadata stored in internal field 1.
#[inline(always)]
fn read_nl_packed_field(obj: Local<'_, v8::Object>) -> Option<usize> {
    if obj.internal_field_count() != crate::dom_wrapper::NL_PACKED_FIELD_COUNT {
        return None;
    }
    // SAFETY: Internal-field count is verified to match the exclusive
    // `NL_PACKED_FIELD_COUNT` (7) reserved solely for live NodeList wrappers,
    // which store an even-aligned packed integer in slot 1 via `DOM_PTR_TAG`.
    let packed = unsafe { obj.get_aligned_pointer_from_internal_field(1, DOM_PTR_TAG) } as usize;
    ((packed >> 45) == NL_PACKED_MAGIC).then_some(packed)
}

/// Zero-`PinScope` 2-FFI fast path returning `owner_nid` directly from a native
/// 4-field `childNodes` `NodeList` without unpacking `owner`'s internal fields.
#[inline(always)]
pub(crate) fn native_child_nodes_owner_nid_fast(obj: Local<'_, v8::Object>) -> Option<i32> {
    let packed = read_nl_packed_field(obj)?;
    if (packed & NL_HAS_FAST_NID_BIT) == 0 {
        return None;
    }
    Some(((packed as u32) >> 1) as i32)
}

crate::webidl::core::v8_util::ext_refs!(=>
    cb_nl_proxy_get, cb_nl_proxy_has, cb_nl_proxy_ownkeys, cb_nl_proxy_gopd, cb_nl_proxy_set,
    cb_nl_proxy_defprop, cb_nl_proxy_delprop,
);

use crate::webidl::core::v8_util::{
    as_arr, as_obj, priv_key, prop_arr, prop_i32, prop_obj, prop_str, prop_str_lossy, set_prop_str,
    webidl_cb,
};

use crate::webidl::core::v8_util::parse_array_index;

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
        if let Some(ids) = crate::dom_direct::with_dom_tree_ref(scope, |h| h.child_nids(nid_i)) {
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
    let raw = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
    get_prop(scope, raw, "namespaceURI")
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope) == "http://www.w3.org/1999/xhtml")
}

fn collect_elements_by_name<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    want_name: &str,
) -> Vec<Local<'s, v8::Value>> {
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

fn live_nl_items<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Value>> {
    if let Some(want_name) = nl_by_name(scope, target) {
        return collect_elements_by_name(scope, global, owner, &want_name);
    }
    if nl_is_labels(scope, target) {
        crate::webidl::html::html_controls::compute_ctrl_labels(scope, global, owner)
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
    let dom_ep = crate::dom_direct::with_dom_tree_ref(scope, |h| h.dom_mutation_epoch())? as f64;
    let js_ep = crate::webidl::core::bootstrap::current_mutation_epoch(scope, global);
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
    for (name, val) in [
        ("diting#lc-dom-ep", v8::Number::new(scope, stamp.0).into()),
        ("diting#lc-js-ep", v8::Number::new(scope, stamp.1).into()),
        ("diting#lc-ceil", v8::Integer::new(scope, stamp.2).into()),
        ("diting#lc-arr", arr.into()),
    ] {
        let k = priv_key(scope, name);
        holder.set_private(scope, k, val);
    }
}

fn make_readonly_prop_desc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Local<'s, v8::Object> {
    let desc = v8::Object::new(scope);
    let f = v8::Boolean::new(scope, false);
    let t = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "value", val);
    set_prop(scope, desc, "writable", f.into());
    set_prop(scope, desc, "enumerable", t.into());
    set_prop(scope, desc, "configurable", t.into());
    desc
}

fn vec_to_v8_array<'s, T: Into<Local<'s, v8::Value>>>(
    items: Vec<T>,
    scope: &mut v8::PinScope<'s, '_>,
) -> Local<'s, v8::Array> {
    let arr = v8::Array::new(scope, items.len() as i32);
    for (i, v) in items.into_iter().enumerate() {
        arr.set_index(scope, i as u32, v.into());
    }
    arr
}

fn live_nl_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    let can_cache = !nl_is_labels(scope, target) && nid_val(scope, owner).is_number();
    let stamp = can_cache.then(|| live_cache_stamp(scope, global)).flatten();
    if let Some(arr) = stamp.and_then(|st| read_cached_array(scope, target, st)) {
        return arr;
    }
    let arr = vec_to_v8_array(live_nl_items(scope, global, target, owner), scope);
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
    let packed = read_nl_packed_field(obj)?;
    let kind = ((packed >> 32) & 0x7) as i32;
    let raw_o = obj.get_internal_field(scope, 0)?;
    let val_o: Local<v8::Value> = raw_o.try_into().ok()?;
    let owner = Local::<v8::Object>::try_from(val_o).ok()?;
    Some((owner, kind))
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
            collect_elements_by_name(scope, global, owner, &want_name)
        }
        NL_KIND_LABELS => {
            crate::webidl::html::html_controls::compute_ctrl_labels(scope, global, owner)
        }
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
    let stamp = can_cache.then(|| live_cache_stamp(scope, global)).flatten();
    if let Some(arr) = stamp.and_then(|st| native_nl_read_cache(scope, holder, st)) {
        return arr;
    }
    let arr = vec_to_v8_array(native_nl_items(scope, global, holder, owner, kind), scope);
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
    crate::dom_direct::with_dom_tree_ref(scope, |h| h.child_count(nid).max(0) as u32)
}

fn nl_native_alloc_cb(
    _scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
}

fn nl_idx_getter(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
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
    })
}

#[inline]
fn native_nl_len(
    scope: &mut v8::PinScope<'_, '_>,
    holder: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    kind: i32,
) -> u32 {
    if kind == NL_KIND_CHILD_NODES {
        if let Some(n) = native_child_nodes_len_fast(scope, owner) {
            return n;
        }
    }
    let global = scope.get_current_context().global(scope);
    native_nl_array(scope, global, holder, owner, kind).length()
}

fn nl_idx_query(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some((owner, kind)) = native_nl_parts(scope, holder) else {
            return v8::Intercepted::kNo;
        };
        if index < native_nl_len(scope, holder, owner, kind) {
            // PropertyAttribute::READ_ONLY (1): writable=false, enumerable=true, configurable=true.
            rv.set_int32(1);
            return v8::Intercepted::kYes;
        }
        v8::Intercepted::kNo
    })
}

fn nl_idx_descriptor(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some((owner, kind)) = native_nl_parts(scope, holder) else {
            return v8::Intercepted::kNo;
        };
        let global = scope.get_current_context().global(scope);
        let arr = native_nl_array(scope, global, holder, owner, kind);
        if index < arr.length() {
            if let Some(val) = arr.get_index(scope, index) {
                rv.set(make_readonly_prop_desc(scope, val).into());
                return v8::Intercepted::kYes;
            }
        }
        v8::Intercepted::kNo
    })
}

fn nl_idx_enumerator(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Array>,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let holder = args.holder();
        let Some((owner, kind)) = native_nl_parts(scope, holder) else {
            return;
        };
        let len = native_nl_len(scope, holder, owner, kind);
        let out = v8::Array::new(scope, len as i32);
        for i in 0..len {
            let idx_v = v8::Integer::new_from_unsigned(scope, i);
            out.set_index(scope, i, idx_v.into());
        }
        rv.set(out);
    });
}

#[inline]
fn nl_idx_reject(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::PropertyCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<v8::Boolean>,
    msg: &str,
) -> v8::Intercepted {
    if args.should_throw_on_error() {
        crate::webidl::svg::svg_values::svg_throw_type(scope, msg);
    } else {
        rv.set_bool(false);
    }
    v8::Intercepted::kYes
}

fn nl_idx_setter(
    scope: &mut v8::PinScope<'_, '_>,
    _index: u32,
    _value: Local<'_, v8::Value>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        nl_idx_reject(
            scope,
            &args,
            &mut rv,
            "Failed to set an indexed property on 'NodeList': Indexed property setter is not supported.",
        )
    })
}

fn nl_idx_definer(
    scope: &mut v8::PinScope<'_, '_>,
    _index: u32,
    _desc: &v8::PropertyDescriptor,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        nl_idx_reject(
            scope,
            &args,
            &mut rv,
            "Failed to define an indexed property on 'NodeList': Indexed property setter is not supported.",
        )
    })
}

fn nl_idx_deleter(
    scope: &mut v8::PinScope<'_, '_>,
    _index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        nl_idx_reject(
            scope,
            &args,
            &mut rv,
            "Failed to delete an indexed property on 'NodeList': Indexed property deleter is not supported.",
        )
    })
}

/// Lazily build and cache the native 4-internal-field `NodeList` allocator
/// carrying V8's C++ `IndexedPropertyHandlerConfiguration`. Returns `None` when
/// no live `LayoutStyleHost` is attached (e.g. snapshot bake), so callers fall back to
/// the snapshot-safe Proxy factory.
fn get_or_build_live_nl_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::ObjectTemplate>> {
    if let Some(cached) = cached_live_nl_template(scope) {
        return Some(cached);
    }
    if !has_layout_host(scope) {
        return None;
    }
    let nl_proto = prop_obj(scope, global, "NodeList")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)?;
    let tmpl = v8::FunctionTemplate::builder(nl_native_alloc_cb).build(scope);
    let inst = tmpl.instance_template(scope);
    inst.set_internal_field_count(crate::dom_wrapper::NL_PACKED_FIELD_COUNT);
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
    let pk = crate::webidl::core::v8_util::istr(scope, b"prototype");
    alloc_fn.set(scope, pk.into(), nl_proto.into());
    store_live_nl_template(scope, inst, alloc_fn);
    Some(inst)
}

#[inline(always)]
fn init_native_nl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tmpl: Local<'_, v8::ObjectTemplate>,
    owner: Local<'_, v8::Object>,
    kind: i32,
    fast_nid: Option<i32>,
    name: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    let nl = tmpl.new_instance(scope)?;
    nl.set_internal_field(0, owner.into());
    let packed = pack_nl_aligned(kind, fast_nid);
    nl.set_aligned_pointer_in_internal_field(1, packed as *const std::ffi::c_void, DOM_PTR_TAG);
    if let Some(nm) = name {
        nl.set_internal_field(2, nm.into());
    }
    Some(nl.into())
}

#[inline]
fn alloc_native_nl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    tmpl: Local<'_, v8::ObjectTemplate>,
    owner: Local<'_, v8::Object>,
    kind: i32,
    name: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    let fast_nid = if kind == NL_KIND_CHILD_NODES {
        match dom_node_nid_and_brand(scope, owner) {
            Some((nid, brand)) if nid >= 0 => {
                let is_doc_root = (brand & DOM_BRAND_DOCUMENT) != 0
                    && get_prop(scope, owner, "_root").is_some_and(|v| !v.is_undefined());
                (!is_doc_root).then_some(nid)
            }
            _ => None,
        }
    } else {
        None
    };
    init_native_nl(scope, tmpl, owner, kind, fast_nid, name)
}

pub(crate) fn live_nodelist_len(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> Option<u32> {
    if let Some(nid) = native_child_nodes_owner_nid_fast(this) {
        if let Some(len) =
            crate::dom_direct::with_dom_tree_ref(scope, |h| h.child_count(nid).max(0) as u32)
        {
            return Some(len);
        }
    }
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

#[inline]
fn read_cached_child_nodes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner: Local<'_, v8::Object>,
    packed3: bool,
) -> Option<Local<'s, v8::Value>> {
    if packed3 {
        owner
            .get_internal_field(scope, 1)
            .and_then(|d| Local::<v8::Value>::try_from(d).ok())
            .filter(|v| v.is_object())
    } else {
        let cache_k = cached_child_nodes_priv(scope);
        owner.get_private(scope, cache_k).filter(|v| v.is_object())
    }
}

#[inline]
fn store_cached_child_nodes(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
    packed3: bool,
    nl: Local<'_, v8::Value>,
) {
    if packed3 {
        owner.set_internal_field(1, nl.into());
    } else {
        let cache_k = cached_child_nodes_priv(scope);
        owner.set_private(scope, cache_k, nl);
    }
}

/// Pre-unpacked fast path for `el.childNodes` on packed 3-field Elements.
#[inline]
pub(crate) fn get_or_create_child_nodes_packed3<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner: Local<'_, v8::Object>,
    owner_nid: i32,
) -> Option<Local<'s, v8::Value>> {
    if let Some(cached) = read_cached_child_nodes(scope, owner, true) {
        return Some(cached);
    }
    if let Some(tmpl) = cached_live_nl_template(scope) {
        if let Some(nl) = init_native_nl(
            scope,
            tmpl,
            owner,
            NL_KIND_CHILD_NODES,
            (owner_nid >= 0).then_some(owner_nid),
            None,
        ) {
            owner.set_internal_field(1, nl.into());
            return Some(nl);
        }
    }
    let global = scope.get_current_context().global(scope);
    get_or_create_child_nodes(scope, global, owner)
}

/// Zero-`global` fast path for `Node.prototype.childNodes`.
pub(crate) fn get_or_create_child_nodes_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let packed3 = owner.internal_field_count() == crate::dom_wrapper::DOM_PACKED_FIELD_COUNT;
    if let Some(cached) = read_cached_child_nodes(scope, owner, packed3) {
        return Some(cached);
    }
    if let Some(tmpl) = cached_live_nl_template(scope) {
        if let Some(nl) = alloc_native_nl(scope, tmpl, owner, NL_KIND_CHILD_NODES, None) {
            store_cached_child_nodes(scope, owner, packed3, nl);
            return Some(nl);
        }
    }
    let global = scope.get_current_context().global(scope);
    get_or_create_child_nodes(scope, global, owner)
}

fn alloc_proxy_nl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    extra: Option<(&str, Local<'_, v8::Value>)>,
) -> Option<Local<'s, v8::Value>> {
    let nl_proto = prop_obj(scope, global, "NodeList")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)?;
    let hk = priv_key(scope, "diting#nl-handler");
    let handler = global.get_private(scope, hk).and_then(as_obj)?;
    let target = object_create(scope, nl_proto)?;
    let owner_k = priv_key(scope, "diting#nl-owner");
    let extra_k = extra.map(|(ek, ev)| (priv_key(scope, ek), ev));
    let proxy = crate::webidl::core::dispatch::new_platform_proxy(scope, target, handler)?;
    for obj in [target, proxy.into()] {
        obj.set_private(scope, owner_k, owner.into());
        if let Some((pk, ev)) = extra_k {
            obj.set_private(scope, pk, ev);
        }
    }
    Some(proxy.into())
}

pub(crate) fn get_or_create_child_nodes<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let packed3 = owner.internal_field_count() == crate::dom_wrapper::DOM_PACKED_FIELD_COUNT;
    if let Some(cached) = read_cached_child_nodes(scope, owner, packed3) {
        return Some(cached);
    }
    let nl = get_or_build_live_nl_template(scope, global)
        .and_then(|tmpl| alloc_native_nl(scope, tmpl, owner, NL_KIND_CHILD_NODES, None))
        .or_else(|| alloc_proxy_nl(scope, global, owner, None))?;
    store_cached_child_nodes(scope, owner, packed3, nl);
    Some(nl)
}

pub(crate) fn get_or_create_ctrl_labels<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let cache_k = priv_key(scope, "diting#ctrl-labels");
    if let Some(cached) = owner.get_private(scope, cache_k).filter(|v| v.is_object()) {
        return Some(cached);
    }
    let nl = get_or_build_live_nl_template(scope, global)
        .and_then(|tmpl| alloc_native_nl(scope, tmpl, owner, NL_KIND_LABELS, None))
        .or_else(|| {
            let tr: Local<v8::Value> = v8::Boolean::new(scope, true).into();
            alloc_proxy_nl(scope, global, owner, Some(("diting#nl-kind", tr)))
        })?;
    owner.set_private(scope, cache_k, nl);
    Some(nl)
}

/// Live `NodeList` for `Document.prototype.getElementsByName(name)` (HTML §3.1.2).
pub(crate) fn make_live_elements_by_name<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    name: Local<'_, v8::String>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(tmpl) = get_or_build_live_nl_template(scope, global) {
        if let Some(nl) = alloc_native_nl(scope, tmpl, owner, NL_KIND_BY_NAME, Some(name.into())) {
            return Some(nl);
        }
    }
    alloc_proxy_nl(scope, global, owner, Some(("diting#nl-name", name.into())))
}

webidl_cb!(fn cb_nl_proxy_get(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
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
                        return None;
                    }
                }
                rv.set_undefined();
                return None;
            }
        }
        if ps == "length" {
            if let Some(owner) = nl_owner(scope, target) {
                let len = live_nl_array(scope, global, target, owner).length();
                rv.set_uint32(len);
                return None;
            }
        }
    }
    if let Some(v) = crate::webidl::core::v8_util::reflect_call(scope, "get", &[target.into(), prop, receiver]) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_nl_proxy_has(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    if prop.is_string() {
        let ps = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_array_index(&ps) {
            if let Some(owner) = nl_owner(scope, target) {
                let len = live_nl_array(scope, global, target, owner).length();
                rv.set_bool(idx < len);
                return None;
            }
        }
    }
    if let Some(v) = crate::webidl::core::v8_util::reflect_call(scope, "has", &[target.into(), prop]) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_nl_proxy_ownkeys(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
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
    if let Some(tkeys) = crate::webidl::core::v8_util::reflect_call(scope, "ownKeys", &[target.into()]).and_then(as_arr) {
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

webidl_cb!(fn cb_nl_proxy_gopd(scope, args, mut rv) -> Option<()> {
    let target = as_obj(args.get(0))?;
    let prop = args.get(1);
    let global = scope.get_current_context().global(scope);
    if prop.is_string() {
        let ps = prop.to_rust_string_lossy(scope);
        if let Some(idx) = parse_array_index(&ps) {
            if let Some(owner) = nl_owner(scope, target) {
                let kids = live_nl_array(scope, global, target, owner);
                if idx < kids.length() {
                    if let Some(val) = kids.get_index(scope, idx) {
                        rv.set(make_readonly_prop_desc(scope, val).into());
                        return None;
                    }
                }
                rv.set_undefined();
                return None;
            }
        }
    }
    if let Some(v) = crate::webidl::core::v8_util::reflect_call(scope,
        "getOwnPropertyDescriptor",
        &[target.into(), prop],
    ) {
        rv.set(v);
    }
});

fn nl_proxy_mut_trap(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
    method: &str,
    argc: usize,
) {
    let prop = args.get(1);
    if prop.is_string() && parse_array_index(&prop.to_rust_string_lossy(scope)).is_some() {
        rv.set_bool(false);
        return;
    }
    let call_args: Vec<Local<v8::Value>> = (0..argc).map(|i| args.get(i as i32)).collect();
    if let Some(v) = crate::webidl::core::v8_util::reflect_call(scope, method, &call_args) {
        rv.set(v);
    }
}

webidl_cb!(fn cb_nl_proxy_set(scope, args, mut rv) {
    nl_proxy_mut_trap(scope, &args, &mut rv, "set", 4);
});

webidl_cb!(fn cb_nl_proxy_defprop(scope, args, mut rv) {
    nl_proxy_mut_trap(scope, &args, &mut rv, "defineProperty", 3);
});

webidl_cb!(fn cb_nl_proxy_delprop(scope, args, mut rv) {
    nl_proxy_mut_trap(scope, &args, &mut rv, "deleteProperty", 2);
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
    if let Some(root_nid) = nid.is_number().then(|| nid.int32_value(scope)).flatten() {
        if !has_js_root {
            if let Some(Ok(ids)) = crate::dom_direct::with_dom_tree_ref(scope, |h| {
                h.query_selector_all(root_nid, selector)
            }) {
                let filter = super::domcore_elem_query::parser_script_filter(scope, global);
                for id in ids {
                    if scope.is_execution_terminating() {
                        return Vec::new();
                    }
                    let iv: Local<v8::Value> = v8::Integer::new(scope, id).into();
                    if let Some((ceil, map_v)) = filter {
                        if super::domcore_elem_query::parser_map_idx(scope, map_v, iv)
                            .is_some_and(|idx| idx > ceil)
                        {
                            continue;
                        }
                    }
                    let w = wrap_elem(scope, global, iv);
                    if let Some(eo) = as_obj(w) {
                        out.push(eo);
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
        let raw_cur =
            crate::webidl::core::dispatch::unwrap_platform_proxy(scope, cur).unwrap_or(cur);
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
    let raw = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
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
    let stamp = cacheable.then(|| live_cache_stamp(scope, global)).flatten();
    if let Some(cached) = stamp.and_then(|s| read_cached_array(scope, st, s)) {
        return Some(cached);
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
        "selectOptions" => Some(vec_to_v8_array(
            crate::webidl::html::html_controls_sel::eval_select_options(scope, owner),
            scope,
        )),
        "selectedOptions" => Some(vec_to_v8_array(
            crate::webidl::html::html_controls_sel::eval_select_selected_options(scope, owner),
            scope,
        )),
        "formElements" => {
            let nl = crate::webidl::html::htmlelem_form_iframe::collect_form_associated_controls(
                scope,
                global,
                owner,
                "input, select, textarea, button, fieldset, output, object",
            );
            Some(nl)
        }
        "radioNodeList" => {
            let name = prop_str_lossy(scope, spec, "a0").unwrap_or_default();
            let nl = crate::webidl::html::htmlelem_form_iframe::collect_form_associated_controls(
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
            if let Some(nid_i) = nid.is_number().then(|| nid.int32_value(scope)).flatten() {
                if let Some(ids) =
                    crate::dom_direct::with_dom_tree_ref(scope, |h| h.element_children(nid_i))
                {
                    for id in ids {
                        let id_v: Local<v8::Value> = v8::Integer::new(scope, id).into();
                        let w = wrap_elem(scope, global, id_v);
                        if w.boolean_value(scope) {
                            out.set_index(scope, oi, w);
                            oi += 1;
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
                return Some(vec_to_v8_array(
                    collect_descendant_elements(scope, global, owner),
                    scope,
                ));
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
                let raw_el =
                    crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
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
                let raw =
                    crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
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
                let raw =
                    crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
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
    priv_call(
        scope,
        global,
        b"diting#g:mkCollection",
        &[empty.into(), hk.into(), owner.into(), spec.into()],
    )
}

pub(crate) fn get_or_create_live_children<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let cache_k = priv_key(scope, "diting#children");
    if let Some(cached) = owner.get_private(scope, cache_k).filter(|v| v.is_object()) {
        return Some(cached);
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
    if let Some(cached) = doc.get_private(scope, cache_k).filter(|v| v.is_object()) {
        return Some(cached);
    }
    let col = make_live_html_collection(scope, global, doc, kind, None, None)?;
    doc.set_private(scope, cache_k, col);
    Some(col)
}
