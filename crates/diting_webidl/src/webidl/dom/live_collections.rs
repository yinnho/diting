//! Live `NodeList` (`Node.childNodes`) and live `HTMLCollection`
//! (`ParentNode.children`, `getElementsByTagName`, `getElementsByTagNameNS`,
//! `getElementsByClassName`) backing helpers.

use v8::Local;

use super::domcore_node::nid_val;
pub(crate) use super::live_collections_html::{
    collect_descendant_elements_sel, eval_live_spec, get_or_create_doc_collection,
    get_or_create_live_children, make_live_html_collection,
};
use crate::dom_wrapper::{
    DOM_BRAND_DOCUMENT, DOM_PTR_TAG, cached_child_nodes_priv, cached_live_nl_template,
    dom_node_nid_and_brand, store_live_nl_template,
};
use crate::layout_host::has_layout_host;
use crate::webidl::core::value_families::object_create;
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{RawCb, make_native_fn};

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

crate::webidl::core::v8_util::ext_refs!(=>
    cb_nl_proxy_get, cb_nl_proxy_has, cb_nl_proxy_ownkeys, cb_nl_proxy_gopd, cb_nl_proxy_set,
    cb_nl_proxy_defprop, cb_nl_proxy_delprop,
);

use crate::webidl::core::v8_util::{
    as_arr, as_obj, priv_key, prop_arr, prop_i32, prop_obj, webidl_cb,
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

pub(super) fn owner_node_doc<'s>(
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
        if let Some(ids) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.child_nids(nid_i)) {
            out.reserve(ids.len());
            for cid in ids {
                if cid < 0 {
                    continue;
                }
                let w = super::dom_wrap_sel::wrap_nid_fast(scope, global, cid);
                if !w.is_null_or_undefined() {
                    out.push(w);
                }
            }
        }
        return out;
    }
    // Detached/JS-backed Document or Node (e.g. DOMParser document without _nid)
    if let Some(arr) = prop_arr(scope, owner, "_children") {
        for i in 0..arr.length() {
            if let Some(v) = arr.get_index(scope, i)
                && !v.is_null_or_undefined()
            {
                out.push(v);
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

pub(super) fn is_html_ns(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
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
    if let Some(fast) =
        super::live_collections_html::collect_elements_by_name_fast(scope, global, owner, want_name)
    {
        return fast;
    }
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
#[inline]
fn live_cache_stamp_epochs(scope: &v8::PinScope<'_, '_>) -> Option<(u64, u64)> {
    crate::dom_wrapper::with_fast_realm(scope, |st| {
        let dom_g = st.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        let dom_ep = crate::dom_direct::DirectDom(dom).dom_mutation_epoch();
        let js_ep = st.dom_core.borrow().mutation_epoch();
        Some((dom_ep, js_ep))
    })
    .flatten()
}

#[inline]
pub(super) fn hc_cache_stamp_for_nid(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    fast_nid: Option<i32>,
) -> Option<(u64, u64, i32)> {
    let (dom_ep, js_ep, check_ceil) = crate::dom_wrapper::with_fast_realm(scope, |st| {
        let dom_g = st.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        let dd = crate::dom_direct::DirectDom(dom);
        let dom_ep = dd.dom_mutation_epoch();
        let js_ep = st.dom_core.borrow().mutation_epoch();
        // `__parserScriptCeiling` only filters main-document parser-inserted
        // scripts; detached & iframe trees skip the V8 property lookup entirely
        // (and avoid triggering iframe `WindowProperties` Proxy traps).
        let check_ceil = fast_nid.is_none_or(|n| dd.is_connected(n));
        Some((dom_ep, js_ep, check_ceil))
    })
    .flatten()?;
    if !check_ceil {
        return Some((dom_ep, js_ep, -1));
    }
    let ceil_obj = if crate::dom_wrapper::has_child_iframes(scope) {
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
            .unwrap_or_else(|| Local::new(scope, global))
    } else {
        Local::new(scope, global)
    };
    let ck = crate::dom_wrapper::cached_parser_ceil_key(scope);
    let ceil = if ceil_obj.has_own_property(scope, ck.into()) == Some(true) {
        ceil_obj
            .get(scope, ck.into())
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(-1)
    } else {
        -1
    };
    Some((dom_ep, js_ep, ceil))
}

#[inline]
pub(crate) fn live_cache_stamp_raw(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(u64, u64, i32)> {
    hc_cache_stamp_for_nid(scope, global, None)
}

/// Zero-stack-allocation stackless preorder descendant element collector
/// operating directly on an already-borrowed `DomReadView`.
pub(super) fn collect_descendant_nids_in_view(
    rv: &diting_dom::tree::DomReadView<'_>,
    root_nid: i32,
    mut pred: impl FnMut(&diting_dom::tree::Node, &diting_dom::diting_html5ever::QualName) -> bool,
) -> Option<Vec<i32>> {
    if root_nid < 0 {
        return None;
    }
    let root = diting_dom::NodeId::new(root_nid as u32);
    let root_node = rv.get(root)?;
    let Some(mut cur) = root_node.first_child.filter(|&c| c != root) else {
        return Some(Vec::new());
    };
    let mut out = Vec::with_capacity(64);
    while let Some(node) = rv.get(cur) {
        if let diting_dom::NodeData::Element { name, .. } = &node.data
            && pred(node, name)
        {
            out.push(cur.raw() as i32);
        }
        if let Some(child) = node.first_child
            && child != cur
        {
            cur = child;
            continue;
        }
        if let Some(next) = node.next_sibling
            && next != cur
        {
            cur = next;
            continue;
        }
        let mut p = node.parent.filter(|&pid| pid != cur);
        loop {
            let Some(pid) = p else {
                return Some(out);
            };
            if pid == root {
                return Some(out);
            }
            let Some(pn) = rv.get(pid) else {
                return Some(out);
            };
            if let Some(next) = pn.next_sibling
                && next != pid
            {
                cur = next;
                break;
            }
            p = pn.parent.filter(|&gp| gp != pid);
        }
    }
    Some(out)
}

/// Zero-stack-allocation stackless preorder descendant element collector.
#[inline]
pub(super) fn collect_descendant_nids_stackless(
    scope: &v8::PinScope<'_, '_>,
    root_nid: i32,
    pred: impl FnMut(&diting_dom::tree::Node, &diting_dom::diting_html5ever::QualName) -> bool,
) -> Option<Vec<i32>> {
    if root_nid < 0 {
        return None;
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        collect_descendant_nids_in_view(&rv, root_nid, pred)
    })
    .flatten()
}

pub(crate) fn live_cache_stamp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(f64, f64, i32)> {
    let (dom_ep, js_ep, ceil) = live_cache_stamp_raw(scope, global)?;
    Some((dom_ep as f64, js_ep as f64, ceil))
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

pub(super) fn vec_to_v8_array<'s, T: Into<Local<'s, v8::Value>>>(
    items: Vec<T>,
    scope: &mut v8::PinScope<'s, '_>,
) -> Local<'s, v8::Array> {
    let vals: Vec<Local<'s, v8::Value>> = items.into_iter().map(Into::into).collect();
    v8::Array::new_with_elements(scope, &vals)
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

const NL_CACHE_VALID_BIT: usize = 1usize << 47;
const NL_CACHE_EP_MASK: u64 = (1u64 << 46) - 1;

#[inline(always)]
fn pack_nl_cache_ep(ep: u64) -> usize {
    NL_CACHE_VALID_BIT | (((ep & NL_CACHE_EP_MASK) as usize) << 1)
}

#[inline(always)]
fn pack_nl_cache_ceil(ceil: i32) -> usize {
    NL_CACHE_VALID_BIT | (((ceil as u32) as usize) << 1)
}

#[inline]
fn native_nl_read_cache<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    holder: Local<'_, v8::Object>,
    stamp: (u64, u64, i32),
) -> Option<Local<'s, v8::Array>> {
    // SAFETY: `holder` has verified `NL_PACKED_FIELD_COUNT` (7); slots 4..=6
    // hold either `0` (initial uncached nullptr) or aligned-pointer stamps.
    let s_dom = unsafe { holder.get_aligned_pointer_from_internal_field(4, DOM_PTR_TAG) } as usize;
    if s_dom != pack_nl_cache_ep(stamp.0) {
        return None;
    }
    let s_js = unsafe { holder.get_aligned_pointer_from_internal_field(5, DOM_PTR_TAG) } as usize;
    if s_js != pack_nl_cache_ep(stamp.1) {
        return None;
    }
    let s_ceil = unsafe { holder.get_aligned_pointer_from_internal_field(6, DOM_PTR_TAG) } as usize;
    if s_ceil != pack_nl_cache_ceil(stamp.2) {
        return None;
    }
    let raw = holder.get_internal_field(scope, 3)?;
    let val: Local<v8::Value> = raw.try_into().ok()?;
    Local::<v8::Array>::try_from(val).ok()
}

#[inline]
fn native_nl_read_cached_len(
    scope: &mut v8::PinScope<'_, '_>,
    holder: Local<'_, v8::Object>,
    stamp: (u64, u64, i32),
) -> Option<u32> {
    // SAFETY: `holder` has verified `NL_PACKED_FIELD_COUNT` (7); slots 4..=6
    // hold either `0` (initial uncached nullptr) or aligned-pointer stamps.
    let s_dom = unsafe { holder.get_aligned_pointer_from_internal_field(4, DOM_PTR_TAG) } as usize;
    if s_dom != pack_nl_cache_ep(stamp.0) {
        return None;
    }
    let s_js = unsafe { holder.get_aligned_pointer_from_internal_field(5, DOM_PTR_TAG) } as usize;
    if s_js != pack_nl_cache_ep(stamp.1) {
        return None;
    }
    let s_ceil = unsafe { holder.get_aligned_pointer_from_internal_field(6, DOM_PTR_TAG) } as usize;
    if s_ceil != pack_nl_cache_ceil(stamp.2) {
        return None;
    }
    let raw = holder.get_internal_field(scope, 3)?;
    let val: Local<v8::Value> = raw.try_into().ok()?;
    if let Ok(arr) = Local::<v8::Array>::try_from(val) {
        return Some(arr.length());
    }
    Local::<v8::Int32>::try_from(val)
        .ok()
        .map(|i| i.value().max(0) as u32)
}

#[inline]
fn native_nl_store_cached_len(
    scope: &mut v8::PinScope<'_, '_>,
    holder: Local<'_, v8::Object>,
    stamp: (u64, u64, i32),
    len: u32,
) {
    holder.set_internal_field(3, v8::Integer::new_from_unsigned(scope, len).into());
    holder.set_aligned_pointer_in_internal_field(
        4,
        pack_nl_cache_ep(stamp.0) as *const std::ffi::c_void,
        DOM_PTR_TAG,
    );
    holder.set_aligned_pointer_in_internal_field(
        5,
        pack_nl_cache_ep(stamp.1) as *const std::ffi::c_void,
        DOM_PTR_TAG,
    );
    holder.set_aligned_pointer_in_internal_field(
        6,
        pack_nl_cache_ceil(stamp.2) as *const std::ffi::c_void,
        DOM_PTR_TAG,
    );
}

#[inline]
fn native_nl_store_cache(
    holder: Local<'_, v8::Object>,
    stamp: (u64, u64, i32),
    arr: Local<'_, v8::Array>,
) {
    holder.set_internal_field(3, arr.into());
    holder.set_aligned_pointer_in_internal_field(
        4,
        pack_nl_cache_ep(stamp.0) as *const std::ffi::c_void,
        DOM_PTR_TAG,
    );
    holder.set_aligned_pointer_in_internal_field(
        5,
        pack_nl_cache_ep(stamp.1) as *const std::ffi::c_void,
        DOM_PTR_TAG,
    );
    holder.set_aligned_pointer_in_internal_field(
        6,
        pack_nl_cache_ceil(stamp.2) as *const std::ffi::c_void,
        DOM_PTR_TAG,
    );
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

fn native_nl_array_packed<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    holder: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    kind: i32,
    packed: usize,
) -> Local<'s, v8::Array> {
    let has_fast_nid = (packed & NL_HAS_FAST_NID_BIT) != 0;
    let can_cache = kind != NL_KIND_LABELS
        && (has_fast_nid
            || dom_node_nid_and_brand(scope, owner).is_some()
            || nid_val(scope, owner).is_number());
    let stamp = can_cache
        .then(|| {
            if kind == NL_KIND_CHILD_NODES {
                // `live_children_of` never consults `__parserScriptCeiling`.
                live_cache_stamp_epochs(scope).map(|(d, j)| (d, j, -1))
            } else {
                live_cache_stamp_raw(scope, global)
            }
        })
        .flatten();
    if let Some(arr) = stamp.and_then(|st| native_nl_read_cache(scope, holder, st)) {
        return arr;
    }
    let arr = vec_to_v8_array(native_nl_items(scope, global, holder, owner, kind), scope);
    if let Some(st) = stamp {
        native_nl_store_cache(holder, st, arr);
    }
    arr
}

fn native_nl_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    holder: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    kind: i32,
) -> Local<'s, v8::Array> {
    let packed = read_nl_packed_field(holder).unwrap_or(0);
    native_nl_array_packed(scope, global, holder, owner, kind, packed)
}

#[inline]
fn native_child_nodes_len_fast(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
) -> Option<u32> {
    if let Some((nid, brand)) = dom_node_nid_and_brand(scope, owner)
        && nid >= 0
    {
        if (brand & DOM_BRAND_DOCUMENT) == 0
            || get_prop(scope, owner, "_root").is_none_or(|v| v.is_undefined())
        {
            return crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                h.child_count(nid).max(0) as u32
            });
        }
        // JS-backed `_IframeDocument` / `DOMParser` Document: count without allocating a V8 Array.
        if let Some(arr) = prop_arr(scope, owner, "_children") {
            let mut n = 0u32;
            for i in 0..arr.length() {
                if arr
                    .get_index(scope, i)
                    .is_some_and(|v| !v.is_null_or_undefined())
                {
                    n += 1;
                }
            }
            return Some(n);
        }
        let has_dt = u32::from(get_prop(scope, owner, "doctype").is_some_and(|v| v.is_object()));
        let has_de =
            u32::from(get_prop(scope, owner, "documentElement").is_some_and(|v| v.is_object()));
        return Some(has_dt + has_de);
    }
    None
}

fn native_nl_len_no_array(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    holder: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    kind: i32,
) -> Option<u32> {
    match kind {
        NL_KIND_CHILD_NODES => native_child_nodes_len_fast(scope, owner),
        NL_KIND_BY_NAME => {
            let stamp = live_cache_stamp_raw(scope, global);
            if let Some(st) = stamp
                && let Some(cached_len) = native_nl_read_cached_len(scope, holder, st)
            {
                return Some(cached_len);
            }
            let slot2 = holder
                .get_internal_field(scope, 2)
                .and_then(|d| Local::<v8::Value>::try_from(d).ok())
                .filter(|v| v.is_string());
            let mut stack_buf = [0u8; 64];
            let owned: String;
            let want_name: &str = if let Some(s) =
                slot2.and_then(|v| Local::<v8::String>::try_from(v).ok())
                && let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut stack_buf)
            {
                a
            } else {
                owned = slot2
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                &owned
            };
            let len = super::live_collections_html::count_elements_by_name_fast(
                scope, global, owner, want_name,
            )?;
            if let Some(st) = stamp {
                native_nl_store_cached_len(scope, holder, st, len);
            }
            Some(len)
        }
        NL_KIND_LABELS => {
            let stamp = live_cache_stamp_epochs(scope).map(|(d, j)| (d, j, -1));
            if let Some(st) = stamp
                && let Some(cached_len) = native_nl_read_cached_len(scope, holder, st)
            {
                return Some(cached_len);
            }
            let len = super::live_collections_html::count_ctrl_labels_fast(scope, owner)?;
            if let Some(st) = stamp {
                native_nl_store_cached_len(scope, holder, st, len);
            }
            Some(len)
        }
        _ => None,
    }
}

fn nl_native_alloc_cb(
    _scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
}

/// Run a live `NodeList` property interceptor in `holder`'s creation context.
/// V8 invokes C++ `IndexedPropertyHandler` callbacks in the *caller*'s context
/// (for example a CDP isolated world whose global lacks DOM wrapper tables),
/// so cross-world reads must switch to `holder`'s owning realm.
#[inline]
fn with_nl_holder_realm<R>(
    scope: &mut v8::PinScope<'_, '_>,
    holder: Local<'_, v8::Object>,
    f: impl FnOnce(&mut v8::PinScope<'_, '_>, Local<'_, v8::Object>) -> R,
) -> R {
    let cur_ctx = scope.get_current_context();
    if crate::dom_wrapper::has_child_iframes(scope)
        && let Some(owner_ctx) = holder.get_creation_context(scope)
        && owner_ctx != cur_ctx
    {
        let cscope = &mut v8::ContextScope::new(scope, owner_ctx);
        let global = owner_ctx.global(cscope);
        return f(cscope, global);
    }
    let global = cur_ctx.global(scope);
    f(scope, global)
}

fn nl_idx_getter(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some(packed) = read_nl_packed_field(holder) else {
            return v8::Intercepted::kNo;
        };
        let kind = ((packed >> 32) & 0x7) as i32;
        // Ultra-fast cache-hit path for `childNodes[i]` (e.g. `...body.childNodes`
        // spread): avoids `owner` unpack, `get_current_context`, and
        // `get_creation_context` when epoch cache is already warm.
        if kind == NL_KIND_CHILD_NODES
            && (packed & NL_HAS_FAST_NID_BIT) != 0
            && let Some((dom_ep, js_ep)) = live_cache_stamp_epochs(scope)
            && let Some(arr) = native_nl_read_cache(scope, holder, (dom_ep, js_ep, -1))
        {
            if index < arr.length()
                && let Some(v) = arr.get_index(scope, index)
            {
                rv.set(v);
                return v8::Intercepted::kYes;
            }
            return v8::Intercepted::kNo;
        }
        let Some(owner) = holder
            .get_internal_field(scope, 0)
            .and_then(|d| Local::<v8::Value>::try_from(d).ok())
            .and_then(as_obj)
        else {
            return v8::Intercepted::kNo;
        };
        with_nl_holder_realm(scope, holder, |rscope, global| {
            let arr = native_nl_array_packed(rscope, global, holder, owner, kind, packed);
            if index < arr.length()
                && let Some(v) = arr.get_index(rscope, index)
            {
                rv.set(v);
                return v8::Intercepted::kYes;
            }
            v8::Intercepted::kNo
        })
    })
}

#[inline]
fn native_nl_len(
    scope: &mut v8::PinScope<'_, '_>,
    holder: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    kind: i32,
) -> u32 {
    if kind == NL_KIND_CHILD_NODES
        && let Some(n) = native_child_nodes_len_fast(scope, owner)
    {
        return n;
    }
    with_nl_holder_realm(scope, holder, |rscope, global| {
        if let Some(n) = native_nl_len_no_array(rscope, global, holder, owner, kind) {
            return n;
        }
        native_nl_array(rscope, global, holder, owner, kind).length()
    })
}

fn nl_idx_query(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some(packed) = read_nl_packed_field(holder) else {
            return v8::Intercepted::kNo;
        };
        let kind = ((packed >> 32) & 0x7) as i32;
        if kind == NL_KIND_CHILD_NODES
            && (packed & NL_HAS_FAST_NID_BIT) != 0
            && let Some(n) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                h.child_count(((packed as u32) >> 1) as i32).max(0) as u32
            })
        {
            if index < n {
                rv.set_int32(1);
                return v8::Intercepted::kYes;
            }
            return v8::Intercepted::kNo;
        }
        let Some(owner) = holder
            .get_internal_field(scope, 0)
            .and_then(|d| Local::<v8::Value>::try_from(d).ok())
            .and_then(as_obj)
        else {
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
        with_nl_holder_realm(scope, holder, |rscope, global| {
            let arr = native_nl_array(rscope, global, holder, owner, kind);
            if index < arr.length()
                && let Some(val) = arr.get_index(rscope, index)
            {
                rv.set(make_readonly_prop_desc(rscope, val).into());
                return v8::Intercepted::kYes;
            }
            v8::Intercepted::kNo
        })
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

/// O(1) brand check for live `NodeList` instances without computing `.length`.
#[inline]
pub(crate) fn is_live_nodelist(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> bool {
    read_nl_packed_field(this).is_some() || nl_owner(scope, this).is_some()
}

/// Zero-TLS, zero-`HandleScope` `.length` fast path for native `childNodes`
/// `NodeList` wrappers whose slot-1 aligned pointer was already unpacked.
#[inline(always)]
pub(super) fn live_child_nodes_len_iso(iso: &v8::Isolate, packed: usize) -> Option<u32> {
    if (packed >> 45) != NL_PACKED_MAGIC || (packed & NL_HAS_FAST_NID_BIT) == 0 {
        return None;
    }
    let nid = ((packed as u32) >> 1) as i32;
    crate::dom_wrapper::with_fast_dom_tree_iso(iso, |h| h.child_count(nid).max(0) as u32)
}

/// Fast `.length` for a `NodeList` whose `internal_field_count()` is already
/// verified equal to `NL_PACKED_FIELD_COUNT` (7).
#[inline]
pub(crate) fn live_nodelist_len_packed(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> Option<u32> {
    // SAFETY: Caller verified `this.internal_field_count() == NL_PACKED_FIELD_COUNT` (7).
    let packed = unsafe { this.get_aligned_pointer_from_internal_field(1, DOM_PTR_TAG) } as usize;
    if (packed >> 45) != NL_PACKED_MAGIC {
        return None;
    }
    if (packed & NL_HAS_FAST_NID_BIT) != 0 {
        let nid = ((packed as u32) >> 1) as i32;
        if let Some(len) =
            crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.child_count(nid).max(0) as u32)
        {
            return Some(len);
        }
    }
    let kind = ((packed >> 32) & 0x7) as i32;
    let raw_o = this.get_internal_field(scope, 0)?;
    let val_o: Local<v8::Value> = raw_o.try_into().ok()?;
    let owner = Local::<v8::Object>::try_from(val_o).ok()?;
    if kind == NL_KIND_CHILD_NODES
        && let Some(len) = native_child_nodes_len_fast(scope, owner)
    {
        return Some(len);
    }
    let global = scope.get_current_context().global(scope);
    if let Some(len) = native_nl_len_no_array(scope, global, this, owner, kind) {
        return Some(len);
    }
    Some(native_nl_array_packed(scope, global, this, owner, kind, packed).length())
}

pub(crate) fn live_nodelist_len(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> Option<u32> {
    if this.internal_field_count() == crate::dom_wrapper::NL_PACKED_FIELD_COUNT
        && let Some(len) = live_nodelist_len_packed(scope, this)
    {
        return Some(len);
    }
    let owner = nl_owner(scope, this)?;
    let global = scope.get_current_context().global(scope);
    if let Some(want_name) = nl_by_name(scope, this)
        && let Some(len) = super::live_collections_html::count_elements_by_name_fast(
            scope, global, owner, &want_name,
        )
    {
        return Some(len);
    }
    if nl_is_labels(scope, this)
        && let Some(len) = super::live_collections_html::count_ctrl_labels_fast(scope, owner)
    {
        return Some(len);
    }
    if !nl_is_labels(scope, this)
        && nl_by_name(scope, this).is_none()
        && let Some(len) = native_child_nodes_len_fast(scope, owner)
    {
        return Some(len);
    }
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
    if let Some(tmpl) = cached_live_nl_template(scope)
        && let Some(nl) = init_native_nl(
            scope,
            tmpl,
            owner,
            NL_KIND_CHILD_NODES,
            (owner_nid >= 0).then_some(owner_nid),
            None,
        )
    {
        owner.set_internal_field(1, nl.into());
        return Some(nl);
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
    if let Some(tmpl) = cached_live_nl_template(scope)
        && let Some(nl) = alloc_native_nl(scope, tmpl, owner, NL_KIND_CHILD_NODES, None)
    {
        store_cached_child_nodes(scope, owner, packed3, nl);
        return Some(nl);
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
    if let Some(tmpl) = get_or_build_live_nl_template(scope, global)
        && let Some(nl) = alloc_native_nl(scope, tmpl, owner, NL_KIND_BY_NAME, Some(name.into()))
    {
        return Some(nl);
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
        if let Some(idx) = parse_array_index(&ps)
            && let Some(owner) = nl_owner(scope, target) {
                let kids = live_nl_array(scope, global, target, owner);
                if idx < kids.length()
                    && let Some(v) = kids.get_index(scope, idx) {
                        rv.set(v);
                        return None;
                    }
                rv.set_undefined();
                return None;
            }
        if ps == "length"
            && let Some(owner) = nl_owner(scope, target) {
                let len = live_nl_array(scope, global, target, owner).length();
                rv.set_uint32(len);
                return None;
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
        if let Some(idx) = parse_array_index(&ps)
            && let Some(owner) = nl_owner(scope, target) {
                let len = live_nl_array(scope, global, target, owner).length();
                rv.set_bool(idx < len);
                return None;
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
        if let Some(idx) = parse_array_index(&ps)
            && let Some(owner) = nl_owner(scope, target) {
                let kids = live_nl_array(scope, global, target, owner);
                if idx < kids.length()
                    && let Some(val) = kids.get_index(scope, idx) {
                        rv.set(make_readonly_prop_desc(scope, val).into());
                        return None;
                    }
                rv.set_undefined();
                return None;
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
