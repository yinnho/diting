//! Fast-path Trusted Types / CSP DOM insertion helpers split out of
//! `trusted_types_sinks_ext.rs` to keep both files well under the 1,500-line cap.

use crate::dom_wrapper::{
    DOM_BRAND_COMMENT, DOM_BRAND_ELEMENT, DOM_BRAND_FRAGMENT, DOM_BRAND_TEXT, HTML_TAG_HEAD,
    HTML_TAG_IFRAME, HTML_TAG_LINK, HTML_TAG_SCRIPT, dom_brand_tag_id, dom_node_nid_and_brand,
    dom_node_nid_and_brand_fast,
};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_fn, idx_obj, istr, owner_doc_get, priv_get_obj, prop_u32,
};
use crate::webidl::dom::domcore_node::ops_obj;
use crate::webidl::fetch::blob_form::v8_str;
use crate::webidl::finalize::finalize_window::read_patch_slot;
use crate::webidl::security::trusted_types::{priv_key, tt_sink_flags};
use crate::webidl::worker::worker_core::call_method;
use v8::Local;

const PRIV_META_CSP_APPLIED: &str = "diting#meta_csp_applied";

/// Single-borrow O(1) `DomTree` check for `DOM_BRAND_ELEMENT` nodes whose
/// packed `KNOWN_HTML_TAG_ID` is `0` (all SVG elements, MathML, XML, and
/// custom elements). Rejects `<script>`/`<svg:script>`/`<head>` as parents and
/// `<script>`/`<svg:script>`/`<iframe>`/`<link>` as inserted children so 100%
/// of Trusted Types / CSP subresource & `<head>` meta hooks stay exact.
#[inline]
pub(in crate::webidl::security) fn tt_zero_tid_pair_clean(
    scope: &v8::PinScope<'_, '_>,
    p_zero_nid: Option<i32>,
    c_zero_nid: Option<i32>,
) -> bool {
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        if let Some(pnid) = p_zero_nid {
            if pnid < 0 {
                return false;
            }
            let Some(n) = rv.get(diting_dom::NodeId::new(pnid as u32)) else {
                return false;
            };
            let ok = matches!(
                &n.data,
                diting_dom::NodeData::Element { name, .. }
                    if !name.local.as_str().eq_ignore_ascii_case("script")
                        && !name.local.as_str().eq_ignore_ascii_case("head")
            );
            if !ok {
                return false;
            }
        }
        if let Some(cnid) = c_zero_nid {
            if cnid < 0 {
                return false;
            }
            let Some(n) = rv.get(diting_dom::NodeId::new(cnid as u32)) else {
                return false;
            };
            return matches!(
                &n.data,
                diting_dom::NodeData::Element { name, .. }
                    if !name.local.as_str().eq_ignore_ascii_case("script")
                        && !name.local.as_str().eq_ignore_ascii_case("iframe")
                        && !name.local.as_str().eq_ignore_ascii_case("link")
            );
        }
        true
    })
    .unwrap_or(false)
}

#[inline]
pub(super) fn is_non_script_zero_tid_elem(scope: &v8::PinScope<'_, '_>, nid: i32) -> bool {
    nid >= 0
        && crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            rv.get(diting_dom::NodeId::new(nid as u32))
                .is_some_and(|n| {
                    matches!(
                        &n.data,
                        diting_dom::NodeData::Element { name, .. }
                            if !name.local.as_str().eq_ignore_ascii_case("script")
                    )
                })
        })
        .unwrap_or(false)
}

#[inline]
pub(super) fn is_clean_tt_insert_parent(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> bool {
    let Some((nid, b)) = dom_node_nid_and_brand(scope, obj) else {
        return false;
    };
    if (b & DOM_BRAND_FRAGMENT) != 0 {
        return true;
    }
    if (b & DOM_BRAND_ELEMENT) != 0 {
        let tid = dom_brand_tag_id(b);
        return if tid != 0 {
            tid != HTML_TAG_SCRIPT && tid != HTML_TAG_HEAD
        } else {
            tt_zero_tid_pair_clean(scope, Some(nid), None)
        };
    }
    false
}

#[inline]
pub(super) fn is_clean_tt_insert_arg(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> bool {
    let Ok(obj) = Local::<v8::Object>::try_from(val) else {
        return false;
    };
    let Some((nid, b)) = dom_node_nid_and_brand(scope, obj) else {
        return false;
    };
    if (b & DOM_BRAND_ELEMENT) != 0 {
        let tid = dom_brand_tag_id(b);
        return if tid != 0 {
            tid != HTML_TAG_SCRIPT && tid != HTML_TAG_IFRAME && tid != HTML_TAG_LINK
        } else {
            tt_zero_tid_pair_clean(scope, None, Some(nid))
        };
    }
    (b & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT | DOM_BRAND_FRAGMENT)) != 0
}

#[inline]
fn iframe_csp_has_policies_fast(
    scope: &mut v8::PinScope<'_, '_>,
    ic: Local<'_, v8::Object>,
) -> bool {
    let non_empty_str = |sc: &mut v8::PinScope<'_, '_>, k: &[u8]| {
        let key = istr(sc, k);
        ic.get(sc, key.into())
            .and_then(|v| Local::<v8::String>::try_from(v).ok())
            .is_some_and(|s| s.length() > 0)
    };
    let non_empty_arr = |sc: &mut v8::PinScope<'_, '_>, k: &[u8]| {
        let key = istr(sc, k);
        ic.get(sc, key.into())
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .is_some_and(|a| a.length() > 0)
    };
    non_empty_str(scope, b"csp")
        || non_empty_str(scope, b"cspRo")
        || non_empty_arr(scope, b"metaPolicies")
        || non_empty_arr(scope, b"inheritedMetaPolicies")
}

/// Exact fast-path check for `Element.prototype.innerHTML`: returns `true` iff
/// neither an active iframe Policy Container nor the main document enforces or
/// report-only checks Trusted Types sinks for `this` (`nid`). Mirrors
/// `find_owner_iframe_csp` + `check_iframe_tt_sink` + `tt_sink_flags` without
/// V8 trampoline bounces or `cfg` array lookups; returns `false` on any
/// ambiguous/detached-fragment case so the caller falls back to `tt_setter_wrap_slow`.
#[inline]
pub(in crate::webidl::security) fn is_tt_el_inner_html_unrestricted(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    nid: i32,
) -> bool {
    if !crate::dom_wrapper::has_child_iframes(scope) {
        return tt_sink_flags(scope, global) == 0;
    }
    if let Some(owner_doc) = owner_doc_get(scope, this.into()).and_then(as_obj) {
        if let Some(ic) = priv_get_obj(scope, owner_doc, b"diting#iframeCsp") {
            return !iframe_csp_has_policies_fast(scope, ic);
        }
        return tt_sink_flags(scope, global) == 0;
    }
    let walk = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        if h.is_connected(nid) {
            return (true, -1i32, 0i32);
        }
        let view = h.0.read_view();
        let mut cur = diting_dom::NodeId::new(nid as u32);
        for _ in 0..256 {
            let Some(p) = view.get(cur).and_then(|n| n.parent) else {
                break;
            };
            cur = p;
        }
        let top_nt = view.get(cur).map_or(0, |n| match &n.data {
            diting_dom::NodeData::Document => 9,
            diting_dom::NodeData::DocumentFragment => 11,
            _ => 1,
        });
        (false, cur.raw() as i32, top_nt)
    });
    match walk {
        Some((true, _, _)) => tt_sink_flags(scope, global) == 0,
        Some((false, top_nid, _))
            if top_nid >= 0 && crate::dom_wrapper::is_doc_root_nid(scope, top_nid) =>
        {
            let k = istr(scope, b"_ownerDoc");
            let Some(owner_doc) = crate::dom_wrapper::wrapper_get_fast(scope, top_nid)
                .and_then(|r| r.get(scope, k.into()))
                .and_then(as_obj)
            else {
                return false;
            };
            if let Some(ic) = priv_get_obj(scope, owner_doc, b"diting#iframeCsp") {
                !iframe_csp_has_policies_fast(scope, ic)
            } else {
                tt_sink_flags(scope, global) == 0
            }
        }
        Some((false, top_nid, top_nt)) if top_nt != 11 => {
            let rid = crate::dom_wrapper::node_creation_realm(scope, top_nid);
            if rid != 0
                && let Some((_, Some(w))) = crate::dom_wrapper::lookup_creation_realm(scope, rid)
            {
                if let Some(ic) = priv_get_obj(scope, w, b"diting#iframeCsp") {
                    return !iframe_csp_has_policies_fast(scope, ic);
                }
                return tt_sink_flags(scope, global) == 0;
            }
            false
        }
        _ => false,
    }
}

#[inline]
fn is_clean_tt_insert_arg_packed_fast(
    scope: &v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> bool {
    if !val.is_object() {
        return true;
    }
    let Ok(obj) = Local::<v8::Object>::try_from(val) else {
        return false;
    };
    // fast-path: non-packed / proxy / non-Node objects return false so caller runs tt_head_insert_slow.
    let Some((nid, b)) = dom_node_nid_and_brand_fast(obj) else {
        return false;
    };
    if (b & DOM_BRAND_ELEMENT) != 0 {
        let tid = dom_brand_tag_id(b);
        return if tid != 0 {
            tid != HTML_TAG_SCRIPT && tid != HTML_TAG_IFRAME && tid != HTML_TAG_LINK
        } else {
            tt_zero_tid_pair_clean(scope, None, Some(nid))
        };
    }
    (b & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT | DOM_BRAND_FRAGMENT)) != 0
}

/// Fast path for `Element.prototype.append` (`is_prepend = false`) and
/// `Element.prototype.prepend` (`is_prepend = true`):
/// - For 0 args on a clean packed Element, returns immediately (no-op).
/// - For 1 clean packed DOM Node arg on `append` (or `prepend` into an empty
///   parent), invokes `try_append_child_detached_packed` / `node_append_child_packed`
///   directly in Rust with zero V8 trampoline bounce and clears `rv` to `undefined`.
/// - For 1..=8 clean args (primitives or clean packed DOM Nodes), calls `orig`
///   with a stack-allocated arg slice, skipping prototype checks, `is_doc_head`,
///   and `tagName` string lookup.
///
/// Returns `false` on any `<script>`/`<head>`/`<iframe>`/`<link>` or non-packed
/// receiver/argument so `cb_tt_head_insert_wrap` falls back to `tt_head_insert_slow`.
pub(super) fn try_fast_tt_el_append_prepend<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
    is_prepend: bool,
) -> bool {
    let this = args.this();
    // fast-path: non-packed / proxy / <script> / <head> returns false so caller runs tt_head_insert_slow.
    let Some((pnid, pbrand)) = dom_node_nid_and_brand_fast(this) else {
        return false;
    };
    if pnid < 0 || (pbrand & DOM_BRAND_ELEMENT) == 0 {
        return false;
    }
    let ptid = dom_brand_tag_id(pbrand);
    let mut p_zero_nid = None;
    if ptid != 0 {
        if ptid == HTML_TAG_SCRIPT || ptid == HTML_TAG_HEAD {
            return false;
        }
    } else {
        p_zero_nid = Some(pnid);
    }
    let nargs = args.length();
    if nargs == 0 {
        return p_zero_nid.is_none() || tt_zero_tid_pair_clean(scope, p_zero_nid, None);
    }
    if nargs == 1 {
        let arg0 = args.get(0);
        if let Ok(child_obj) = Local::<v8::Object>::try_from(arg0)
            && let Some((cnid, cbrand)) = dom_node_nid_and_brand_fast(child_obj)
        {
            let mut c_zero_nid = None;
            let clean_child = if (cbrand & DOM_BRAND_ELEMENT) != 0 {
                let ctid = dom_brand_tag_id(cbrand);
                if ctid != 0 {
                    ctid != HTML_TAG_SCRIPT && ctid != HTML_TAG_IFRAME && ctid != HTML_TAG_LINK
                } else {
                    c_zero_nid = Some(cnid);
                    true
                }
            } else {
                (cbrand & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT | DOM_BRAND_FRAGMENT)) != 0
            };
            if !clean_child {
                return false;
            }
            if (p_zero_nid.is_some() || c_zero_nid.is_some())
                && !tt_zero_tid_pair_clean(scope, p_zero_nid, c_zero_nid)
            {
                return false;
            }
            let can_direct_append = !is_prepend
                || crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.first_child(pnid) < 0)
                    == Some(true);
            if can_direct_append {
                if crate::webidl::dom::dom_tokens_life::try_append_child_detached_packed(
                    scope, this, pnid, pbrand, child_obj, cnid, cbrand,
                ) {
                    return true;
                }
                crate::webidl::dom::domcore_node_tree::node_append_child_packed(
                    scope, args, this, pnid, pbrand, child_obj, cnid, cbrand, rv,
                );
                rv.set_undefined();
                return true;
            }
        }
    }
    if nargs > 8 {
        return false;
    }
    if p_zero_nid.is_some() && !tt_zero_tid_pair_clean(scope, p_zero_nid, None) {
        return false;
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let mut stack = [undef; 8];
    for (i, slot) in stack.iter_mut().take(nargs as usize).enumerate() {
        let a = args.get(i as i32);
        if !is_clean_tt_insert_arg_packed_fast(scope, a) {
            return false;
        }
        *slot = a;
    }
    let packed_slot = args.data().int32_value(scope).unwrap_or(0) & 0xF_FFFF;
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, packed_slot).into();
    let Some(cfg) = read_patch_slot(scope, slot_v).and_then(as_arr) else {
        return false;
    };
    let Some(orig) = idx_fn(scope, cfg, 0) else {
        return false;
    };
    let _ = orig.call(scope, this.into(), &stack[..nargs as usize]);
    true
}

pub(in crate::webidl::security) fn scan_head_meta_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    head: Local<'_, v8::Object>,
) {
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let sel = v8_str(scope, "meta[http-equiv]");
    let Some(metas) = call_method(scope, head, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    else {
        return;
    };
    let len = prop_u32(scope, metas, "length").unwrap_or(0);
    if len == 0 {
        return;
    }
    let applied_pk = priv_key(scope, PRIV_META_CSP_APPLIED);
    let he_k = v8_str(scope, "http-equiv");
    let ct_k = v8_str(scope, "content");
    let tv = v8::Boolean::new(scope, true);
    for i in 0..len {
        let Some(m) = idx_obj(scope, metas, i) else {
            continue;
        };
        if m.has_private(scope, applied_pk) == Some(true) {
            continue;
        }
        let he = call_method(scope, m, "getAttribute", &[he_k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if !he.trim().eq_ignore_ascii_case("content-security-policy") {
            continue;
        }
        let content = call_method(scope, m, "getAttribute", &[ct_k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let _ = m.set_private(scope, applied_pk, tv.into());
        if !content.trim().is_empty() {
            let cv = v8_str(scope, &content);
            let nid = crate::dom_wrapper::dom_node_nid(scope, m).unwrap_or(0) as u32;
            let nv = v8::Integer::new_from_unsigned(scope, nid);
            let _ = call_method(scope, ops, "op_csp_add_meta", &[cv.into(), nv.into()]);
        }
    }
}

pub(super) fn scan_iframe_head_meta_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iframe_doc: Local<'_, v8::Object>,
    head: Local<'_, v8::Object>,
) {
    let sel = v8_str(scope, "meta[http-equiv]");
    let Some(metas) = call_method(scope, head, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    else {
        return;
    };
    let len = prop_u32(scope, metas, "length").unwrap_or(0);
    if len == 0 {
        return;
    }
    let applied_pk = priv_key(scope, PRIV_META_CSP_APPLIED);
    let he_k = v8_str(scope, "http-equiv");
    let ct_k = v8_str(scope, "content");
    let tv = v8::Boolean::new(scope, true);
    for i in 0..len {
        let Some(m) = idx_obj(scope, metas, i) else {
            continue;
        };
        if m.has_private(scope, applied_pk) == Some(true) {
            continue;
        }
        let he = call_method(scope, m, "getAttribute", &[he_k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if !he.trim().eq_ignore_ascii_case("content-security-policy") {
            continue;
        }
        let content = call_method(scope, m, "getAttribute", &[ct_k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let _ = m.set_private(scope, applied_pk, tv.into());
        if !content.trim().is_empty() {
            crate::webidl::security::csp_report::append_iframe_meta_csp(
                scope, global, iframe_doc, &content,
            );
        }
    }
}
