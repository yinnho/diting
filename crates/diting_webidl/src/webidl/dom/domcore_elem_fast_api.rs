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

pub(crate) use extra::{
    FAST_CD_DATA_SET, FAST_CHILD_NODE_REMOVE, FAST_EL_RM_ATTR_NS, FAST_EL_SET_ATTR_NS,
    FAST_INPUT_CHECKED_SET, FAST_INPUT_VALUE_SET, FAST_NODE_IS_CONNECTED_GET, FAST_NODE_TYPE_GET,
    node_is_connected_pure_in_scope, remove_child_node_in_scope,
};
pub(crate) use geom::{
    install_dom_exc_alloc, install_domrect_fast_getters, install_el_has_attr_fast,
    install_el_matches_fast, install_el_scroll_fast_accessors, install_el_scroll_fast_methods,
    install_node_contains_fast, try_throw_dom_exc_pure,
};

use v8::{Local, Name};

use crate::dom_wrapper::{
    DOM_BRAND_CDATA, DOM_BRAND_COMMENT, DOM_BRAND_DOCTYPE, DOM_BRAND_DOCUMENT, DOM_BRAND_ELEMENT,
    DOM_BRAND_FRAGMENT, DOM_BRAND_SHADOW_ROOT, DOM_BRAND_TEXT, dom_brand_tag_id,
    dom_node_nid_and_brand_fast, fast_ptrs_from_iso, html_tag_pair, v8_str_ascii_fast,
    with_fast_dom_core_tree,
};
use crate::webidl::core::v8_util::istr;
use crate::webidl::fetch::blob_form::{call_global, call_method, v8_str};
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
                && let Some((existed, w)) = with_fast_dom_core_tree(isolate, |c, dom, h| {
                    let existed = !has_cr
                        || dom
                            .with_node(diting_dom::NodeId::new(nid as u32), |n| {
                                n.get_attribute("class").is_some()
                            })
                            .unwrap_or(false);
                    (
                        existed,
                        c.set_attribute(dom, Some(h), nid, "class", val_str, ""),
                    )
                })
            {
                if existed && !w.has_reactions() && !w.conn && !w.sh {
                    return;
                }
                // SAFETY: `opts` originates from this active Fast API callback.
                v8::callback_scope!(unsafe scope, opts);
                if !existed {
                    let rid = super::domcore_elem_attr::elem_doc_realm_id_fast(scope, recv, nid);
                    crate::dom_wrapper::record_attr_creation_realm(scope, nid, "", "class", rid);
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
    let global = scope.get_current_context().global(scope);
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
                    let global = scope.get_current_context().global(scope);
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
    let global = scope.get_current_context().global(scope);
    super::domcore_elem_attr::remove_element_attr_native(scope, global, recv, name_s.into());
}

unsafe extern "C" fn fast_el_rm_attr(
    recv: Local<v8::Object>,
    name: *const v8::fast_api::FastApiOneByteString,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let (bytes, opts) = unsafe { ((&*name).as_bytes(), &*options) };
        if let Ok(n_s) = std::str::from_utf8(bytes)
            && !n_s.is_empty()
            && n_s.is_ascii()
            && !n_s.bytes().any(|b| b.is_ascii_uppercase())
            && !is_special_rm_attr(n_s)
            && let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv)
            && (brand & DOM_BRAND_ELEMENT) != 0
            && nid >= 0
        {
            let isolate = unsafe { opts.isolate_unchecked() };
            if let Some(has_cr) = fast_attr_realm_state(isolate, nid)
                && let Some((removed_cr, w)) = with_fast_dom_core_tree(isolate, |c, dom, h| {
                    let had = if has_cr {
                        dom.with_node(diting_dom::NodeId::new(nid as u32), |n| {
                            n.get_attribute(n_s).is_some()
                        })
                        .unwrap_or(false)
                    } else {
                        false
                    };
                    (had, c.remove_attribute(dom, Some(h), nid, n_s, false, ""))
                })
            {
                if !removed_cr && !w.has_reactions() {
                    return;
                }
                let mut stack = [0u8; 256];
                let mut heap = Vec::new();
                let stable = copy_one_byte_off_heap(bytes, &mut stack, &mut heap);
                v8::callback_scope!(unsafe scope, opts);
                if removed_cr && let Ok(local) = std::str::from_utf8(stable) {
                    crate::dom_wrapper::remove_attr_creation_realm(scope, nid, "", local);
                }
                if w.has_reactions() {
                    let global = scope.get_current_context().global(scope);
                    super::domcore_elem_attr::handle_dom_attr_write(scope, global, recv, &w, true);
                }
                return;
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
        if !c.has_mo.get() {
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
// 5. DOMTokenList.prototype.add(tok) / remove(tok) (`FAST_DTL_ADD` / `FAST_DTL_REMOVE`)
// ---------------------------------------------------------------------------

#[inline]
fn dtl_single_token_op(
    scope: &mut v8::PinScope<'_, '_>,
    recv: Local<v8::Object>,
    tok: &str,
    is_add: bool,
) {
    let Some((h, el)) = super::dom_tokens_life::dtl_resolve(scope, recv) else {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    };
    let Some(attr) = super::dom_tokens_life::with_dtl(scope, h, |s| s.attr.clone()) else {
        crate::webidl::core::convert::illegal_invocation(scope);
        return;
    };
    if !super::dom_tokens_life::validate_token(scope, tok) {
        return;
    }
    if is_add {
        let mut toks = super::dom_tokens_life::dtl_read_tokens(scope, el, &attr);
        if !toks.iter().any(|t| t == tok) {
            toks.push(tok.to_string());
        }
        super::dom_tokens_life::dtl_write_tokens(scope, el, &attr, &toks);
    } else {
        let mut toks = super::dom_tokens_life::dtl_read_tokens(scope, el, &attr);
        toks.retain(|x| x != tok);
        let has_attr = if let Some(nid) = super::dom_tokens_life::dtl_elem_nid(scope, el) {
            crate::dom_wrapper::with_fast_dom_tree(scope, |d| d.has_attribute(nid, &attr))
                .unwrap_or(true)
        } else {
            let ak = v8_str(scope, &attr);
            call_method(scope, el, "hasAttribute", &[ak.into()])
                .is_none_or(|v| v.boolean_value(scope))
        };
        if !has_attr {
            return;
        }
        super::dom_tokens_life::dtl_write_tokens(scope, el, &attr, &toks);
    }
}

unsafe extern "C" fn fast_dtl_add(
    recv: Local<v8::Object>,
    tok: *const v8::fast_api::FastApiOneByteString,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let (bytes, opts) = unsafe { ((&*tok).as_bytes(), &*options) };
        let mut stack = [0u8; 256];
        let mut heap = Vec::new();
        let stable = copy_one_byte_off_heap(bytes, &mut stack, &mut heap);
        v8::callback_scope!(unsafe scope, opts);
        if let Ok(s) = std::str::from_utf8(stable) {
            dtl_single_token_op(scope, recv, s, true);
        } else if let Some(vs) =
            v8::String::new_from_one_byte(scope, stable, v8::NewStringType::Normal)
        {
            let s = vs.to_rust_string_lossy(scope);
            dtl_single_token_op(scope, recv, &s, true);
        }
    });
}

unsafe extern "C" fn fast_dtl_remove(
    recv: Local<v8::Object>,
    tok: *const v8::fast_api::FastApiOneByteString,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let (bytes, opts) = unsafe { ((&*tok).as_bytes(), &*options) };
        let mut stack = [0u8; 256];
        let mut heap = Vec::new();
        let stable = copy_one_byte_off_heap(bytes, &mut stack, &mut heap);
        v8::callback_scope!(unsafe scope, opts);
        if let Ok(s) = std::str::from_utf8(stable) {
            dtl_single_token_op(scope, recv, s, false);
        } else if let Some(vs) =
            v8::String::new_from_one_byte(scope, stable, v8::NewStringType::Normal)
        {
            let s = vs.to_rust_string_lossy(scope);
            dtl_single_token_op(scope, recv, &s, false);
        }
    });
}

define_fast_cfunc!(
    pub(crate) static FAST_DTL_ADD: FAST_DTL_ADD_INFO =
        fast_dtl_add(V8Value, SeqOneByteString, CallbackOptions) -> Void;
);

define_fast_cfunc!(
    pub(crate) static FAST_DTL_REMOVE: FAST_DTL_REMOVE_INFO =
        fast_dtl_remove(V8Value, SeqOneByteString, CallbackOptions) -> Void;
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
        ("add", cb_add, &FAST_DTL_ADD),
        ("remove", cb_remove, &FAST_DTL_REMOVE),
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
    push_fast_cfunc_refs(refs, &FAST_DTL_ADD);
    push_fast_cfunc_refs(refs, &FAST_DTL_REMOVE);
    push_fast_cfunc_refs(refs, &FAST_EL_SET_ATTR_NS);
    push_fast_cfunc_refs(refs, &FAST_EL_RM_ATTR_NS);
    push_fast_cfunc_refs(refs, &FAST_CHILD_NODE_REMOVE);
    push_fast_cfunc_refs(refs, &FAST_CD_DATA_SET);
    push_fast_cfunc_refs(refs, &FAST_INPUT_CHECKED_SET);
    push_fast_cfunc_refs(refs, &FAST_INPUT_VALUE_SET);
    push_fast_cfunc_refs(refs, &FAST_NODE_TYPE_GET);
    push_fast_cfunc_refs(refs, &FAST_NODE_IS_CONNECTED_GET);
    geom::push_geom_fast_api_refs(refs);
}
