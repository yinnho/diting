//! Fast-path Trusted Types / CSP DOM insertion helpers split out of
//! `trusted_types_sinks_ext.rs` to keep both files well under the 1,500-line cap.

use crate::dom_wrapper::{
    DOM_BRAND_COMMENT, DOM_BRAND_ELEMENT, DOM_BRAND_FRAGMENT, DOM_BRAND_SHADOW_ROOT, DOM_BRAND_SVG,
    DOM_BRAND_TEXT, HTML_TAG_FORM, HTML_TAG_HEAD, HTML_TAG_IFRAME, HTML_TAG_INPUT, HTML_TAG_LINK,
    HTML_TAG_SCRIPT, HTML_TAG_SELECT, HTML_TAG_STYLE, HTML_TAG_TEMPLATE, cached_realm_doc_flags,
    detached_append_realm_ready, dom_brand_tag_id, dom_node_nid_and_brand,
    dom_node_nid_and_brand_fast, drain_pending_gc, with_fast_dom_tree,
};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_fn, idx_obj, istr, owner_doc_get, priv_get_obj, prop_u32,
};
use crate::webidl::dom::dom_tokens_life::{
    run_scan_op_native, try_append_child_detached_packed, with_dom_core_tree_host_fast,
    with_dom_tree_fast,
};
use crate::webidl::dom::dom_wrap_sel::wrap_nid_fast;
use crate::webidl::dom::domcore_move_before::finish_single_insert_native;
use crate::webidl::dom::domcore_node::{ops_obj, sr_slot_arr};
use crate::webidl::dom::domcore_node_tree::{node_append_child_packed, node_insert_before_direct};
use crate::webidl::dom::domcore_scan::{has_live_range_entries, note_cross_doc_move_fast};
use crate::webidl::dom::named_access::sync_node_non_main_doc_for_children;
use crate::webidl::dom::selection_text::has_live_ranges;
use crate::webidl::fetch::blob_form::v8_str;
use crate::webidl::security::trusted_types::{priv_key, tt_sink_flags};
use crate::webidl::worker::worker_core::call_method;
use std::mem::MaybeUninit;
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

/// Fast O(1) brand filter for `tt_head_insert_slow`: returns `false` when
/// `item_obj` is provably not `<script>` / `<svg:script>` / `<iframe>` / `<link>`,
/// skipping `get_prototype` and 4x `proto_matches` walks.
#[inline]
pub(super) fn tt_slow_item_may_be_subresource(
    scope: &mut v8::PinScope<'_, '_>,
    item_obj: Local<'_, v8::Object>,
) -> bool {
    let Some((_, brand)) =
        dom_node_nid_and_brand_fast(item_obj).or_else(|| dom_node_nid_and_brand(scope, item_obj))
    else {
        return true;
    };
    if (brand & DOM_BRAND_ELEMENT) == 0 {
        return false;
    }
    let tid = dom_brand_tag_id(brand);
    tid == 0 || matches!(tid, HTML_TAG_SCRIPT | HTML_TAG_IFRAME | HTML_TAG_LINK)
}

/// Fast O(1) brand filter for `tt_head_insert_slow`: returns `false` when
/// `this` is provably not `<head>`, skipping `is_doc_head` and `prop_str("tagName")`.
#[inline]
pub(super) fn tt_slow_parent_may_be_head(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
) -> bool {
    let Some((_, brand)) =
        dom_node_nid_and_brand_fast(this).or_else(|| dom_node_nid_and_brand(scope, this))
    else {
        return true;
    };
    if (brand & DOM_BRAND_ELEMENT) == 0 {
        return false;
    }
    let tid = dom_brand_tag_id(brand);
    tid == 0 || tid == HTML_TAG_HEAD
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
    (b & DOM_BRAND_SHADOW_ROOT) == 0
        && (b & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT | DOM_BRAND_FRAGMENT)) != 0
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
fn is_plain_html_detached_child_tag(ctag: u8) -> bool {
    ctag != 0
        && !matches!(
            ctag,
            HTML_TAG_INPUT
                | 10
                | HTML_TAG_FORM
                | HTML_TAG_SELECT
                | 15
                | HTML_TAG_SCRIPT
                | HTML_TAG_STYLE
                | HTML_TAG_LINK
                | HTML_TAG_TEMPLATE
                | HTML_TAG_IFRAME
                | 80
                | 81
                | 82
                | 83
        )
}

#[inline]
fn is_plain_parent_for_fast_insert(pbrand: i32) -> bool {
    if (pbrand & DOM_BRAND_SHADOW_ROOT) != 0 {
        return false;
    }
    if (pbrand & DOM_BRAND_FRAGMENT) != 0 {
        return true;
    }
    if (pbrand & DOM_BRAND_ELEMENT) == 0 {
        return false;
    }
    let ptid = dom_brand_tag_id(pbrand);
    if ptid != 0 {
        !matches!(
            ptid,
            HTML_TAG_SCRIPT | HTML_TAG_HEAD | HTML_TAG_STYLE | HTML_TAG_SELECT | HTML_TAG_TEMPLATE
        )
    } else {
        (pbrand & DOM_BRAND_SVG) != 0
    }
}

/// Detached-tree fast path for appends involving `DOM_BRAND_SVG` elements
/// (whose packed HTML `tag_id == 0`, so `try_append_child_detached_packed`
/// skips them). Supports both main-document (`doc_flags == 0`) and same-iframe
/// (`doc_flags == 1`) detached trees. Caller must verify `tt_zero_tid_pair_clean`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn try_append_child_detached_svg_packed(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    pnid: i32,
    pbrand: i32,
    child: Local<'_, v8::Object>,
    cnid: i32,
    cbrand: i32,
) -> bool {
    if pnid < 0
        || cnid < 0
        || pnid == cnid
        || (cbrand & DOM_BRAND_SHADOW_ROOT) != 0
        || !is_plain_parent_for_fast_insert(pbrand)
    {
        return false;
    }
    let child_is_svg = (cbrand & DOM_BRAND_SVG) != 0;
    let child_ok = if child_is_svg {
        true
    } else if (cbrand & DOM_BRAND_ELEMENT) != 0 {
        is_plain_html_detached_child_tag(dom_brand_tag_id(cbrand))
    } else {
        (cbrand & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT)) != 0
    };
    if !child_ok {
        return false;
    }
    let Some((fstate, _)) = cached_realm_doc_flags(scope) else {
        return false;
    };
    let has_gc = if fstate == 0 {
        let Some(gc) = detached_append_realm_ready(scope) else {
            return false;
        };
        gc
    } else if fstate == 1 {
        let Some(gc) = crate::dom_core::mutate::check_detached_iframe_fast(scope, pnid, cnid)
        else {
            return false;
        };
        let same_od = match (
            owner_doc_get(scope, this.into()),
            owner_doc_get(scope, child.into()),
        ) {
            (None, None) => true,
            (Some(a), Some(b)) => a.strict_equals(b),
            _ => false,
        };
        if !same_od {
            return false;
        }
        gc
    } else {
        return false;
    };
    let ok = with_dom_core_tree_host_fast(scope, |c, dom, h| {
        if child_is_svg
            && dom.with_node(diting_dom::NodeId::new(cnid as u32), |n| {
                matches!(
                    &n.data,
                    diting_dom::NodeData::Element { name, .. }
                        if name.local.as_str().eq_ignore_ascii_case("style")
                )
            }) == Some(true)
        {
            return false;
        }
        c.append_child_detached_fast(dom, h, pnid, cnid, false)
    }) == Some(true);
    if ok {
        if has_gc {
            drain_pending_gc(scope);
        }
        return true;
    }
    false
}

#[inline]
pub(crate) fn same_iframe_realm_no_cross_doc(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    pnid: i32,
    child: Local<'_, v8::Object>,
    cnid: i32,
) -> bool {
    let p_rid = crate::dom_wrapper::node_creation_realm(scope, pnid);
    if p_rid == 0 || p_rid != crate::dom_wrapper::node_creation_realm(scope, cnid) {
        return false;
    }
    match (
        owner_doc_get(scope, this.into()),
        owner_doc_get(scope, child.into()),
    ) {
        (None, None) => true,
        (Some(a), Some(b)) => a.strict_equals(b),
        _ => false,
    }
}

/// Classify a clean parent node `(pnid, pbrand)` for Trusted Types / CSP hooks.
/// Returns `Some(p_zero_nid)` when `this` is a non-`<script>` / non-`<head>`
/// Element or DocumentFragment/ShadowRoot; `p_zero_nid` is `Some(pnid)` when
/// `tag_id == 0` and still needs a `DomTree` tag-name check.
#[inline]
fn classify_tt_clean_parent(pnid: i32, pbrand: i32) -> Option<Option<i32>> {
    if pnid < 0 {
        return None;
    }
    if (pbrand & DOM_BRAND_FRAGMENT) != 0 {
        return Some(None);
    }
    if (pbrand & DOM_BRAND_ELEMENT) != 0 {
        let ptid = dom_brand_tag_id(pbrand);
        if ptid != 0 {
            return (ptid != HTML_TAG_SCRIPT && ptid != HTML_TAG_HEAD).then_some(None);
        }
        return Some(Some(pnid));
    }
    None
}

/// Classify a clean inserted child node `(cnid, cbrand)` for Trusted Types / CSP.
/// Rejects `<script>`, `<iframe>`, `<link>`, and `ShadowRoot`; returns
/// `Some(c_zero_nid)` where `c_zero_nid` is `Some(cnid)` when `tag_id == 0`.
#[inline]
fn classify_tt_clean_child(cnid: i32, cbrand: i32) -> Option<Option<i32>> {
    if cnid < 0 || (cbrand & DOM_BRAND_SHADOW_ROOT) != 0 {
        return None;
    }
    if (cbrand & DOM_BRAND_ELEMENT) != 0 {
        let ctid = dom_brand_tag_id(cbrand);
        if ctid != 0 {
            return (ctid != HTML_TAG_SCRIPT && ctid != HTML_TAG_IFRAME && ctid != HTML_TAG_LINK)
                .then_some(None);
        }
        return Some(Some(cnid));
    }
    ((cbrand & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT | DOM_BRAND_FRAGMENT)) != 0).then_some(None)
}

#[inline]
fn zero_tid_parent_clean_and_not_style(
    rv: &diting_dom::DomReadView<'_>,
    pnid: i32,
) -> (bool, bool) {
    let Some(n) = rv.get(diting_dom::NodeId::new(pnid as u32)) else {
        return (false, false);
    };
    match &n.data {
        diting_dom::NodeData::Element { name, .. } => {
            let l = name.local.as_str();
            if l.eq_ignore_ascii_case("script") || l.eq_ignore_ascii_case("head") {
                return (false, false);
            }
            let plain = !l.eq_ignore_ascii_case("style")
                && !l.eq_ignore_ascii_case("select")
                && !l.eq_ignore_ascii_case("template");
            (true, plain)
        }
        _ => (false, false),
    }
}

#[inline]
fn zero_tid_child_clean(rv: &diting_dom::DomReadView<'_>, cnid: i32) -> bool {
    rv.get(diting_dom::NodeId::new(cnid as u32))
        .is_some_and(|n| {
            matches!(
                &n.data,
                diting_dom::NodeData::Element { name, .. }
                    if !name.local.as_str().eq_ignore_ascii_case("script")
                        && !name.local.as_str().eq_ignore_ascii_case("iframe")
                        && !name.local.as_str().eq_ignore_ascii_case("link")
            )
        })
}

/// Fast path for `Node.prototype.appendChild(child)`: handles packed nodes,
/// platform proxies (`<form>`, `<select>`), and `<link>` inserted into a clean
/// non-`<head>`/`<script>` parent (e.g. ShadowRoot stylesheet) without bouncing
/// through `tt_head_insert_slow` (`orig.call` + 4x `proto_matches`).
pub(super) fn try_fast_tt_node_append_child<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> bool {
    let this = args.this();
    let nargs = args.length();
    if !(nargs == 1 || (nargs == 2 && !args.get(1).is_object())) {
        return false;
    }
    let arg0 = args.get(0);
    let Ok(child_obj) = Local::<v8::Object>::try_from(arg0) else {
        return false;
    };
    let (Some((pnid, pbrand)), Some((cnid, cbrand))) = (
        dom_node_nid_and_brand_fast(this).or_else(|| dom_node_nid_and_brand(scope, this)),
        dom_node_nid_and_brand_fast(child_obj).or_else(|| dom_node_nid_and_brand(scope, child_obj)),
    ) else {
        return false;
    };
    let Some(p_zero_nid) = classify_tt_clean_parent(pnid, pbrand) else {
        return false;
    };
    let mut c_zero_nid = None;
    let mut c_is_link = false;
    let clean_child = if cnid < 0 || (cbrand & DOM_BRAND_SHADOW_ROOT) != 0 {
        false
    } else if (cbrand & DOM_BRAND_ELEMENT) != 0 {
        let tid = dom_brand_tag_id(cbrand);
        if tid != 0 {
            if tid == HTML_TAG_LINK {
                c_is_link = true;
                true
            } else {
                tid != HTML_TAG_SCRIPT && tid != HTML_TAG_IFRAME
            }
        } else {
            c_zero_nid = Some(cnid);
            true
        }
    } else {
        (cbrand & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT | DOM_BRAND_FRAGMENT)) != 0
    };
    if !clean_child
        || ((p_zero_nid.is_some() || c_zero_nid.is_some())
            && !tt_zero_tid_pair_clean(scope, p_zero_nid, c_zero_nid))
    {
        return false;
    }
    if c_is_link {
        let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
        crate::webidl::security::csp_report::record_inserted_subresource_meta(scope, global, arg0);
    } else {
        if try_append_child_detached_packed(scope, this, pnid, pbrand, child_obj, cnid, cbrand) {
            rv.set(arg0);
            return true;
        }
        if (p_zero_nid.is_some() || c_zero_nid.is_some())
            && try_append_child_detached_svg_packed(
                scope, this, pnid, pbrand, child_obj, cnid, cbrand,
            )
        {
            rv.set(arg0);
            return true;
        }
    }
    node_append_child_packed(scope, args, this, pnid, pbrand, child_obj, cnid, cbrand, rv);
    true
}

/// Fast path for `Node.prototype.insertBefore(newNode, refNode)` (`cb_tt_head_insert_wrap` tag 2):
/// - Unpacks `(pnid, pbrand)` and `(cnid, cbrand)` once via `dom_node_nid_and_brand_fast`.
/// - Does NOT reject `refNode` when `refNode` is an existing `<script>`/`<iframe>`/`<link>`
///   (only `newNode` is inserted).
/// - Handles `insertBefore(child, null)` directly via `try_append_child_detached_packed` /
///   `try_append_child_detached_svg_packed` / `node_append_child_packed`, eliminating the
///   `call_method(this, "appendChild")` V8 round-trip in Vue 3 (`NewsSite-Nuxt`).
/// - Handles `insertBefore(child, refNode)` in one `DomTree` validation borrow + direct
///   `run_scan_op_native` + `finish_single_insert_native`.
pub(super) fn try_fast_tt_node_insert_before<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> bool {
    let nargs = args.length();
    if !(nargs == 2 || (nargs == 3 && !args.get(2).is_object())) {
        return false;
    }
    let this = args.this();
    let Some((pnid, pbrand)) =
        dom_node_nid_and_brand_fast(this).or_else(|| dom_node_nid_and_brand(scope, this))
    else {
        return false;
    };
    let Some(p_zero_nid) = classify_tt_clean_parent(pnid, pbrand) else {
        return false;
    };
    let arg0 = args.get(0);
    let Ok(child_obj) = Local::<v8::Object>::try_from(arg0) else {
        return false;
    };
    let Some((cnid, cbrand)) =
        dom_node_nid_and_brand_fast(child_obj).or_else(|| dom_node_nid_and_brand(scope, child_obj))
    else {
        return false;
    };
    let Some(c_zero_nid) = classify_tt_clean_child(cnid, cbrand) else {
        return false;
    };

    let ref_arg = args.get(1);
    if nargs == 2 && ref_arg.is_null_or_undefined() {
        if (p_zero_nid.is_some() || c_zero_nid.is_some())
            && !tt_zero_tid_pair_clean(scope, p_zero_nid, c_zero_nid)
        {
            return false;
        }
        if try_append_child_detached_packed(scope, this, pnid, pbrand, child_obj, cnid, cbrand) {
            rv.set(arg0);
            return true;
        }
        if (p_zero_nid.is_some() || c_zero_nid.is_some())
            && try_append_child_detached_svg_packed(
                scope, this, pnid, pbrand, child_obj, cnid, cbrand,
            )
        {
            rv.set(arg0);
            return true;
        }
        if pnid != cnid && (cbrand & DOM_BRAND_FRAGMENT) == 0 {
            let is_anc = (cbrand & DOM_BRAND_ELEMENT) != 0
                && with_fast_dom_tree(scope, |h| {
                    h.0.is_host_including_inclusive_ancestor(
                        diting_dom::NodeId::new(pnid as u32),
                        diting_dom::NodeId::new(cnid as u32),
                    )
                })
                .unwrap_or(true);
            if !is_anc {
                node_append_child_packed(
                    scope, args, this, pnid, pbrand, child_obj, cnid, cbrand, rv,
                );
                return true;
            }
        }
        node_insert_before_direct(scope, args, rv);
        return true;
    }

    let doc_flags_opt = match cached_realm_doc_flags(scope) {
        Some((f @ (0 | 1), _)) => Some(f),
        _ => None,
    };
    if (cbrand & DOM_BRAND_FRAGMENT) == 0
        && pnid != cnid
        && let Some(doc_flags) = doc_flags_opt
        && let Ok(ref_obj) = Local::<v8::Object>::try_from(ref_arg)
        && let Some((rnid, _)) =
            dom_node_nid_and_brand_fast(ref_obj).or_else(|| dom_node_nid_and_brand(scope, ref_obj))
        && rnid >= 0
        && cnid != rnid
    {
        let c_is_elem = (cbrand & DOM_BRAND_ELEMENT) != 0;
        let known_style =
            (pbrand & DOM_BRAND_ELEMENT) != 0 && dom_brand_tag_id(pbrand) == HTML_TAG_STYLE;
        // Single `DomTree` borrow: TT zero-tid safety + ref child check + acyclicity + old parent + leaf check.
        let probe = with_fast_dom_tree(scope, |h| {
            let view = h.0.read_view();
            let mut parent_not_style = !known_style;
            if let Some(pn) = p_zero_nid {
                let (tt_ok, plain) = zero_tid_parent_clean_and_not_style(&view, pn);
                if !tt_ok {
                    return (0u8, -1i32, false);
                }
                if !plain {
                    parent_not_style = false;
                }
            }
            if let Some(cn) = c_zero_nid
                && !zero_tid_child_clean(&view, cn)
            {
                return (0u8, -1i32, false);
            }
            if !parent_not_style || h.parent_node(rnid) != pnid {
                return (1u8, -1i32, false);
            }
            let (is_leaf, plain_leaf) =
                crate::webidl::dom::domcore_elem_fast_api::probe_plain_leaf_child_in_view(
                    &view, cnid, cbrand,
                );
            if c_is_elem
                && !is_leaf
                && h.0.is_host_including_inclusive_ancestor(
                    diting_dom::NodeId::new(pnid as u32),
                    diting_dom::NodeId::new(cnid as u32),
                )
            {
                return (1u8, -1i32, false);
            }
            (2u8, h.parent_node(cnid), plain_leaf)
        });
        match probe {
            Some((0, _, _)) => return false,
            Some((2, old_pid, c_plain_leaf)) => {
                use crate::webidl::dom::domcore_elem_fast_api::{
                    PackedInsertSpec, exec_packed_single_insert,
                };
                let spec = PackedInsertSpec {
                    pnid,
                    cnid,
                    c_is_elem,
                    c_plain_leaf,
                    old_pid,
                    doc_flags,
                    kind: 1,
                    n0: cnid,
                    n1: rnid,
                    is_batch: nargs >= 3 && args.get(2).boolean_value(scope),
                };
                match exec_packed_single_insert(scope, this, child_obj, spec) {
                    None => return true,
                    Some(true) => {
                        rv.set(arg0);
                        return true;
                    }
                    Some(false) => {
                        node_insert_before_direct(scope, args, rv);
                        return true;
                    }
                }
            }
            Some((1, _, _)) => {
                node_insert_before_direct(scope, args, rv);
                return true;
            }
            _ => {}
        }
    }

    if (p_zero_nid.is_some() || c_zero_nid.is_some())
        && !tt_zero_tid_pair_clean(scope, p_zero_nid, c_zero_nid)
    {
        return false;
    }
    node_insert_before_direct(scope, args, rv);
    true
}

#[derive(Clone, Copy)]
enum FastAppendItem<'s> {
    Node(Local<'s, v8::Object>, i32, i32),
    Prim(Local<'s, v8::Value>),
}

/// Append or prepend a single primitive string/number/bool/null/undefined as a
/// brand-new `Text` node directly in Rust (zero `orig.call`, zero V8
/// `createTextNode`, and zero V8 `Text` wrapper allocation when no MO/reactions).
fn try_insert_prim_text_direct(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    pnid: i32,
    pbrand: i32,
    val: Local<'_, v8::Value>,
    is_prepend: bool,
) -> bool {
    if !matches!(cached_realm_doc_flags(scope), Some((0, _))) {
        return false;
    }
    if (pbrand & DOM_BRAND_ELEMENT) != 0 {
        let ptid = dom_brand_tag_id(pbrand);
        if matches!(ptid, HTML_TAG_STYLE | HTML_TAG_SELECT | HTML_TAG_TEMPLATE) {
            return false;
        }
    }
    let Some(sv) = val.to_string(scope) else {
        return true; // exception already pending
    };
    let mut s_buf = [MaybeUninit::<u8>::uninit(); 256];
    let s_cow = sv.to_rust_cow_lossy(scope, &mut s_buf);

    let first_child = if is_prepend {
        let Some(fc) = with_fast_dom_tree(scope, |h| h.first_child(pnid)) else {
            return false;
        };
        fc
    } else {
        -1
    };
    let use_insert_before = is_prepend && first_child >= 0;

    // Fastest path: detached plain parent, append at end (or prepend into empty parent)
    // with zero V8 wrapper minted.
    if !use_insert_before
        && is_plain_parent_for_fast_insert(pbrand)
        && let Some(has_gc) = detached_append_realm_ready(scope)
    {
        let detached_ok = with_dom_core_tree_host_fast(scope, |c, dom, h| {
            let dh = crate::dom_direct::DirectDom(dom);
            if c.has_mo.get() || dh.is_connected(pnid) {
                return false;
            }
            let cnid = dh.create_text_node(&s_cow);
            c.append_child_detached_fast(dom, h, pnid, cnid, false)
        });
        if detached_ok == Some(true) {
            if has_gc {
                drain_pending_gc(scope);
            }
            return true;
        }
    }

    let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
    let sr_arr = sr_slot_arr(scope, global);
    if has_live_range_entries(scope, sr_arr) {
        return false;
    }
    let Some(cnid) = with_dom_tree_fast(scope, |h| h.create_text_node(&s_cow)) else {
        return false;
    };
    let (kind, n0, n1) = if use_insert_before {
        (1, cnid, first_child)
    } else {
        (0, pnid, cnid)
    };
    let Some(Some(payload)) = run_scan_op_native(scope, global, kind, n0, n1, false, None) else {
        return true;
    };
    if payload.has_post_reactions()
        && let Ok(c_obj) = Local::<v8::Object>::try_from(wrap_nid_fast(scope, global, cnid))
    {
        finish_single_insert_native(scope, global, sr_arr, this, c_obj, false, &payload, kind);
    }
    true
}

/// Fast path for `Element.prototype.append` (`is_prepend = false`) and
/// `Element.prototype.prepend` (`is_prepend = true`):
/// - 0 args on a clean packed Element/Fragment: immediate no-op.
/// - 1 clean packed DOM Node arg: direct Rust append (`try_append_child_detached_packed` /
///   `try_append_child_detached_svg_packed` / `node_append_child_packed`) or direct Rust
///   `prepend` before `firstChild` via `run_scan_op_native` + `finish_single_insert_native`.
/// - 1 primitive arg: direct Rust `create_text_node` + attach (zero V8 `createTextNode`
///   and zero V8 wrapper allocation on plain trees).
/// - 2..=64 clean packed DOM Nodes (including SVG `tid == 0`) & primitives: single
///   `DomTree` validation borrow + two-phase direct Rust insertion when `!has_mo`,
///   `!has_live_ranges`, and `foreign_doc_state == 0`, eliminating `orig.call` +
///   throwaway `DocumentFragment` allocations on `Charts-observable-plot` & `NewsSite-Nuxt`.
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
    // fast-path: non-node / <script> / <head> returns false so caller runs tt_head_insert_slow.
    let Some((pnid, pbrand)) =
        dom_node_nid_and_brand_fast(this).or_else(|| dom_node_nid_and_brand(scope, this))
    else {
        return false;
    };
    let Some(p_zero_nid) = classify_tt_clean_parent(pnid, pbrand) else {
        return false;
    };
    let nargs = args.length();
    if nargs == 0 {
        return p_zero_nid.is_none() || tt_zero_tid_pair_clean(scope, p_zero_nid, None);
    }
    if nargs == 1 {
        let arg0 = args.get(0);
        if let Ok(child_obj) = Local::<v8::Object>::try_from(arg0) {
            let Some((cnid, cbrand)) = dom_node_nid_and_brand_fast(child_obj)
                .or_else(|| dom_node_nid_and_brand(scope, child_obj))
            else {
                return false;
            };
            let Some(c_zero_nid) = classify_tt_clean_child(cnid, cbrand) else {
                return false;
            };
            if (p_zero_nid.is_some() || c_zero_nid.is_some())
                && !tt_zero_tid_pair_clean(scope, p_zero_nid, c_zero_nid)
            {
                return false;
            }
            let fc = if is_prepend {
                with_fast_dom_tree(scope, |h| h.first_child(pnid)).unwrap_or(-2)
            } else {
                -1
            };
            if !is_prepend || fc == -1 {
                if try_append_child_detached_packed(
                    scope, this, pnid, pbrand, child_obj, cnid, cbrand,
                ) {
                    return true;
                }
                if (p_zero_nid.is_some() || c_zero_nid.is_some())
                    && try_append_child_detached_svg_packed(
                        scope, this, pnid, pbrand, child_obj, cnid, cbrand,
                    )
                {
                    return true;
                }
                node_append_child_packed(
                    scope, args, this, pnid, pbrand, child_obj, cnid, cbrand, rv,
                );
                rv.set_undefined();
                return true;
            }
            if fc >= 0
                && (cbrand & DOM_BRAND_FRAGMENT) == 0
                && cnid != pnid
                && cnid != fc
                && let Some((doc_flags @ (0 | 1), _)) = cached_realm_doc_flags(scope)
            {
                let c_is_elem = (cbrand & DOM_BRAND_ELEMENT) != 0;
                let known_style =
                    (pbrand & DOM_BRAND_ELEMENT) != 0 && dom_brand_tag_id(pbrand) == HTML_TAG_STYLE;
                let prepend_probe = if known_style {
                    None
                } else {
                    with_fast_dom_tree(scope, |h| {
                        let view = h.0.read_view();
                        if let Some(pn) = p_zero_nid
                            && !zero_tid_parent_clean_and_not_style(&view, pn).1
                        {
                            return (false, -1i32, false);
                        }
                        let (is_leaf, plain_leaf) =
                            crate::webidl::dom::domcore_elem_fast_api::probe_plain_leaf_child_in_view(
                                &view, cnid, cbrand,
                            );
                        if c_is_elem
                            && !is_leaf
                            && h.0.is_host_including_inclusive_ancestor(
                                diting_dom::NodeId::new(pnid as u32),
                                diting_dom::NodeId::new(cnid as u32),
                            )
                        {
                            return (false, -1i32, false);
                        }
                        (true, h.parent_node(cnid), plain_leaf)
                    })
                };
                if let Some((true, old_pid, c_plain_leaf)) = prepend_probe {
                    use crate::webidl::dom::domcore_elem_fast_api::{
                        PackedInsertSpec, exec_packed_single_insert,
                    };
                    let spec = PackedInsertSpec {
                        pnid,
                        cnid,
                        c_is_elem,
                        c_plain_leaf,
                        old_pid,
                        doc_flags,
                        kind: 1,
                        n0: cnid,
                        n1: fc,
                        is_batch: false,
                    };
                    if exec_packed_single_insert(scope, this, child_obj, spec) != Some(false) {
                        return true;
                    }
                }
            }
            return call_orig_append_prepend(scope, args, this, &[arg0]);
        } else if !arg0.is_symbol() {
            let p_plain = if let Some(pn) = p_zero_nid {
                let Some((tt_ok, plain)) = with_fast_dom_tree(scope, |h| {
                    let view = h.0.read_view();
                    zero_tid_parent_clean_and_not_style(&view, pn)
                }) else {
                    return false;
                };
                if !tt_ok {
                    return false;
                }
                plain
            } else {
                true
            };
            if p_plain && try_insert_prim_text_direct(scope, this, pnid, pbrand, arg0, is_prepend) {
                return true;
            }
            return call_orig_append_prepend(scope, args, this, &[arg0]);
        } else {
            return false;
        }
    }

    let n = nargs as usize;
    if n > 4096 {
        return false;
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let mut stack_items = [FastAppendItem::Prim(undef); 16];
    let mut heap_items: Vec<FastAppendItem<'s>> = Vec::new();
    let mut zero_cnids: Vec<i32> = Vec::new();
    let mut any_frag = false;
    let mut any_prim = false;

    if n > 16 {
        heap_items.reserve(n);
    }
    let mut stack_len = 0usize;
    for i in 0..n {
        let a = args.get(i as i32);
        let item = if let Ok(obj) = Local::<v8::Object>::try_from(a) {
            let Some((cnid, cbrand)) =
                dom_node_nid_and_brand_fast(obj).or_else(|| dom_node_nid_and_brand(scope, obj))
            else {
                return false;
            };
            let Some(c_zero_nid) = classify_tt_clean_child(cnid, cbrand) else {
                return false;
            };
            if (cbrand & DOM_BRAND_FRAGMENT) != 0 {
                any_frag = true;
            }
            if let Some(zn) = c_zero_nid {
                zero_cnids.push(zn);
            }
            FastAppendItem::Node(obj, cnid, cbrand)
        } else if !a.is_symbol() {
            any_prim = true;
            FastAppendItem::Prim(a)
        } else {
            return false;
        };
        if n <= 16 {
            stack_items[stack_len] = item;
            stack_len += 1;
        } else {
            heap_items.push(item);
        }
    }
    let items: &[FastAppendItem<'s>] = if n <= 16 {
        &stack_items[..stack_len]
    } else {
        &heap_items
    };

    // Single `DomTree` borrow: validate all zero-tid TT tags, parent plainness,
    // connectivity, `first_child`, acyclicity, and `prepend` uniqueness.
    let known_parent_plain = is_plain_parent_for_fast_insert(pbrand)
        || ((pbrand & DOM_BRAND_ELEMENT) != 0 && dom_brand_tag_id(pbrand) == 0);
    let doc_flags = match cached_realm_doc_flags(scope) {
        Some((f @ (0 | 1), _)) => f,
        _ => 2i8,
    };
    let check_direct =
        !any_frag && known_parent_plain && (doc_flags == 0 || (doc_flags == 1 && !any_prim));
    let parent_live_iframe = check_direct
        && doc_flags == 1
        && crate::dom_wrapper::wrapper_is_in_live_iframe(scope, pnid);

    let probe = with_dom_core_tree_host_fast(scope, |c, dom, _h| {
        let view = dom.read_view();
        let mut parent_plain = known_parent_plain;
        if let Some(pn) = p_zero_nid {
            let (tt_ok, plain) = zero_tid_parent_clean_and_not_style(&view, pn);
            if !tt_ok {
                return (0u8, false, -1i32, false); // TT slow fallback
            }
            parent_plain &= plain;
        }
        for &zn in &zero_cnids {
            if !zero_tid_child_clean(&view, zn) {
                return (0u8, false, -1i32, false); // TT slow fallback
            }
        }
        if !check_direct || !parent_plain || c.has_mo.get() {
            return (1u8, false, -1i32, false); // clean for TT, use orig.call
        }
        let dh = crate::dom_direct::DirectDom(dom);
        let parent_conn = dh.is_connected(pnid);
        let in_live_tree = parent_conn || parent_live_iframe;
        let fc = if is_prepend { dh.first_child(pnid) } else { -1 };
        let use_ib = is_prepend && fc >= 0;
        let p_node_id = diting_dom::NodeId::new(pnid as u32);
        // For connected multi-arg insertion, stay 100% WPT-exact on multi-script
        // pending link/iframe flags by requiring leaf or SVG elements when connected.
        let mut seen_stack = [0i32; 64];
        let mut seen_len = 0usize;
        let mut seen_heap: Vec<i32> = Vec::new();
        let mut any_reparent = false;
        for item in items {
            if let FastAppendItem::Node(_, cnid, cbrand) = *item {
                if cnid == pnid || (use_ib && cnid == fc) {
                    return (1u8, parent_conn, fc, any_reparent);
                }
                if use_ib {
                    if seen_stack[..seen_len].contains(&cnid) || seen_heap.contains(&cnid) {
                        return (1u8, parent_conn, fc, any_reparent);
                    }
                    if seen_len < seen_stack.len() {
                        seen_stack[seen_len] = cnid;
                        seen_len += 1;
                    } else {
                        seen_heap.push(cnid);
                    }
                }
                if dh.parent_node(cnid) >= 0 {
                    any_reparent = true;
                }
                let c_id = diting_dom::NodeId::new(cnid as u32);
                if (cbrand & DOM_BRAND_ELEMENT) != 0 {
                    if dom.is_host_including_inclusive_ancestor(p_node_id, c_id) {
                        return (1u8, parent_conn, fc, any_reparent);
                    }
                    if in_live_tree
                        && (cbrand & DOM_BRAND_SVG) == 0
                        && view.get(c_id).is_some_and(|nd| nd.first_child.is_some())
                    {
                        return (1u8, parent_conn, fc, any_reparent);
                    }
                }
            }
        }
        (2u8, parent_conn, fc, any_reparent)
    });

    match probe {
        Some((0, _, _, _)) | None => return false,
        Some((2, parent_conn, fc, any_reparent)) => {
            let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
            let sr_arr = sr_slot_arr(scope, global);
            let ranges_clear = if any_reparent {
                !has_live_ranges(scope, global)
            } else {
                !has_live_range_entries(scope, sr_arr)
            };
            if ranges_clear {
                let use_ib = is_prepend && fc >= 0;
                let kind = i32::from(use_ib);
                let mut post: Vec<(
                    Local<'s, v8::Object>,
                    bool,
                    crate::layout_host::DomScanPayload,
                )> = Vec::new();
                // Phase 1: link all items in DOM order before firing any reactions.
                for item in items {
                    match *item {
                        FastAppendItem::Node(child_obj, cnid, cbrand) => {
                            if !use_ib && !parent_conn && !parent_live_iframe {
                                if try_append_child_detached_packed(
                                    scope, this, pnid, pbrand, child_obj, cnid, cbrand,
                                ) {
                                    continue;
                                }
                                if ((pbrand | cbrand) & DOM_BRAND_SVG) != 0
                                    && try_append_child_detached_svg_packed(
                                        scope, this, pnid, pbrand, child_obj, cnid, cbrand,
                                    )
                                {
                                    continue;
                                }
                            }
                            if doc_flags != 0
                                && !same_iframe_realm_no_cross_doc(
                                    scope, this, pnid, child_obj, cnid,
                                )
                            {
                                note_cross_doc_move_fast(scope, global, this, child_obj);
                            }
                            let (n0, n1) = if use_ib { (cnid, fc) } else { (pnid, cnid) };
                            let Some(Some(payload)) = run_scan_op_native(
                                scope,
                                global,
                                kind,
                                n0,
                                n1,
                                false,
                                Some((cnid, child_obj)),
                            ) else {
                                return true;
                            };
                            let c_is_elem = (cbrand & DOM_BRAND_ELEMENT) != 0;
                            if doc_flags != 0
                                || payload.conn
                                || payload.has_post_reactions()
                                || c_is_elem
                            {
                                post.push((child_obj, c_is_elem, payload));
                            }
                        }
                        FastAppendItem::Prim(val) => {
                            let Some(sv) = val.to_string(scope) else {
                                return true;
                            };
                            let mut s_buf = [MaybeUninit::<u8>::uninit(); 256];
                            let s_cow = sv.to_rust_cow_lossy(scope, &mut s_buf);
                            let Some(cnid) =
                                with_dom_tree_fast(scope, |h| h.create_text_node(&s_cow))
                            else {
                                return true;
                            };
                            if !use_ib
                                && !parent_conn
                                && let Some(has_gc) = detached_append_realm_ready(scope)
                                && with_dom_core_tree_host_fast(scope, |c, dom, h| {
                                    c.append_child_detached_fast(dom, h, pnid, cnid, false)
                                }) == Some(true)
                            {
                                if has_gc {
                                    drain_pending_gc(scope);
                                }
                                continue;
                            }
                            let (n0, n1) = if use_ib { (cnid, fc) } else { (pnid, cnid) };
                            let Some(Some(payload)) =
                                run_scan_op_native(scope, global, kind, n0, n1, false, None)
                            else {
                                return true;
                            };
                            if payload.has_post_reactions()
                                && let Ok(c_obj) = Local::<v8::Object>::try_from(wrap_nid_fast(
                                    scope, global, cnid,
                                ))
                            {
                                post.push((c_obj, false, payload));
                            }
                        }
                    }
                }
                // Phase 2: post-insert reactions after all siblings are attached.
                for (child_obj, c_is_elem, payload) in &post {
                    finish_single_insert_native(
                        scope, global, sr_arr, this, *child_obj, *c_is_elem, payload, kind,
                    );
                    if doc_flags != 0 || *c_is_elem {
                        sync_node_non_main_doc_for_children(scope, this, &[*child_obj]);
                    }
                }
                return true;
            }
        }
        Some((1, _, _, _)) => {}
        _ => return false,
    }

    // Clean for TT/CSP, but needs full `orig.call` (MO / live ranges / fragment / foreign doc).
    if n <= 8 {
        let mut stack = [undef; 8];
        for (i, slot) in stack.iter_mut().take(n).enumerate() {
            *slot = args.get(i as i32);
        }
        call_orig_append_prepend(scope, args, this, &stack[..n])
    } else {
        let fwd: Vec<Local<v8::Value>> = (0..nargs).map(|i| args.get(i)).collect();
        call_orig_append_prepend(scope, args, this, &fwd)
    }
}

#[inline]
fn call_orig_append_prepend<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'s>,
    this: Local<'s, v8::Object>,
    fwd: &[Local<'s, v8::Value>],
) -> bool {
    if let Some(host_fn) = crate::webidl::core::v8_util::as_fn(args.data()) {
        let _ = host_fn.call(scope, this.into(), fwd);
        return true;
    }
    let packed_slot = args.data().int32_value(scope).unwrap_or(0) & 0xF_FFFF;
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, packed_slot).into();
    let Some(cfg) = crate::webidl::iframe::iframe_fast_apis::read_top_patch_slot(scope, slot_v)
        .and_then(as_arr)
    else {
        return false;
    };
    let Some(orig) = idx_fn(scope, cfg, 0) else {
        return false;
    };
    let _ = orig.call(scope, this.into(), fwd);
    true
}

/// Fast single-node append helper invoked by `FAST_EL_APPEND_1` / `FAST_EL_PREPEND_1`.
pub(crate) fn try_fast_single_append_node(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    child_obj: Local<'_, v8::Object>,
) -> bool {
    // fast-path: non-packed / <script> / <head> / <iframe> / <link> falls back to caller's slow path.
    let (Some((pnid, pbrand)), Some((cnid, cbrand))) = (
        dom_node_nid_and_brand_fast(this),
        dom_node_nid_and_brand_fast(child_obj),
    ) else {
        return false;
    };
    let (Some(p_zero), Some(c_zero)) = (
        classify_tt_clean_parent(pnid, pbrand),
        classify_tt_clean_child(cnid, cbrand),
    ) else {
        return false;
    };
    if (p_zero.is_some() || c_zero.is_some()) && !tt_zero_tid_pair_clean(scope, p_zero, c_zero) {
        return false;
    }
    if try_append_child_detached_packed(scope, this, pnid, pbrand, child_obj, cnid, cbrand) {
        return true;
    }
    if (p_zero.is_some() || c_zero.is_some())
        && try_append_child_detached_svg_packed(scope, this, pnid, pbrand, child_obj, cnid, cbrand)
    {
        return true;
    }
    if (cbrand & DOM_BRAND_FRAGMENT) != 0 || pnid == cnid {
        return false;
    }
    let Some((doc_flags @ (0 | 1), _)) = cached_realm_doc_flags(scope) else {
        return false;
    };
    if (pbrand & DOM_BRAND_ELEMENT) != 0 && dom_brand_tag_id(pbrand) == HTML_TAG_STYLE {
        return false;
    }
    let c_is_elem = (cbrand & DOM_BRAND_ELEMENT) != 0;
    let probe = with_fast_dom_tree(scope, |h| {
        let view = h.0.read_view();
        let (is_leaf, plain_leaf) =
            crate::webidl::dom::domcore_elem_fast_api::probe_plain_leaf_child_in_view(
                &view, cnid, cbrand,
            );
        if c_is_elem
            && !is_leaf
            && h.0.is_host_including_inclusive_ancestor(
                diting_dom::NodeId::new(pnid as u32),
                diting_dom::NodeId::new(cnid as u32),
            )
        {
            return (false, -1i32, false);
        }
        (true, h.parent_node(cnid), plain_leaf)
    });
    let Some((true, old_pid, c_plain_leaf)) = probe else {
        return false;
    };
    use crate::webidl::dom::domcore_elem_fast_api::{PackedInsertSpec, exec_packed_single_insert};
    exec_packed_single_insert(
        scope,
        this,
        child_obj,
        PackedInsertSpec {
            pnid,
            cnid,
            c_is_elem,
            c_plain_leaf,
            old_pid,
            doc_flags,
            kind: 0,
            n0: pnid,
            n1: cnid,
            is_batch: false,
        },
    ) != Some(false)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom_wrapper::{DOM_BRAND_HTML, DOM_TAG_ID_SHIFT};
    use diting_dom::DomTree;
    use diting_runtime::vm::Vm;

    #[test]
    fn tt_brand_classifiers_reject_script_head_iframe_link_and_shadow_root() {
        let pack = |brand: i32, tid: u8| brand | ((tid as i32) << DOM_TAG_ID_SHIFT);
        // Clean HTML div (tid = 1 is a non-special HTML tag)
        assert_eq!(
            classify_tt_clean_parent(10, pack(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, 1)),
            Some(None)
        );
        // `<script>` and `<head>` parents MUST be rejected so TT/CSP slow path runs.
        assert_eq!(
            classify_tt_clean_parent(
                10,
                pack(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, HTML_TAG_SCRIPT)
            ),
            None
        );
        assert_eq!(
            classify_tt_clean_parent(10, pack(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, HTML_TAG_HEAD)),
            None
        );
        // DocumentFragment parent is clean; SVG (tid == 0) returns deferred nid.
        assert_eq!(classify_tt_clean_parent(10, DOM_BRAND_FRAGMENT), Some(None));
        assert_eq!(
            classify_tt_clean_parent(10, DOM_BRAND_ELEMENT | DOM_BRAND_SVG),
            Some(Some(10))
        );

        // Child classifier rejects `<script>`, `<iframe>`, `<link>`, and `ShadowRoot`.
        assert_eq!(
            classify_tt_clean_child(
                11,
                pack(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, HTML_TAG_SCRIPT)
            ),
            None
        );
        assert_eq!(
            classify_tt_clean_child(
                11,
                pack(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, HTML_TAG_IFRAME)
            ),
            None
        );
        assert_eq!(
            classify_tt_clean_child(11, pack(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, HTML_TAG_LINK)),
            None
        );
        assert_eq!(
            classify_tt_clean_child(11, DOM_BRAND_FRAGMENT | DOM_BRAND_SHADOW_ROOT),
            None
        );
        // Text, Comment, DocumentFragment, and SVG (deferred) children are accepted.
        assert_eq!(classify_tt_clean_child(11, DOM_BRAND_TEXT), Some(None));
        assert_eq!(classify_tt_clean_child(11, DOM_BRAND_COMMENT), Some(None));
        assert_eq!(classify_tt_clean_child(11, DOM_BRAND_FRAGMENT), Some(None));
        assert_eq!(
            classify_tt_clean_child(11, DOM_BRAND_ELEMENT | DOM_BRAND_SVG),
            Some(Some(11))
        );
    }

    #[test]
    fn tt_zero_tid_pair_clean_allows_svg_and_blocks_script_head_iframe_link() {
        let mut vm = Vm::new();
        let _realm = crate::attach_realm_state(&mut vm);
        let dom = DomTree::new();
        let dh = crate::dom_direct::DirectDom(&dom);
        let svg_ns = "http://www.w3.org/2000/svg";
        let svg_id = dh.create_element("svg", svg_ns);
        let g_id = dh.create_element("g", svg_ns);
        let svg_script_id = dh.create_element("script", svg_ns);
        let svg_style_id = dh.create_element("style", svg_ns);
        let head_id = dh.create_element("head", svg_ns);
        let iframe_id = dh.create_element("iframe", svg_ns);
        let link_id = dh.create_element("link", svg_ns);
        crate::set_dom_tree(&mut vm, Some(dom));

        vm.with_scope(|scope| {
            crate::dom_wrapper::sync_isolate_fast_ptrs(scope);
            assert!(tt_zero_tid_pair_clean(scope, Some(svg_id), Some(g_id)));
            assert!(!tt_zero_tid_pair_clean(
                scope,
                Some(svg_script_id),
                Some(g_id)
            ));
            assert!(!tt_zero_tid_pair_clean(scope, Some(head_id), Some(g_id)));
            assert!(!tt_zero_tid_pair_clean(
                scope,
                Some(svg_id),
                Some(svg_script_id)
            ));
            assert!(!tt_zero_tid_pair_clean(
                scope,
                Some(svg_id),
                Some(iframe_id)
            ));
            assert!(!tt_zero_tid_pair_clean(scope, Some(svg_id), Some(link_id)));

            let style_res = with_fast_dom_tree(scope, |h| {
                let rv = h.0.read_view();
                (
                    zero_tid_parent_clean_and_not_style(&rv, svg_id),
                    zero_tid_parent_clean_and_not_style(&rv, svg_style_id),
                    zero_tid_parent_clean_and_not_style(&rv, svg_script_id),
                )
            })
            .unwrap();
            assert_eq!(style_res, ((true, true), (true, false), (false, false)));
        });
    }

    #[test]
    fn tt_slow_filters_skip_plain_nodes_and_flag_special_tags() {
        use crate::dom_wrapper::{DOM_BRAND_HTML, DOM_TAG_ID_SHIFT, write_dom_fields_unchecked};

        let mut vm = Vm::new();
        let _realm = crate::attach_realm_state(&mut vm);
        vm.with_scope(|scope| {
            fn make_node<'s>(
                sc: &mut v8::PinScope<'s, '_>,
                nid: i32,
                brand: i32,
            ) -> Local<'s, v8::Object> {
                let ot = v8::ObjectTemplate::new(sc);
                ot.set_internal_field_count(2);
                let obj = ot.new_instance(sc).unwrap();
                write_dom_fields_unchecked(sc, obj, nid, brand);
                obj
            }
            let pack = |brand: i32, tid: u8| brand | ((tid as i32) << DOM_TAG_ID_SHIFT);

            let div = make_node(scope, 1, pack(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, 1));
            let text = make_node(scope, 2, DOM_BRAND_TEXT);
            let frag = make_node(scope, 3, DOM_BRAND_FRAGMENT);
            let head = make_node(
                scope,
                4,
                pack(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, HTML_TAG_HEAD),
            );
            let script = make_node(
                scope,
                5,
                pack(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, HTML_TAG_SCRIPT),
            );
            let iframe = make_node(
                scope,
                6,
                pack(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, HTML_TAG_IFRAME),
            );
            let link = make_node(
                scope,
                7,
                pack(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, HTML_TAG_LINK),
            );
            let form = make_node(
                scope,
                8,
                pack(DOM_BRAND_ELEMENT | DOM_BRAND_HTML, HTML_TAG_FORM),
            );

            // Plain elements, Text, DocumentFragment, and Form never trigger subresource or head checks.
            assert!(!tt_slow_item_may_be_subresource(scope, div));
            assert!(!tt_slow_item_may_be_subresource(scope, text));
            assert!(!tt_slow_item_may_be_subresource(scope, frag));
            assert!(!tt_slow_item_may_be_subresource(scope, form));
            assert!(!tt_slow_parent_may_be_head(scope, div));
            assert!(!tt_slow_parent_may_be_head(scope, frag));
            assert!(!tt_slow_parent_may_be_head(scope, form));

            // Subresource elements and <head> are accurately preserved.
            assert!(tt_slow_item_may_be_subresource(scope, script));
            assert!(tt_slow_item_may_be_subresource(scope, iframe));
            assert!(tt_slow_item_may_be_subresource(scope, link));
            assert!(tt_slow_parent_may_be_head(scope, head));

            // Platform-proxied <form> unwraps via dom_node_nid_and_brand and stays clean.
            let handler = v8::Object::new(scope);
            let form_proxy =
                crate::webidl::core::dispatch::new_platform_proxy(scope, form, handler).unwrap();
            assert!(!tt_slow_item_may_be_subresource(scope, form_proxy.into()));
            assert!(!tt_slow_parent_may_be_head(scope, form_proxy.into()));
        });
    }
}
