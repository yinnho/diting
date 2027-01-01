//! Backing cache (`HcCached`), lazy `ArrayBuffer` NID storage, and zero-`ContextScope`
//! indexed fast path for native live `HTMLCollection` wrappers.
//! Split out of `live_collections_native.rs` to keep both files well under the 1,500-line cap.

use std::cell::Cell;
use std::ffi::CStr;

use diting_runtime::vm::cppgc_bridge;
use v8::Local;

use crate::dom_wrapper::{
    DOM_BRAND_DOCUMENT, FastOwnerDocResult, cached_main_doc_fast, cached_realm_doc_flags,
    dom_node_nid_and_brand_fast, iframe_fast_doc_for_rid, iframe_fast_doc_is_html_and_rid,
    iframe_fast_resolve_owner_doc, known_html_tag_id, node_creation_realm,
    realm_all_docs_html_fast, v8_str_ascii_fast, with_fast_dom_tree, wrapper_get_fast,
};
use crate::webidl::core::v8_util::{as_arr, istr, owner_doc_get};
use crate::webidl::dom::collections_api::{lookup_single, supported_names};
use crate::webidl::dom::dom_wrap_sel::wrap_nid_fast;
use crate::webidl::dom::live_collections::{is_html_document, owner_node_doc};
use crate::webidl::fetch::blob_form::get_prop;

use super::fast_cache::{HcFastEntry, hc_fast_cache_slot};
use super::{hc_fast_nid, hc_slot_val};

/// Unique CppHeap tag for native live `HTMLCollection` metadata (`TAG_EVENT = 1`,
/// `TAG_EVENT_TARGET_LISTENERS = 2`).
pub(super) const TAG_HC_META: u16 = 3;

/// Zero-handle Oilpan backing for native live `HTMLCollection` instances.
///
/// Storing `packed` + precomputed `(owner_key, fast_slot)` + epoch cache stamps
/// in a CppHeap object replaces V8's out-of-line
/// `SlowGetAlignedPointerFromInternalField` (`Isolate::Current()` TLS lookup!)
/// and `SetAlignedPointerInInternalField` with a single inline
/// `v8::Object::unwrap::<TAG_HC_META, HcMetaCppObj>` (taking `&mut Isolate`
/// directly, zero TLS).
pub(super) struct HcMetaCppObj {
    pub(super) packed: usize,
    pub(super) owner_key: u64,
    pub(super) fast_slot: u8,
    pub(super) cache_valid: Cell<bool>,
    pub(super) cache_dom_ep: Cell<u64>,
    pub(super) cache_js_ep: Cell<u64>,
    pub(super) cache_ceil: Cell<i32>,
    pub(super) cache_root_nid: Cell<i32>,
}

// SAFETY: `HcMetaCppObj` holds only plain primitive scalars (zero V8/Oilpan handles).
unsafe impl v8::cppgc::GarbageCollected for HcMetaCppObj {
    fn trace(&self, _visitor: &mut v8::cppgc::Visitor) {}

    fn get_name(&self) -> &'static CStr {
        c"DitingLiveHtmlCollection"
    }
}

/// Classify `getElementsByTagName(a0)` into `(star_tag, simple_kind_tag)`:
/// - `"*"` -> `(true, 1)`
/// - exact lowercase ASCII known HTML tag (`1..=111`) -> `(false, tag_id + 1)`
/// - everything else (uppercase, prefixed, unknown/custom) -> `(false, 0)`
#[inline]
pub(super) fn classify_tag_name_arg(
    scope: &mut v8::PinScope<'_, '_>,
    a0: Option<Local<'_, v8::Value>>,
) -> (bool, u8) {
    let Some(s) = a0.and_then(|v| Local::<v8::String>::try_from(v).ok()) else {
        return (false, 0);
    };
    let mut b = [0u8; 32];
    let Some(ascii) = v8_str_ascii_fast(scope, s, &mut b) else {
        return (false, 0);
    };
    if ascii == "*" {
        return (true, 1);
    }
    let tid = known_html_tag_id(ascii);
    if tid != 0 {
        (false, tid + 1)
    } else {
        (false, 0)
    }
}

#[inline]
pub(super) fn wrap_hc_meta(
    scope: &mut v8::PinScope<'_, '_>,
    hc: Local<'_, v8::Object>,
    packed: usize,
    simple_kind_tag: u8,
) -> bool {
    let owner_nid = ((packed as u32) >> 1) as i32;
    let owner_key = HcFastEntry::pack_key(owner_nid, simple_kind_tag);
    let fast_slot = hc_fast_cache_slot(owner_nid, simple_kind_tag) as u8;
    let meta = HcMetaCppObj {
        packed,
        owner_key,
        fast_slot,
        cache_valid: Cell::new(false),
        cache_dom_ep: Cell::new(0),
        cache_js_ep: Cell::new(0),
        cache_ceil: Cell::new(0),
        cache_root_nid: Cell::new(-1),
    };
    cppgc_bridge::alloc_and_wrap::<TAG_HC_META, HcMetaCppObj>(scope, hc, meta).is_some()
}

/// Fast direct unwrap for V8 property interceptor callbacks (`args.holder()`)
/// where V8 guarantees `holder` is an API wrapper built by `live_hc_template`.
#[inline(always)]
pub(super) fn unwrap_hc_holder_meta(
    scope: &mut v8::PinScope<'_, '_>,
    holder: Local<'_, v8::Object>,
) -> Option<v8::cppgc::UnsafePtr<HcMetaCppObj>> {
    debug_assert!(holder.is_api_wrapper());
    // SAFETY: `holder` is an instance of `live_hc_template` wrapped with `TAG_HC_META`.
    unsafe { v8::Object::unwrap::<TAG_HC_META, HcMetaCppObj>(scope, holder) }
}

/// Safe unwrap for arbitrary JS objects (`this` on `HTMLCollection.prototype`).
#[inline(always)]
pub(super) fn read_hc_packed_meta(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<(usize, u64, u8)> {
    // SAFETY: `cppgc_bridge::with_unwrapped` checks `is_api_wrapper()` and tag equality.
    unsafe {
        cppgc_bridge::with_unwrapped::<TAG_HC_META, HcMetaCppObj, (usize, u64, u8)>(
            scope,
            obj,
            |m| (m.packed, m.owner_key, m.fast_slot),
        )
    }
}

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
fn val_is_back_compat(scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>) -> bool {
    let mut cm_buf = [0u8; 16];
    if let Ok(s) = Local::<v8::String>::try_from(v)
        && let Some(a) = v8_str_ascii_fast(scope, s, &mut cm_buf)
    {
        return a == "BackCompat";
    }
    v.to_rust_string_lossy(scope) == "BackCompat"
}

#[inline]
fn iframe_doc_compat_is_quirks(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
) -> bool {
    let cmk = istr(scope, b"_compatMode");
    doc.get(scope, cmk.into())
        .filter(|v| v.is_string())
        .is_some_and(|v| val_is_back_compat(scope, v))
}

/// Fast zero-`LookupIterator` owner-document resolution for detached packed
/// DOM nodes (`FastOwnerDocResult::Slow { saw_doc: false, start_is_doc_root: false, .. }`),
/// such as `iframeDoc.createElement("li")` (Backbone `TodoView.el`) and its
/// innerHTML descendants.
///
/// Returns:
/// - `Some(Some(doc))` when resolved to a specific document object (iframe or custom),
/// - `Some(None)` when verified to belong to the main document,
/// - `None` to fall back to `owner_node_doc`.
#[inline]
fn resolve_detached_owner_doc_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    owner: Local<'_, v8::Object>,
    nid: i32,
    top_nid: i32,
) -> Option<Option<Local<'s, v8::Object>>> {
    if let Some(v) = owner_doc_get(scope, owner.into())
        && let Ok(doc) = Local::<v8::Object>::try_from(v)
    {
        return Some(Some(doc));
    }
    let top_obj = if top_nid != nid {
        wrapper_get_fast(scope, top_nid)
    } else {
        None
    };
    if let Some(top) = top_obj
        && let Some(v) = owner_doc_get(scope, top.into())
        && let Ok(doc) = Local::<v8::Object>::try_from(v)
    {
        return Some(Some(doc));
    }
    let od_key = istr(scope, b"_ownerDoc");
    if owner.has_own_property(scope, od_key.into()) != Some(false) {
        return None;
    }
    if let Some(top) = top_obj
        && top.has_own_property(scope, od_key.into()) != Some(false)
    {
        return None;
    }
    let rid = node_creation_realm(scope, top_nid);
    if rid != 0 {
        return iframe_fast_doc_for_rid(scope, rid).map(Some);
    }
    if top_nid == nid || top_obj.is_some() || realm_all_docs_html_fast(scope).is_some() {
        return Some(None);
    }
    None
}

/// Zero-`LookupIterator` check for whether `owner`'s node document is an HTML
/// document (`is_html_document(owner_node_doc(owner))`), avoiding
/// `v8::Object::Get("nodeType")` + `v8::Object::Get("ownerDocument")` on
/// packed DOM elements/documents and registered `_IframeDocument`s, with full
/// proxy fallback via `owner_node_doc`.
#[inline]
pub(crate) fn owner_is_html_doc_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) -> bool {
    // fast-path: proxies and non-packed JS objects fall through to `owner_node_doc` below.
    if let Some((nid, brand)) = dom_node_nid_and_brand_fast(owner) {
        if let Some(all_html) = realm_all_docs_html_fast(scope) {
            return all_html;
        }
        if (brand & DOM_BRAND_DOCUMENT) != 0 {
            if let Some((_, main_html)) = cached_realm_doc_flags(scope)
                && main_html >= 0
                && cached_main_doc_fast(scope).is_some_and(|md| md == owner)
            {
                return main_html != 0;
            }
            return is_html_document(scope, owner);
        }
        if nid >= 0
            && let Some((fstate, main_html)) = cached_realm_doc_flags(scope)
        {
            match iframe_fast_resolve_owner_doc(scope, nid, (fstate >= 0).then_some(fstate as i32))
            {
                FastOwnerDocResult::MainDoc => {
                    if main_html >= 0 {
                        return main_html != 0;
                    }
                    if let Some(md) = cached_main_doc_fast(scope) {
                        return is_html_document(scope, md);
                    }
                }
                FastOwnerDocResult::ForeignDoc(doc) => {
                    if let Some((is_html, _)) = iframe_fast_doc_is_html_and_rid(scope, doc) {
                        return is_html;
                    }
                    return is_html_document(scope, doc);
                }
                FastOwnerDocResult::Slow {
                    top_nid,
                    saw_doc: false,
                    start_is_doc_root: false,
                    ..
                } => {
                    if let Some(resolved) =
                        resolve_detached_owner_doc_fast(scope, owner, nid, top_nid)
                    {
                        match resolved {
                            Some(doc) => {
                                if let Some((is_html, _)) =
                                    iframe_fast_doc_is_html_and_rid(scope, doc)
                                {
                                    return is_html;
                                }
                                if main_html >= 0
                                    && cached_main_doc_fast(scope).is_some_and(|md| md == doc)
                                {
                                    return main_html != 0;
                                }
                                return is_html_document(scope, doc);
                            }
                            None => {
                                if main_html >= 0 {
                                    return main_html != 0;
                                }
                                if let Some(md) = cached_main_doc_fast(scope) {
                                    return is_html_document(scope, md);
                                }
                            }
                        }
                    }
                }
                FastOwnerDocResult::Slow { .. } | FastOwnerDocResult::Unavailable => {}
            }
        }
    } else if !owner.is_proxy()
        && let Some((is_html, _)) = iframe_fast_doc_is_html_and_rid(scope, owner)
    {
        return is_html;
    }
    let owner_s = Local::new(scope, owner);
    owner_node_doc(scope, global, owner_s)
        .map(|d| is_html_document(scope, d))
        .unwrap_or(true)
}

/// Zero-`ownerDocument`-lookup check for whether `owner`'s node document is in
/// quirks mode (`compatMode === "BackCompat"`), replacing `owner_node_doc`
/// (`v8::Object::Get("nodeType")` + `v8::Object::Get("ownerDocument")`) on
/// packed DOM elements/documents and registered `_IframeDocument`s, with full
/// proxy fallback via `owner_node_doc`.
#[inline]
pub(crate) fn owner_is_quirks_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
) -> bool {
    // fast-path: proxies and non-packed JS objects fall through to `owner_node_doc` below.
    if let Some((nid, brand)) = dom_node_nid_and_brand_fast(owner) {
        if (brand & DOM_BRAND_DOCUMENT) != 0 {
            if cached_main_doc_fast(scope).is_some_and(|md| md == owner) {
                if with_fast_dom_tree(scope, |h| h.document_is_quirks()) == Some(false) {
                    return false;
                }
                if cached_realm_doc_flags(scope).is_some_and(|(_, mh)| mh == 0) {
                    return false;
                }
            }
            return get_prop(scope, owner, "compatMode")
                .is_some_and(|v| val_is_back_compat(scope, v));
        }
        if nid >= 0
            && let Some((fstate, main_html)) = cached_realm_doc_flags(scope)
        {
            if fstate == 0 {
                if main_html == 0
                    || with_fast_dom_tree(scope, |h| h.document_is_quirks()) == Some(false)
                {
                    return false;
                }
                if let Some(md) = cached_main_doc_fast(scope) {
                    return get_prop(scope, md, "compatMode")
                        .is_some_and(|v| val_is_back_compat(scope, v));
                }
            } else {
                match iframe_fast_resolve_owner_doc(
                    scope,
                    nid,
                    (fstate >= 0).then_some(fstate as i32),
                ) {
                    FastOwnerDocResult::MainDoc => {
                        if main_html == 0
                            || with_fast_dom_tree(scope, |h| h.document_is_quirks()) == Some(false)
                        {
                            return false;
                        }
                        if let Some(md) = cached_main_doc_fast(scope) {
                            return get_prop(scope, md, "compatMode")
                                .is_some_and(|v| val_is_back_compat(scope, v));
                        }
                    }
                    FastOwnerDocResult::ForeignDoc(doc) => {
                        if iframe_fast_doc_is_html_and_rid(scope, doc)
                            .is_some_and(|(is_html, _)| !is_html)
                        {
                            return false;
                        }
                        return iframe_doc_compat_is_quirks(scope, doc);
                    }
                    FastOwnerDocResult::Slow {
                        top_nid,
                        saw_doc: false,
                        start_is_doc_root: false,
                        ..
                    } => {
                        if let Some(resolved) =
                            resolve_detached_owner_doc_fast(scope, owner, nid, top_nid)
                        {
                            match resolved {
                                Some(doc) => {
                                    if let Some((is_html, _)) =
                                        iframe_fast_doc_is_html_and_rid(scope, doc)
                                    {
                                        if !is_html {
                                            return false;
                                        }
                                        return iframe_doc_compat_is_quirks(scope, doc);
                                    }
                                    if cached_main_doc_fast(scope).is_some_and(|md| md == doc) {
                                        if main_html == 0
                                            || with_fast_dom_tree(scope, |h| h.document_is_quirks())
                                                == Some(false)
                                        {
                                            return false;
                                        }
                                        return get_prop(scope, doc, "compatMode")
                                            .is_some_and(|v| val_is_back_compat(scope, v));
                                    }
                                    return get_prop(scope, doc, "compatMode")
                                        .is_some_and(|v| val_is_back_compat(scope, v));
                                }
                                None => {
                                    if main_html == 0
                                        || with_fast_dom_tree(scope, |h| h.document_is_quirks())
                                            == Some(false)
                                    {
                                        return false;
                                    }
                                    if let Some(md) = cached_main_doc_fast(scope) {
                                        return get_prop(scope, md, "compatMode")
                                            .is_some_and(|v| val_is_back_compat(scope, v));
                                    }
                                }
                            }
                        }
                    }
                    FastOwnerDocResult::Slow { .. } | FastOwnerDocResult::Unavailable => {}
                }
            }
        }
    } else if !owner.is_proxy()
        && let Some((is_html, _)) = iframe_fast_doc_is_html_and_rid(scope, owner)
    {
        if !is_html {
            return false;
        }
        return iframe_doc_compat_is_quirks(scope, owner);
    }
    let owner_s = Local::new(scope, owner);
    owner_node_doc(scope, global, owner_s)
        .and_then(|d| get_prop(scope, d, "compatMode"))
        .is_some_and(|v| val_is_back_compat(scope, v))
}

#[inline]
pub(super) fn read_hc_cached<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    holder: Local<'_, v8::Object>,
    stamp: (u64, u64, i32),
    root_nid: i32,
) -> Option<HcCached<'s>> {
    let ptr = unwrap_hc_holder_meta(scope, holder)?;
    // SAFETY: `ptr` is stack-pinned and `holder` is rooted for this call.
    let m = unsafe { ptr.as_ref() };
    if !m.cache_valid.get()
        || m.cache_dom_ep.get() != stamp.0
        || m.cache_js_ep.get() != stamp.1
        || m.cache_ceil.get() != stamp.2
        || m.cache_root_nid.get() != root_nid
    {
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
    scope: &mut v8::PinScope<'_, '_>,
    holder: Local<'_, v8::Object>,
    stamp: (u64, u64, i32),
    root_nid: i32,
    cached: &HcCached<'_>,
) {
    let val: Local<v8::Value> = match cached {
        HcCached::Array(a) => (*a).into(),
        HcCached::LazyNids(ab) => (*ab).into(),
    };
    holder.set_internal_field(4, val.into());
    if let Some(ptr) = unwrap_hc_holder_meta(scope, holder) {
        // SAFETY: `ptr` is stack-pinned and `holder` is rooted for this call.
        let m = unsafe { ptr.as_ref() };
        m.cache_dom_ep.set(stamp.0);
        m.cache_js_ep.set(stamp.1);
        m.cache_ceil.set(stamp.2);
        m.cache_root_nid.set(root_nid);
        m.cache_valid.set(true);
    }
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
    match read_hc_cached(scope, holder, (dom_ep, js_ep, -1), -1)? {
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
