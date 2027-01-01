//! V8 158 Fast API callbacks and declarative macro helpers for hot DOM, SVG,
//! Node, CharacterData, and HTMLInputElement operations:
//! - `Element.prototype.className` setter (`FAST_EL_CLASS_NAME_SET`)
//! - `Element.prototype.id` setter (`FAST_EL_ID_SET`)
//! - `Element.prototype.removeAttribute` (`FAST_EL_RM_ATTR`)
//! - `Node.prototype.nodeValue` setter (`FAST_NODE_VALUE_SET`)
//! - `DOMTokenList.prototype.add(token)` / `remove(token)` (`FAST_DTL_ADD` / `FAST_DTL_REMOVE`)
//! - Plus Wave 11 Phase A Fast APIs in `dom_fast_api_extra.rs`:
//!   `FAST_EL_SET_ATTR_NS`, `FAST_EL_RM_ATTR_NS`, `FAST_CHILD_NODE_REMOVE`,
//!   `FAST_CD_DATA_SET`, `FAST_INPUT_CHECKED_SET`, `FAST_INPUT_VALUE_SET`,
//!   `FAST_NODE_TYPE_GET`, `FAST_NODE_IS_CONNECTED_GET`.
//!
//! Safety contract (Blueprint §3.2):
//! - `Type::Void` Fast APIs are 100% lazy-deopt safe in V8 158 even when slow fallback runs JS.
//! - Non-Void primitive Fast APIs (`Type::Int32` / `Type::Bool`) NEVER invoke user JS on any path.
//! - Every `SeqOneByteString` slice is copied off the V8 GC heap before any V8 allocation.
//! - Every `dom_node_nid_and_brand_fast` falls back to `*_slow` within 50 lines (`R-FAST-FALLBACK`).
//! - All 3 external references per `SyncCFunction` are registered via `push_dom_fast_api_refs`.

macro_rules! fast_api_type {
    (Void) => {
        v8::fast_api::Type::Void.as_info()
    };
    (Bool) => {
        v8::fast_api::Type::Bool.as_info()
    };
    (Int32) => {
        v8::fast_api::Type::Int32.as_info()
    };
    (Uint32) => {
        v8::fast_api::Type::Uint32.as_info()
    };
    (Float64) => {
        v8::fast_api::Type::Float64.as_info()
    };
    (V8Value) => {
        v8::fast_api::Type::V8Value.as_info()
    };
    (SeqOneByteString) => {
        v8::fast_api::Type::SeqOneByteString.as_info()
    };
    (CallbackOptions) => {
        v8::fast_api::Type::CallbackOptions.as_info()
    };
}

macro_rules! define_fast_cfunc {
    (
        $vis:vis static $name:ident : $info:ident = $cb:ident ( $($arg:ident),* $(,)? ) -> $ret:ident ;
    ) => {
        static $info: crate::webidl::finalize::finalize_window::SyncCFunctionInfo =
            crate::webidl::finalize::finalize_window::SyncCFunctionInfo(
                v8::fast_api::CFunctionInfo::new(
                    fast_api_type!($ret),
                    &[ $( fast_api_type!($arg) ),* ],
                    v8::fast_api::Int64Representation::Number,
                ),
            );

        $vis static $name: crate::webidl::finalize::finalize_window::SyncCFunction =
            crate::webidl::finalize::finalize_window::SyncCFunction::new(
                $cb as *const std::ffi::c_void,
                &$info,
            );
    };
}

#[path = "dom_fast_api_extra.rs"]
mod extra;
#[path = "dom_fast_api_geom.rs"]
mod geom;

#[cfg(test)]
pub(crate) use extra::EXTRA_FAST_HIT_COUNTS;
pub(crate) use extra::{
    FAST_CD_DATA_SET, FAST_CHILD_NODE_REMOVE, FAST_EL_RM_ATTR_NS, FAST_EL_SET_ATTR_NS,
    FAST_INPUT_CHECKED_SET, FAST_INPUT_VALUE_SET, FAST_NODE_IS_CONNECTED_GET, FAST_NODE_TYPE_GET,
    finish_remove_child_fast_or_slow, node_is_connected_pure_in_scope, remove_child_node_in_scope,
};
#[cfg(test)]
pub(crate) use geom::{
    FAST_HIT_COUNTS as GEOM_FAST_HIT_COUNTS, dtl_contains_fast_hits, reset_dtl_contains_fast_hits,
};
pub(crate) use geom::{
    install_dom_exc_alloc, install_domrect_fast_getters, install_el_has_attr_fast,
    install_el_matches_fast, install_el_scroll_fast_accessors, install_el_scroll_fast_methods,
    install_node_contains_fast, try_throw_dom_exc_pure,
};

#[cfg(test)]
pub(crate) static CORE_FAST_HIT_COUNTS: [std::sync::atomic::AtomicUsize; 7] = [
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
];

#[cfg(test)]
static DTL_HITS_REF: std::sync::OnceLock<&'static [std::sync::atomic::AtomicUsize; 3]> =
    std::sync::OnceLock::new();

#[cfg(test)]
pub(crate) fn register_dtl_hit_counts(c: &'static [std::sync::atomic::AtomicUsize; 3]) {
    let _ = DTL_HITS_REF.set(c);
}

#[cfg(test)]
pub(crate) fn dtl_hit_counts() -> [usize; 3] {
    DTL_HITS_REF.get().map_or([0, 0, 0], |arr| {
        [
            arr[0].load(std::sync::atomic::Ordering::Relaxed),
            arr[1].load(std::sync::atomic::Ordering::Relaxed),
            arr[2].load(std::sync::atomic::Ordering::Relaxed),
        ]
    })
}

#[inline(always)]
fn bump_core_hit(idx: usize) {
    #[cfg(test)]
    CORE_FAST_HIT_COUNTS[idx].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(test))]
    let _ = idx;
}

use v8::{Local, Name};

use crate::dom_wrapper::{
    DOM_BRAND_CDATA, DOM_BRAND_COMMENT, DOM_BRAND_DOCTYPE, DOM_BRAND_DOCUMENT, DOM_BRAND_ELEMENT,
    DOM_BRAND_FRAGMENT, DOM_BRAND_SHADOW_ROOT, DOM_BRAND_TEXT, dom_brand_tag_id,
    dom_node_nid_and_brand_fast, fast_ptrs_from_iso, html_tag_pair, v8_str_ascii_fast,
    with_fast_dom_core_tree,
};
use crate::webidl::core::v8_util::istr;
use crate::webidl::fetch::blob_form::{call_global, v8_str};
use crate::webidl::finalize::finalize_window::{
    RawCb, make_native_fn, make_native_fn_fast, push_fast_cfunc_refs,
};

#[inline]
pub(super) fn copy_one_byte_off_heap<'a>(
    bytes: &[u8],
    stack: &'a mut [u8; 256],
    heap: &'a mut Vec<u8>,
) -> &'a [u8] {
    if bytes.len() <= stack.len() {
        stack[..bytes.len()].copy_from_slice(bytes);
        &stack[..bytes.len()]
    } else {
        heap.clear();
        heap.extend_from_slice(bytes);
        heap.as_slice()
    }
}

/// Check surrogate-attr & creation-realm flags for `nid` without opening a
/// `PinScope`. Returns:
/// - `None` when surrogate attributes are active in this realm (caller must
///   fall back to slow path so UTF-16 sidecars stay in sync),
/// - `Some(has_cr)` otherwise, where `has_cr` is true iff creation realms are
///   active (e.g. inside an iframe such as Speedometer 3.1's `testFrame`).
#[inline]
pub(super) fn fast_attr_realm_state(isolate: &v8::Isolate, nid: i32) -> Option<bool> {
    let any_surr = super::domcore_elem_attr::any_surrogate_attr_ever();
    let has_surr_or_cr = if let Some(fp) = fast_ptrs_from_iso(isolate) {
        let w = fp.wrappers.get();
        if w.is_null() {
            return None;
        }
        // SAFETY: `alive == true` guarantees `DomWrapperTable` is live.
        unsafe { &*w }.borrow().has_surrogate_or_creation_realm(nid)
    } else {
        let addr = diting_runtime::isolate_identity(isolate);
        (any_surr && crate::dom_wrapper::has_surrogate_attrs_by_addr(addr))
            || crate::dom_wrapper::needs_attr_realm_slow_path_by_addr(addr, nid)
    };
    if has_surr_or_cr
        && any_surr
        && crate::dom_wrapper::has_surrogate_attrs_by_addr(diting_runtime::isolate_identity(
            isolate,
        ))
    {
        return None;
    }
    Some(has_surr_or_cr)
}

// ---------------------------------------------------------------------------
// 1. Element.prototype.className setter (`FAST_EL_CLASS_NAME_SET`)
// ---------------------------------------------------------------------------

#[inline(never)]
fn fast_el_class_name_set_slow(
    recv: Local<v8::Object>,
    val_arg: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    // SAFETY: `opts` originates from an active V8 Fast API callback on this thread.
    v8::callback_scope!(unsafe scope, opts);
    super::domcore_elem::el_class_name_set_impl(scope, recv, val_arg);
}

// SAFETY: V8 TurboFan invokes Fast API callbacks with valid `Local` handles and
// a non-null `FastApiCallbackOptions` pointer for the duration of the call.
unsafe extern "C" fn fast_el_class_name_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_core_hit(0);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        // SAFETY: `options` is guaranteed non-null and valid for this Fast API call.
        let opts = unsafe { &*options };
        if let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv)
            && (brand & DOM_BRAND_ELEMENT) != 0
            && nid >= 0
            && let Ok(s) = Local::<v8::String>::try_from(val)
        {
            // SAFETY: `opts` belongs to the currently entered isolate on this thread.
            let isolate = unsafe { opts.isolate_unchecked() };
            let mut buf = [0u8; 256];
            if let Some(val_str) = v8_str_ascii_fast(isolate, s, &mut buf)
                && let Some(has_cr) = fast_attr_realm_state(isolate, nid)
                && let Some((need_cr_cold, root_info, w)) =
                    super::domcore_elem_attr::try_fast_plain_attr_write_iso(
                        isolate, nid, "class", val_str, true, has_cr,
                    )
            {
                if !need_cr_cold && !w.has_reactions() && !w.conn && !w.sh {
                    return;
                }
                // SAFETY: `opts` originates from this active Fast API callback.
                v8::callback_scope!(unsafe scope, opts);
                if need_cr_cold {
                    super::domcore_elem_attr::record_attr_realm_from_root_info(
                        scope, recv, nid, "class", root_info,
                    );
                }
                if w.has_reactions() || w.conn || w.sh {
                    super::domcore_elem_attr::finish_class_name_write(scope, recv, &w);
                }
                return;
            }
        }
        fast_el_class_name_set_slow(recv, val, opts);
    });
}

define_fast_cfunc!(
    pub(crate) static FAST_EL_CLASS_NAME_SET: FAST_EL_CLASS_NAME_SET_INFO =
        fast_el_class_name_set(V8Value, V8Value, CallbackOptions) -> Void;
);

// ---------------------------------------------------------------------------
// 2. Element.prototype.id setter (`FAST_EL_ID_SET`)
// ---------------------------------------------------------------------------

#[inline(never)]
fn fast_el_id_set_slow(
    recv: Local<v8::Object>,
    val_arg: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    v8::callback_scope!(unsafe scope, opts);
    let ak = istr(scope, b"id");
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    super::domcore_elem_attr::set_element_attr_native(scope, global, recv, ak.into(), val_arg);
}

#[inline]
fn is_doc_named_tag_id(tag_id: u8) -> bool {
    matches!(
        html_tag_pair(tag_id).map(|(l, _)| l),
        None | Some("embed" | "form" | "iframe" | "img" | "object")
    )
}

unsafe extern "C" fn fast_el_id_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_core_hit(1);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        if let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv)
            && (brand & DOM_BRAND_ELEMENT) != 0
            && nid >= 0
            && !is_doc_named_tag_id(dom_brand_tag_id(brand))
            && let Ok(s) = Local::<v8::String>::try_from(val)
        {
            let isolate = unsafe { opts.isolate_unchecked() };
            let mut buf = [0u8; 256];
            if let Some(val_str) = v8_str_ascii_fast(isolate, s, &mut buf)
                && let Some(has_cr) = fast_attr_realm_state(isolate, nid)
                && let Some((existed, w)) = with_fast_dom_core_tree(isolate, |c, dom, h| {
                    let existed = !has_cr
                        || dom
                            .with_node(diting_dom::NodeId::new(nid as u32), |n| {
                                n.get_attribute("id").is_some()
                            })
                            .unwrap_or(false);
                    (
                        existed,
                        c.set_attribute(dom, Some(h), nid, "id", val_str, ""),
                    )
                })
            {
                if existed && !w.has_reactions() && !w.sh {
                    return;
                }
                v8::callback_scope!(unsafe scope, opts);
                if !existed {
                    let rid = super::domcore_elem_attr::elem_doc_realm_id_fast(scope, recv, nid);
                    crate::dom_wrapper::record_attr_creation_realm(scope, nid, "", "id", rid);
                }
                if w.has_reactions() {
                    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
                    super::domcore_elem_attr::handle_dom_attr_write(scope, global, recv, &w, true);
                }
                return;
            }
        }
        fast_el_id_set_slow(recv, val, opts);
    });
}

define_fast_cfunc!(
    pub(crate) static FAST_EL_ID_SET: FAST_EL_ID_SET_INFO =
        fast_el_id_set(V8Value, V8Value, CallbackOptions) -> Void;
);

// ---------------------------------------------------------------------------
// 3. Element.prototype.removeAttribute (`FAST_EL_RM_ATTR`)
// ---------------------------------------------------------------------------

#[inline]
fn is_special_rm_attr(n: &str) -> bool {
    n.starts_with("on")
        || n.starts_with("aria-")
        || matches!(
            n,
            "id" | "name"
                | "class"
                | "style"
                | "open"
                | "popover"
                | "type"
                | "selected"
                | "disabled"
                | "value"
                | "checked"
                | "slot"
                | "href"
                | "src"
                | "srcdoc"
                | "form"
                | "list"
                | "usemap"
                | "ismap"
                | "tabindex"
                | "contenteditable"
                | "inert"
                | "hidden"
                | "readonly"
                | "required"
                | "min"
                | "max"
                | "minlength"
                | "maxlength"
                | "pattern"
                | "step"
                | "multiple"
                | "rel"
                | "media"
                | "crossorigin"
                | "integrity"
                | "referrerpolicy"
                | "sandbox"
                | "allow"
        )
}

#[inline(never)]
fn fast_el_rm_attr_slow(
    recv: Local<v8::Object>,
    bytes: &[u8],
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    let mut stack = [0u8; 256];
    let mut heap = Vec::new();
    let stable = copy_one_byte_off_heap(bytes, &mut stack, &mut heap);
    v8::callback_scope!(unsafe scope, opts);
    let Some(name_s) = v8::String::new_from_one_byte(scope, stable, v8::NewStringType::Normal)
    else {
        return;
    };
    if let Some(host_fn) = crate::webidl::core::v8_util::as_fn(opts.data) {
        let _ = host_fn.call(scope, recv.into(), &[name_s.into()]);
        return;
    }
    let pk = crate::webidl::core::v8_util::priv_key_bytes(scope, b"diting:el_attr_cache");
    if recv.has_private(scope, pk) == Some(true)
        && let Ok(n_str) = std::str::from_utf8(stable)
    {
        super::attributes_api::detach_cached_attr_by_name(scope, recv, n_str);
    }
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    super::domcore_elem_attr::remove_element_attr_native(scope, global, recv, name_s.into());
}

unsafe extern "C" fn fast_el_rm_attr(
    recv: Local<v8::Object>,
    name: *const v8::fast_api::FastApiOneByteString,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_core_hit(2);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let (bytes, opts) = unsafe { ((&*name).as_bytes(), &*options) };
        if !bytes.is_empty() && bytes.is_ascii() && !bytes.iter().any(|b| b.is_ascii_uppercase()) {
            // SAFETY: checked `bytes.is_ascii()` above.
            let n_s = unsafe { std::str::from_utf8_unchecked(bytes) };
            // fast-path: non-packed / proxy / special attrs fall back to `fast_el_rm_attr_slow` below.
            if !is_special_rm_attr(n_s)
                && let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv)
                && (brand & DOM_BRAND_ELEMENT) != 0
                && nid >= 0
            {
                let isolate = unsafe { opts.isolate_unchecked() };
                if let Some(has_cr) = fast_attr_realm_state(isolate, nid) {
                    let had_opt = with_fast_dom_core_tree(isolate, |_, dom, _| {
                        dom.with_node(diting_dom::NodeId::new(nid as u32), |n| {
                            n.get_attribute(n_s).is_some()
                        })
                        .unwrap_or(false)
                    });
                    if had_opt == Some(false) {
                        // Absent attribute: exact DOM no-op with zero CallbackScope.
                        return;
                    }
                    if had_opt == Some(true) {
                        // If element has cached `Attr` nodes (`attributes_api`), delegate
                        // to slow/host_fn BEFORE removal so `detach_row` clears `ownerElement`.
                        let has_attr_cache = {
                            let mut stack = [0u8; 256];
                            let mut heap = Vec::new();
                            let stable = copy_one_byte_off_heap(bytes, &mut stack, &mut heap);
                            v8::callback_scope!(unsafe scope, opts);
                            let pk = crate::webidl::core::v8_util::priv_key_bytes(
                                scope,
                                b"diting:el_attr_cache",
                            );
                            if recv.has_private(scope, pk) == Some(true) {
                                if let Some(name_s) = v8::String::new_from_one_byte(
                                    scope,
                                    stable,
                                    v8::NewStringType::Normal,
                                ) {
                                    if let Some(host_fn) =
                                        crate::webidl::core::v8_util::as_fn(opts.data)
                                    {
                                        let _ = host_fn.call(scope, recv.into(), &[name_s.into()]);
                                    } else {
                                        if let Ok(n_str) = std::str::from_utf8(stable) {
                                            super::attributes_api::detach_cached_attr_by_name(
                                                scope, recv, n_str,
                                            );
                                        }
                                        let global =
                                            crate::webidl::iframe::iframe_fast_apis::top_global_of(
                                                scope,
                                            );
                                        super::domcore_elem_attr::remove_element_attr_native(
                                            scope,
                                            global,
                                            recv,
                                            name_s.into(),
                                        );
                                    }
                                }
                                true
                            } else {
                                // Remove right inside this scope using `stable` (off-heap).
                                let local = unsafe { std::str::from_utf8_unchecked(stable) };
                                if let Some(w) = with_fast_dom_core_tree(scope, |c, dom, h| {
                                    c.remove_attribute(dom, Some(h), nid, local, false, "")
                                }) {
                                    if has_cr {
                                        crate::dom_wrapper::remove_attr_creation_realm(
                                            scope, nid, "", local,
                                        );
                                    }
                                    if w.has_reactions() {
                                        let global =
                                            crate::webidl::iframe::iframe_fast_apis::top_global_of(
                                                scope,
                                            );
                                        super::domcore_elem_attr::handle_dom_attr_write(
                                            scope, global, recv, &w, true,
                                        );
                                    }
                                }
                                true
                            }
                        };
                        if has_attr_cache {
                            return;
                        }
                    }
                }
            }
        }
        fast_el_rm_attr_slow(recv, bytes, opts);
    });
}

define_fast_cfunc!(
    pub(crate) static FAST_EL_RM_ATTR: FAST_EL_RM_ATTR_INFO =
        fast_el_rm_attr(V8Value, SeqOneByteString, CallbackOptions) -> Void;
);

// ---------------------------------------------------------------------------
// 4. Node.prototype.nodeValue setter (`FAST_NODE_VALUE_SET`)
// ---------------------------------------------------------------------------

#[inline(never)]
fn fast_node_value_set_slow(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    v8::callback_scope!(unsafe scope, opts);
    if let Some(host_fn) = crate::webidl::core::v8_util::as_fn(opts.data) {
        let _ = host_fn.call(scope, recv.into(), &[val]);
        return;
    }
    super::dom_patches_api::nodelevel::nodelevel_set_from_data(scope, recv, opts.data, val);
}

/// Shared fast text-node/comment-node writer used by both `FAST_NODE_VALUE_SET`
/// (`null | undefined -> ""`) and `FAST_CD_DATA_SET` (`null -> ""`,
/// `undefined -> "undefined"`).
#[inline]
pub(super) fn try_fast_text_node_set(
    recv: Local<v8::Object>,
    nid: i32,
    val: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
    undefined_is_empty: bool,
) -> bool {
    let isolate = unsafe { opts.isolate_unchecked() };
    let mut small = [0u8; 256];
    let mut med = [0u8; 2048];
    let mut ibuf = [0u8; 16];
    let ascii_opt: Option<&str> = if val.is_null() {
        Some("")
    } else if val.is_undefined() {
        Some(if undefined_is_empty { "" } else { "undefined" })
    } else if let Ok(s) = Local::<v8::String>::try_from(val) {
        let len = s.length();
        if len == 0 {
            Some("")
        } else if !s.is_onebyte() {
            None
        } else if len <= small.len() {
            v8_str_ascii_fast(isolate, s, &mut small)
        } else if len <= med.len() {
            v8_str_ascii_fast(isolate, s, &mut med)
        } else {
            None
        }
    } else if let Ok(iv) = Local::<v8::Int32>::try_from(val) {
        Some(crate::dom_core::mutate::fmt_i32_ascii(
            iv.value(),
            &mut ibuf,
        ))
    } else {
        None
    };
    let Some(new_str) = ascii_opt else {
        return false;
    };
    v8::callback_scope!(unsafe scope, opts);
    let global = scope.get_current_context().global(scope);
    let top_g = if crate::dom_wrapper::has_child_iframes(scope) {
        crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
            .unwrap_or(global)
    } else {
        global
    };
    let has_ranges = super::domcore_node::sr_slot_arr(scope, top_g)
        .and_then(|arr| arr.get_index(scope, 6))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        .is_none_or(|m| m.size() > 0);
    if has_ranges {
        return false;
    }
    if super::domcore_chardata::any_cd_u16_surrogate_ever() {
        let k = istr(scope, b"diting#cd-u16");
        let pk_u16 = v8::Private::for_api(scope, Some(k));
        if recv
            .get_private(scope, pk_u16)
            .is_some_and(|v| !v.is_undefined())
        {
            return false;
        }
    }
    let res = with_fast_dom_core_tree(scope, |c, dom, h| {
        let node_id = diting_dom::NodeId::new(nid as u32);
        let parent_is_script = dom
            .with_node(node_id, |n| n.parent)
            .flatten()
            .and_then(|pid| {
                dom.with_node(pid, |pn| {
                    matches!(&pn.data, diting_dom::NodeData::Element { name, .. } if name.local.as_str() == "script")
                })
            })
            .unwrap_or(false);
        if parent_is_script {
            return None;
        }
        if !c.has_mo.get()
            || !crate::dom_core::mo::mo_may_watch_node_in_dom(
                c,
                dom,
                node_id,
                crate::dom_core::mo::MoKindMask::CharacterData,
            )
        {
            let same = dom
                .with_node(node_id, |n| match &n.data {
                    diting_dom::NodeData::Text { contents }
                    | diting_dom::NodeData::Comment { contents } => contents == new_str,
                    _ => false,
                })
                .unwrap_or(false);
            if same {
                return Some(false);
            }
        }
        Some(c.set_text_content(dom, Some(h), nid, new_str))
    })
    .flatten();
    if let Some(mo_armed) = res {
        if mo_armed {
            let _ = call_global(scope, top_g, "__moArm", &[]);
        }
        return true;
    }
    false
}

unsafe extern "C" fn fast_node_value_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_core_hit(3);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        if let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv) {
            if (brand
                & (DOM_BRAND_ELEMENT
                    | DOM_BRAND_DOCUMENT
                    | DOM_BRAND_FRAGMENT
                    | DOM_BRAND_SHADOW_ROOT
                    | DOM_BRAND_DOCTYPE))
                != 0
            {
                return;
            }
            if (brand & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT)) != 0
                && (brand & DOM_BRAND_CDATA) == 0
                && nid >= 0
                && try_fast_text_node_set(recv, nid, val, opts, true)
            {
                return;
            }
        }
        fast_node_value_set_slow(recv, val, opts);
    });
}

define_fast_cfunc!(
    pub(crate) static FAST_NODE_VALUE_SET: FAST_NODE_VALUE_SET_INFO =
        fast_node_value_set(V8Value, V8Value, CallbackOptions) -> Void;
);

// ---------------------------------------------------------------------------
// 5. Node.prototype.hasChildNodes() (`Type::Bool` — 100% pure-native!)
//    & Element.prototype.childElementCount (`Type::Uint32` — 100% pure-native!)
// ---------------------------------------------------------------------------

#[inline]
fn node_has_child_nodes_pure_in_scope(
    scope: &mut v8::PinScope<'_, '_>,
    recv: Local<'_, v8::Value>,
) -> bool {
    let Ok(raw) = Local::<v8::Object>::try_from(recv) else {
        geom::throw_type_pure(scope, "Illegal invocation");
        return false;
    };
    let this = crate::webidl::core::dispatch::unwrap_membrane_only(scope, raw).unwrap_or(raw);
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, this).filter(|&n| n >= 0) {
        return crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.first_child(nid) >= 0)
            .unwrap_or(false);
    }
    if geom::is_pure_iframe_doc(scope, this) {
        return extra::own_data_prop_pure(scope, this, b"_root")
            .is_some_and(|v| v.is_object() && !v.is_null())
            || extra::own_data_prop_pure(scope, this, b"_doctype")
                .is_some_and(|v| v.is_object() && !v.is_null());
    }
    if crate::dom_wrapper::dom_node_brand(scope, this).is_none() {
        geom::throw_type_pure(scope, "Illegal invocation");
    }
    false
}

#[inline(never)]
fn fast_node_has_child_nodes_slow(
    recv: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) -> bool {
    v8::callback_scope!(unsafe scope, opts);
    node_has_child_nodes_pure_in_scope(scope, recv)
}

unsafe extern "C" fn fast_node_has_child_nodes(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> bool {
    bump_core_hit(4);
    diting_runtime::op_reg::guard_v8_boundary(false, || {
        let opts = unsafe { &*options };
        // fast-path: non-packed / proxy / iframe-doc falls back to `fast_node_has_child_nodes_slow`.
        if let Ok(obj) = Local::<v8::Object>::try_from(recv)
            && let Some((nid, _)) = dom_node_nid_and_brand_fast(obj)
            && nid >= 0
        {
            let isolate = unsafe { opts.isolate_unchecked() };
            if let Some(has) =
                crate::dom_wrapper::with_fast_dom_tree_iso(isolate, |h| h.first_child(nid) >= 0)
            {
                return has;
            }
        }
        fast_node_has_child_nodes_slow(recv, opts)
    })
}

define_fast_cfunc!(
    pub(crate) static FAST_NODE_HAS_CHILD_NODES: FAST_NODE_HAS_CHILD_NODES_INFO =
        fast_node_has_child_nodes(V8Value, CallbackOptions) -> Bool;
);

crate::webidl::core::v8_util::webidl_cb!(pub(crate) fn cb_node_has_child_nodes_native(scope, args, mut rv) {
    rv.set_bool(node_has_child_nodes_pure_in_scope(scope, args.this().into()));
});

#[inline]
fn el_child_elem_count_pure_in_scope(
    scope: &mut v8::PinScope<'_, '_>,
    recv: Local<'_, v8::Value>,
) -> u32 {
    let Ok(raw) = Local::<v8::Object>::try_from(recv) else {
        geom::throw_type_pure(scope, "Illegal invocation");
        return 0;
    };
    let this = crate::webidl::core::dispatch::unwrap_membrane_only(scope, raw).unwrap_or(raw);
    if let Some((nid, brand)) = crate::dom_wrapper::dom_node_nid_and_brand(scope, this)
        && nid >= 0
        && (brand & (DOM_BRAND_ELEMENT | DOM_BRAND_DOCUMENT | DOM_BRAND_FRAGMENT)) != 0
    {
        return crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            h.element_nav(nid, 0).max(0) as u32
        })
        .unwrap_or(0);
    }
    if geom::is_pure_iframe_doc(scope, this) {
        return u32::from(
            extra::own_data_prop_pure(scope, this, b"_root")
                .is_some_and(|v| v.is_object() && !v.is_null()),
        );
    }
    geom::throw_type_pure(scope, "Illegal invocation");
    0
}

#[inline(never)]
fn fast_el_child_elem_count_slow(
    recv: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) -> u32 {
    v8::callback_scope!(unsafe scope, opts);
    el_child_elem_count_pure_in_scope(scope, recv)
}

unsafe extern "C" fn fast_el_child_elem_count_get(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> u32 {
    bump_core_hit(5);
    diting_runtime::op_reg::guard_v8_boundary(0, || {
        let opts = unsafe { &*options };
        // fast-path: non-packed / proxy / iframe-doc falls back to `fast_el_child_elem_count_slow`.
        if let Ok(obj) = Local::<v8::Object>::try_from(recv)
            && let Some((nid, brand)) = dom_node_nid_and_brand_fast(obj)
            && nid >= 0
            && (brand & DOM_BRAND_ELEMENT) != 0
        {
            let isolate = unsafe { opts.isolate_unchecked() };
            if let Some(cnt) =
                crate::dom_wrapper::with_fast_dom_tree_iso(isolate, |h| h.element_nav(nid, 0))
            {
                return cnt.max(0) as u32;
            }
        }
        fast_el_child_elem_count_slow(recv, opts)
    })
}

define_fast_cfunc!(
    pub(crate) static FAST_EL_CHILD_ELEM_COUNT_GET: FAST_EL_CHILD_ELEM_COUNT_GET_INFO =
        fast_el_child_elem_count_get(V8Value, CallbackOptions) -> Uint32;
);

crate::webidl::core::v8_util::webidl_cb!(pub(crate) fn cb_el_child_elem_count_native(scope, args, mut rv) {
    rv.set_uint32(el_child_elem_count_pure_in_scope(scope, args.this().into()));
});

pub(crate) fn install_node_has_child_nodes_fast(
    scope: &mut v8::PinScope<'_, '_>,
    np: Local<'_, v8::Object>,
) {
    if let Some(f) = make_native_fn_fast(
        scope,
        cb_node_has_child_nodes_native,
        FAST_NODE_HAS_CHILD_NODES.as_slice(),
        "hasChildNodes",
        0,
        None,
    ) {
        let mut desc = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k: Local<Name> = v8_str(scope, "hasChildNodes").into();
        let _ = np.define_property(scope, k, &desc);
    }
}

pub(crate) fn install_el_child_elem_count_fast(
    scope: &mut v8::PinScope<'_, '_>,
    ep: Local<'_, v8::Object>,
) {
    if let Some(gfn) = make_native_fn_fast(
        scope,
        cb_el_child_elem_count_native,
        FAST_EL_CHILD_ELEM_COUNT_GET.as_slice(),
        "get childElementCount",
        0,
        None,
    ) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gfn.into(), undef);
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k: Local<Name> = v8_str(scope, "childElementCount").into();
        let _ = ep.define_property(scope, k, &desc);
    }
}

// ---------------------------------------------------------------------------
// 6. Element.prototype.append(node) / prepend(node) (`Type::Void`)
// ---------------------------------------------------------------------------

/// Classify `cnid` inside an already-open `DomReadView`:
/// returns `(is_leaf_no_shadow, is_plain_iframe_leaf)`.
/// - `is_leaf_no_shadow`: `cnid` has no child nodes and no shadow root, so for
///   any `pnid != cnid` it cannot be a host-including inclusive ancestor of `pnid`.
/// - `is_plain_iframe_leaf`: `cnid` is a Text/Comment or leaf Element whose tag
///   cannot trigger iframe subresource/CE/FACE/radio/named-item post-insert hooks.
#[inline]
pub(crate) fn probe_plain_leaf_child_in_view(
    rv: &diting_dom::DomReadView<'_>,
    cnid: i32,
    cbrand: i32,
) -> (bool, bool) {
    if (cbrand & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT)) != 0 {
        return (true, true);
    }
    if (cbrand & DOM_BRAND_ELEMENT) == 0 {
        return (false, false);
    }
    let cid = diting_dom::NodeId::new(cnid as u32);
    let Some(rn) = rv.get(cid) else {
        return (false, false);
    };
    if rn.first_child.is_some() || (rv.has_shadow_roots() && rv.shadow_root(cid).is_some()) {
        return (false, false);
    }
    let plain = match &rn.data {
        diting_dom::NodeData::Element { name, attrs, .. } => {
            let loc = name.local.as_str();
            !loc.contains('-')
                && !loc.eq_ignore_ascii_case("iframe")
                && !loc.eq_ignore_ascii_case("frame")
                && !loc.eq_ignore_ascii_case("script")
                && !loc.eq_ignore_ascii_case("link")
                && !loc.eq_ignore_ascii_case("style")
                && !loc.eq_ignore_ascii_case("object")
                && !loc.eq_ignore_ascii_case("embed")
                && !loc.eq_ignore_ascii_case("img")
                && !loc.eq_ignore_ascii_case("form")
                && !loc.eq_ignore_ascii_case("legend")
                && !loc.eq_ignore_ascii_case("input")
                && !attrs.iter().any(|a| a.name.local.as_str() == "is")
        }
        _ => false,
    };
    (true, plain)
}

/// Fast-or-slow post-insert reactions after `run_scan_op_native`:
/// for a plain leaf / Text / Comment inserted in an iframe (`!payload.conn`)
/// with `!payload.has_post_reactions()`, skips `classify_iframe_insert`,
/// `sync_face_after_dom_mutation`, `elem_special_kind`, and
/// `sync_node_non_main_doc_for_children` in O(1) with zero V8 / `DomTree` work.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_single_insert_fast_or_slow(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    this: Local<'_, v8::Object>,
    child_obj: Local<'_, v8::Object>,
    cnid: i32,
    cbrand: i32,
    c_is_elem: bool,
    c_plain_leaf: bool,
    payload: &crate::layout_host::DomScanPayload,
    kind: i32,
) {
    if !payload.conn && !payload.has_post_reactions() && c_plain_leaf {
        return;
    }
    let check_named = c_is_elem && !c_plain_leaf;
    let need_named = super::domcore_move_before::finish_single_insert_native_packed(
        scope,
        global,
        sr_arr,
        this,
        child_obj,
        Some((cnid, cbrand)),
        c_is_elem,
        payload,
        kind,
        check_named,
    );
    if need_named {
        super::named_access::sync_node_non_main_doc_for_children(scope, this, &[child_obj]);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct PackedInsertSpec {
    pub pnid: i32,
    pub cnid: i32,
    pub cbrand: i32,
    pub c_is_elem: bool,
    pub c_plain_leaf: bool,
    pub old_pid: i32,
    pub doc_flags: i8,
    pub kind: i32,
    pub n0: i32,
    pub n1: i32,
    pub is_batch: bool,
}

#[inline]
pub(crate) fn exec_packed_single_insert(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    child_obj: Local<'_, v8::Object>,
    s: PackedInsertSpec,
) -> Option<bool> {
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let sr_arr = super::domcore_node::sr_slot_arr(scope, global);
    let ranges_clear = if s.old_pid < 0 {
        !super::domcore_scan::has_live_range_entries(scope, sr_arr)
    } else {
        !super::domcore_scan::needs_pre_remove_for_child_fast(scope, global, sr_arr, s.cnid)
    };
    if !ranges_clear {
        return Some(false);
    }
    if s.doc_flags != 0
        && !crate::webidl::security::trusted_types_sinks::ext::same_iframe_realm_no_cross_doc(
            scope, this, s.pnid, child_obj, s.cnid,
        )
    {
        super::domcore_scan::note_cross_doc_move_fast(scope, global, this, child_obj);
    }
    let Some(Some(payload)) = super::dom_tokens_life::run_scan_op_native(
        scope,
        global,
        s.kind,
        s.n0,
        s.n1,
        s.is_batch,
        Some((s.cnid, child_obj)),
    ) else {
        return None;
    };
    finish_single_insert_fast_or_slow(
        scope,
        global,
        sr_arr,
        this,
        child_obj,
        s.cnid,
        s.cbrand,
        s.c_is_elem,
        s.c_plain_leaf,
        &payload,
        s.kind,
    );
    Some(true)
}

#[inline(never)]
fn fast_el_append_prepend_slow(
    recv: Local<v8::Object>,
    arg0: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
    is_prepend: bool,
) {
    v8::callback_scope!(unsafe scope, opts);
    if let Some(host_fn) = crate::webidl::core::v8_util::as_fn(opts.data) {
        let _ = host_fn.call(scope, recv.into(), &[arg0]);
        return;
    }
    if crate::webidl::security::trusted_types_sinks::ext::tt_head_insert_slow_one(
        scope, opts.data, recv, arg0,
    ) {
        return;
    }
    let _ = crate::webidl::fetch::blob_form::call_method(
        scope,
        recv,
        if is_prepend { "prepend" } else { "append" },
        &[arg0],
    );
}

unsafe extern "C" fn fast_el_append_1(
    recv: Local<v8::Object>,
    arg0: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_core_hit(6);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        if let Ok(child_obj) = Local::<v8::Object>::try_from(arg0) {
            v8::callback_scope!(unsafe scope, opts);
            if crate::webidl::security::trusted_types_sinks::ext::try_fast_single_append_node(
                scope, recv, child_obj,
            ) {
                return;
            }
        }
        fast_el_append_prepend_slow(recv, arg0, opts, false);
    });
}

unsafe extern "C" fn fast_el_prepend_1(
    recv: Local<v8::Object>,
    arg0: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_core_hit(6);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        if let Ok(child_obj) = Local::<v8::Object>::try_from(arg0) {
            v8::callback_scope!(unsafe scope, opts);
            // fast-path: empty parent -> identical to append; non-empty falls back to slow path.
            if let Some((pnid, _)) = dom_node_nid_and_brand_fast(recv)
                && pnid >= 0
                && crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.first_child(pnid))
                    == Some(-1)
                && crate::webidl::security::trusted_types_sinks::ext::try_fast_single_append_node(
                    scope, recv, child_obj,
                )
            {
                return;
            }
        }
        fast_el_append_prepend_slow(recv, arg0, opts, true);
    });
}

define_fast_cfunc!(
    pub(crate) static FAST_EL_APPEND_1: FAST_EL_APPEND_1_INFO =
        fast_el_append_1(V8Value, V8Value, CallbackOptions) -> Void;
);
define_fast_cfunc!(
    pub(crate) static FAST_EL_PREPEND_1: FAST_EL_PREPEND_1_INFO =
        fast_el_prepend_1(V8Value, V8Value, CallbackOptions) -> Void;
);

// ---------------------------------------------------------------------------
// Installers & external-reference registration
// ---------------------------------------------------------------------------

pub(crate) fn install_el_fast_id(
    scope: &mut v8::PinScope<'_, '_>,
    ep: Local<'_, v8::Object>,
    cb_id_get: RawCb,
    cb_id_set: RawCb,
) {
    if let (Some(gfn), Some(sfn)) = (
        make_native_fn(scope, cb_id_get, "get id", 0, None),
        make_native_fn_fast(
            scope,
            cb_id_set,
            FAST_EL_ID_SET.as_slice(),
            "set id",
            1,
            None,
        ),
    ) {
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gfn.into(), sfn.into());
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k: Local<Name> = v8_str(scope, "id").into();
        let _ = ep.define_property(scope, k, &desc);
    }
}

pub(crate) fn install_el_fast_rm_attr(scope: &mut v8::PinScope<'_, '_>, ep: Local<'_, v8::Object>) {
    if let Some(f) = make_native_fn_fast(
        scope,
        super::domcore_elem_attr::cb_el_rm_attr,
        FAST_EL_RM_ATTR.as_slice(),
        "removeAttribute",
        1,
        None,
    ) {
        let mut desc = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let k: Local<Name> = v8_str(scope, "removeAttribute").into();
        let _ = ep.define_property(scope, k, &desc);
    }
}

pub(crate) fn install_dtl_fast_add_remove(
    scope: &mut v8::PinScope<'_, '_>,
    proto: Local<'_, v8::Object>,
    cb_add: RawCb,
    cb_remove: RawCb,
) {
    for (name, slow, fast) in [
        ("add", cb_add, &super::dom_tokens_life::FAST_DTL_ADD),
        (
            "remove",
            cb_remove,
            &super::dom_tokens_life::FAST_DTL_REMOVE,
        ),
    ] {
        if let Some(f) = make_native_fn_fast(scope, slow, fast.as_slice(), name, 0, None) {
            let mut desc = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
            desc.set_enumerable(true);
            desc.set_configurable(true);
            let k: Local<Name> = v8_str(scope, name).into();
            let _ = proto.define_property(scope, k, &desc);
        }
    }
    geom::install_dtl_contains_fast(scope, proto);
}

pub(crate) fn push_dom_fast_api_refs(refs: &mut Vec<RawCb>) {
    push_fast_cfunc_refs(refs, &FAST_EL_CLASS_NAME_SET);
    push_fast_cfunc_refs(refs, &FAST_EL_ID_SET);
    push_fast_cfunc_refs(refs, &FAST_EL_RM_ATTR);
    push_fast_cfunc_refs(refs, &FAST_NODE_VALUE_SET);
    push_fast_cfunc_refs(refs, &FAST_EL_SET_ATTR_NS);
    push_fast_cfunc_refs(refs, &FAST_EL_RM_ATTR_NS);
    push_fast_cfunc_refs(refs, &FAST_CHILD_NODE_REMOVE);
    push_fast_cfunc_refs(refs, &FAST_CD_DATA_SET);
    push_fast_cfunc_refs(refs, &FAST_INPUT_CHECKED_SET);
    push_fast_cfunc_refs(refs, &FAST_INPUT_VALUE_SET);
    push_fast_cfunc_refs(refs, &FAST_NODE_TYPE_GET);
    push_fast_cfunc_refs(refs, &FAST_NODE_IS_CONNECTED_GET);
    refs.push(cb_node_has_child_nodes_native as RawCb);
    refs.push(cb_el_child_elem_count_native as RawCb);
    push_fast_cfunc_refs(refs, &FAST_NODE_HAS_CHILD_NODES);
    push_fast_cfunc_refs(refs, &FAST_EL_CHILD_ELEM_COUNT_GET);
    super::dom_tokens_life::push_dtl_fast_refs(refs);
    push_fast_cfunc_refs(refs, &FAST_EL_APPEND_1);
    push_fast_cfunc_refs(refs, &FAST_EL_PREPEND_1);
    geom::push_geom_fast_api_refs(refs);
}

/// Zero-reunpack, zero-TLS fast path for connected/iframe/shadow `appendChild`
/// when `cb_tt_node_append_child` already unpacked `(pnid, pbrand)` and
/// `(cnid, cbrand)` and verified `clean_parent && clean_child`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn node_append_child_packed<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    this: Local<'s, v8::Object>,
    pnid: i32,
    pbrand: i32,
    c: Local<'s, v8::Object>,
    cnid: i32,
    cbrand: i32,
    rv: &mut v8::ReturnValue<v8::Value>,
) {
    use super::dom_tokens_life::with_dom_tree_fast;
    use super::dom_wrap_sel::wrap_nid_fast;
    use super::domcore_move_before::is_host_including_inclusive_ancestor;
    use super::domcore_node::{
        ELEM_KIND_SCRIPT, ELEM_KIND_STYLE, maybe_mark_parser_script_started_before_mutation,
        notify_element_children_changed, sr_slot_arr, throw_dom_in_node_realm,
    };
    use super::domcore_node_tree::{
        node_append_child_direct, note_cross_doc_move_before_reparent, resolve_elem_kind_from_brand,
    };
    use crate::dom_wrapper::{DOM_BRAND_ELEMENT, DOM_BRAND_FRAGMENT, cached_realm_doc_flags};

    if pnid < 0 || cnid < 0 || (cbrand & DOM_BRAND_FRAGMENT) != 0 {
        node_append_child_direct(scope, args, rv);
        return;
    }
    let c_is_elem = (cbrand & DOM_BRAND_ELEMENT) != 0;
    let (is_anc, old_pid, c_plain_leaf) = if pnid == cnid {
        (true, -1, false)
    } else {
        with_dom_tree_fast(scope, |h| {
            let view = h.0.read_view();
            let (is_leaf, plain_leaf) = probe_plain_leaf_child_in_view(&view, cnid, cbrand);
            let c_id = diting_dom::NodeId::new(cnid as u32);
            let can_anc = !is_leaf
                || view.has_template_hosts()
                || (view.has_shadow_roots() && view.shadow_root(c_id).is_some());
            drop(view);
            let anc = c_is_elem
                && can_anc
                && h.0.is_host_including_inclusive_ancestor(
                    diting_dom::NodeId::new(pnid as u32),
                    c_id,
                );
            (anc, if anc { -1 } else { h.parent_node(cnid) }, plain_leaf)
        })
        .unwrap_or_else(|| {
            (
                c_is_elem && is_host_including_inclusive_ancestor(scope, this, c),
                -1,
                false,
            )
        })
    };
    if is_anc {
        throw_dom_in_node_realm(
            scope,
            this,
            "Failed to execute 'appendChild' on 'Node': The new child element contains the parent.",
            "HierarchyRequestError",
        );
        return;
    }
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let sr_arr = sr_slot_arr(scope, global);
    if old_pid >= 0
        && super::domcore_scan::needs_pre_remove_for_child_fast(scope, global, sr_arr, cnid)
        && let Ok(old_p) = Local::<v8::Object>::try_from(wrap_nid_fast(scope, global, old_pid))
    {
        super::selection_text::adjust_ranges_for_pre_remove(scope, global, old_p, c, None);
    }
    let this_kind = resolve_elem_kind_from_brand(scope, global, sr_arr, this, pbrand);
    if this_kind == ELEM_KIND_SCRIPT {
        maybe_mark_parser_script_started_before_mutation(scope, global, this);
    }
    if !matches!(cached_realm_doc_flags(scope), Some((0, _)))
        && !crate::webidl::security::trusted_types_sinks::ext::same_iframe_realm_no_cross_doc(
            scope, this, pnid, c, cnid,
        )
    {
        note_cross_doc_move_before_reparent(scope, global, this, c);
    }
    let is_batch = args.length() >= 2 && args.get(1).boolean_value(scope);
    let Some(Some(payload)) = super::dom_tokens_life::run_scan_op_native(
        scope,
        global,
        0,
        pnid,
        cnid,
        is_batch,
        Some((cnid, c)),
    ) else {
        return;
    };
    if this_kind == ELEM_KIND_SCRIPT || this_kind == ELEM_KIND_STYLE {
        notify_element_children_changed(scope, global, this);
    }
    finish_single_insert_fast_or_slow(
        scope,
        global,
        sr_arr,
        this,
        c,
        cnid,
        cbrand,
        c_is_elem,
        c_plain_leaf,
        &payload,
        0,
    );
    rv.set(c.into());
}
