//! Wave 11 Phase A V8 158 Fast API callbacks for hot DOM / SVG / Node / Input
//! paths (child module of [`super`]):
//! - `Element.prototype.setAttributeNS(ns, name, val)` (`FAST_EL_SET_ATTR_NS`, `Void`)
//! - `Element.prototype.removeAttributeNS(ns, name)` (`FAST_EL_RM_ATTR_NS`, `Void`)
//! - `Element`/`CharacterData.prototype.remove()` (`FAST_CHILD_NODE_REMOVE`, `Void`)
//! - `CharacterData.prototype.data` setter (`FAST_CD_DATA_SET`, `Void`)
//! - `HTMLInputElement.prototype.checked` setter (`FAST_INPUT_CHECKED_SET`, `Void`)
//! - `HTMLInputElement.prototype.value` setter (`FAST_INPUT_VALUE_SET`, `Void`)
//! - `Node.prototype.nodeType` getter (`FAST_NODE_TYPE_GET`, `Int32` — 100% pure-native!)
//! - `Node.prototype.isConnected` getter (`FAST_NODE_IS_CONNECTED_GET`, `Bool` — 100% pure-native!)

use v8::Local;

use super::{copy_one_byte_off_heap, fast_attr_realm_state, try_fast_text_node_set};
use crate::dom_core::mutate::fmt_i32_ascii;
use crate::dom_wrapper::{
    DOM_BRAND_CDATA, DOM_BRAND_COMMENT, DOM_BRAND_ELEMENT, DOM_BRAND_TEXT, HTML_TAG_IFRAME,
    HTML_TAG_INPUT, HTML_TAG_STYLE, dom_brand_tag_id, dom_brand_to_node_type, dom_node_brand,
    dom_node_brand_fast, dom_node_nid, dom_node_nid_and_brand_fast, fast_ptrs_from_iso,
    iframe_fast_node_is_connected, is_doc_root_nid, v8_str_ascii_fast, with_fast_dom_core_tree,
    with_fast_dom_tree, wrapper_get_fast,
};
use crate::layout_host::DomAttrWrite;
use crate::webidl::core::v8_util::{as_arr, as_map, as_obj, istr, priv_get_arr};
use crate::webidl::dom::domcore_elem_attr::{
    elem_doc_realm_id_fast, fmt_i64_ascii, handle_dom_attr_write, remove_element_attr_ns_vals,
    schedule_anim_checks, set_element_attr_ns_vals,
};
use crate::webidl::dom::domcore_node::{ELEM_KIND_OTHER, sr_slot_arr};
use crate::webidl::fetch::blob_form::call_global;
use crate::webidl::html::html_controls::{
    normalize_valid_input_type_static, set_input_checked_impl, set_input_value_impl,
};

#[cfg(test)]
pub(crate) static EXTRA_FAST_HIT_COUNTS: [std::sync::atomic::AtomicUsize; 8] = [
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
    std::sync::atomic::AtomicUsize::new(0),
];

#[inline(always)]
fn bump_extra_hit(idx: usize) {
    #[cfg(test)]
    EXTRA_FAST_HIT_COUNTS[idx].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(not(test))]
    let _ = idx;
}

// ---------------------------------------------------------------------------
// 1. Element.prototype.setAttributeNS(ns, name, value) (`FAST_EL_SET_ATTR_NS`)
// ---------------------------------------------------------------------------

#[inline]
fn is_fast_attr_ns_name(qn: &str) -> bool {
    if qn.is_empty() || !qn.is_ascii() || qn == "xmlns" {
        return false;
    }
    if qn.bytes().any(|b| {
        matches!(
            b,
            b'\t' | b'\n' | 0x0C | b'\r' | b' ' | 0 | b'/' | b'=' | b'>' | b':'
        )
    }) {
        return false;
    }
    if qn.len() >= 2 && qn.as_bytes()[..2].eq_ignore_ascii_case(b"on") {
        return false;
    }
    !qn.eq_ignore_ascii_case("src")
        && !qn.eq_ignore_ascii_case("srcdoc")
        && !qn.eq_ignore_ascii_case("href")
        && !qn.eq_ignore_ascii_case("style")
}

#[inline]
fn try_fast_set_attr_ns_str(
    isolate: &v8::Isolate,
    nid: i32,
    ns_str: &str,
    qn: &str,
    val_str: &str,
) -> Option<(bool, DomAttrWrite)> {
    let has_cr = fast_attr_realm_state(isolate, nid)?;
    with_fast_dom_core_tree(isolate, |c, dom, h| {
        let node_id = diting_dom::NodeId::new(nid as u32);
        if !c.has_mo.get() && !c.has_ce.get() && qn != "rel" {
            let same = dom
                .with_node(node_id, |n| n.get_attribute_ns(ns_str, qn) == Some(val_str))
                .unwrap_or(false);
            if same {
                return (true, DomAttrWrite::default());
            }
        }
        let existed = !has_cr
            || dom
                .with_node(node_id, |n| n.get_attribute_ns(ns_str, qn).is_some())
                .unwrap_or(false);
        (
            existed,
            c.set_attribute_ns_strict(dom, Some(h), nid, qn, val_str, ns_str, false),
        )
    })
}

#[inline]
fn try_fast_set_attr_ns_exec(
    isolate: &v8::Isolate,
    nid: i32,
    ns_str: &str,
    qn: &str,
    val: Local<v8::Value>,
) -> Option<(bool, DomAttrWrite)> {
    if let Ok(val_s) = Local::<v8::String>::try_from(val) {
        let len = val_s.length();
        if len == 0 {
            return try_fast_set_attr_ns_str(isolate, nid, ns_str, qn, "");
        }
        if !val_s.is_onebyte() {
            return None;
        }
        if len <= 128 {
            let mut small = [0u8; 128];
            let s = v8_str_ascii_fast(isolate, val_s, &mut small)?;
            return try_fast_set_attr_ns_str(isolate, nid, ns_str, qn, s);
        }
        if len <= 2048 {
            let mut med = [0u8; 2048];
            let s = v8_str_ascii_fast(isolate, val_s, &mut med)?;
            return try_fast_set_attr_ns_str(isolate, nid, ns_str, qn, s);
        }
        let mut heap = vec![0u8; len];
        let s = v8_str_ascii_fast(isolate, val_s, &mut heap)?;
        return try_fast_set_attr_ns_str(isolate, nid, ns_str, qn, s);
    }
    if let Ok(iv) = Local::<v8::Int32>::try_from(val) {
        let mut ibuf = [0u8; 16];
        return try_fast_set_attr_ns_str(
            isolate,
            nid,
            ns_str,
            qn,
            fmt_i32_ascii(iv.value(), &mut ibuf),
        );
    }
    if let Ok(nv) = Local::<v8::Number>::try_from(val) {
        let f = nv.value();
        if f.is_finite() && f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0 {
            let mut ibuf = [0u8; 24];
            return try_fast_set_attr_ns_str(
                isolate,
                nid,
                ns_str,
                qn,
                fmt_i64_ascii(f as i64, &mut ibuf),
            );
        }
    }
    None
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn finish_fast_set_attr_ns_cold(
    recv: Local<v8::Object>,
    nid: i32,
    ns_bytes: &[u8],
    name_bytes: &[u8],
    is_cls: bool,
    existed: bool,
    w: &DomAttrWrite,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    let mut n_stack = [0u8; 256];
    let mut n_heap = Vec::new();
    let stable_name = copy_one_byte_off_heap(name_bytes, &mut n_stack, &mut n_heap);
    let mut ns_stack = [0u8; 256];
    let mut ns_heap = Vec::new();
    let stable_ns = copy_one_byte_off_heap(ns_bytes, &mut ns_stack, &mut ns_heap);
    v8::callback_scope!(unsafe scope, opts);
    if !existed
        && let (Ok(ns_s), Ok(local)) = (
            std::str::from_utf8(stable_ns),
            std::str::from_utf8(stable_name),
        )
    {
        let rid = elem_doc_realm_id_fast(scope, recv, nid);
        crate::dom_wrapper::record_attr_creation_realm(scope, nid, ns_s, local, rid);
    }
    if w.has_reactions() || (is_cls && w.conn) {
        let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
        if w.has_reactions() {
            handle_dom_attr_write(scope, global, recv, w, false);
        }
        if is_cls && w.conn {
            schedule_anim_checks(scope, global, recv);
        }
    }
}

#[inline(never)]
fn fast_el_set_attr_ns_slow(
    recv: Local<v8::Object>,
    ns: Local<v8::Value>,
    bytes: &[u8],
    val: Local<v8::Value>,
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
    let _ = set_element_attr_ns_vals(scope, recv, ns, name_s.into(), val, None, true);
}

unsafe extern "C" fn fast_el_set_attr_ns(
    recv: Local<v8::Object>,
    ns: Local<v8::Value>,
    name: *const v8::fast_api::FastApiOneByteString,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_extra_hit(0);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let (bytes, opts) = unsafe { ((&*name).as_bytes(), &*options) };
        if let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv)
            && (brand & DOM_BRAND_ELEMENT) != 0
            && nid >= 0
            && let Ok(qn) = std::str::from_utf8(bytes)
            && is_fast_attr_ns_name(qn)
        {
            let isolate = unsafe { opts.isolate_unchecked() };
            let mut ns_buf = [0u8; 64];
            let ns_opt: Option<&str> = if ns.is_null_or_undefined() {
                Some("")
            } else if let Ok(ns_v8) = Local::<v8::String>::try_from(ns) {
                v8_str_ascii_fast(isolate, ns_v8, &mut ns_buf)
                    .filter(|&s| s != crate::webidl::dom::dom_names::XMLNS_NS)
            } else {
                None
            };
            if let Some(ns_str) = ns_opt
                && let Some((existed, w)) = try_fast_set_attr_ns_exec(isolate, nid, ns_str, qn, val)
            {
                let is_cls = ns_str.is_empty() && qn.eq_ignore_ascii_case("class");
                if !existed || w.has_reactions() || (is_cls && w.conn) {
                    finish_fast_set_attr_ns_cold(
                        recv,
                        nid,
                        ns_str.as_bytes(),
                        bytes,
                        is_cls,
                        existed,
                        &w,
                        opts,
                    );
                }
                return;
            }
        }
        fast_el_set_attr_ns_slow(recv, ns, bytes, val, opts);
    });
}

define_fast_cfunc!(
    pub(crate) static FAST_EL_SET_ATTR_NS: FAST_EL_SET_ATTR_NS_INFO =
        fast_el_set_attr_ns(V8Value, V8Value, SeqOneByteString, V8Value, CallbackOptions) -> Void;
);

// ---------------------------------------------------------------------------
// 2. Element.prototype.removeAttributeNS(ns, name) (`FAST_EL_RM_ATTR_NS`)
// ---------------------------------------------------------------------------

#[inline(never)]
fn fast_el_rm_attr_ns_slow(
    recv: Local<v8::Object>,
    ns: Local<v8::Value>,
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
        let _ = host_fn.call(scope, recv.into(), &[ns, name_s.into()]);
        return;
    }
    let pk = crate::webidl::core::v8_util::priv_key_bytes(scope, b"diting:el_attr_cache");
    if recv.has_private(scope, pk) == Some(true)
        && let Ok(local_s) = std::str::from_utf8(stable)
    {
        let ns_opt = (!ns.is_null_or_undefined())
            .then(|| ns.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty());
        super::super::attributes_api::detach_cached_attr_by_ns(
            scope,
            recv,
            ns_opt.as_deref(),
            local_s,
        );
    }
    let _ = remove_element_attr_ns_vals(scope, recv, ns, name_s.into());
}

unsafe extern "C" fn fast_el_rm_attr_ns(
    recv: Local<v8::Object>,
    ns: Local<v8::Value>,
    name: *const v8::fast_api::FastApiOneByteString,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_extra_hit(1);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let (bytes, opts) = unsafe { ((&*name).as_bytes(), &*options) };
        // fast-path: non-packed / proxy receivers fall back to `fast_el_rm_attr_ns_slow` below.
        if let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv)
            && (brand & DOM_BRAND_ELEMENT) != 0
            && nid >= 0
            && bytes.is_ascii()
        {
            // SAFETY: checked `bytes.is_ascii()` above.
            let n_s = unsafe { std::str::from_utf8_unchecked(bytes) };
            let isolate = unsafe { opts.isolate_unchecked() };
            let mut ns_buf = [0u8; 64];
            let ns_opt: Option<&str> = if ns.is_null_or_undefined() {
                Some("")
            } else if let Ok(ns_v8) = Local::<v8::String>::try_from(ns) {
                v8_str_ascii_fast(isolate, ns_v8, &mut ns_buf)
            } else {
                None
            };
            if let Some(ns_str) = ns_opt
                && !(ns_str.is_empty()
                    && n_s.len() >= 2
                    && n_s.as_bytes()[..2].eq_ignore_ascii_case(b"on"))
                && let Some(has_cr) = fast_attr_realm_state(isolate, nid)
            {
                let had_opt = with_fast_dom_core_tree(isolate, |c, dom, _| {
                    let had = dom
                        .with_node(diting_dom::NodeId::new(nid as u32), |n| {
                            n.get_attribute_ns(ns_str, n_s).is_some()
                        })
                        .unwrap_or(false);
                    (had, c.has_mo.get() || c.has_ce.get())
                });
                if let Some((false, false)) = had_opt {
                    return;
                }
                if had_opt.is_some() {
                    let mut n_stack = [0u8; 256];
                    let mut n_heap = Vec::new();
                    let stable_n = copy_one_byte_off_heap(bytes, &mut n_stack, &mut n_heap);
                    let mut ns_stack = [0u8; 256];
                    let mut ns_heap = Vec::new();
                    let stable_ns =
                        copy_one_byte_off_heap(ns_str.as_bytes(), &mut ns_stack, &mut ns_heap);
                    v8::callback_scope!(unsafe scope, opts);
                    let pk = crate::webidl::core::v8_util::priv_key_bytes(
                        scope,
                        b"diting:el_attr_cache",
                    );
                    if recv.has_private(scope, pk) == Some(true) {
                        if let Some(name_s) = v8::String::new_from_one_byte(
                            scope,
                            stable_n,
                            v8::NewStringType::Normal,
                        ) {
                            if let Some(host_fn) = crate::webidl::core::v8_util::as_fn(opts.data) {
                                let _ = host_fn.call(scope, recv.into(), &[ns, name_s.into()]);
                            } else {
                                let n_c = unsafe { std::str::from_utf8_unchecked(stable_n) };
                                let ns_c = unsafe { std::str::from_utf8_unchecked(stable_ns) };
                                super::super::attributes_api::detach_cached_attr_by_ns(
                                    scope,
                                    recv,
                                    (!ns_c.is_empty()).then_some(ns_c),
                                    n_c,
                                );
                                let _ = remove_element_attr_ns_vals(scope, recv, ns, name_s.into());
                            }
                        }
                        return;
                    }
                    let n_c = unsafe { std::str::from_utf8_unchecked(stable_n) };
                    let ns_c = unsafe { std::str::from_utf8_unchecked(stable_ns) };
                    let had_attr = had_opt.is_some_and(|(h, _)| h);
                    if let Some(w) = with_fast_dom_core_tree(scope, |c, dom, h| {
                        c.remove_attribute(dom, Some(h), nid, n_c, true, ns_c)
                    }) {
                        let is_cls_sty = ns_c.is_empty()
                            && (n_c.eq_ignore_ascii_case("class")
                                || n_c.eq_ignore_ascii_case("style"));
                        if has_cr && had_attr {
                            crate::dom_wrapper::remove_attr_creation_realm(scope, nid, ns_c, n_c);
                        }
                        if w.has_reactions() || (is_cls_sty && w.conn) {
                            let global =
                                crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
                            if w.has_reactions() {
                                handle_dom_attr_write(scope, global, recv, &w, false);
                            }
                            if is_cls_sty && w.conn {
                                schedule_anim_checks(scope, global, recv);
                            }
                        }
                    }
                    return;
                }
            }
        }
        fast_el_rm_attr_ns_slow(recv, ns, bytes, opts);
    });
}

define_fast_cfunc!(
    pub(crate) static FAST_EL_RM_ATTR_NS: FAST_EL_RM_ATTR_NS_INFO =
        fast_el_rm_attr_ns(V8Value, V8Value, SeqOneByteString, CallbackOptions) -> Void;
);

// ---------------------------------------------------------------------------
// 3. Element / CharacterData `.remove()` (`FAST_CHILD_NODE_REMOVE`)
// ---------------------------------------------------------------------------

#[inline]
fn has_active_anims_fast(
    scope: &mut v8::PinScope<'_, '_>,
    sr_arr: Option<Local<'_, v8::Array>>,
) -> bool {
    let Some(st) = sr_arr.and_then(|a| a.get_index(scope, 4)).and_then(as_arr) else {
        return false;
    };
    crate::webidl::anim::anim_lifecycle::st_map(
        scope,
        st,
        crate::webidl::anim::anim_lifecycle::ST_ANIM_TRACKED,
    )
    .is_some_and(|m| m.size() > 0)
        || crate::webidl::anim::anim_lifecycle::st_map(
            scope,
            st,
            crate::webidl::anim::anim_lifecycle::ST_TRANS_TRACKED,
        )
        .is_some_and(|m| m.size() > 0)
}

#[inline]
fn node_is_special_removed_elem(n: &diting_dom::tree::Node, check_doc_named: bool) -> bool {
    let diting_dom::NodeData::Element { name, .. } = &n.data else {
        return false;
    };
    let l = name.local.as_str();
    if l == "style" || l == "iframe" {
        return true;
    }
    if l == "input"
        && n.get_attribute("form").is_some()
        && n.get_attribute("type")
            .is_some_and(|t| t.eq_ignore_ascii_case("radio"))
    {
        return true;
    }
    check_doc_named
        && matches!(l, "embed" | "form" | "img" | "object")
        && (n.get_attribute("id").is_some() || n.get_attribute("name").is_some())
}

#[inline]
fn removed_subtree_has_special_elem(
    scope: &v8::PinScope<'_, '_>,
    root_nid: i32,
    eids: &[i32],
    check_doc_named: bool,
) -> bool {
    with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        if !eids.is_empty() {
            for &eid in eids {
                if eid >= 0
                    && let Some(n) = rv.get(diting_dom::NodeId::new(eid as u32))
                    && node_is_special_removed_elem(n, check_doc_named)
                {
                    return true;
                }
            }
            return false;
        }
        // When `eids` is empty (e.g. inside an `<iframe>` or detached parent),
        // inspect `root_nid` directly (zero-alloc for leaves) and its descendants.
        let root = diting_dom::NodeId::new(root_nid as u32);
        let Some(rn) = rv.get(root) else {
            return false;
        };
        if node_is_special_removed_elem(rn, check_doc_named) {
            return true;
        }
        let mut c = rn.first_child;
        if c.is_none() {
            return false;
        }
        let mut stack: Vec<diting_dom::NodeId> = Vec::with_capacity(8);
        while let Some(cid) = c {
            stack.push(cid);
            c = rv.get(cid).and_then(|cn| cn.next_sibling);
        }
        let mut visited = 1usize;
        while let Some(cur) = stack.pop() {
            visited += 1;
            if visited > 50_000 {
                return true;
            }
            let Some(n) = rv.get(cur) else {
                continue;
            };
            if node_is_special_removed_elem(n, check_doc_named) {
                return true;
            }
            let mut kc = n.first_child;
            while let Some(kid) = kc {
                stack.push(kid);
                kc = rv.get(kid).and_then(|kn| kn.next_sibling);
            }
        }
        false
    })
    .unwrap_or(true)
}

#[inline]
fn remove_packed_child_in_scope(
    scope: &mut v8::PinScope<'_, '_>,
    recv: Local<'_, v8::Object>,
    nid: i32,
    brand: i32,
) -> bool {
    let Some((pid, parent_is_special)) = with_fast_dom_tree(scope, |h| {
        let p = h.parent_node(nid);
        if p < 0 {
            return (p, false);
        }
        let special =
            h.0.with_node(diting_dom::NodeId::new(p as u32), |n| match &n.data {
                diting_dom::NodeData::Document => true,
                diting_dom::NodeData::Element { name, .. } => {
                    matches!(
                        name.local.as_str(),
                        "script" | "style" | "textarea" | "select"
                    )
                }
                _ => false,
            })
            .unwrap_or(true);
        (p, special)
    }) else {
        return false;
    };
    if pid < 0 {
        // An iframe `<html>` root has no DomTree parent; let slow path detach `_IframeDocument._root`.
        return !is_doc_root_nid(scope, nid);
    }
    if parent_is_special {
        return false;
    }
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    if priv_get_arr(scope, global, b"diting#g:activeNodeIters").is_some_and(|a| a.length() > 0)
        || super::super::selection_text::has_live_ranges(scope, global)
    {
        return false;
    }
    let Some(Some(payload)) =
        super::super::dom_tokens_life::run_scan_op_native(scope, global, 2, nid, pid, false, None)
    else {
        return false;
    };
    let c_is_elem = (brand & DOM_BRAND_ELEMENT) != 0;
    if !needs_full_remove_finish(
        scope,
        global,
        None,
        ELEM_KIND_OTHER,
        1,
        nid,
        brand,
        c_is_elem,
        &payload,
    ) {
        if (payload.bits() & 0x004) != 0 {
            let _ = call_global(scope, global, "__moArm", &[]);
        }
        return true;
    }
    let sr_arr = sr_slot_arr(scope, global);
    if let Ok(parent_obj) = Local::<v8::Object>::try_from(
        super::super::dom_wrap_sel::wrap_nid_fast(scope, global, pid),
    ) {
        // Pass `this_tag_id = 1` (non-zero, non-textarea) since we already verified
        // `parent` is not `<textarea>`, `<style>`, `<script>`, or `<select>`.
        super::super::domcore_scan::finish_remove_child_native(
            scope,
            global,
            sr_arr,
            parent_obj,
            ELEM_KIND_OTHER,
            1,
            recv,
            nid,
            brand,
            c_is_elem,
            &payload,
        );
    }
    true
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn needs_full_remove_finish(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr_opt: Option<Local<'_, v8::Array>>,
    this_kind: u8,
    this_tag_id: u8,
    c_nid: i32,
    c_brand: i32,
    c_is_elem: bool,
    payload: &crate::layout_host::DomScanPayload,
) -> bool {
    let bits = payload.bits();
    if this_kind != ELEM_KIND_OTHER || this_tag_id == 0 || this_tag_id == 15 {
        return true;
    }
    if !c_is_elem {
        return (bits & !0x004) != 0 || !payload.nd.is_empty();
    }
    if (bits & !0x004) != 0 || !payload.nd.is_empty() {
        return true;
    }
    let c_tag_id = dom_brand_tag_id(c_brand);
    if c_tag_id == HTML_TAG_STYLE
        || c_tag_id == HTML_TAG_IFRAME
        || (c_tag_id == HTML_TAG_INPUT && payload.e.len() <= 1)
    {
        return true;
    }
    let has_frame = !payload.e.is_empty()
        && crate::webidl::iframe::iframe_context::has_registered_frames_fast(scope)
        && crate::webidl::iframe::iframe_registry::any_registered_frame_in_removed_subtree(
            scope,
            Some(c_nid),
            Some(&payload.e),
        );
    if has_frame {
        return true;
    }
    let has_fs_or_dlg = crate::dom_wrapper::cached_main_doc_fast(scope).is_none_or(|d| {
        crate::webidl::core::v8_util::priv_get(scope, d, b"diting#d:fullscreenEl")
            .is_some_and(|v| v.is_object())
    }) || priv_get_arr(scope, global, b"diting#g:openCloseables")
        .is_some_and(|a| a.length() > 0)
        || priv_get_arr(scope, global, b"diting#g:modalDialogs").is_some_and(|a| a.length() > 0);
    if has_fs_or_dlg || super::super::domcore_scan::ce_ever_fast(scope, global) {
        return true;
    }
    let sr_arr = sr_arr_opt.or_else(|| sr_slot_arr(scope, global));
    if has_active_anims_fast(scope, sr_arr) {
        return true;
    }
    let non_main_doc = !matches!(
        crate::dom_wrapper::cached_realm_doc_flags(scope),
        Some((0, _))
    );
    removed_subtree_has_special_elem(scope, c_nid, &payload.e, non_main_doc)
}

/// Fast-path post-removal finisher shared by `cb_node_remove_child` (`Editor-TipTap`):
/// skips `finish_remove_child_native` completely for plain `Text`/`Comment` nodes
/// and plain leaf elements with zero observers/CE/anims/frames/dialogs/named-docs.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn finish_remove_child_fast_or_slow(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    this: Local<'_, v8::Object>,
    this_kind: u8,
    this_tag_id: u8,
    c: Local<'_, v8::Object>,
    c_nid: i32,
    c_brand: i32,
    c_is_elem: bool,
    payload: &crate::layout_host::DomScanPayload,
) {
    if !needs_full_remove_finish(
        scope,
        global,
        sr_arr,
        this_kind,
        this_tag_id,
        c_nid,
        c_brand,
        c_is_elem,
        payload,
    ) {
        if (payload.bits() & 0x004) != 0 {
            let _ = call_global(scope, global, "__moArm", &[]);
        }
        return;
    }
    super::super::domcore_scan::finish_remove_child_native(
        scope,
        global,
        sr_arr,
        this,
        this_kind,
        this_tag_id,
        c,
        c_nid,
        c_brand,
        c_is_elem,
        payload,
    );
}

pub(crate) fn remove_child_node_in_scope(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) {
    // fast-path: non-packed / proxy / special-parent falls back to `cb_el_remove_slow_in_scope`.
    if let Some((nid, brand)) = dom_node_nid_and_brand_fast(this)
        && nid >= 0
        && (brand & (DOM_BRAND_ELEMENT | DOM_BRAND_TEXT | DOM_BRAND_COMMENT)) != 0
        && (brand & DOM_BRAND_CDATA) == 0
        && remove_packed_child_in_scope(scope, this, nid, brand)
    {
        return;
    }
    super::super::domcore_elem_mut::cb_el_remove_slow_in_scope(scope, this);
}

#[inline(never)]
fn fast_child_node_remove_slow(
    recv: Local<v8::Object>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    v8::callback_scope!(unsafe scope, opts);
    super::super::domcore_elem_mut::cb_el_remove_slow_in_scope(scope, recv);
}

unsafe extern "C" fn fast_child_node_remove(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_extra_hit(2);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        if let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv)
            && nid >= 0
            && (brand & (DOM_BRAND_ELEMENT | DOM_BRAND_TEXT | DOM_BRAND_COMMENT)) != 0
            && (brand & DOM_BRAND_CDATA) == 0
        {
            let isolate = unsafe { opts.isolate_unchecked() };
            // Zero-PinScope early-out when detached and not an iframe root.
            if let Some(fp) = fast_ptrs_from_iso(isolate)
                && !fp.realm_state.get().is_null()
            {
                let st = unsafe { &*fp.realm_state.get() };
                let detached = st
                    .dom_tree
                    .borrow()
                    .as_ref()
                    .is_some_and(|d| crate::dom_direct::DirectDom(d).parent_node(nid) < 0);
                if detached && !st.dom_wrappers.borrow().is_doc_root_nid(nid) {
                    return;
                }
            }
            v8::callback_scope!(unsafe scope, opts);
            if remove_packed_child_in_scope(scope, recv, nid, brand) {
                return;
            }
            super::super::domcore_elem_mut::cb_el_remove_slow_in_scope(scope, recv);
            return;
        }
        fast_child_node_remove_slow(recv, opts);
    });
}

define_fast_cfunc!(
    pub(crate) static FAST_CHILD_NODE_REMOVE: FAST_CHILD_NODE_REMOVE_INFO =
        fast_child_node_remove(V8Value, CallbackOptions) -> Void;
);

// ---------------------------------------------------------------------------
// 4. CharacterData.prototype.data setter (`FAST_CD_DATA_SET`)
// ---------------------------------------------------------------------------

#[inline(never)]
fn fast_cd_data_set_slow(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    v8::callback_scope!(unsafe scope, opts);
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let _ = super::super::domcore_chardata::cd_data_set_impl(scope, global, recv, val);
}

unsafe extern "C" fn fast_cd_data_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_extra_hit(3);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        if let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv)
            && (brand & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT)) != 0
            && (brand & DOM_BRAND_CDATA) == 0
            && nid >= 0
            && try_fast_text_node_set(recv, nid, val, opts, false)
        {
            return;
        }
        fast_cd_data_set_slow(recv, val, opts);
    });
}

define_fast_cfunc!(
    pub(crate) static FAST_CD_DATA_SET: FAST_CD_DATA_SET_INFO =
        fast_cd_data_set(V8Value, V8Value, CallbackOptions) -> Void;
);

// ---------------------------------------------------------------------------
// 5. HTMLInputElement.prototype.checked setter (`FAST_INPUT_CHECKED_SET`)
// ---------------------------------------------------------------------------

#[inline(never)]
fn fast_input_checked_set_slow(
    recv: Local<v8::Object>,
    checked: bool,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    v8::callback_scope!(unsafe scope, opts);
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    set_input_checked_impl(scope, global, recv, checked);
}

unsafe extern "C" fn fast_input_checked_set(
    recv: Local<v8::Object>,
    checked: bool,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_extra_hit(4);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        if let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv)
            && (brand & DOM_BRAND_ELEMENT) != 0
            && nid >= 0
        {
            let isolate = unsafe { opts.isolate_unchecked() };
            let fast_res = with_fast_dom_core_tree(isolate, |c, dom, h| {
                let id = diting_dom::NodeId::new(nid as u32);
                let (is_ok, was_some) = dom
                    .with_node(id, |n| {
                        let diting_dom::NodeData::Element { name, .. } = &n.data else {
                            return (false, false);
                        };
                        if name.local.as_str() != "input" {
                            return (false, false);
                        }
                        if checked
                            && n.get_attribute("type")
                                .is_some_and(|t| t.eq_ignore_ascii_case("radio"))
                        {
                            return (false, false);
                        }
                        (true, n.live_checked().is_some())
                    })
                    .unwrap_or((false, false));
                if !is_ok {
                    return None;
                }
                let conn = dom.is_connected(id);
                dom.with_node_mut(id, |n| n.set_live_checked(checked));
                dom.note_live_change_for(id);
                c.bump_mutation_epoch();
                if h.has_layout_observers() {
                    h.invalidate_layout(conn);
                }
                Some(was_some)
            })
            .flatten();
            if let Some(was_some) = fast_res {
                if was_some {
                    v8::callback_scope!(unsafe scope, opts);
                    let k = istr(scope, b"diting#checked-clean-after-reset");
                    let pk = v8::Private::for_api(scope, Some(k));
                    if recv.get_private(scope, pk).is_some_and(|v| v.is_true()) {
                        let fl = v8::Boolean::new(scope, false);
                        let _ = recv.set_private(scope, pk, fl.into());
                    }
                }
                return;
            }
        }
        fast_input_checked_set_slow(recv, checked, opts);
    });
}

define_fast_cfunc!(
    pub(crate) static FAST_INPUT_CHECKED_SET: FAST_INPUT_CHECKED_SET_INFO =
        fast_input_checked_set(V8Value, Bool, CallbackOptions) -> Void;
);

// ---------------------------------------------------------------------------
// 6. HTMLInputElement.prototype.value setter (`FAST_INPUT_VALUE_SET`)
// ---------------------------------------------------------------------------

#[inline(never)]
fn fast_input_value_set_slow(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    v8::callback_scope!(unsafe scope, opts);
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let _ = set_input_value_impl(scope, global, recv, val);
}

#[inline]
fn try_fast_input_value_str(isolate: &v8::Isolate, nid: i32, val_str: &str) -> Option<(bool, u32)> {
    if val_str.bytes().any(|b| b == b'\r' || b == b'\n') {
        return None;
    }
    with_fast_dom_core_tree(isolate, |c, dom, h| {
        let id = diting_dom::NodeId::new(nid as u32);
        let changed = dom.with_node(id, |n| {
            let diting_dom::NodeData::Element { name, .. } = &n.data else {
                return None;
            };
            if name.local.as_str() != "input" {
                return None;
            }
            let raw_ty = n.get_attribute_ns("", "type").unwrap_or("");
            if !matches!(
                normalize_valid_input_type_static(raw_ty),
                "text" | "search" | "tel" | "password"
            ) {
                return None;
            }
            let prev = n
                .live_value()
                .or_else(|| n.get_attribute("value"))
                .unwrap_or("");
            Some(prev.bytes().any(|b| b == b'\r' || b == b'\n') || prev != val_str)
        })??;
        let len = val_str.len();
        let conn = dom.is_connected(id);
        dom.with_node_mut(id, |n| n.set_live_value(val_str.to_string()));
        dom.note_live_change_for(id);
        if changed {
            crate::dom_direct::DirectDom(dom).set_selection(nid, len, len);
        }
        c.bump_mutation_epoch();
        if h.has_layout_observers() {
            h.invalidate_layout(conn || changed);
        }
        Some((changed, len as u32))
    })
    .flatten()
}

unsafe extern "C" fn fast_input_value_set(
    recv: Local<v8::Object>,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    bump_extra_hit(5);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        let opts = unsafe { &*options };
        // fast-path: non-packed / proxy / non-text inputs fall back to `fast_input_value_set_slow` below.
        if let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv)
            && (brand & DOM_BRAND_ELEMENT) != 0
            && nid >= 0
        {
            let isolate = unsafe { opts.isolate_unchecked() };
            let mut small = [0u8; 256];
            let mut med = [0u8; 2048];
            let mut ibuf = [0u8; 16];
            let val_opt: Option<&str> = if val.is_null() {
                Some("")
            } else if val.is_undefined() {
                Some("undefined")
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
                Some(fmt_i32_ascii(iv.value(), &mut ibuf))
            } else {
                None
            };
            if let Some(val_str) = val_opt
                && let Some((changed, len)) = try_fast_input_value_str(isolate, nid, val_str)
            {
                v8::callback_scope!(unsafe scope, opts);
                let ue_k = istr(scope, b"diting#user_edited");
                let pk_ue = v8::Private::for_api(scope, Some(ue_k));
                if recv.has_private(scope, pk_ue) == Some(true) {
                    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
                    crate::webidl::html::html_input_sanitize::clear_user_edit(scope, global, recv);
                }
                let rl_k = istr(scope, b"diting#rawLiveVal");
                let pk_rl = v8::Private::for_api(scope, Some(rl_k));
                if recv.has_private(scope, pk_rl) == Some(true) {
                    let undef: Local<v8::Value> = v8::undefined(scope).into();
                    let _ = recv.set_private(scope, pk_rl, undef);
                }
                if changed {
                    crate::webidl::dom::dom_wrap_sel::sel_start_set(scope, recv, len);
                    crate::webidl::dom::dom_wrap_sel::sel_end_set(scope, recv, len);
                    crate::webidl::dom::dom_wrap_sel::sel_dir_set(scope, recv, "none");
                }
                return;
            }
        }
        fast_input_value_set_slow(recv, val, opts);
    });
}

define_fast_cfunc!(
    pub(crate) static FAST_INPUT_VALUE_SET: FAST_INPUT_VALUE_SET_INFO =
        fast_input_value_set(V8Value, V8Value, CallbackOptions) -> Void;
);

// ---------------------------------------------------------------------------
// 7. Node.prototype.nodeType getter (`FAST_NODE_TYPE_GET` — `Type::Int32`)
//    CRITICAL V8 158 INVARIANT: ZERO user JS on EVERY path (including slow)!
// ---------------------------------------------------------------------------

#[inline(never)]
fn fast_node_type_get_slow(
    recv: Local<v8::Object>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) -> i32 {
    v8::callback_scope!(unsafe scope, opts);
    // 1. Legacy 2-field DOM wrapper or platform Proxy (`<form>`, `<select>`):
    //    pure internal-field & private-marker inspection — zero JS execution.
    if let Some(b) = dom_node_brand(scope, recv) {
        let nt = dom_brand_to_node_type(b);
        if nt != 0 {
            return nt;
        }
    }
    if let Some(nid) = dom_node_nid(scope, recv)
        && nid >= 0
        && let Some(nt) = with_fast_dom_tree(scope, |h| h.node_type(nid))
        && nt != 0
    {
        return nt;
    }
    // 2. Pure-constant subclass prototype lookup (e.g. `Object.create(Text.prototype)`):
    //    walks ONLY non-Proxy prototypes into snapshot-baked `data[5]` (`Map<proto, i32>`)
    //    or directly against `top_global`'s canonical DOM node prototypes (ZERO user JS!).
    if recv.is_proxy() {
        return 0;
    }
    let top_g = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let data_opt = (!opts.data.is_undefined() && !opts.data.is_function())
        .then(|| super::super::dom_patches_api::nodelevel::read_nl_slot(scope, top_g, opts.data))
        .flatten();
    if let Some(data) = data_opt
        && let Some(const_map) = data.get_index(scope, 5).and_then(as_map)
    {
        let np = data.get_index(scope, 3);
        let mut cur = recv.get_prototype(scope);
        for _ in 0..32 {
            let Some(p) = cur else {
                break;
            };
            if p.is_null() {
                break;
            }
            if let Some(np_v) = np
                && crate::webidl::iframe::iframe_proto::proto_matches(scope, p, np_v)
            {
                break;
            }
            if let Some(v) = const_map.get(scope, p)
                && let Some(nt) = v.int32_value(scope)
            {
                return nt;
            }
            let Some(po) = as_obj(p) else {
                break;
            };
            if po.is_proxy() {
                break;
            }
            if let Some(hp) = crate::webidl::iframe::iframe_proto::host_proto_of(scope, p)
                && let Some(v) = const_map.get(scope, hp.into())
                && let Some(nt) = v.int32_value(scope)
            {
                return nt;
            }
            cur = po.get_prototype(scope);
        }
        return 0;
    }
    // Pure-native fallback when invoked from `child_ctx` (`opts.data` is `host_fn`):
    // walk non-Proxy prototypes and match canonical `top_global` WebIDL prototypes.
    let mut cur = recv.get_prototype(scope);
    let mut protos: [Option<(Local<v8::Value>, i32)>; 8] = [None; 8];
    let mut plen = 0usize;
    let pk = istr(scope, b"prototype");
    for (cname, nt) in [
        (b"Element" as &[u8], 1),
        (b"Attr", 2),
        (b"Text", 3),
        (b"CDATASection", 4),
        (b"ProcessingInstruction", 7),
        (b"Comment", 8),
        (b"Document", 9),
        (b"DocumentType", 10),
    ] {
        let ck = istr(scope, cname);
        if let Some(c) = own_data_prop_pure(scope, top_g, cname).and_then(as_obj)
            && let Some(pr) = c.get(scope, pk.into()).filter(|v| v.is_object())
        {
            protos[plen] = Some((pr, nt));
            plen += 1;
            let _ = ck;
        }
    }
    let frag_proto = own_data_prop_pure(scope, top_g, b"DocumentFragment")
        .and_then(as_obj)
        .and_then(|c| c.get(scope, pk.into()))
        .filter(|v| v.is_object());
    for _ in 0..32 {
        let Some(p) = cur else {
            break;
        };
        if p.is_null() {
            break;
        }
        let Some(po) = as_obj(p) else {
            break;
        };
        if po.is_proxy() {
            break;
        }
        let canon = crate::webidl::iframe::iframe_proto::host_proto_of(scope, p)
            .map(Local::<v8::Value>::from)
            .unwrap_or(p);
        for &(pr, nt) in protos[..plen].iter().flatten() {
            if canon.strict_equals(pr) {
                return nt;
            }
        }
        if frag_proto.is_some_and(|fp| canon.strict_equals(fp)) {
            return 11;
        }
        cur = po.get_prototype(scope);
    }
    0
}

unsafe extern "C" fn fast_node_type_get(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> i32 {
    bump_extra_hit(6);
    diting_runtime::op_reg::guard_v8_boundary(0, || {
        if let Some(b) = dom_node_brand_fast(recv) {
            let nt = dom_brand_to_node_type(b);
            if nt != 0 {
                return nt;
            }
        }
        fast_node_type_get_slow(recv, unsafe { &*options })
    })
}

define_fast_cfunc!(
    pub(crate) static FAST_NODE_TYPE_GET: FAST_NODE_TYPE_GET_INFO =
        fast_node_type_get(V8Value, CallbackOptions) -> Int32;
);

// ---------------------------------------------------------------------------
// 8. Node.prototype.isConnected getter (`FAST_NODE_IS_CONNECTED_GET` — `Type::Bool`)
//    CRITICAL V8 158 INVARIANT: ZERO user JS on EVERY path (including slow)!
// ---------------------------------------------------------------------------

/// Read an own data property on a non-Proxy `v8::Object` purely via C++
/// descriptor inspection — guaranteed NEVER to invoke any JS getter or Proxy trap.
#[inline]
pub(super) fn own_data_prop_pure<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    key_bytes: &[u8],
) -> Option<Local<'s, v8::Value>> {
    if obj.is_proxy() {
        return None;
    }
    let k: Local<v8::Name> = istr(scope, key_bytes).into();
    if obj.has_own_property(scope, k) != Some(true) {
        return None;
    }
    let desc = obj.get_own_property_descriptor(scope, k).and_then(as_obj)?;
    let vk = istr(scope, b"value");
    if desc.has_own_property(scope, vk.into()) != Some(true) {
        return None;
    }
    desc.get(scope, vk.into())
}

pub(crate) fn node_is_connected_pure_in_scope(
    scope: &mut v8::PinScope<'_, '_>,
    recv: Local<'_, v8::Object>,
) -> bool {
    let Some(nid) = dom_node_nid(scope, recv).filter(|&n| n >= 0) else {
        return false;
    };
    if let Some(conn) = iframe_fast_node_is_connected(scope, nid) {
        return conn;
    }
    // Pure-native fallback for iframe `_root` / `_doctype` without calling any JS getter:
    let top_nid = with_fast_dom_tree(scope, |h| {
        let view = h.0.read_view();
        let has_shadow = view.has_shadow_roots();
        let mut cur = diting_dom::NodeId::new(nid as u32);
        for _ in 0..256 {
            let Some(node) = view.get(cur) else {
                break;
            };
            if let Some(p) = node.parent {
                cur = p;
                continue;
            }
            if has_shadow && let Some(host) = view.shadow_host(cur) {
                cur = host;
                continue;
            }
            break;
        }
        cur.raw() as i32
    })
    .unwrap_or(nid);
    let top_obj = if top_nid == nid {
        Some(Local::new(scope, recv))
    } else {
        wrapper_get_fast(scope, top_nid)
    };
    let Some(top_obj) = top_obj else {
        return false;
    };
    if own_data_prop_pure(scope, top_obj, b"_isIframeDocRoot").is_some_and(|v| v.is_true()) {
        return true;
    }
    let od = own_data_prop_pure(scope, top_obj, b"_ownerDoc")
        .and_then(as_obj)
        .or_else(|| {
            crate::webidl::core::v8_util::owner_doc_get(scope, top_obj.into()).and_then(as_obj)
        });
    if let Some(od) = od {
        let tv: Local<v8::Value> = top_obj.into();
        if own_data_prop_pure(scope, od, b"_root").is_some_and(|r| r.strict_equals(tv))
            || own_data_prop_pure(scope, od, b"_doctype").is_some_and(|d| d.strict_equals(tv))
        {
            return true;
        }
    }
    false
}

#[inline(never)]
fn fast_node_is_connected_get_slow(
    recv: Local<v8::Object>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) -> bool {
    v8::callback_scope!(unsafe scope, opts);
    node_is_connected_pure_in_scope(scope, recv)
}

unsafe extern "C" fn fast_node_is_connected_get(
    recv: Local<v8::Object>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) -> bool {
    bump_extra_hit(7);
    diting_runtime::op_reg::guard_v8_boundary(false, || {
        let opts = unsafe { &*options };
        // fast-path: non-packed / proxy / foreign-root nodes fall back to `fast_node_is_connected_get_slow` below.
        if let Some((nid, _)) = dom_node_nid_and_brand_fast(recv)
            && nid >= 0
        {
            let isolate = unsafe { opts.isolate_unchecked() };
            if let Some(fp) = fast_ptrs_from_iso(isolate)
                && !fp.realm_state.get().is_null()
            {
                let st = unsafe { &*fp.realm_state.get() };
                if fp.foreign_doc_state.get() == 0 {
                    if let Some(conn) =
                        crate::dom_wrapper::with_fast_dom_tree_iso(isolate, |h| h.is_connected(nid))
                    {
                        return conn;
                    }
                } else {
                    let walk = {
                        let dom_g = st.dom_tree.borrow();
                        dom_g.as_ref().map(|dom| {
                            let view = dom.read_view();
                            let doc_nid = view.document().raw() as i32;
                            let has_shadow = view.has_shadow_roots();
                            let mut cur = diting_dom::NodeId::new(nid as u32);
                            let mut top_needs_js = false;
                            for _ in 0..256 {
                                let raw = cur.raw() as i32;
                                if raw == doc_nid {
                                    return (raw, false, Some(true));
                                }
                                let Some(node) = view.get(cur) else {
                                    return (raw, false, Some(false));
                                };
                                if matches!(node.data, diting_dom::NodeData::Document) {
                                    return (raw, false, Some(true));
                                }
                                if let Some(p) = node.parent {
                                    cur = p;
                                    continue;
                                }
                                if has_shadow && let Some(host) = view.shadow_host(cur) {
                                    cur = host;
                                    continue;
                                }
                                top_needs_js = matches!(
                                    node.data,
                                    diting_dom::NodeData::DocumentFragment
                                        | diting_dom::NodeData::Doctype { .. }
                                );
                                break;
                            }
                            (cur.raw() as i32, top_needs_js, None)
                        })
                    };
                    if let Some((top_nid, top_needs_js, direct)) = walk {
                        if let Some(ans) = direct {
                            return ans;
                        }
                        let tbl = st.dom_wrappers.borrow();
                        if tbl.is_iframe_root(top_nid) {
                            return true;
                        }
                        if !top_needs_js && !tbl.is_doc_root_nid(top_nid) {
                            return false;
                        }
                    }
                }
            }
        }
        fast_node_is_connected_get_slow(recv, opts)
    })
}

define_fast_cfunc!(
    pub(crate) static FAST_NODE_IS_CONNECTED_GET: FAST_NODE_IS_CONNECTED_GET_INFO =
        fast_node_is_connected_get(V8Value, CallbackOptions) -> Bool;
);

// ---------------------------------------------------------------------------
// Unit tests: TurboFan 15,000+ iteration hot loops + deopt/Proxy safety proofs
// ---------------------------------------------------------------------------

#[cfg(test)]
mod fast_api_wave1_tests {
    use std::rc::Rc;

    use diting_dom::DomTree;
    use diting_runtime::vm::Vm;

    use crate::layout_host::{
        DomFallbackBoxGeom, DomFontCssRule, DomInnerTextStyle, DomIoStyleProps, DomSyncedFontFace,
        LayoutStyleHost, RegisteredPropReply, WritePlacement,
    };

    struct TestLayoutHost;

    impl LayoutStyleHost for TestLayoutHost {
        fn scroll_pos(&self, _: i32, _: bool) -> (f64, f64) {
            (0.0, 0.0)
        }
        fn set_scroll_axis(&self, _: i32, _: bool, _: bool, _: f64) -> bool {
            false
        }
        fn has_layout_observers(&self) -> bool {
            false
        }
        fn invalidate_layout(&self, _: bool) {}
        fn invalidate_attr_layout(&self, _: i32, _: &str, _: Option<&str>, _: Option<&str>) {}
        fn csp_meta(&self, _: Option<&str>) -> bool {
            false
        }
        fn set_viewport(&self, _: f32, _: f32) {}
        fn set_media_env(&self, _: Vec<(String, String)>, _: bool) {}
        fn document_base_url(&self) -> String {
            "https://example.test/".to_string()
        }
        fn document_write(&self, _: Option<&str>) -> Vec<WritePlacement> {
            Vec::new()
        }
        fn computed_style_prop(&self, _: i32, _: &str) -> String {
            String::new()
        }
        fn computed_style_entries(&self, _: i32, _: &str) -> Option<Vec<(String, String)>> {
            None
        }
        fn io_style_props(&self, _: i32) -> Option<DomIoStyleProps> {
            None
        }
        fn dom_custom_prop_for(&self, _: i32, _: &str, _: &str) -> String {
            String::new()
        }
        fn dom_custom_props_all_for(&self, _: i32, _: &str) -> Vec<(String, String)> {
            Vec::new()
        }
        fn registered_prop_query(&self, _: Option<&str>) -> RegisteredPropReply {
            RegisteredPropReply::Entries(Vec::new())
        }
        fn css_zoom(&self, _: i32) -> f64 {
            1.0
        }
        fn anim_candidate_selectors(&self) -> Option<(String, String)> {
            None
        }
        fn add_css_transition(&self, _: i32, _: &str, _: &str, _: &str, _: f64, _: f64, _: &str) {}
        fn layout_rect(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 4]> {
            None
        }
        fn local_geom(&self, _: i32, _: Option<(f32, f32, bool)>) -> Option<[f64; 10]> {
            None
        }
        fn iframe_host_geom(&self, _: i32, _: &str) -> Option<[f64; 15]> {
            None
        }
        fn client_offset_geom(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn viewport_bars(&self, _: i32, _: &str) -> Option<[f64; 6]> {
            None
        }
        fn scroll_extent(&self, _: i32, _: &str) -> Option<[f64; 2]> {
            None
        }
        fn implicit_root_viewport(&self) -> Option<(f64, f64)> {
            Some((1280.0, 720.0))
        }
        fn fallback_box_geom(&self, _: i32, _: bool) -> DomFallbackBoxGeom {
            DomFallbackBoxGeom::default()
        }
        fn is_viewport_fixed(&self, _: i32) -> bool {
            false
        }
        fn is_scroll_container(&self, _: i32, _: &str) -> bool {
            false
        }
        fn scrollbar_hit(&self, _: i32, _: f32, _: f32, _: &str) -> Option<(u8, f64)> {
            None
        }
        fn text_elem_rects(&self, _: bool, _: i32, _: u32, _: u32) -> Option<Vec<[f64; 4]>> {
            None
        }
        fn paint_order(&self) -> Vec<i32> {
            Vec::new()
        }
        fn event_offset(&self, _: i32, _: f32, _: f32) -> Option<[f64; 2]> {
            None
        }
        fn observer_geom_stamp(&self) -> String {
            "0".to_string()
        }
        fn inner_text(&self, _: i32) -> Option<String> {
            None
        }
        fn inner_text_style(&self, _: i32) -> Option<DomInnerTextStyle> {
            None
        }
        fn font_validate(&self, _: u64, _: &str) -> bool {
            false
        }
        fn font_sync(&self, _: u32, _: Vec<DomSyncedFontFace>) {}
        fn font_css_rules(&self, _: u32, _: &str) -> Vec<DomFontCssRule> {
            Vec::new()
        }
    }

    fn boot_vm() -> Vm {
        let mut vm = Vm::new();
        let dom = DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let head = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("head"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, head);
        dom.append_child(html, body);
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, Rc::new(crate::DomCore::new()));
        crate::set_layout_host(&mut vm, Rc::new(TestLayoutHost));
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::webidl::install_core_bootstrap(scope, g);
            crate::webidl::install_dom_core(scope, g);
            crate::webidl::install_html_core(scope, g);
            crate::webidl::install_streams_and_async(scope, g);
            crate::webidl::install_cssom_and_elements(scope, g);
            crate::webidl::install_fetch_and_forms_early(scope, g);
            crate::webidl::install_persona_and_timers(scope, g);
            crate::webidl::install_canvas_and_media_early(scope, g);
            crate::webidl::install_workers_iframes_storage(scope, g);
            crate::webidl::install_dom_html_apis(scope, g);
            crate::webidl::install_crypto_net_perf(scope, g);
            crate::webidl::apply_surface_stage(scope, g);
            crate::webidl::apply_interface_sweep_stage(scope, g);
            crate::webidl::install_cssom_svg_gaps(scope, g);
            crate::webidl::install_tail_and_security(scope, g);
            crate::webidl::apply_prototype_ladders_and_mixins(scope, g);
            crate::webidl::apply_final_chrome_shape(scope, g);
            crate::webidl::run_diting_init(scope, g, true);
        });
        vm
    }

    #[test]
    fn fast_api_wave1_turbofan_node_type_and_is_connected_zero_deopt() {
        let mut vm = boot_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    'use strict';
                    const div = document.createElement('div');
                    const txt = document.createTextNode('hi');
                    const cmt = document.createComment('c');
                    const frag = document.createDocumentFragment();
                    const attr = document.createAttribute('data-a');
                    const form = document.createElement('form');
                    const det = document.createElement('span');
                    document.body.appendChild(div);
                    div.appendChild(txt);
                    div.appendChild(cmt);
                    document.body.appendChild(form);

                    let flag = 1;
                    let trip = false;
                    // Adversarial receivers: mutating getters & Proxy traps must NEVER run
                    // inside non-Void Fast APIs (zero kUnsupportedDeopt crashes!).
                    Object.defineProperty(frag, 'host', {
                        get() { if (trip) flag = 2; return document; }
                    });
                    Object.defineProperty(det, 'parentNode', {
                        get() { if (trip) flag = 2; return document; }
                    });
                    const trapProto = new Proxy({}, {
                        getPrototypeOf() { if (trip) flag = 2; return Text.prototype; }
                    });
                    const trapChild = Object.create(trapProto);
                    const pxDiv = new Proxy(div, {
                        get(t, k, r) { if (trip) flag = 2; return Reflect.get(t, k, r); },
                        getPrototypeOf() { if (trip) flag = 2; return Element.prototype; }
                    });
                    const fakeText = Object.create(Text.prototype);
                    const fakeDoc = Object.create(Document.prototype);
                    const fakeAttr = Object.create(Attr.prototype);
                    const plainObj = {};

                    const ntGet = Object.getOwnPropertyDescriptor(Node.prototype, 'nodeType').get;
                    const icGet = Object.getOwnPropertyDescriptor(Node.prototype, 'isConnected').get;

                    function hotNodeType(n) {
                        return ntGet.call(n) + flag;
                    }
                    function hotIsConnected(n) {
                        return (icGet.call(n) ? 10 : 0) + flag;
                    }

                    // 20,000+ iterations on real DOM nodes to compile with TurboFan Fast API
                    let ntSum = 0;
                    let icSum = 0;
                    for (let i = 0; i < 20000; i++) {
                        ntSum += hotNodeType(div);
                        ntSum += hotNodeType(txt);
                        ntSum += hotNodeType(cmt);
                        icSum += hotIsConnected(div);
                        icSum += hotIsConnected(det);
                    }
                    if (ntSum !== 20000 * ((1 + 1) + (3 + 1) + (8 + 1))) {
                        throw new Error('ntSum=' + ntSum);
                    }
                    if (icSum !== 20000 * ((10 + 1) + (0 + 1))) {
                        throw new Error('icSum=' + icSum);
                    }

                    // Trigger adversarial slow paths after TurboFan compilation
                    trip = true;
                    const checks = {
                        divNt: hotNodeType(div),
                        txtNt: hotNodeType(txt),
                        cmtNt: hotNodeType(cmt),
                        fragNt: hotNodeType(frag),
                        attrNt: hotNodeType(attr),
                        docNt: hotNodeType(document),
                        formNt: hotNodeType(form),
                        fakeTextNt: hotNodeType(fakeText),
                        fakeDocNt: hotNodeType(fakeDoc),
                        fakeAttrNt: hotNodeType(fakeAttr),
                        plainNt: hotNodeType(plainObj),
                        pxNt: hotNodeType(pxDiv),
                        trapChildNt: hotNodeType(trapChild),
                        divIc: hotIsConnected(div),
                        txtIc: hotIsConnected(txt),
                        formIc: hotIsConnected(form),
                        detIc: hotIsConnected(det),
                        fragIc: hotIsConnected(frag),
                        attrIc: hotIsConnected(attr),
                        plainIc: hotIsConnected(plainObj),
                        pxIc: hotIsConnected(pxDiv),
                        flagAfter: flag,
                    };
                    if (checks.flagAfter !== 1) throw new Error('adversarial JS ran! flag=' + checks.flagAfter);
                    if (checks.divNt !== 2 || checks.txtNt !== 4 || checks.cmtNt !== 9) throw new Error('core nt ' + JSON.stringify(checks));
                    if (checks.fragNt !== 12 || checks.attrNt !== 3 || checks.docNt !== 10 || checks.formNt !== 2) throw new Error('sub nt ' + JSON.stringify(checks));
                    if (checks.fakeTextNt !== 4 || checks.fakeDocNt !== 10 || checks.fakeAttrNt !== 3) throw new Error('proto nt ' + JSON.stringify(checks));
                    if (checks.plainNt !== 1 || checks.pxNt !== 1 || checks.trapChildNt !== 1) throw new Error('bad nt ' + JSON.stringify(checks));
                    if (checks.divIc !== 11 || checks.txtIc !== 11 || checks.formIc !== 11) throw new Error('conn ic ' + JSON.stringify(checks));
                    if (checks.detIc !== 1 || checks.fragIc !== 1 || checks.attrIc !== 1 || checks.plainIc !== 1 || checks.pxIc !== 1) {
                        throw new Error('disconn ic ' + JSON.stringify(checks));
                    }

                    // Also exercise hot-loop on invalid/proxy/fragment receivers directly (15,000+ iters)
                    let badNt = 0;
                    let badIc = 0;
                    for (let i = 0; i < 15000; i++) {
                        badNt += hotNodeType(pxDiv);
                        badNt += hotNodeType(trapChild);
                        badIc += hotIsConnected(frag);
                        badIc += hotIsConnected(pxDiv);
                    }
                    if (flag !== 1 || badNt !== 30000 || badIc !== 30000) {
                        throw new Error('hot bad loop failed: ' + flag + ',' + badNt + ',' + badIc);
                    }
                    return 'OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "OK");
    }

    #[test]
    fn fast_api_wave1_svg_attr_ns_remove_chardata_and_input_hotloops() {
        let mut vm = boot_vm();
        let res = vm
            .eval_string(
                r#"
                (() => {
                    'use strict';
                    const SVG_NS = 'http://www.w3.org/2000/svg';
                    const XLINK_NS = 'http://www.w3.org/1999/xlink';
                    const svg = document.createElementNS(SVG_NS, 'svg');
                    const path = document.createElementNS(SVG_NS, 'path');
                    svg.appendChild(path);
                    document.body.appendChild(svg);

                    // 1. setAttributeNS + removeAttributeNS TurboFan hot loop (16,000+ iters)
                    const bigPath = 'M0,0 ' + 'L10,20 '.repeat(400);
                    for (let i = 0; i < 16000; i++) {
                        path.setAttributeNS(null, 'd', i === 15999 ? bigPath : 'M0,' + i);
                        path.setAttributeNS(null, 'stroke-width', i);
                        path.setAttributeNS(SVG_NS, 'custom', 'v' + (i & 7));
                        if ((i & 3) === 0) path.removeAttributeNS(SVG_NS, 'custom');
                    }
                    if (path.getAttributeNS(null, 'd') !== bigPath) throw new Error('bigPath mismatch');
                    if (path.getAttributeNS(null, 'stroke-width') !== '15999') throw new Error('int attr mismatch');
                    if (path.getAttributeNS(SVG_NS, 'custom') !== 'v7') throw new Error('ns attr mismatch');
                    path.removeAttributeNS(SVG_NS, 'custom');
                    if (path.hasAttributeNS(SVG_NS, 'custom')) throw new Error('removeAttributeNS failed');
                    // Edge cases: prefixed xlink, null/undefined/float/UTF-8, NamespaceError, <3 args
                    path.setAttributeNS(XLINK_NS, 'xlink:href', '#target');
                    if (path.getAttributeNS(XLINK_NS, 'href') !== '#target') throw new Error('xlink:href mismatch');
                    path.setAttributeNS(null, 'data-f', 12.5);
                    if (path.getAttribute('data-f') !== '12.5') throw new Error('float attr mismatch');
                    path.setAttributeNS(null, 'data-u8', 'héllo-🌍');
                    if (path.getAttribute('data-u8') !== 'héllo-🌍') throw new Error('utf8 attr mismatch');
                    let nsErr = '';
                    let nsMsg = '';
                    try { path.setAttributeNS(null, 'bad:prefix', '1'); } catch (e) { nsErr = e.name; nsMsg = String(e.message || ''); }
                    if (nsErr !== 'NamespaceError' && !nsMsg.includes('NamespaceError')) {
                        throw new Error('expected NamespaceError, got ' + nsErr + ': ' + nsMsg);
                    }
                    let arityErr = '';
                    try { path.setAttributeNS(null, 'only2'); } catch (e) { arityErr = e.name; }
                    if (arityErr !== 'TypeError') throw new Error('expected TypeError, got ' + arityErr);

                    // 2. CharacterData.prototype.data setter TurboFan hot loop (16,000+ iters)
                    const tn = document.createTextNode('init');
                    document.body.appendChild(tn);
                    for (let i = 0; i < 16000; i++) {
                        tn.data = (i & 1) ? ('item-' + i) : i;
                    }
                    if (tn.data !== 'item-15999') throw new Error('tn.data=' + tn.data);
                    tn.data = null;
                    if (tn.data !== '') throw new Error('tn.data null=' + tn.data);
                    tn.data = undefined;
                    if (tn.data !== 'undefined') throw new Error('tn.data undef=' + tn.data);
                    tn.data = '日本語🚀';
                    if (tn.data !== '日本語🚀') throw new Error('tn.data utf8=' + tn.data);

                    // 3. HTMLInputElement.prototype.checked + value setters (16,000+ iters)
                    const cb = document.createElement('input');
                    cb.type = 'checkbox';
                    const ti = document.createElement('input');
                    ti.type = 'text';
                    const r1 = document.createElement('input');
                    r1.type = 'radio'; r1.name = 'grp';
                    const r2 = document.createElement('input');
                    r2.type = 'radio'; r2.name = 'grp';
                    document.body.appendChild(cb);
                    document.body.appendChild(ti);
                    document.body.appendChild(r1);
                    document.body.appendChild(r2);
                    for (let i = 0; i < 16000; i++) {
                        cb.checked = (i & 1) === 1;
                        ti.value = (i & 1) ? ('todo-' + i) : '';
                    }
                    if (cb.checked !== true) throw new Error('cb.checked=' + cb.checked);
                    if (ti.value !== 'todo-15999') throw new Error('ti.value=' + ti.value);
                    if (ti.selectionStart !== 'todo-15999'.length) throw new Error('selStart=' + ti.selectionStart);
                    ti.value = 'line1\nline2';
                    if (ti.value !== 'line1line2') throw new Error('newline strip=' + ti.value);
                    ti.value = null;
                    if (ti.value !== '') throw new Error('input null=' + ti.value);
                    ti.value = undefined;
                    if (ti.value !== 'undefined') throw new Error('input undef=' + ti.value);
                    // Radio group exclusivity must still work via slow fallback
                    r1.checked = true;
                    r2.checked = true;
                    if (r1.checked !== false || r2.checked !== true) throw new Error('radio group broken');

                    // 4. Element.prototype.remove() & CharacterData.prototype.remove() (16,000+ iters)
                    const list = document.createElement('ul');
                    document.body.appendChild(list);
                    for (let i = 0; i < 16000; i++) {
                        const li = document.createElement('li');
                        const t = document.createTextNode('row');
                        li.appendChild(t);
                        list.appendChild(li);
                        if ((i & 7) === 0) t.remove();
                        li.remove();
                        li.remove(); // detached no-op fast path
                    }
                    if (list.childNodes.length !== 0) throw new Error('list not empty: ' + list.childNodes.length);

                    // 5. Same tests inside a child <iframe> (matching Speedometer 3.1 testFrame!)
                    const fr = document.createElement('iframe');
                    document.body.appendChild(fr);
                    const idoc = fr.contentDocument;
                    const iSvg = idoc.createElementNS(SVG_NS, 'svg');
                    const iRect = idoc.createElementNS(SVG_NS, 'rect');
                    iSvg.appendChild(iRect);
                    idoc.body.appendChild(iSvg);
                    const iInput = idoc.createElement('input');
                    iInput.type = 'checkbox';
                    const iTxt = idoc.createTextNode('a');
                    idoc.body.appendChild(iInput);
                    idoc.body.appendChild(iTxt);
                    for (let i = 0; i < 5000; i++) {
                        iRect.setAttributeNS(null, 'width', i);
                        iInput.checked = (i & 1) === 1;
                        iTxt.data = 'if-' + i;
                        if (!iRect.isConnected || iRect.nodeType !== 1) throw new Error('iframe fast getter failed');
                    }
                    if (iRect.getAttribute('width') !== '4999') throw new Error('iframe attr=' + iRect.getAttribute('width'));
                    if (iInput.checked !== true || iTxt.data !== 'if-4999') throw new Error('iframe input/text failed');
                    iRect.remove();
                    if (iRect.isConnected !== false) throw new Error('iframe remove isConnected failed');
                    fr.remove();
                    if (fr.isConnected !== false) throw new Error('fr.remove failed');

                    return 'OK';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "OK");
    }
}
