//! Native C++ `ObjectTemplate` implementation of live `HTMLCollection`
//! (`children`, `getElementsByTagName`, `getElementsByTagNameNS`,
//! `getElementsByClassName`, `document.forms/images/links/scripts`).
//!
//! Replaces the per-access JS `v8::Proxy` trap (`cb_coll_proxy_get`) with V8's
//! native `IndexedPropertyHandlerConfiguration` + `NON_MASKING`
//! `NamedPropertyHandlerConfiguration` and aligned-pointer epoch caching in
//! internal fields (`HC_PACKED_FIELD_COUNT = 8`), eliminating string/number/array
//! allocations on O(N) indexed traversal (e.g. jQuery `cleanData(getAll(elem))`).

use v8::Local;

use super::collections_api::{lookup_single, supported_names};
use super::dom_wrap_sel::wrap_nid_fast;
use super::live_collections::{
    collect_descendant_nids_stackless, hc_cache_stamp_for_nid, is_html_document, is_html_ns,
    live_children_of, owner_node_doc, vec_to_v8_array,
};
use super::live_collections_html::{
    collect_descendant_elements, collect_descendant_elements_sel, direct_dom_root_nid,
    elem_qualified_name, is_simple_css_class_token, is_simple_html_tag_selector, qualname_eq_str,
    split_ascii_ws, wrap_nids_to_v8_array,
};
use crate::dom_wrapper::{
    DOM_PTR_TAG, HC_PACKED_FIELD_COUNT, cached_live_hc_template, store_live_hc_template,
    v8_str_ascii_fast,
};
use crate::layout_host::has_layout_host;
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_util::{as_arr, as_obj, istr, prop_i32, prop_obj, prop_str};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};

/// 48-bit aligned pointer packing in `InternalField(1)` of native 8-field
/// `HTMLCollection` instances:
/// - bit `0`: `0` (aligned)
/// - bits `1..=31`: `owner_nid` (`u32`, valid when `HC_HAS_FAST_NID_BIT` is set)
/// - bits `32..=35`: `kind` (`0..=7`)
/// - bit `36`: `HC_HAS_FAST_NID_BIT` (1 iff owner is a direct `DomTree` node)
/// - bit `37`: `HC_HTML_DOC_BIT` (for `tagName`: `is_html_document(owner_doc)`)
/// - bit `38`: `HC_STAR_TAG_BIT` (for `tagName`: `a0 == "*"`)
/// - bits `45..=47`: `HC_PACKED_MAGIC` (`0b111`, disjoint from DOM/NodeList magics)
///
/// Internal field layout (`HC_PACKED_FIELD_COUNT = 8`):
/// - `0`: `owner: v8::Object`
/// - `1`: aligned-pointer `packed` metadata
/// - `2`: `a0: v8::Value` (tag/ns/class string or undefined)
/// - `3`: `a1: v8::Value` (localName for `tagNameNS` or undefined)
/// - `4`: `cached_arr: v8::Array` (cached matching elements)
/// - `5`: aligned-pointer `CACHE_VALID_BIT | ((dom_ep & EP_MASK) << 1)`
/// - `6`: aligned-pointer `CACHE_VALID_BIT | ((js_ep & EP_MASK) << 1)`
/// - `7`: aligned-pointer `CACHE_VALID_BIT | ((ceil as u32 as usize) << 1)`
const HC_PACKED_MAGIC: usize = 0b111;
const HC_HAS_FAST_NID_BIT: usize = 1 << 36;
const HC_HTML_DOC_BIT: usize = 1 << 37;
const HC_STAR_TAG_BIT: usize = 1 << 38;

const HC_KIND_CHILDREN: u8 = 0;
const HC_KIND_TAG_NAME: u8 = 1;
const HC_KIND_TAG_NAME_NS: u8 = 2;
const HC_KIND_CLASS_NAME: u8 = 3;
const HC_KIND_DOC_FORMS: u8 = 4;
const HC_KIND_DOC_IMAGES: u8 = 5;
const HC_KIND_DOC_LINKS: u8 = 6;
const HC_KIND_DOC_SCRIPTS: u8 = 7;

const CACHE_VALID_BIT: usize = 1usize << 47;
const CACHE_EP_MASK: u64 = (1u64 << 46) - 1;

#[inline(always)]
fn pack_cache_ep(ep: u64) -> usize {
    CACHE_VALID_BIT | (((ep & CACHE_EP_MASK) as usize) << 1)
}

#[inline(always)]
fn pack_cache_ceil(ceil: i32) -> usize {
    CACHE_VALID_BIT | (((ceil as u32) as usize) << 1)
}

#[inline(always)]
fn pack_hc_aligned(kind: u8, fast_nid: Option<i32>, html_doc: bool, star_tag: bool) -> usize {
    let (has_nid, nid_bits) = match fast_nid {
        Some(n) if n >= 0 => (HC_HAS_FAST_NID_BIT, ((n as u32) as usize) << 1),
        _ => (0, 0),
    };
    let html_bit = if html_doc { HC_HTML_DOC_BIT } else { 0 };
    let star_bit = if star_tag { HC_STAR_TAG_BIT } else { 0 };
    (HC_PACKED_MAGIC << 45)
        | star_bit
        | html_bit
        | has_nid
        | (((kind as usize) & 0xF) << 32)
        | nid_bits
}

#[inline(always)]
fn read_hc_packed_field(obj: Local<'_, v8::Object>) -> Option<usize> {
    if obj.internal_field_count() != HC_PACKED_FIELD_COUNT {
        return None;
    }
    // SAFETY: Internal-field count is verified to match the exclusive
    // `HC_PACKED_FIELD_COUNT` (8) reserved solely for live `HTMLCollection`
    // instances, which store an even-aligned packed integer in slot 1 via
    // `DOM_PTR_TAG`.
    let packed = unsafe { obj.get_aligned_pointer_from_internal_field(1, DOM_PTR_TAG) } as usize;
    ((packed >> 45) == HC_PACKED_MAGIC).then_some(packed)
}

#[inline(always)]
fn hc_fast_nid(packed: usize) -> Option<i32> {
    if (packed & HC_HAS_FAST_NID_BIT) == 0 {
        return None;
    }
    Some(((packed as u32) >> 1) as i32)
}

#[inline(always)]
fn hc_kind(packed: usize) -> u8 {
    ((packed >> 32) & 0xF) as u8
}

#[inline]
fn hc_owner<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    holder: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let raw = holder.get_internal_field(scope, 0)?;
    let val: Local<v8::Value> = raw.try_into().ok()?;
    Local::<v8::Object>::try_from(val).ok()
}

#[inline]
fn hc_slot_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    holder: Local<'_, v8::Object>,
    slot: usize,
) -> Option<Local<'s, v8::Value>> {
    let raw = holder.get_internal_field(scope, slot)?;
    Local::<v8::Value>::try_from(raw).ok()
}

/// Cached backing for a native `HTMLCollection`: either an eagerly wrapped
/// `v8::Array` (fallback/parser-ceiling paths) or a GC-managed `v8::ArrayBuffer`
/// holding packed little-endian `i32` node IDs whose DOM wrappers are minted
/// lazily on indexed/named access.
enum HcCached<'s> {
    Array(Local<'s, v8::Array>),
    LazyNids(Local<'s, v8::ArrayBuffer>),
}

#[inline]
fn hc_cache_stamp_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    fast_nid: Option<i32>,
) -> Option<(u64, u64, i32)> {
    hc_cache_stamp_for_nid(scope, global, fast_nid)
}

#[inline]
fn nids_to_array_buffer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ids: &[i32],
) -> Local<'s, v8::ArrayBuffer> {
    let byte_len = ids.len().saturating_mul(std::mem::size_of::<i32>());
    let ab = v8::ArrayBuffer::new(scope, byte_len);
    if byte_len > 0
        && let Some(ptr) = ab.data()
    {
        // SAFETY: `ab` owns `byte_len` contiguous bytes for the duration of this copy.
        unsafe {
            std::ptr::copy_nonoverlapping(
                ids.as_ptr() as *const u8,
                ptr.as_ptr() as *mut u8,
                byte_len,
            );
        }
    }
    ab
}

#[inline]
fn lazy_ab_len(ab: Local<'_, v8::ArrayBuffer>) -> u32 {
    (ab.byte_length() / std::mem::size_of::<i32>()) as u32
}

#[inline]
fn lazy_ab_nid_at(ab: Local<'_, v8::ArrayBuffer>, index: u32) -> Option<i32> {
    let off = (index as usize).checked_mul(std::mem::size_of::<i32>())?;
    if off + std::mem::size_of::<i32>() > ab.byte_length() {
        return None;
    }
    let ptr = ab.data()?.as_ptr() as *const u8;
    // SAFETY: Bounds checked above; `read_unaligned` avoids alignment assumptions.
    Some(unsafe { (ptr.add(off) as *const i32).read_unaligned() })
}

#[inline]
fn lazy_ab_as_nids(ab: Local<'_, v8::ArrayBuffer>) -> Vec<i32> {
    let count = ab.byte_length() / std::mem::size_of::<i32>();
    if count == 0 {
        return Vec::new();
    }
    let Some(ptr) = ab.data() else {
        return Vec::new();
    };
    let mut out = vec![0i32; count];
    // SAFETY: `ab` has `count * 4` valid bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(
            ptr.as_ptr() as *const u8,
            out.as_mut_ptr() as *mut u8,
            count * std::mem::size_of::<i32>(),
        );
    }
    out
}

impl<'s> HcCached<'s> {
    #[inline]
    fn len(&self) -> u32 {
        match self {
            HcCached::Array(a) => a.length(),
            HcCached::LazyNids(ab) => lazy_ab_len(*ab),
        }
    }

    #[inline]
    fn get_index<'a>(
        &self,
        scope: &mut v8::PinScope<'a, '_>,
        global: Local<'_, v8::Object>,
        index: u32,
    ) -> Option<Local<'a, v8::Value>> {
        match self {
            HcCached::Array(arr) => {
                if index < arr.length() {
                    arr.get_index(scope, index)
                } else {
                    None
                }
            }
            HcCached::LazyNids(ab) => {
                let nid = lazy_ab_nid_at(*ab, index)?;
                let w = wrap_nid_fast(scope, global, nid);
                (!w.is_null_or_undefined()).then_some(w)
            }
        }
    }

    fn lookup_named<'a>(
        &self,
        scope: &mut v8::PinScope<'a, '_>,
        global: Local<'_, v8::Object>,
        name: &str,
    ) -> Option<Local<'a, v8::Value>> {
        if name.is_empty() {
            return None;
        }
        match self {
            HcCached::Array(arr) => lookup_single(scope, *arr, name),
            HcCached::LazyNids(ab) => {
                if lazy_ab_len(*ab) == 0 {
                    return None;
                }
                if !crate::dom_wrapper::has_surrogate_attrs(scope) {
                    let ids = lazy_ab_as_nids(*ab);
                    let found_nid = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                        let rv = h.0.read_view();
                        for &nid in &ids {
                            if nid < 0 {
                                continue;
                            }
                            let Some(node) = rv.get(diting_dom::NodeId::new(nid as u32)) else {
                                continue;
                            };
                            let diting_dom::NodeData::Element {
                                name: el_qn, attrs, ..
                            } = &node.data
                            else {
                                continue;
                            };
                            if attrs.iter().any(|a| {
                                a.name.ns.is_empty()
                                    && a.name.local.as_str() == "id"
                                    && a.value == name
                            }) {
                                return Some(nid);
                            }
                            if el_qn.ns == diting_dom::diting_html5ever::ns!(html)
                                && attrs.iter().any(|a| {
                                    a.name.ns.is_empty()
                                        && a.name.local.as_str() == "name"
                                        && a.value == name
                                })
                            {
                                return Some(nid);
                            }
                        }
                        None
                    })
                    .flatten();
                    if let Some(nid) = found_nid {
                        let w = wrap_nid_fast(scope, global, nid);
                        return (!w.is_null_or_undefined()).then_some(w);
                    }
                    return None;
                }
                let arr = self.materialize_array(scope, global);
                lookup_single(scope, arr, name)
            }
        }
    }

    fn supported_names(
        &self,
        scope: &mut v8::PinScope<'_, '_>,
        global: Local<'_, v8::Object>,
    ) -> Vec<String> {
        match self {
            HcCached::Array(arr) => supported_names(scope, *arr),
            HcCached::LazyNids(ab) => {
                if !crate::dom_wrapper::has_surrogate_attrs(scope) {
                    let ids = lazy_ab_as_nids(*ab);
                    if let Some(names) = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                        let rv = h.0.read_view();
                        let mut seen = std::collections::HashSet::new();
                        let mut out = Vec::new();
                        for &nid in &ids {
                            if nid < 0 {
                                continue;
                            }
                            let Some(node) = rv.get(diting_dom::NodeId::new(nid as u32)) else {
                                continue;
                            };
                            let diting_dom::NodeData::Element {
                                name: el_qn, attrs, ..
                            } = &node.data
                            else {
                                continue;
                            };
                            if let Some(id_a) = attrs
                                .iter()
                                .find(|a| a.name.ns.is_empty() && a.name.local.as_str() == "id")
                                && !id_a.value.is_empty()
                                && seen.insert(id_a.value.clone())
                            {
                                out.push(id_a.value.clone());
                            }
                            if el_qn.ns == diting_dom::diting_html5ever::ns!(html)
                                && let Some(nm_a) = attrs.iter().find(|a| {
                                    a.name.ns.is_empty() && a.name.local.as_str() == "name"
                                })
                                && !nm_a.value.is_empty()
                                && seen.insert(nm_a.value.clone())
                            {
                                out.push(nm_a.value.clone());
                            }
                        }
                        out
                    }) {
                        return names;
                    }
                }
                let arr = self.materialize_array(scope, global);
                supported_names(scope, arr)
            }
        }
    }

    fn materialize_array<'a>(
        &self,
        scope: &mut v8::PinScope<'a, '_>,
        global: Local<'_, v8::Object>,
    ) -> Local<'a, v8::Array> {
        match self {
            HcCached::Array(arr) => Local::new(scope, *arr),
            HcCached::LazyNids(ab) => {
                let ids = lazy_ab_as_nids(*ab);
                let mut elems: Vec<Local<v8::Value>> = Vec::with_capacity(ids.len());
                for id in ids {
                    let w = crate::dom_wrapper::wrapper_get_fast(scope, id)
                        .map(Local::<v8::Value>::from)
                        .unwrap_or_else(|| wrap_nid_fast(scope, global, id));
                    if w.boolean_value(scope) {
                        elems.push(w);
                    }
                }
                v8::Array::new_with_elements(scope, &elems)
            }
        }
    }
}

#[inline]
fn read_hc_cached<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    holder: Local<'_, v8::Object>,
    stamp: (u64, u64, i32),
) -> Option<HcCached<'s>> {
    // SAFETY: `holder` has verified `HC_PACKED_FIELD_COUNT` (8); slots 5..=7
    // hold either `0` (initial uncached nullptr) or aligned-pointer stamps.
    let s_dom = unsafe { holder.get_aligned_pointer_from_internal_field(5, DOM_PTR_TAG) } as usize;
    if s_dom != pack_cache_ep(stamp.0) {
        return None;
    }
    let s_js = unsafe { holder.get_aligned_pointer_from_internal_field(6, DOM_PTR_TAG) } as usize;
    if s_js != pack_cache_ep(stamp.1) {
        return None;
    }
    let s_ceil = unsafe { holder.get_aligned_pointer_from_internal_field(7, DOM_PTR_TAG) } as usize;
    if s_ceil != pack_cache_ceil(stamp.2) {
        return None;
    }
    let val = hc_slot_val(scope, holder, 4)?;
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(val) {
        return Some(HcCached::LazyNids(ab));
    }
    as_arr(val).map(HcCached::Array)
}

#[inline]
fn store_hc_cached(holder: Local<'_, v8::Object>, stamp: (u64, u64, i32), cached: &HcCached<'_>) {
    let val: Local<v8::Value> = match cached {
        HcCached::Array(a) => (*a).into(),
        HcCached::LazyNids(ab) => (*ab).into(),
    };
    holder.set_internal_field(4, val.into());
    holder.set_aligned_pointer_in_internal_field(
        5,
        pack_cache_ep(stamp.0) as *const std::ffi::c_void,
        DOM_PTR_TAG,
    );
    holder.set_aligned_pointer_in_internal_field(
        6,
        pack_cache_ep(stamp.1) as *const std::ffi::c_void,
        DOM_PTR_TAG,
    );
    holder.set_aligned_pointer_in_internal_field(
        7,
        pack_cache_ceil(stamp.2) as *const std::ffi::c_void,
        DOM_PTR_TAG,
    );
}

/// Fast pure-Rust ID collection for common live `HTMLCollection` kinds when no
/// parser script ceiling is active, avoiding eager V8 wrapper minting.
fn try_eval_hc_lazy_nids(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    holder: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    packed: usize,
) -> Option<Vec<i32>> {
    let kind = hc_kind(packed);
    let fast_nid = hc_fast_nid(packed);
    match kind {
        HC_KIND_CHILDREN => {
            let nid_i = fast_nid.or_else(|| {
                let n = super::domcore_node::nid_val(scope, owner);
                n.is_number().then(|| n.int32_value(scope)).flatten()
            })?;
            crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.element_children(nid_i))
        }
        HC_KIND_TAG_NAME => {
            let rnid = fast_nid.or_else(|| direct_dom_root_nid(scope, owner))?;
            if (packed & HC_STAR_TAG_BIT) != 0 {
                return collect_descendant_nids_stackless(scope, rnid, |_, _| true);
            }
            let slot2 = hc_slot_val(scope, holder, 2).filter(|v| !v.is_undefined());
            let mut qn_buf = [0u8; 64];
            let qn_owned: String;
            let qn: &str = if let Some(s) =
                slot2.and_then(|v| Local::<v8::String>::try_from(v).ok())
                && let Some(a) = v8_str_ascii_fast(scope, s, &mut qn_buf)
            {
                a
            } else {
                qn_owned = slot2
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                &qn_owned
            };
            if qn == "*" {
                return collect_descendant_nids_stackless(scope, rnid, |_, _| true);
            }
            let is_html_doc = (packed & HC_HTML_DOC_BIT) != 0;
            let mut low_buf = [0u8; 64];
            let low_owned: String;
            let qn_ascii_lower: &str = if qn.len() <= low_buf.len() && qn.is_ascii() {
                for (d, &b) in low_buf[..qn.len()].iter_mut().zip(qn.as_bytes()) {
                    *d = b.to_ascii_lowercase();
                }
                std::str::from_utf8(&low_buf[..qn.len()]).unwrap_or(qn)
            } else {
                low_owned = qn.to_ascii_lowercase();
                &low_owned
            };
            collect_descendant_nids_stackless(scope, rnid, |_, el| {
                if is_html_doc && el.ns == diting_dom::diting_html5ever::ns!(html) {
                    qualname_eq_str(el, qn_ascii_lower)
                } else {
                    qualname_eq_str(el, qn)
                }
            })
        }
        HC_KIND_CLASS_NAME if !crate::dom_wrapper::has_surrogate_attrs(scope) => {
            let rnid = fast_nid.or_else(|| direct_dom_root_nid(scope, owner))?;
            let raw = hc_slot_val(scope, holder, 2)
                .filter(|v| !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let tokens = split_ascii_ws(&raw);
            if tokens.is_empty() {
                return Some(Vec::new());
            }
            let owner_s = Local::new(scope, owner);
            let quirks = owner_node_doc(scope, global, owner_s)
                .and_then(|d| get_prop(scope, d, "compatMode"))
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "BackCompat");
            collect_descendant_nids_stackless(scope, rnid, |node, _| {
                let Some(cls_str) = node.get_attribute("class") else {
                    return false;
                };
                tokens.iter().all(|&want| {
                    cls_str.split(['\t', '\n', '\x0C', '\r', ' ']).any(|et| {
                        !et.is_empty()
                            && if quirks {
                                et.eq_ignore_ascii_case(want)
                            } else {
                                et == want
                            }
                    })
                })
            })
        }
        _ => None,
    }
}

#[inline]
fn native_hc_can_cache(
    scope: &mut v8::PinScope<'_, '_>,
    owner: Local<'_, v8::Object>,
    packed: usize,
) -> bool {
    (packed & HC_HAS_FAST_NID_BIT) != 0 || super::domcore_node::nid_val(scope, owner).is_number()
}

fn eval_hc_uncached<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    holder: Local<'_, v8::Object>,
    owner: Local<'s, v8::Object>,
    packed: usize,
) -> Local<'s, v8::Array> {
    let kind = hc_kind(packed);
    let fast_nid = hc_fast_nid(packed);
    match kind {
        HC_KIND_CHILDREN => {
            let nid_opt = fast_nid.or_else(|| {
                let n = super::domcore_node::nid_val(scope, owner);
                n.is_number().then(|| n.int32_value(scope)).flatten()
            });
            if let Some(nid_i) = nid_opt
                && let Some(ids) =
                    crate::dom_direct::with_dom_tree_ref(scope, |h| h.element_children(nid_i))
            {
                let mut elems: Vec<Local<v8::Value>> = Vec::with_capacity(ids.len());
                for id in ids {
                    let w = wrap_nid_fast(scope, global, id);
                    if w.boolean_value(scope) {
                        elems.push(w);
                    }
                }
                return v8::Array::new_with_elements(scope, &elems);
            }
            let out = v8::Array::new(scope, 0);
            let mut oi = 0u32;
            for child in live_children_of(scope, global, owner) {
                if let Some(co) = as_obj(child)
                    && prop_i32(scope, co, "nodeType") == Some(1)
                {
                    out.set_index(scope, oi, co.into());
                    oi += 1;
                }
            }
            out
        }
        HC_KIND_TAG_NAME => {
            let root_nid = fast_nid.or_else(|| direct_dom_root_nid(scope, owner));
            if (packed & HC_STAR_TAG_BIT) != 0 {
                if let Some(rnid) = root_nid
                    && let Some(ids) = collect_descendant_nids_stackless(scope, rnid, |_, _| true)
                    && let Some(arr) = wrap_nids_to_v8_array(scope, global, ids)
                {
                    return arr;
                }
                return vec_to_v8_array(collect_descendant_elements(scope, global, owner), scope);
            }
            let qn = hc_slot_val(scope, holder, 2)
                .filter(|v| !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if qn == "*" {
                if let Some(rnid) = root_nid
                    && let Some(ids) = collect_descendant_nids_stackless(scope, rnid, |_, _| true)
                    && let Some(arr) = wrap_nids_to_v8_array(scope, global, ids)
                {
                    return arr;
                }
                return vec_to_v8_array(collect_descendant_elements(scope, global, owner), scope);
            }
            let is_html_doc = (packed & HC_HTML_DOC_BIT) != 0;
            let qn_ascii_lower = qn.to_ascii_lowercase();
            if let Some(rnid) = root_nid
                && let Some(ids) = collect_descendant_nids_stackless(scope, rnid, |_, el| {
                    if is_html_doc && el.ns == diting_dom::diting_html5ever::ns!(html) {
                        qualname_eq_str(el, &qn_ascii_lower)
                    } else {
                        qualname_eq_str(el, &qn)
                    }
                })
                && let Some(arr) = wrap_nids_to_v8_array(scope, global, ids)
            {
                return arr;
            }
            let out = v8::Array::new(scope, 0);
            let mut oi = 0u32;
            let elems = if is_html_doc && is_simple_html_tag_selector(&qn) {
                collect_descendant_elements_sel(scope, global, owner, &qn_ascii_lower)
            } else {
                collect_descendant_elements(scope, global, owner)
            };
            for el in elems {
                if scope.is_execution_terminating() {
                    return v8::Array::new(scope, 0);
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
            out
        }
        HC_KIND_TAG_NAME_NS => {
            let want_ns: Option<String> = hc_slot_val(scope, holder, 2)
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty());
            let want_ln = hc_slot_val(scope, holder, 3)
                .filter(|v| !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let ns_wild = want_ns.as_deref() == Some("*");
            let ln_wild = want_ln == "*";
            let root_nid = fast_nid.or_else(|| direct_dom_root_nid(scope, owner));
            if let Some(rnid) = root_nid
                && let Some(ids) = collect_descendant_nids_stackless(scope, rnid, |_, el| {
                    let el_ns = el.ns.as_str();
                    let ns_ok = ns_wild
                        || match want_ns.as_deref() {
                            None => el_ns.is_empty(),
                            Some(w) => el_ns == w,
                        };
                    ns_ok && (ln_wild || el.local.as_str() == want_ln.as_str())
                })
                && let Some(arr) = wrap_nids_to_v8_array(scope, global, ids)
            {
                return arr;
            }
            let out = v8::Array::new(scope, 0);
            let mut oi = 0u32;
            for el in collect_descendant_elements(scope, global, owner) {
                if scope.is_execution_terminating() {
                    return v8::Array::new(scope, 0);
                }
                let el_ns = prop_str(scope, el, "namespaceURI").filter(|s| !s.is_empty());
                if !ns_wild && el_ns != want_ns {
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
            out
        }
        HC_KIND_CLASS_NAME => {
            let raw = hc_slot_val(scope, holder, 2)
                .filter(|v| !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let tokens = split_ascii_ws(&raw);
            if tokens.is_empty() {
                return v8::Array::new(scope, 0);
            }
            let quirks = owner_node_doc(scope, global, owner)
                .and_then(|d| get_prop(scope, d, "compatMode"))
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "BackCompat");
            let root_nid = fast_nid.or_else(|| direct_dom_root_nid(scope, owner));
            if let Some(rnid) = root_nid
                && let Some(ids) = collect_descendant_nids_stackless(scope, rnid, |node, _| {
                    let Some(cls_str) = node.get_attribute("class") else {
                        return false;
                    };
                    if tokens.len() == 1 {
                        let want = tokens[0];
                        return cls_str.split(['\t', '\n', '\x0C', '\r', ' ']).any(|et| {
                            !et.is_empty()
                                && if quirks {
                                    et.eq_ignore_ascii_case(want)
                                } else {
                                    et == want
                                }
                        });
                    }
                    tokens.iter().all(|&want| {
                        cls_str.split(['\t', '\n', '\x0C', '\r', ' ']).any(|et| {
                            !et.is_empty()
                                && if quirks {
                                    et.eq_ignore_ascii_case(want)
                                } else {
                                    et == want
                                }
                        })
                    })
                })
                && let Some(arr) = wrap_nids_to_v8_array(scope, global, ids)
            {
                return arr;
            }
            let out = v8::Array::new(scope, 0);
            let mut oi = 0u32;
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
                    return v8::Array::new(scope, 0);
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
            out
        }
        HC_KIND_DOC_FORMS | HC_KIND_DOC_IMAGES | HC_KIND_DOC_SCRIPTS => {
            let tag = match kind {
                HC_KIND_DOC_FORMS => "form",
                HC_KIND_DOC_IMAGES => "img",
                _ => "script",
            };
            let root_nid = fast_nid.or_else(|| direct_dom_root_nid(scope, owner));
            if let Some(rnid) = root_nid
                && let Some(ids) = collect_descendant_nids_stackless(scope, rnid, |_, el| {
                    el.ns == diting_dom::diting_html5ever::ns!(html) && el.local.as_str() == tag
                })
                && let Some(arr) = wrap_nids_to_v8_array(scope, global, ids)
            {
                return arr;
            }
            let out = v8::Array::new(scope, 0);
            let mut oi = 0u32;
            for el in collect_descendant_elements_sel(scope, global, owner, tag) {
                if scope.is_execution_terminating() {
                    return v8::Array::new(scope, 0);
                }
                let raw =
                    crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
                let ln = prop_str(scope, raw, "localName");
                if is_html_ns(scope, el) && ln.as_deref() == Some(tag) {
                    out.set_index(scope, oi, el.into());
                    oi += 1;
                }
            }
            out
        }
        HC_KIND_DOC_LINKS => {
            let root_nid = fast_nid.or_else(|| direct_dom_root_nid(scope, owner));
            if let Some(rnid) = root_nid
                && let Some(ids) = collect_descendant_nids_stackless(scope, rnid, |node, el| {
                    el.ns == diting_dom::diting_html5ever::ns!(html)
                        && matches!(el.local.as_str(), "a" | "area")
                        && node.get_attribute("href").is_some()
                })
                && let Some(arr) = wrap_nids_to_v8_array(scope, global, ids)
            {
                return arr;
            }
            let out = v8::Array::new(scope, 0);
            let mut oi = 0u32;
            let hk = v8_str(scope, "href");
            for el in collect_descendant_elements_sel(scope, global, owner, "a[href], area[href]") {
                if scope.is_execution_terminating() {
                    return v8::Array::new(scope, 0);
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
            out
        }
        _ => v8::Array::new(scope, 0),
    }
}

fn native_hc_cached<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    holder: Local<'_, v8::Object>,
    packed: usize,
) -> HcCached<'s> {
    let fast_nid = hc_fast_nid(packed);
    let fast_stamp = fast_nid
        .is_some()
        .then(|| hc_cache_stamp_fast(scope, global, fast_nid))
        .flatten();
    if let Some(st) = fast_stamp
        && let Some(cached) = read_hc_cached(scope, holder, st)
    {
        return cached;
    }
    let Some(owner) = hc_owner(scope, holder) else {
        return HcCached::Array(v8::Array::new(scope, 0));
    };
    let stamp = fast_stamp.or_else(|| {
        native_hc_can_cache(scope, owner, packed)
            .then(|| hc_cache_stamp_fast(scope, global, fast_nid))
            .flatten()
    });
    if fast_stamp.is_none()
        && let Some(st) = stamp
        && let Some(cached) = read_hc_cached(scope, holder, st)
    {
        return cached;
    }
    let cached = if stamp.is_some_and(|st| st.2 < 0)
        && let Some(ids) = try_eval_hc_lazy_nids(scope, global, holder, owner, packed)
    {
        HcCached::LazyNids(nids_to_array_buffer(scope, &ids))
    } else {
        HcCached::Array(eval_hc_uncached(scope, global, holder, owner, packed))
    };
    if let Some(st) = stamp
        && !scope.is_execution_terminating()
    {
        store_hc_cached(holder, st, &cached);
    }
    cached
}

/// Run a live `HTMLCollection` property interceptor in `holder`'s creation
/// context so cross-world reads (e.g. CDP isolated worlds) access `holder`'s
/// owning realm DOM tables.
#[inline]
fn with_hc_holder_realm<R>(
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

fn make_hc_prop_desc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
    enumerable: bool,
) -> Local<'s, v8::Object> {
    let desc = v8::Object::new(scope);
    let f = v8::Boolean::new(scope, false);
    let en = v8::Boolean::new(scope, enumerable);
    let t = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "value", val);
    set_prop(scope, desc, "writable", f.into());
    set_prop(scope, desc, "enumerable", en.into());
    set_prop(scope, desc, "configurable", t.into());
    desc
}

#[inline]
fn hc_reject(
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

// ---------------------------------------------------------------------------
// IndexedPropertyHandler callbacks
// ---------------------------------------------------------------------------

fn hc_idx_getter(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some(packed) = read_hc_packed_field(holder) else {
            return v8::Intercepted::kNo;
        };
        with_hc_holder_realm(scope, holder, |rscope, global| {
            let cached = native_hc_cached(rscope, global, holder, packed);
            if let Some(v) = cached.get_index(rscope, global, index) {
                rv.set(v);
                return v8::Intercepted::kYes;
            }
            v8::Intercepted::kNo
        })
    })
}

fn hc_idx_query(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some(packed) = read_hc_packed_field(holder) else {
            return v8::Intercepted::kNo;
        };
        let len = with_hc_holder_realm(scope, holder, |rscope, global| {
            native_hc_cached(rscope, global, holder, packed).len()
        });
        if index < len {
            // PropertyAttribute::READ_ONLY (1): writable=false, enumerable=true, configurable=true.
            rv.set_int32(1);
            return v8::Intercepted::kYes;
        }
        v8::Intercepted::kNo
    })
}

fn hc_idx_descriptor(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some(packed) = read_hc_packed_field(holder) else {
            return v8::Intercepted::kNo;
        };
        with_hc_holder_realm(scope, holder, |rscope, global| {
            let cached = native_hc_cached(rscope, global, holder, packed);
            if let Some(val) = cached.get_index(rscope, global, index) {
                rv.set(make_hc_prop_desc(rscope, val, true).into());
                return v8::Intercepted::kYes;
            }
            v8::Intercepted::kNo
        })
    })
}

fn hc_idx_enumerator(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Array>,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let holder = args.holder();
        let Some(packed) = read_hc_packed_field(holder) else {
            return;
        };
        let len = with_hc_holder_realm(scope, holder, |rscope, global| {
            native_hc_cached(rscope, global, holder, packed).len()
        });
        let out = v8::Array::new(scope, len as i32);
        for i in 0..len {
            let idx_v = v8::Integer::new_from_unsigned(scope, i);
            out.set_index(scope, i, idx_v.into());
        }
        rv.set(out);
    });
}

fn hc_idx_setter(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    _value: Local<'_, v8::Value>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let msg = format!(
            "Failed to set an indexed property [{index}] on 'HTMLCollection': Index property setter is not supported."
        );
        hc_reject(scope, &args, &mut rv, &msg)
    })
}

fn hc_idx_definer(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    _desc: &v8::PropertyDescriptor,
    _args: v8::PropertyCallbackArguments<'_>,
    _rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let msg = format!(
            "Failed to set an indexed property [{index}] on 'HTMLCollection': Index property setter is not supported."
        );
        throw_type_error(scope, &msg);
        v8::Intercepted::kYes
    })
}

fn hc_idx_deleter(
    scope: &mut v8::PinScope<'_, '_>,
    index: u32,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let holder = args.holder();
        let Some(packed) = read_hc_packed_field(holder) else {
            return v8::Intercepted::kNo;
        };
        let len = with_hc_holder_realm(scope, holder, |rscope, global| {
            native_hc_cached(rscope, global, holder, packed).len()
        });
        if index < len {
            return hc_reject(
                scope,
                &args,
                &mut rv,
                "Failed to delete an indexed property on 'HTMLCollection': Indexed property deleter is not supported.",
            );
        }
        v8::Intercepted::kNo
    })
}

// ---------------------------------------------------------------------------
// NamedPropertyHandler callbacks (NON_MASKING | ONLY_INTERCEPT_STRINGS)
// ---------------------------------------------------------------------------

#[inline]
fn key_to_cow<'a>(
    scope: &mut v8::PinScope<'_, '_>,
    key: Local<'_, v8::Name>,
    buf: &'a mut [u8; 64],
) -> std::borrow::Cow<'a, str> {
    if let Ok(s) = Local::<v8::String>::try_from(key)
        && let Some(ascii) = v8_str_ascii_fast(scope, s, buf)
    {
        return std::borrow::Cow::Borrowed(ascii);
    }
    std::borrow::Cow::Owned(key.to_rust_string_lossy(scope))
}

fn hc_named_getter(
    scope: &mut v8::PinScope<'_, '_>,
    key: Local<'_, v8::Name>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let mut buf = [0u8; 64];
        let name = key_to_cow(scope, key, &mut buf);
        if name.is_empty() {
            return v8::Intercepted::kNo;
        }
        let holder = args.holder();
        let Some(packed) = read_hc_packed_field(holder) else {
            return v8::Intercepted::kNo;
        };
        with_hc_holder_realm(scope, holder, |rscope, global| {
            let cached = native_hc_cached(rscope, global, holder, packed);
            if let Some(hit) = cached.lookup_named(rscope, global, &name) {
                rv.set(hit);
                return v8::Intercepted::kYes;
            }
            v8::Intercepted::kNo
        })
    })
}

fn hc_named_query(
    scope: &mut v8::PinScope<'_, '_>,
    key: Local<'_, v8::Name>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Integer>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let mut buf = [0u8; 64];
        let name = key_to_cow(scope, key, &mut buf);
        if name.is_empty() {
            return v8::Intercepted::kNo;
        }
        let holder = args.holder();
        let Some(packed) = read_hc_packed_field(holder) else {
            return v8::Intercepted::kNo;
        };
        with_hc_holder_realm(scope, holder, |rscope, global| {
            let cached = native_hc_cached(rscope, global, holder, packed);
            if cached.lookup_named(rscope, global, &name).is_some() {
                // Return DONT_ENUM (2) without READ_ONLY so `Object.create(collection)`
                // can define shadowing own properties on the receiver per WebIDL §3.9.2,
                // while `hc_named_definer` + `hc_named_descriptor` enforce read-only
                // semantics directly on the `HTMLCollection` itself.
                rv.set_int32(2);
                return v8::Intercepted::kYes;
            }
            v8::Intercepted::kNo
        })
    })
}

fn hc_named_descriptor(
    scope: &mut v8::PinScope<'_, '_>,
    key: Local<'_, v8::Name>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Value>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        let mut buf = [0u8; 64];
        let name = key_to_cow(scope, key, &mut buf);
        if name.is_empty() {
            return v8::Intercepted::kNo;
        }
        let holder = args.holder();
        let Some(packed) = read_hc_packed_field(holder) else {
            return v8::Intercepted::kNo;
        };
        with_hc_holder_realm(scope, holder, |rscope, global| {
            let cached = native_hc_cached(rscope, global, holder, packed);
            if let Some(hit) = cached.lookup_named(rscope, global, &name) {
                rv.set(make_hc_prop_desc(rscope, hit, false).into());
                return v8::Intercepted::kYes;
            }
            v8::Intercepted::kNo
        })
    })
}

fn hc_named_enumerator(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Array>,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let holder = args.holder();
        let Some(packed) = read_hc_packed_field(holder) else {
            return;
        };
        let names = with_hc_holder_realm(scope, holder, |rscope, global| {
            let cached = native_hc_cached(rscope, global, holder, packed);
            cached.supported_names(rscope, global)
        });
        let out = v8::Array::new(scope, names.len() as i32);
        for (i, n) in names.into_iter().enumerate() {
            if let Some(ns) = v8::String::new(scope, &n) {
                out.set_index(scope, i as u32, ns.into());
            }
        }
        rv.set(out);
    });
}

fn hc_named_reject_if_supported(
    scope: &mut v8::PinScope<'_, '_>,
    key: Local<'_, v8::Name>,
    args: &v8::PropertyCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<v8::Boolean>,
    msg: &str,
) -> v8::Intercepted {
    let mut buf = [0u8; 64];
    let name = key_to_cow(scope, key, &mut buf);
    if name.is_empty() {
        return v8::Intercepted::kNo;
    }
    let holder = args.holder();
    let Some(packed) = read_hc_packed_field(holder) else {
        return v8::Intercepted::kNo;
    };
    let supported = with_hc_holder_realm(scope, holder, |rscope, global| {
        let cached = native_hc_cached(rscope, global, holder, packed);
        cached.lookup_named(rscope, global, &name).is_some()
    });
    if supported {
        return hc_reject(scope, args, rv, msg);
    }
    v8::Intercepted::kNo
}

fn hc_named_definer(
    scope: &mut v8::PinScope<'_, '_>,
    key: Local<'_, v8::Name>,
    _desc: &v8::PropertyDescriptor,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        hc_named_reject_if_supported(
            scope,
            key,
            &args,
            &mut rv,
            "Failed to define a named property on 'HTMLCollection': Named property setter is not supported.",
        )
    })
}

fn hc_named_deleter(
    scope: &mut v8::PinScope<'_, '_>,
    key: Local<'_, v8::Name>,
    args: v8::PropertyCallbackArguments<'_>,
    mut rv: v8::ReturnValue<v8::Boolean>,
) -> v8::Intercepted {
    diting_runtime::op_reg::guard_v8_boundary(v8::Intercepted::kNo, || {
        hc_named_reject_if_supported(
            scope,
            key,
            &args,
            &mut rv,
            "Failed to delete a named property on 'HTMLCollection': Named property deleter is not supported.",
        )
    })
}

// ---------------------------------------------------------------------------
// Template builder & public entry points
// ---------------------------------------------------------------------------

fn hc_native_alloc_cb(
    _scope: &mut v8::PinScope<'_, '_>,
    _args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_, v8::Value>,
) {
}

fn get_or_build_live_hc_template<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::ObjectTemplate>> {
    if let Some(cached) = cached_live_hc_template(scope) {
        return Some(cached);
    }
    if !has_layout_host(scope) {
        return None;
    }
    let hc_proto = prop_obj(scope, global, "HTMLCollection")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)?;
    let tmpl = v8::FunctionTemplate::builder(hc_native_alloc_cb).build(scope);
    let inst = tmpl.instance_template(scope);
    inst.set_internal_field_count(HC_PACKED_FIELD_COUNT);
    inst.set_indexed_property_handler(
        v8::IndexedPropertyHandlerConfiguration::new()
            .getter(hc_idx_getter)
            .setter(hc_idx_setter)
            .query(hc_idx_query)
            .deleter(hc_idx_deleter)
            .enumerator(hc_idx_enumerator)
            .definer(hc_idx_definer)
            .descriptor(hc_idx_descriptor),
    );
    inst.set_named_property_handler(
        v8::NamedPropertyHandlerConfiguration::new()
            .getter(hc_named_getter)
            .query(hc_named_query)
            .deleter(hc_named_deleter)
            .enumerator(hc_named_enumerator)
            .definer(hc_named_definer)
            .descriptor(hc_named_descriptor)
            .flags(
                v8::PropertyHandlerFlags::NON_MASKING
                    | v8::PropertyHandlerFlags::ONLY_INTERCEPT_STRINGS,
            ),
    );
    let alloc_fn = tmpl.get_function(scope)?;
    let pk = istr(scope, b"prototype");
    alloc_fn.set(scope, pk.into(), hc_proto.into());
    store_live_hc_template(scope, inst, alloc_fn);
    Some(inst)
}

/// Construct a native C++ `ObjectTemplate`-backed live `HTMLCollection` for the
/// supported DOM live collection kinds. Returns `None` during snapshot bake or
/// for unrecognized kinds so `make_live_html_collection` falls back cleanly.
pub(crate) fn try_make_native_html_collection<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    kind: &str,
    a0: Option<Local<'_, v8::Value>>,
    a1: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    let kind_code = match kind {
        "children" => HC_KIND_CHILDREN,
        "tagName" => HC_KIND_TAG_NAME,
        "tagNameNS" => HC_KIND_TAG_NAME_NS,
        "className" => HC_KIND_CLASS_NAME,
        "docForms" => HC_KIND_DOC_FORMS,
        "docImages" => HC_KIND_DOC_IMAGES,
        "docLinks" => HC_KIND_DOC_LINKS,
        "docScripts" => HC_KIND_DOC_SCRIPTS,
        _ => return None,
    };
    let tmpl = get_or_build_live_hc_template(scope, global)?;
    let star_tag = kind_code == HC_KIND_TAG_NAME
        && a0
            .and_then(|v| Local::<v8::String>::try_from(v).ok())
            .is_some_and(|s| {
                let mut b = [0u8; 4];
                v8_str_ascii_fast(scope, s, &mut b) == Some("*")
            });
    let html_doc = if kind_code == HC_KIND_TAG_NAME && !star_tag {
        let owner_s = Local::new(scope, owner);
        owner_node_doc(scope, global, owner_s)
            .map(|d| is_html_document(scope, d))
            .unwrap_or(true)
    } else {
        true
    };
    let fast_nid = direct_dom_root_nid(scope, owner);
    let hc = tmpl.new_instance(scope)?;
    hc.set_internal_field(0, owner.into());
    let packed = pack_hc_aligned(kind_code, fast_nid, html_doc, star_tag);
    hc.set_aligned_pointer_in_internal_field(1, packed as *const std::ffi::c_void, DOM_PTR_TAG);
    if let Some(v0) = a0 {
        hc.set_internal_field(2, v0.into());
    }
    if let Some(v1) = a1 {
        hc.set_internal_field(3, v1.into());
    }
    Some(hc.into())
}

#[inline]
fn unwrap_native_hc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, usize)> {
    if let Some(packed) = read_hc_packed_field(this) {
        return Some((Local::new(scope, this), packed));
    }
    let raw = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, this)?;
    let packed = read_hc_packed_field(raw)?;
    Some((raw, packed))
}

#[inline]
pub(crate) fn is_native_hc(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) -> bool {
    unwrap_native_hc(scope, this).is_some()
}

#[inline]
pub(crate) fn native_hc_len(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> Option<u32> {
    let (holder, packed) = unwrap_native_hc(scope, this)?;
    let global = scope.get_current_context().global(scope);
    Some(native_hc_cached(scope, global, holder, packed).len())
}

#[inline]
pub(crate) fn native_hc_item<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    idx: u32,
) -> Option<Local<'s, v8::Value>> {
    let (holder, packed) = unwrap_native_hc(scope, this)?;
    let global = scope.get_current_context().global(scope);
    let cached = native_hc_cached(scope, global, holder, packed);
    if let Some(v) = cached.get_index(scope, global, idx)
        && !v.is_null_or_undefined()
    {
        return Some(v);
    }
    Some(v8::null(scope).into())
}

#[inline]
pub(crate) fn native_hc_named_item<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let (holder, packed) = unwrap_native_hc(scope, this)?;
    let global = scope.get_current_context().global(scope);
    let cached = native_hc_cached(scope, global, holder, packed);
    let hit = cached.lookup_named(scope, global, name);
    Some(hit.unwrap_or_else(|| v8::null(scope).into()))
}
