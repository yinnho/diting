//! Backing cache (`HcCached`), lazy `ArrayBuffer` NID storage, and zero-`ContextScope`
//! indexed fast path for native live `HTMLCollection` wrappers.
//! Split out of `live_collections_native.rs` to keep both files well under the 1,500-line cap.

use v8::Local;

use crate::dom_wrapper::DOM_PTR_TAG;
use crate::webidl::core::v8_util::as_arr;
use crate::webidl::dom::collections_api::{lookup_single, supported_names};
use crate::webidl::dom::dom_wrap_sel::wrap_nid_fast;

use super::{hc_fast_nid, hc_slot_val, pack_cache_ceil, pack_cache_ep};

/// Cached backing for a native `HTMLCollection`: either an eagerly wrapped
/// `v8::Array` (fallback/parser-ceiling paths) or a GC-managed `v8::ArrayBuffer`
/// holding packed little-endian `i32` node IDs whose DOM wrappers are minted
/// lazily on indexed/named access.
pub(super) enum HcCached<'s> {
    Array(Local<'s, v8::Array>),
    LazyNids(Local<'s, v8::ArrayBuffer>),
}

#[inline]
pub(super) fn nids_to_array_buffer<'s>(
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
pub(super) fn lazy_ab_len(ab: Local<'_, v8::ArrayBuffer>) -> u32 {
    (ab.byte_length() / std::mem::size_of::<i32>()) as u32
}

#[inline]
pub(super) fn lazy_ab_nid_at(ab: Local<'_, v8::ArrayBuffer>, index: u32) -> Option<i32> {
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
    pub(super) fn len(&self) -> u32 {
        match self {
            HcCached::Array(a) => a.length(),
            HcCached::LazyNids(ab) => lazy_ab_len(*ab),
        }
    }

    #[inline]
    pub(super) fn get_index<'a>(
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
                if let Some(hit) = crate::dom_wrapper::wrapper_get_fast(scope, nid) {
                    return Some(hit.into());
                }
                let _gc_guard = crate::dom_wrapper::defer_pending_gc_guard(scope);
                let w = wrap_nid_fast(scope, global, nid);
                (!w.is_null_or_undefined()).then_some(w)
            }
        }
    }

    pub(super) fn lookup_named<'a>(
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
                        let _gc_guard = crate::dom_wrapper::defer_pending_gc_guard(scope);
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

    pub(super) fn supported_names(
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
                let _gc_guard = crate::dom_wrapper::defer_pending_gc_guard(scope);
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
pub(super) fn read_hc_cached<'s>(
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
pub(super) fn store_hc_cached(
    holder: Local<'_, v8::Object>,
    stamp: (u64, u64, i32),
    cached: &HcCached<'_>,
) {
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

#[inline]
pub(super) fn try_hc_idx_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    holder: Local<'_, v8::Object>,
    packed: usize,
    index: u32,
) -> Option<Option<Local<'s, v8::Value>>> {
    let fast_nid = hc_fast_nid(packed)?;
    if crate::dom_wrapper::has_membrane_objects(scope)
        || crate::dom_wrapper::fast_ptrs_from_iso(scope).is_none()
    {
        return None;
    }
    let (dom_ep, js_ep, false) = crate::dom_wrapper::with_fast_realm(scope, |st| {
        let dom_g = st.dom_tree.borrow();
        let dd = crate::dom_direct::DirectDom(dom_g.as_ref()?);
        Some((
            dd.dom_mutation_epoch(),
            st.dom_core.borrow().mutation_epoch(),
            dd.is_connected(fast_nid),
        ))
    })
    .flatten()?
    else {
        return None;
    };
    match read_hc_cached(scope, holder, (dom_ep, js_ep, -1))? {
        HcCached::Array(arr) => Some(
            (index < arr.length())
                .then(|| arr.get_index(scope, index))
                .flatten(),
        ),
        HcCached::LazyNids(ab) => {
            let Some(nid) = lazy_ab_nid_at(ab, index) else {
                return Some(None);
            };
            if let Some(hit) = crate::dom_wrapper::wrapper_get_fast(scope, nid) {
                return Some(Some(hit.into()));
            }
            crate::dom_wrapper::try_wrap_hc_elem_fast(scope, nid, fast_nid)
                .map(|el| Some(el.into()))
        }
    }
}
