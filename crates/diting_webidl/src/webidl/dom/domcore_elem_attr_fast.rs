//! Fast-path plain attribute writer, creation-realm fusion, `setAttributeNS`
//! direct implementation, and V8 Fast API `Element.prototype.setAttribute`
//! handler split out of [`super`] to keep both files well under the 1,500-line cap.

use std::borrow::Cow;
use std::mem::MaybeUninit;

use v8::Local;

use super::{
    any_surrogate_attr_ever, clear_raw_attr_surrogate, copy_bytes_off_heap,
    finish_attr_write_and_sheet, finish_class_name_write, fmt_i64_ascii, handle_dom_attr_write,
    is_special_set_attr_for_brand, maybe_prepare_script_attr, maybe_trigger_live_frame_src,
    prop_str_lossy, resolve_elem_global_opt, schedule_anim_checks, set_element_attr_impl,
    sync_raw_attr_surrogate, v8_arg_to_str,
};
use crate::dom_core::mutate::fmt_i32_ascii;
use crate::dom_wrapper::{
    DOM_BRAND_ELEMENT, DOM_BRAND_HTML, DOM_BRAND_MATHML, DOM_BRAND_SVG, PooledV8Str,
    dom_node_nid_and_brand_fast, fast_ptrs_from_iso, has_creation_realms, iframe_root_realm_fast,
    record_attr_creation_realm, with_fast_dom_core_tree,
};
use crate::layout_host::DomAttrWrite;
use crate::webidl::core::v8_util::{istr, priv_get_arr, priv_set};
use crate::webidl::dom::dom_tokens_life::{with_dom_core_tree_host_fast, with_dom_tree_fast};
use crate::webidl::dom::domcore_node::nid_i32;
use crate::webidl::finalize::finalize_ladders::check_min_args;
use crate::webidl::finalize::finalize_window::{SyncCFunction, SyncCFunctionInfo};
use crate::webidl::security::trusted_types;

#[cfg(test)]
pub(crate) static FAST_EL_SET_ATTR_HITS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

const PRIV_NS_URI_CACHE: &[u8] = b"diting#g:nsUriCache";

/// Zero-`StringTable`-probe cached namespace URI string for packed HTML/SVG/MathML
/// elements (`cb_el_ns_uri_get` — eliminates `v8::StringTable::TryLookupKey` in
/// `Charts-observable-plot`).
#[inline]
pub(crate) fn cached_ns_uri_str<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    brand: i32,
) -> Option<Local<'s, v8::Value>> {
    let idx = if (brand & DOM_BRAND_HTML) != 0 {
        0u32
    } else if (brand & DOM_BRAND_SVG) != 0 {
        1u32
    } else if (brand & DOM_BRAND_MATHML) != 0 {
        2u32
    } else {
        return None;
    };
    let top_g = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let arr = priv_get_arr(scope, top_g, PRIV_NS_URI_CACHE).unwrap_or_else(|| {
        let a = v8::Array::new(scope, 3);
        let h = istr(scope, b"http://www.w3.org/1999/xhtml");
        let s = istr(scope, b"http://www.w3.org/2000/svg");
        let m = istr(scope, b"http://www.w3.org/1998/Math/MathML");
        a.set_index(scope, 0, h.into());
        a.set_index(scope, 1, s.into());
        a.set_index(scope, 2, m.into());
        priv_set(scope, top_g, PRIV_NS_URI_CACHE, a.into());
        a
    });
    arr.get_index(scope, idx)
}

/// Zero-`CallbackScope` single-borrow plain/class attribute writer used by
/// `FAST_EL_SET_ATTR` and `FAST_EL_CLASS_NAME_SET`.
///
/// Returns `(need_cr_cold, root_info, write)`:
/// - Uses `DomTree::set_plain_attr_fast` (single borrow + same-value no-op).
/// - When `has_cr && !existed` and the element's `DomTree` creation realm already
///   matches its connected document/iframe root realm (`node_rid == root_rid`),
///   `need_cr_cold` is `false` — eliminating `CallbackScope` on first-time SVG/HTML
///   attribute writes inside Speedometer iframes!
#[inline]
pub(crate) fn try_fast_plain_attr_write_iso(
    isolate: &v8::Isolate,
    nid: i32,
    n_s: &str,
    val_str: &str,
    is_class: bool,
    has_cr: bool,
) -> Option<(bool, Option<i32>, DomAttrWrite)> {
    with_fast_dom_core_tree(isolate, |c, dom, h| {
        let has_mo = c.has_mo.get();
        let has_ce = c.has_ce.get();
        let is_ce_node = has_ce && c.ce_query(nid).0;
        let node_id = diting_dom::NodeId::new(nid.max(0) as u32);
        let can_noop = !is_ce_node
            && n_s != "rel"
            && (!has_mo
                || !crate::dom_core::mo::mo_may_watch_node_in_dom(
                    c,
                    dom,
                    node_id,
                    crate::dom_core::mo::MoKindMask::Attributes,
                ));
        let is_core_special = matches!(n_s, "id" | "name" | "slot" | "href" | "rel" | "style")
            || n_s.eq_ignore_ascii_case("style");
        if can_noop && !is_core_special {
            let has_obs = h.has_layout_observers();
            let (changed, existed, mutated, conn, root_info, dom_realms) =
                dom.set_plain_attr_fast(node_id, n_s, val_str, is_class, has_cr, !has_obs);
            if !changed {
                return (false, None, DomAttrWrite::default());
            }
            let need_cr_cold = has_cr
                && !existed
                && !same_realm_as_root_iso_known(isolate, node_id, root_info, dom_realms);
            if mutated {
                c.bump_mutation_epoch();
                if has_obs {
                    h.invalidate_attr_layout(nid, n_s, Some(val_str), None);
                }
                return (
                    need_cr_cold,
                    root_info,
                    DomAttrWrite {
                        conn: is_class && conn,
                        ..DomAttrWrite::default()
                    },
                );
            }
            return (
                need_cr_cold,
                root_info,
                c.set_attribute(dom, Some(h), nid, n_s, val_str, ""),
            );
        }
        let (need_cr_cold, root_info) = if has_cr {
            let view = dom.read_view();
            let node_id = diting_dom::NodeId::new(nid as u32);
            let ex = view
                .get(node_id)
                .and_then(|n| n.get_attribute(n_s))
                .is_some();
            if !ex {
                let rinfo = walk_root_info_in_view(&view, nid);
                let need = !same_realm_as_root_in_view(isolate, &view, node_id, rinfo);
                (need, rinfo)
            } else {
                (false, None)
            }
        } else {
            (false, None)
        };
        (
            need_cr_cold,
            root_info,
            c.set_attribute(dom, Some(h), nid, n_s, val_str, ""),
        )
    })
}

#[inline]
fn same_realm_as_root_iso_known(
    isolate: &v8::Isolate,
    node_id: diting_dom::NodeId,
    root_info: Option<i32>,
    dom_realms: (u32, u32),
) -> bool {
    let Some(rnid) = root_info else {
        return false;
    };
    let (node_dom_rid, root_dom_rid) = dom_realms;
    if rnid == 0 {
        let tbl_rid = fast_ptrs_from_iso(isolate)
            .filter(|fp| !fp.wrappers.get().is_null())
            .map_or(0, |fp| {
                // SAFETY: `fp.alive` guarantees `DomWrapperTable` is live on this isolate.
                unsafe { &*fp.wrappers.get() }
                    .borrow()
                    .node_creation_realm_override(node_id.raw() as i32)
            });
        return tbl_rid == 0 && node_dom_rid == 0;
    }
    if rnid > 0
        && let Some(fp) = fast_ptrs_from_iso(isolate)
        && !fp.wrappers.get().is_null()
    {
        // SAFETY: `fp.alive` guarantees `DomWrapperTable` is live on this isolate.
        let tbl = unsafe { &*fp.wrappers.get() }.borrow();
        if tbl.is_iframe_root(rnid) {
            let root_rid = tbl.iframe_root_realm_cached(rnid).unwrap_or(root_dom_rid);
            if root_rid != 0 {
                let tbl_rid = tbl.node_creation_realm_override(node_id.raw() as i32);
                let node_rid = if tbl_rid != 0 { tbl_rid } else { node_dom_rid };
                return node_rid == root_rid;
            }
        }
    }
    false
}

#[inline]
fn same_realm_as_root_in_view(
    isolate: &v8::Isolate,
    view: &diting_dom::DomReadView<'_>,
    node_id: diting_dom::NodeId,
    root_info: Option<i32>,
) -> bool {
    let Some(rnid) = root_info else {
        return false;
    };
    if rnid == 0 {
        let tbl_rid = fast_ptrs_from_iso(isolate)
            .filter(|fp| !fp.wrappers.get().is_null())
            .map_or(0, |fp| {
                // SAFETY: `fp.alive` guarantees `DomWrapperTable` is live on this isolate.
                unsafe { &*fp.wrappers.get() }
                    .borrow()
                    .node_creation_realm_override(node_id.raw() as i32)
            });
        let doc_id = view.document();
        return tbl_rid == 0 && view.effective_node_realm_with_root(node_id, doc_id) == 0;
    }
    if rnid > 0
        && let Some(fp) = fast_ptrs_from_iso(isolate)
        && !fp.wrappers.get().is_null()
    {
        // SAFETY: `fp.alive` guarantees `DomWrapperTable` is live on this isolate.
        let tbl = unsafe { &*fp.wrappers.get() }.borrow();
        if tbl.is_iframe_root(rnid) {
            let r_id = diting_dom::NodeId::new(rnid as u32);
            let root_rid = tbl
                .iframe_root_realm_cached(rnid)
                .unwrap_or_else(|| view.effective_node_realm_with_root(r_id, r_id));
            if root_rid != 0 {
                let tbl_rid = tbl.node_creation_realm_override(node_id.raw() as i32);
                let node_rid = if tbl_rid != 0 {
                    tbl_rid
                } else {
                    view.effective_node_realm_with_root(node_id, r_id)
                };
                return node_rid == root_rid;
            }
        }
    }
    false
}

#[inline]
fn same_realm_as_root_iso(
    isolate: &v8::Isolate,
    dom: &diting_dom::DomTree,
    node_id: diting_dom::NodeId,
    root_info: Option<i32>,
) -> bool {
    if root_info.is_none() {
        return false;
    }
    let view = dom.read_view();
    same_realm_as_root_in_view(isolate, &view, node_id, root_info)
}

/// Single-deref ASCII reader on an already-dereferenced `&v8::String`, avoiding
/// repeated `Local::deref -> scope_owner::OWNER` (`_tlv_get_addr`) checks per call.
#[inline(always)]
pub(super) fn v8_str_ref_ascii<'b>(
    isolate: &v8::Isolate,
    s: &v8::String,
    buf: &'b mut [u8],
) -> Option<&'b str> {
    if !s.is_onebyte() {
        return None;
    }
    let len = s.length();
    if len > buf.len() {
        return None;
    }
    if len == 0 {
        return Some("");
    }
    s.write_one_byte_v2(isolate, 0, &mut buf[..len], v8::WriteFlags::empty());
    let slice = &buf[..len];
    if slice.is_ascii() {
        // SAFETY: verified `slice.is_ascii()`.
        Some(unsafe { std::str::from_utf8_unchecked(slice) })
    } else {
        None
    }
}

#[inline]
pub(crate) fn record_attr_realm_from_root_info(
    scope: &mut v8::PinScope<'_, '_>,
    recv: Local<'_, v8::Object>,
    nid: i32,
    n_s: &str,
    root_info: Option<i32>,
) {
    let rid = resolve_doc_realm_id_from_root(scope, recv, root_info);
    record_attr_creation_realm(scope, nid, "", n_s, rid);
}

/// Tiered zero-heap V8 string reader for attribute values:
/// - Single `Local::deref` on `s` (1 `scope_owner::OWNER` check instead of 5)
/// - `""` for empty strings
/// - 256-byte and 1024-byte ASCII stack buffers for ordinary attributes and
///   medium SVG `d="..."` paths (zero TLS, zero UTF-8 conversion)
/// - `PooledV8Str` reusable UTF-8 buffer for large SVG paths
#[inline]
pub(super) fn with_attr_val_str_fast<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    s: Local<'_, v8::String>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>, &str) -> R,
) -> R {
    let s_ref: &v8::String = &s;
    let len = s_ref.length();
    if len == 0 {
        return f(scope, "");
    }
    if s_ref.is_onebyte() {
        if len <= 256 {
            let mut small = [0u8; 256];
            s_ref.write_one_byte_v2(scope, 0, &mut small[..len], v8::WriteFlags::empty());
            if small[..len].is_ascii() {
                // SAFETY: verified ASCII.
                let a = unsafe { std::str::from_utf8_unchecked(&small[..len]) };
                return f(scope, a);
            }
        } else if len <= 1024 {
            let mut med = [0u8; 1024];
            s_ref.write_one_byte_v2(scope, 0, &mut med[..len], v8::WriteFlags::empty());
            if med[..len].is_ascii() {
                // SAFETY: verified ASCII.
                let a = unsafe { std::str::from_utf8_unchecked(&med[..len]) };
                return f(scope, a);
            }
        }
    }
    let pooled = PooledV8Str::read(scope, s);
    f(scope, &pooled)
}

#[inline]
fn walk_root_info_in_view(view: &diting_dom::DomReadView<'_>, nid: i32) -> Option<i32> {
    let start = diting_dom::NodeId::new(nid as u32);
    let root = view.root_of_fast(start);
    if root == view.document() {
        return Some(0);
    }
    let r = root.raw() as i32;
    (r != nid).then_some(r)
}

#[inline]
fn resolve_doc_realm_id_from_root(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    root_info: Option<i32>,
) -> u32 {
    if root_info == Some(0) {
        return 0;
    }
    if let Some(root_nid) = root_info
        && let Some(rid) = iframe_root_realm_fast(scope, root_nid)
    {
        return rid;
    }
    if let Some(od) = crate::webidl::core::v8_util::owner_doc_get(scope, el.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return crate::webidl::iframe::iframe_proto::doc_realm_id(scope, od);
    }
    crate::webidl::iframe::iframe_proto::node_doc_realm_id(scope, el)
}

#[inline]
pub(crate) fn elem_doc_realm_id_fast(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    nid: i32,
) -> u32 {
    if !has_creation_realms(scope) {
        return 0;
    }
    let root_info = with_dom_tree_fast(scope, |dom| {
        let view = dom.0.read_view();
        walk_root_info_in_view(&view, nid)
    })
    .flatten();
    resolve_doc_realm_id_from_root(scope, el, root_info)
}

/// Write a plain (non-special or `"class"`) null-namespace attribute from a
/// Rust `&str` slice, fusing:
/// 1. Same-value early-out when neither an attribute-observing MutationObserver
///    nor CustomElement is active (skipping `bump_mutation_epoch`,
///    `invalidate_attr_layout`, `DomTree` double borrow, creation-realm lookup,
///    and `finish_class_name_write`).
/// 2. Single-borrow `DomTree::set_plain_attr_fast` for plain/SVG/class writes
///    (eliminating the separate `DomReadView` borrow and second `attrs` scan on
///    every iframe/SVG or observer-free attribute write).
#[inline]
pub(super) fn write_plain_attr_str_with_realm(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    nid: i32,
    n_s: &str,
    val_str: &str,
    allow_same_val_noop: bool,
) -> Option<DomAttrWrite> {
    let check_realm = has_creation_realms(scope);
    let (need_cr_cold, root_info, w) = with_dom_core_tree_host_fast(scope, |c, dom, h| {
        let has_mo = c.has_mo.get();
        let has_ce = c.has_ce.get();
        let is_ce_node = has_ce && c.ce_query(nid).0;
        let node_id = diting_dom::NodeId::new(nid.max(0) as u32);
        let can_noop = allow_same_val_noop
            && !is_ce_node
            && n_s != "rel"
            && (!has_mo
                || !crate::dom_core::mo::mo_may_watch_node_in_dom(
                    c,
                    dom,
                    node_id,
                    crate::dom_core::mo::MoKindMask::Attributes,
                ));
        let is_core_special = matches!(n_s, "id" | "name" | "slot" | "href" | "rel" | "style")
            || n_s.eq_ignore_ascii_case("style");
        if can_noop && !is_core_special {
            let is_class = n_s == "class" || n_s.eq_ignore_ascii_case("class");
            let has_obs = h.is_some_and(|host| host.has_layout_observers());
            let (changed, existed, mutated, conn, root_info, dom_realms) =
                dom.set_plain_attr_fast(node_id, n_s, val_str, is_class, check_realm, !has_obs);
            if !changed {
                return (false, None, DomAttrWrite::default());
            }
            let need_cr = check_realm
                && !existed
                && !same_realm_as_root_iso_known(scope, node_id, root_info, dom_realms);
            if mutated {
                c.bump_mutation_epoch();
                if has_obs && let Some(host) = h {
                    host.invalidate_attr_layout(nid, n_s, Some(val_str), None);
                }
                return (
                    need_cr,
                    root_info,
                    DomAttrWrite {
                        conn: is_class && conn,
                        ..DomAttrWrite::default()
                    },
                );
            }
            // Connected main-doc element with active layout observers: delegate
            // to `c.set_attribute` so pre-mutation layout triage inspects old value.
            return (
                need_cr,
                root_info,
                c.set_attribute(dom, h, nid, n_s, val_str, ""),
            );
        }
        let node_id = diting_dom::NodeId::new(nid as u32);
        let (need_cr, root_info) = if check_realm || can_noop {
            let view = dom.read_view();
            let old_opt = view.get(node_id).and_then(|n| n.get_attribute(n_s));
            if can_noop && old_opt == Some(val_str) {
                return (false, None, DomAttrWrite::default());
            }
            if check_realm && old_opt.is_none() {
                let rinfo = walk_root_info_in_view(&view, nid);
                let need = !same_realm_as_root_in_view(scope, &view, node_id, rinfo);
                (need, rinfo)
            } else {
                (false, None)
            }
        } else {
            (false, None)
        };
        (
            need_cr,
            root_info,
            c.set_attribute(dom, h, nid, n_s, val_str, ""),
        )
    })?;
    if need_cr_cold {
        let rid = resolve_doc_realm_id_from_root(scope, this, root_info);
        record_attr_creation_realm(scope, nid, "", n_s, rid);
    }
    Some(w)
}

#[inline]
pub(super) fn write_plain_attr_with_realm(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    nid: i32,
    n_s: &str,
    val_s: Local<'_, v8::String>,
    allow_same_val_noop: bool,
) -> Option<DomAttrWrite> {
    with_attr_val_str_fast(scope, val_s, |scope, val_str| {
        write_plain_attr_str_with_realm(scope, this, nid, n_s, val_str, allow_same_val_noop)
    })
}

/// Direct Rust implementation of `Element.prototype.setAttributeNS`, called by
/// `cb_el_set_attr_ns`, `cb_tt_set_attr_ns_wrap`, and `FAST_EL_SET_ATTR_NS`'s
/// slow fallback (eliminating `orig.call` V8 trampoline bounce and arg Vec allocs).
pub(crate) fn set_element_attr_ns_direct(
    scope: &mut v8::PinScope<'_, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    packed_hint: Option<(i32, i32)>,
    tt_case_sensitive: bool,
) -> Option<()> {
    if !check_min_args(scope, args.length(), 3, "Element", "setAttributeNS") {
        return None;
    }
    set_element_attr_ns_vals(
        scope,
        args.this(),
        args.get(0),
        args.get(1),
        args.get(2),
        packed_hint,
        tt_case_sensitive,
    )
}

pub(crate) fn set_element_attr_ns_vals(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    ns_arg: Local<'_, v8::Value>,
    name_arg: Local<'_, v8::Value>,
    v_arg: Local<'_, v8::Value>,
    packed_hint: Option<(i32, i32)>,
    tt_case_sensitive: bool,
) -> Option<()> {
    let ns_opt = if ns_arg.is_null_or_undefined() {
        None
    } else {
        let s = ns_arg.to_string(scope)?;
        let rs = s.to_rust_string_lossy(scope);
        (!rs.is_empty()).then_some(rs)
    };
    let n_s = v8_arg_to_str(scope, name_arg)?;
    let n_ref: &v8::String = &n_s;
    let mut qn_ascii = [0u8; 128];
    let mut qn_buf = [MaybeUninit::<u8>::uninit(); 128];
    let qn_rust: Cow<'_, str> = if let Some(a) = v8_str_ref_ascii(scope, n_ref, &mut qn_ascii) {
        Cow::Borrowed(a)
    } else {
        n_ref.to_rust_cow_lossy(scope, &mut qn_buf)
    };
    let (norm_ns, _, local_name) =
        super::super::dom_names::validate_and_extract_attr(scope, ns_opt, &qn_rust)?;
    let local_has_upper = local_name.bytes().any(|b| b.is_ascii_uppercase());
    let local_lower: Cow<'_, str> = if local_has_upper {
        Cow::Owned(local_name.to_ascii_lowercase())
    } else {
        Cow::Borrowed(local_name.as_str())
    };
    let needs_tt = !(tt_case_sensitive && local_has_upper)
        && (matches!(local_lower.as_ref(), "src" | "srcdoc" | "href")
            || local_lower.starts_with("on"))
        && !trusted_types::is_skip_attr_tt_check();
    let v_s = if !needs_tt {
        v8_arg_to_str(scope, v_arg)?
    } else {
        let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
        trusted_types::check_element_attribute_tt(
            scope,
            global,
            this,
            &local_lower,
            norm_ns.as_deref(),
            v_arg,
        )?
    };
    let ns_str = norm_ns.as_deref().unwrap_or("");
    let nid_opt = packed_hint
        .map(|(n, _)| n)
        .or_else(|| nid_i32(scope, this))
        .filter(|&n| n >= 0);
    if norm_ns.is_none() {
        if !v_s.contains_only_onebyte() || any_surrogate_attr_ever() {
            sync_raw_attr_surrogate(scope, this, &qn_rust, v_s);
        }
        if any_surrogate_attr_ever() && local_lower.as_ref() != qn_rust.as_ref() {
            clear_raw_attr_surrogate(scope, this, &local_lower);
        }
    }
    let check_realm = has_creation_realms(scope);
    let (need_cr_cold, root_info, w) = nid_opt.and_then(|nid| {
        with_attr_val_str_fast(scope, v_s, |scope, v_rust| {
            with_dom_core_tree_host_fast(scope, |c, dom, h| {
                let node_id = diting_dom::NodeId::new(nid as u32);
                let (existed, root_info) = if check_realm {
                    let view = dom.read_view();
                    let ex = view
                        .get(node_id)
                        .and_then(|n| n.get_attribute_ns(ns_str, &local_name))
                        .is_some();
                    let rinfo = if !ex {
                        walk_root_info_in_view(&view, nid)
                    } else {
                        None
                    };
                    (ex, rinfo)
                } else {
                    (true, None)
                };
                let need_cr = check_realm
                    && !existed
                    && !same_realm_as_root_iso(scope, dom, node_id, root_info);
                (
                    need_cr,
                    root_info,
                    c.set_attribute_ns_strict(dom, h, nid, &qn_rust, v_rust, ns_str, false),
                )
            })
        })
    })?;
    if need_cr_cold && let Some(nid) = nid_opt {
        let rid = resolve_doc_realm_id_from_root(scope, this, root_info);
        record_attr_creation_realm(scope, nid, ns_str, &local_name, rid);
    }
    let is_null_ns = norm_ns.is_none();
    let is_on_ci =
        is_null_ns && qn_rust.len() >= 2 && qn_rust.as_bytes()[..2].eq_ignore_ascii_case(b"on");
    let is_cls_sty = is_null_ns
        && (qn_rust.eq_ignore_ascii_case("class") || qn_rust.eq_ignore_ascii_case("style"));
    let is_src_doc = is_null_ns && matches!(local_lower.as_ref(), "src" | "srcdoc");
    let is_script_attr = (local_lower.as_ref() == "href"
        && (is_null_ns || norm_ns.as_deref() == Some("http://www.w3.org/1999/xlink")))
        || (local_lower.as_ref() == "src" && is_null_ns);
    if !w.has_reactions() && !is_on_ci && !(is_cls_sty && w.conn) && !is_src_doc && !is_script_attr
    {
        return None;
    }
    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    if w.has_reactions() {
        handle_dom_attr_write(scope, global, this, &w, false);
    }
    if is_on_ci {
        let ln = qn_rust.to_ascii_lowercase();
        super::super::domcore_elem_query::invalidate_inline_handler(scope, global, this, &ln, true);
    }
    if is_cls_sty && w.conn {
        schedule_anim_checks(scope, global, this);
    }
    if is_src_doc {
        let _ =
            maybe_trigger_live_frame_src(scope, global, this, local_lower.as_ref() == "src", v_s);
    }
    if is_script_attr && prop_str_lossy(scope, this, "localName") == "script" {
        let want_ns = if local_lower.as_ref() == "src" {
            "http://www.w3.org/1999/xhtml"
        } else {
            "http://www.w3.org/2000/svg"
        };
        maybe_prepare_script_attr(scope, global, this, want_ns);
    }
    Some(())
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn finish_fast_set_attr_cold(
    recv: Local<v8::Object>,
    nid: i32,
    bytes: &[u8],
    val: Local<v8::Value>,
    is_class: bool,
    need_cr_cold: bool,
    root_info: Option<i32>,
    w: &DomAttrWrite,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    let mut stack = [0u8; 256];
    let mut heap = Vec::new();
    let stable = copy_bytes_off_heap(bytes, &mut stack, &mut heap);
    // SAFETY: `opts` originates from this active Fast API callback.
    v8::callback_scope!(unsafe scope, opts);
    if need_cr_cold && let Ok(n_s) = std::str::from_utf8(stable) {
        record_attr_realm_from_root_info(scope, recv, nid, n_s, root_info);
    }
    if is_class {
        if w.has_reactions() || w.conn || w.sh {
            finish_class_name_write(scope, recv, w);
        }
    } else if w.has_reactions() || w.sh {
        if let Some(ce) = &w.ce
            && w.nd.is_none()
            && !w.mo
            && w.sc.is_empty()
            && !w.sh
        {
            let new_v8 = ce
                .new
                .is_some()
                .then(|| Local::<v8::String>::try_from(val).ok())
                .flatten();
            crate::webidl::dom::dom_patches_api::invoke_ce_attr_changed_direct_v8(
                scope,
                None,
                recv,
                Some(nid),
                &ce.local,
                ce.old.as_deref(),
                ce.new.as_deref(),
                ce.ns.as_deref(),
                true,
                None,
                new_v8,
            );
            return;
        }
        let global = resolve_elem_global_opt(scope, None, recv);
        finish_attr_write_and_sheet(scope, global, recv, w);
    }
}

#[inline(never)]
fn fast_el_set_attr_slow(
    recv: Local<v8::Object>,
    bytes: &[u8],
    val: Local<v8::Value>,
    opts: &v8::fast_api::FastApiCallbackOptions,
) {
    let mut stack = [0u8; 256];
    let mut heap = Vec::new();
    let stable = copy_bytes_off_heap(bytes, &mut stack, &mut heap);
    // SAFETY: `opts` originates from an active V8 Fast API callback on this thread.
    v8::callback_scope!(unsafe scope, opts);
    let Some(name_s) = v8::String::new_from_one_byte(scope, stable, v8::NewStringType::Normal)
    else {
        return;
    };
    set_element_attr_impl(scope, None, recv, name_s.into(), val, true);
}

struct F64StackBuf {
    buf: [u8; 40],
    len: usize,
}

impl std::fmt::Write for F64StackBuf {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let b = s.as_bytes();
        if self.len + b.len() > self.buf.len() {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..self.len + b.len()].copy_from_slice(b);
        self.len += b.len();
        Ok(())
    }
}

/// Upgraded zero-TLS V8 Fast API `Element.prototype.setAttribute` writer:
/// - Single-borrow `DomTree::set_plain_attr_fast` + same-value no-op
/// - Zero-`CallbackScope` same-realm skip inside iframes
/// - Zero-TLS `IsolateFastPtrs::utf8_str_pool` scratch for large SVG `d="..."` paths (>2KB)
/// - Single-deref `v8::String` ASCII extraction (1 `scope_owner::OWNER` check)
/// - Handles `v8::String`, `v8::Int32`, integer & normal finite `v8::Number`,
///   `v8::Boolean`, `null`, and `undefined` cleanly on the fast path.
#[inline]
fn try_fast_set_attr_exec_v2(
    isolate: &v8::Isolate,
    nid: i32,
    n_s: &str,
    val: Local<v8::Value>,
    is_class: bool,
) -> Option<(bool, Option<i32>, DomAttrWrite)> {
    let Some(fp) = fast_ptrs_from_iso(isolate) else {
        return crate::dom_core::mutate::try_fast_set_attr_exec(
            isolate,
            nid,
            n_s,
            val,
            any_surrogate_attr_ever(),
        )
        .map(|(ex, w)| (ex, None, w));
    };
    let has_cr = super::super::domcore_elem_fast_api::fast_attr_realm_state(isolate, nid)?;
    if let Ok(val_s) = Local::<v8::String>::try_from(val) {
        let s_ref: &v8::String = &val_s;
        let len = s_ref.length();
        if len == 0 {
            return try_fast_plain_attr_write_iso(isolate, nid, n_s, "", is_class, has_cr);
        }
        if !s_ref.is_onebyte() {
            return None;
        }
        if len <= 256 {
            let mut small = [0u8; 256];
            s_ref.write_one_byte_v2(isolate, 0, &mut small[..len], v8::WriteFlags::empty());
            if !small[..len].is_ascii() {
                return None;
            }
            // SAFETY: verified ASCII.
            let s = unsafe { std::str::from_utf8_unchecked(&small[..len]) };
            return try_fast_plain_attr_write_iso(isolate, nid, n_s, s, is_class, has_cr);
        }
        if len <= 2048 {
            let mut med = [0u8; 2048];
            s_ref.write_one_byte_v2(isolate, 0, &mut med[..len], v8::WriteFlags::empty());
            if !med[..len].is_ascii() {
                return None;
            }
            // SAFETY: verified ASCII.
            let s = unsafe { std::str::from_utf8_unchecked(&med[..len]) };
            return try_fast_plain_attr_write_iso(isolate, nid, n_s, s, is_class, has_cr);
        }
        let Ok(mut pool_str) = fp.utf8_str_pool.try_borrow_mut() else {
            return None;
        };
        pool_str.clear();
        // SAFETY: We write ASCII bytes and immediately clear `pool_str` before dropping the borrow.
        let res = {
            let buf = unsafe { pool_str.as_mut_vec() };
            if buf.len() < len {
                buf.resize(len, 0);
            }
            s_ref.write_one_byte_v2(isolate, 0, &mut buf[..len], v8::WriteFlags::empty());
            if buf[..len].is_ascii() {
                let s = unsafe { std::str::from_utf8_unchecked(&buf[..len]) };
                try_fast_plain_attr_write_iso(isolate, nid, n_s, s, is_class, has_cr)
            } else {
                None
            }
        };
        pool_str.clear();
        return res;
    }
    if let Ok(val_i) = Local::<v8::Int32>::try_from(val) {
        let mut ibuf = [0u8; 16];
        let s = fmt_i32_ascii(val_i.value(), &mut ibuf);
        return try_fast_plain_attr_write_iso(isolate, nid, n_s, s, is_class, has_cr);
    }
    if let Ok(num) = Local::<v8::Number>::try_from(val) {
        let f = num.value();
        if f.is_finite() {
            if f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0 {
                let mut ibuf = [0u8; 24];
                let s = fmt_i64_ascii(f as i64, &mut ibuf);
                return try_fast_plain_attr_write_iso(isolate, nid, n_s, s, is_class, has_cr);
            }
            let af = f.abs();
            if (1e-6..1e15).contains(&af) {
                use std::fmt::Write as _;
                let mut fbuf = F64StackBuf {
                    buf: [0u8; 40],
                    len: 0,
                };
                if write!(fbuf, "{f}").is_ok() {
                    // SAFETY: Rust `f64::Display` writes only ASCII digits, '-', '.'.
                    let s = unsafe { std::str::from_utf8_unchecked(&fbuf.buf[..fbuf.len]) };
                    return try_fast_plain_attr_write_iso(isolate, nid, n_s, s, is_class, has_cr);
                }
            }
        }
        return None;
    }
    if let Ok(b) = Local::<v8::Boolean>::try_from(val) {
        let s = if b.is_true() { "true" } else { "false" };
        return try_fast_plain_attr_write_iso(isolate, nid, n_s, s, is_class, has_cr);
    }
    if val.is_null() {
        return try_fast_plain_attr_write_iso(isolate, nid, n_s, "null", is_class, has_cr);
    }
    if val.is_undefined() {
        return try_fast_plain_attr_write_iso(isolate, nid, n_s, "undefined", is_class, has_cr);
    }
    None
}

#[inline]
fn is_aria_elem_ref_attr(n: &str) -> bool {
    n.starts_with("aria-")
        && matches!(
            n,
            "aria-activedescendant"
                | "aria-controls"
                | "aria-describedby"
                | "aria-details"
                | "aria-errormessage"
                | "aria-flowto"
                | "aria-labelledby"
        )
}

// SAFETY: V8 TurboFan invokes Fast API callbacks with valid handles, a non-null
// `FastApiOneByteString` matching `SeqOneByteString`, and a valid `options` ptr.
unsafe extern "C" fn fast_el_set_attr(
    recv: Local<v8::Object>,
    name: *const v8::fast_api::FastApiOneByteString,
    val: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
) {
    #[cfg(test)]
    FAST_EL_SET_ATTR_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    diting_runtime::op_reg::guard_v8_boundary((), || {
        // SAFETY: `name` and `options` are non-null and valid for the duration of the call.
        let (bytes, opts) = unsafe { ((&*name).as_bytes(), &*options) };
        // fast-path: non-packed/proxy/special receivers fall back to `fast_el_set_attr_slow` below.
        if !bytes.is_empty()
            && bytes.is_ascii()
            && let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv)
            && (brand & DOM_BRAND_ELEMENT) != 0
            && nid >= 0
        {
            // SAFETY: checked `bytes.is_ascii()` above.
            let n_s = unsafe { std::str::from_utf8_unchecked(bytes) };
            let allow_upper = (brand & DOM_BRAND_SVG) != 0;
            let mut has_upper = false;
            let mut valid = true;
            for &b in bytes {
                if b.is_ascii_uppercase() {
                    if !allow_upper {
                        valid = false;
                        break;
                    }
                    has_upper = true;
                } else if matches!(
                    b,
                    b'\t' | b'\n' | 0x0C | b'\r' | b' ' | 0 | b'/' | b'=' | b'>'
                ) {
                    valid = false;
                    break;
                }
            }
            if valid
                && (!is_special_set_attr_for_brand(n_s, has_upper, brand) || n_s == "class")
                && !is_aria_elem_ref_attr(n_s)
            {
                let is_class = n_s == "class";
                // SAFETY: `opts` belongs to the currently entered isolate on this thread.
                let isolate = unsafe { opts.isolate_unchecked() };
                if let Some((need_cr_cold, root_info, w)) =
                    try_fast_set_attr_exec_v2(isolate, nid, n_s, val, is_class)
                {
                    if need_cr_cold || w.has_reactions() || w.sh || (is_class && w.conn) {
                        finish_fast_set_attr_cold(
                            recv,
                            nid,
                            bytes,
                            val,
                            is_class,
                            need_cr_cold,
                            root_info,
                            &w,
                            opts,
                        );
                    }
                    return;
                }
            }
        }
        fast_el_set_attr_slow(recv, bytes, val, opts);
    });
}

static FAST_EL_SET_ATTR_INFO: SyncCFunctionInfo = {
    use v8::fast_api::{CFunctionInfo, Int64Representation, Type};
    SyncCFunctionInfo(CFunctionInfo::new(
        Type::Void.as_info(),
        &[
            Type::V8Value.as_info(),
            Type::SeqOneByteString.as_info(),
            Type::V8Value.as_info(),
            Type::CallbackOptions.as_info(),
        ],
        Int64Representation::Number,
    ))
};

pub(crate) static FAST_EL_SET_ATTR: SyncCFunction = SyncCFunction::new(
    fast_el_set_attr as *const std::ffi::c_void,
    &FAST_EL_SET_ATTR_INFO,
);

#[cold]
#[inline(never)]
fn cb_el_set_attr_slow(info: *const v8::FunctionCallbackInfo) {
    // SAFETY: V8 invokes `FunctionCallback` entries with a valid non-null `info`.
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = v8::FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe cb_scope, info);
    let scope: &mut v8::PinScope<'_, '_> = &mut *cb_scope;
    if !check_min_args(scope, args.length(), 2, "Element", "setAttribute") {
        return;
    }
    set_element_attr_impl(scope, None, args.this(), args.get(0), args.get(1), true);
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn finish_cb_el_set_attr_cold(
    info: &v8::FunctionCallbackInfo,
    recv: Local<v8::Object>,
    nid: i32,
    n_s: &str,
    name_v8: Option<Local<v8::String>>,
    val_arg: Local<v8::Value>,
    is_class: bool,
    need_cr_cold: bool,
    root_info: Option<i32>,
    w: &DomAttrWrite,
) {
    // SAFETY: `info` originates from this active `FunctionCallback` call.
    v8::callback_scope!(unsafe cb_scope, info);
    let scope: &mut v8::PinScope<'_, '_> = &mut *cb_scope;
    if need_cr_cold {
        record_attr_realm_from_root_info(scope, recv, nid, n_s, root_info);
    }
    if is_class {
        if w.has_reactions() || w.conn || w.sh {
            finish_class_name_write(scope, recv, w);
        }
    } else if w.has_reactions() || w.sh {
        if let Some(ce) = &w.ce
            && w.nd.is_none()
            && !w.mo
            && w.sc.is_empty()
            && !w.sh
        {
            let name_h = name_v8.filter(|_| ce.local.as_str() == n_s);
            let new_h = ce
                .new
                .is_some()
                .then(|| Local::<v8::String>::try_from(val_arg).ok())
                .flatten();
            crate::webidl::dom::dom_patches_api::invoke_ce_attr_changed_direct_v8(
                scope,
                None,
                recv,
                Some(nid),
                &ce.local,
                ce.old.as_deref(),
                ce.new.as_deref(),
                ce.ns.as_deref(),
                true,
                name_h,
                new_h,
            );
            return;
        }
        let global = resolve_elem_global_opt(scope, None, recv);
        finish_attr_write_and_sheet(scope, global, recv, w);
    }
}

/// Zero-`CallbackScope`, zero-`OWNER`-TLS fast entry for megamorphic
/// `Element.prototype.setAttribute(name, value)` calls (e.g. React SVG updates
/// across `<rect>`/`<path>`/`<line>`/`<text>`/`<g>` that bypass TurboFan's
/// monomorphic Fast API IC).
#[inline]
pub(super) fn cb_el_set_attr_fast_entry(info: *const v8::FunctionCallbackInfo) {
    let handled = diting_runtime::op_reg::guard_v8_boundary(true, || {
        // SAFETY: V8 invokes `FunctionCallback` entries with a valid non-null `info`.
        let info_ref = unsafe { &*info };
        let parts = info_ref.get_parts();
        if parts.length < 2 {
            return false;
        }
        let args =
            v8::FunctionCallbackArguments::from_function_callback_info_parts(info_ref, &parts);
        let recv = args.this();
        // fast-path: non-packed/proxy/special calls fall back via `cb_el_set_attr_slow`.
        let Some((nid, brand)) = dom_node_nid_and_brand_fast(recv) else {
            return false;
        };
        if (brand & DOM_BRAND_ELEMENT) == 0 || nid < 0 {
            return false;
        }
        let Ok(name_s) = Local::<v8::String>::try_from(args.get(0)) else {
            return false;
        };
        let n_ref: &v8::String = &name_s;
        let nlen = n_ref.length();
        if nlen == 0 || nlen > 64 || !n_ref.is_onebyte() {
            return false;
        }
        // SAFETY: `parts.isolate` is the active V8 isolate for this callback.
        let isolate = unsafe { v8::Isolate::ref_from_raw_isolate_ptr_unchecked(&parts.isolate) };
        let mut nbuf = [0u8; 64];
        n_ref.write_one_byte_v2(isolate, 0, &mut nbuf[..nlen], v8::WriteFlags::empty());
        let bytes = &nbuf[..nlen];
        let allow_upper = (brand & DOM_BRAND_SVG) != 0;
        let mut has_upper = false;
        for &b in bytes {
            if !b.is_ascii() {
                return false;
            }
            if b.is_ascii_uppercase() {
                if !allow_upper {
                    return false;
                }
                has_upper = true;
            } else if matches!(
                b,
                b'\t' | b'\n' | 0x0C | b'\r' | b' ' | 0 | b'/' | b'=' | b'>'
            ) {
                return false;
            }
        }
        // SAFETY: every byte in `bytes` verified ASCII above.
        let n_s = unsafe { std::str::from_utf8_unchecked(bytes) };
        if (is_special_set_attr_for_brand(n_s, has_upper, brand) && n_s != "class")
            || is_aria_elem_ref_attr(n_s)
        {
            return false;
        }
        let is_class = n_s == "class";
        let val_arg = args.get(1);
        let Some((need_cr_cold, root_info, w)) =
            try_fast_set_attr_exec_v2(isolate, nid, n_s, val_arg, is_class)
        else {
            return false;
        };
        if need_cr_cold || w.has_reactions() || w.sh || (is_class && w.conn) {
            finish_cb_el_set_attr_cold(
                info_ref,
                recv,
                nid,
                n_s,
                (!has_upper).then_some(name_s),
                val_arg,
                is_class,
                need_cr_cold,
                root_info,
                &w,
            );
        }
        true
    });
    if !handled {
        diting_runtime::op_reg::guard_ffi_fn(info, cb_el_set_attr_slow);
    }
}
