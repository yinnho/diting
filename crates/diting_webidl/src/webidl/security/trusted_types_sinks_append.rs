//! Fused single-borrow `Node.prototype.appendChild` fast path, zero-`priv_get`
//! `sr_slot_arr` / live-range cache, and same-iframe `ownerDocument` elision
//! split out of `trusted_types_sinks_fast.rs`.

use std::rc::Rc;

use v8::Local;

use super::{
    classify_tt_clean_parent, is_plain_html_detached_child_tag, is_plain_parent_for_fast_insert,
    tt_zero_tid_pair_clean, zero_tid_child_clean, zero_tid_parent_clean_and_not_style,
};
use crate::dom_wrapper::{
    DOM_BRAND_COMMENT, DOM_BRAND_ELEMENT, DOM_BRAND_FRAGMENT, DOM_BRAND_SHADOW_ROOT, DOM_BRAND_SVG,
    DOM_BRAND_TEXT, HTML_TAG_IFRAME, HTML_TAG_LINK, HTML_TAG_SCRIPT, HTML_TAG_STYLE,
    cached_realm_doc_flags, detached_append_realm_ready, dom_brand_tag_id, dom_node_nid_and_brand,
    dom_node_nid_and_brand_fast, drain_pending_gc, fast_ptrs_from_iso, iframe_fast_doc_for_rid,
    with_fast_realm,
};
use crate::webidl::core::v8_util::{PRIV_OWNER_DOC, as_map, owner_doc_get, priv_key_bytes};
use crate::webidl::dom::dom_tokens_life::{
    run_scan_op_native, try_append_child_detached_packed, with_dom_core_tree_host_fast,
};
use crate::webidl::dom::domcore_elem_fast_api::{
    finish_single_insert_fast_or_slow, probe_plain_leaf_child_in_view,
};
use crate::webidl::dom::domcore_node::sr_slot_arr;
use crate::webidl::dom::domcore_node_tree::node_append_child_packed;
use crate::webidl::dom::domcore_scan::{needs_pre_remove_for_child_fast, note_cross_doc_move_fast};

/// Context-embedder slot caching `top_global`'s immutable
/// `diting#s:native_sr_slot` array and slot-6 `live_ranges` `v8::Map` as a
/// 2-element `v8::Array` traced directly by V8 GC (zero `v8::Weak`, zero
/// `LookupIterator` on every `appendChild` / `insertBefore` / `append`).
const CTX_EMBEDDER_SLOT_SR_PAIR: i32 = 2;

struct TtSrSlotMarker;

#[inline]
pub(super) fn cached_sr_and_ranges<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> (Option<Local<'s, v8::Array>>, Option<Local<'s, v8::Map>>) {
    let cur = scope.get_current_context();
    let ctx_opt = if cur.global(scope).strict_equals(global.into()) {
        Some(cur)
    } else {
        global
            .get_creation_context(scope)
            .filter(|c| c.global(scope).strict_equals(global.into()))
    };
    if let Some(ctx) = ctx_opt
        && ctx.get_slot::<TtSrSlotMarker>().is_some()
        && let Some(pair) = ctx
            .get_embedder_data(scope, CTX_EMBEDDER_SLOT_SR_PAIR)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let arr = pair
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok());
        let map = pair.get_index(scope, 1).and_then(as_map);
        if arr.is_some() {
            return (arr, map);
        }
    }
    let sr_arr = sr_slot_arr(scope, global);
    let ranges = sr_arr
        .and_then(|arr| arr.get_index(scope, 6))
        .and_then(as_map);
    if fast_ptrs_from_iso(scope).is_some()
        && let Some(ctx) = ctx_opt
        && let Some(arr) = sr_arr
        && let Some(map) = ranges
    {
        if ctx == cur {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, arr.into());
            pair.set_index(scope, 1, map.into());
            ctx.set_embedder_data(CTX_EMBEDDER_SLOT_SR_PAIR, pair.into());
        } else {
            let cs = &mut v8::ContextScope::new(scope, ctx);
            let pair = v8::Array::new(cs, 2);
            pair.set_index(cs, 0, arr.into());
            pair.set_index(cs, 1, map.into());
            ctx.set_embedder_data(CTX_EMBEDDER_SLOT_SR_PAIR, pair.into());
        }
        ctx.set_slot(Rc::new(TtSrSlotMarker));
    }
    (sr_arr, ranges)
}

#[inline]
pub(super) fn same_owner_doc_pair_fast(
    scope: &mut v8::PinScope<'_, '_>,
    a: Local<'_, v8::Object>,
    b: Local<'_, v8::Object>,
) -> bool {
    if !a.is_proxy() && !b.is_proxy() {
        let pk = priv_key_bytes(scope, PRIV_OWNER_DOC);
        let oa = a.get_private(scope, pk).filter(|v| !v.is_undefined());
        let ob = b.get_private(scope, pk).filter(|v| !v.is_undefined());
        return match (oa, ob) {
            (None, None) => true,
            (Some(va), Some(vb)) => va.strict_equals(vb),
            _ => false,
        };
    }
    match (
        owner_doc_get(scope, a.into()),
        owner_doc_get(scope, b.into()),
    ) {
        (None, None) => true,
        (Some(va), Some(vb)) => va.strict_equals(vb),
        _ => false,
    }
}

#[inline]
fn node_rid_in_borrow(
    tbl: &crate::dom_wrapper::DomWrapperTable,
    view: &diting_dom::DomReadView<'_>,
    nid: i32,
    root_id: diting_dom::NodeId,
) -> u32 {
    let ov = tbl.node_creation_realm_override(nid);
    if ov != 0 {
        return ov;
    }
    view.effective_node_realm_with_root(diting_dom::NodeId::new(nid as u32), root_id)
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn same_iframe_doc_fast_check(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    child: Local<'_, v8::Object>,
    p_rid: u32,
    c_rid: u32,
    p_iframe_rid: Option<u32>,
    c_iframe_rid: Option<u32>,
    same_root: bool,
    has_templates: bool,
    c_is_doc_root: bool,
) -> bool {
    if same_root && !c_is_doc_root {
        return true;
    }
    if p_rid == 0 || p_rid != c_rid {
        return false;
    }
    if p_iframe_rid == Some(p_rid) && c_iframe_rid == Some(p_rid) && !c_is_doc_root {
        return true;
    }
    if !this.is_proxy() && !child.is_proxy() {
        let pk = priv_key_bytes(scope, PRIV_OWNER_DOC);
        // When `this` is connected to iframe `p_rid`'s live document root, its
        // `ownerDocument` is provably `iframe_fast_doc_for_rid(scope, p_rid)` —
        // skip `this.get_private(PRIV_OWNER_DOC)` completely.
        if p_iframe_rid == Some(p_rid) {
            let ob = child.get_private(scope, pk).filter(|v| !v.is_undefined());
            return match ob {
                None => !c_is_doc_root && (c_iframe_rid == Some(p_rid) || !has_templates),
                Some(vb) => {
                    iframe_fast_doc_for_rid(scope, p_rid).is_some_and(|d| d.strict_equals(vb))
                }
            };
        }
        // Symmetrically, when `child` is connected to iframe `p_rid`'s live root,
        // skip `child.get_private(PRIV_OWNER_DOC)` and check only `this`.
        if c_iframe_rid == Some(p_rid) && !c_is_doc_root {
            let oa = this.get_private(scope, pk).filter(|v| !v.is_undefined());
            return match oa {
                None => !has_templates,
                Some(va) => {
                    iframe_fast_doc_for_rid(scope, p_rid).is_some_and(|d| d.strict_equals(va))
                }
            };
        }
        let oa = this.get_private(scope, pk).filter(|v| !v.is_undefined());
        let ob = child.get_private(scope, pk).filter(|v| !v.is_undefined());
        return match (oa, ob) {
            (None, None) => !has_templates,
            (Some(va), Some(vb)) => va.strict_equals(vb),
            (None, Some(vb)) => {
                !has_templates
                    && iframe_fast_doc_for_rid(scope, p_rid).is_some_and(|d| d.strict_equals(vb))
            }
            (Some(va), None) => {
                !has_templates
                    && !c_is_doc_root
                    && iframe_fast_doc_for_rid(scope, p_rid).is_some_and(|d| d.strict_equals(va))
            }
        };
    }
    same_owner_doc_pair_fast(scope, this, child)
}

#[inline]
pub(crate) fn same_iframe_realm_no_cross_doc(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    pnid: i32,
    child: Local<'_, v8::Object>,
    cnid: i32,
) -> bool {
    if pnid < 0 || cnid < 0 {
        return false;
    }
    let Some((p_rid, c_rid, p_iframe_rid, c_iframe_rid, same_root, has_templates, c_is_doc_root)) =
        with_fast_realm(scope, |st| {
            let tbl = st.dom_wrappers.borrow();
            let dom_g = st.dom_tree.borrow();
            let dom = dom_g.as_ref()?;
            let view = dom.read_view();
            let pid = diting_dom::NodeId::new(pnid as u32);
            let cid = diting_dom::NodeId::new(cnid as u32);
            let rp = view.root_of_fast(pid);
            let rc = view.root_of_fast(cid);
            let c_is_doc_root = tbl.is_doc_root_nid(cnid);
            if rp == rc && !c_is_doc_root {
                return Some((0, 0, None, None, true, false, false));
            }
            let p_rid = node_rid_in_borrow(&tbl, &view, pnid, rp);
            let c_rid = node_rid_in_borrow(&tbl, &view, cnid, rc);
            if p_rid == 0 || p_rid != c_rid {
                return Some((0, 0, None, None, false, true, false));
            }
            let p_if = tbl.iframe_root_realm_cached(rp.raw() as i32);
            let c_if = tbl.iframe_root_realm_cached(rc.raw() as i32);
            Some((
                p_rid,
                c_rid,
                p_if,
                c_if,
                false,
                view.has_template_hosts(),
                c_is_doc_root,
            ))
        })
        .flatten()
    else {
        return false;
    };
    same_iframe_doc_fast_check(
        scope,
        this,
        child,
        p_rid,
        c_rid,
        p_iframe_rid,
        c_iframe_rid,
        same_root,
        has_templates,
        c_is_doc_root,
    )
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
        if !same_owner_doc_pair_fast(scope, this, child) {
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

enum FusedAppendProbe {
    TtSlow,
    DoneDetached(bool),
    DetachedIframe {
        has_gc: bool,
        p_rid: u32,
        c_rid: u32,
        same_root: bool,
        has_templates: bool,
    },
    ConnectedFast {
        old_pid: i32,
        c_plain_leaf: bool,
        p_rid: u32,
        c_rid: u32,
        p_iframe_rid: Option<u32>,
        c_iframe_rid: Option<u32>,
        same_root: bool,
        has_templates: bool,
        c_is_doc_root: bool,
    },
    FallbackPacked,
}

/// Fast path for `Node.prototype.appendChild(child)`: handles packed nodes,
/// platform proxies (`<form>`, `<select>`), and `<link>` inserted into a clean
/// non-`<head>`/`<script>` parent without bouncing through `tt_head_insert_slow`.
///
/// Fuses zero-tid TT safety, detached HTML/SVG append, iframe-root detection,
/// acyclicity, leaf classification, and creation-realm lookup into ONE
/// `with_fast_realm` borrow, and caches `sr_slot_arr` + `live_ranges` per isolate.
pub(in super::super) fn try_fast_tt_node_append_child<'s>(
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
    if !clean_child {
        return false;
    }

    // Fused single-borrow path for non-`<link>`, non-`DocumentFragment` packed appends
    // in main-doc (`doc_flags == 0`) and live-iframe (`doc_flags == 1`) realms.
    if !c_is_link
        && pnid != cnid
        && (cbrand & DOM_BRAND_FRAGMENT) == 0
        && let Some((doc_flags @ (0 | 1), _)) = cached_realm_doc_flags(scope)
    {
        let c_is_elem = (cbrand & DOM_BRAND_ELEMENT) != 0;
        let c_is_svg = (cbrand & DOM_BRAND_SVG) != 0;
        let p_known_style =
            (pbrand & DOM_BRAND_ELEMENT) != 0 && dom_brand_tag_id(pbrand) == HTML_TAG_STYLE;
        let p_detached_brand_ok = is_plain_parent_for_fast_insert(pbrand);
        let c_detached_brand_ok = if c_is_svg {
            true
        } else if c_is_elem {
            is_plain_html_detached_child_tag(dom_brand_tag_id(cbrand))
        } else {
            (cbrand & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT)) != 0
        };

        let probe = with_fast_realm(scope, |st| {
            let dom_g = st.dom_tree.borrow();
            let Some(dom) = dom_g.as_ref() else {
                return FusedAppendProbe::FallbackPacked;
            };
            let core_g = st.dom_core.borrow();
            let tbl = st.dom_wrappers.borrow();
            let view = dom.read_view();

            let mut parent_plain = !p_known_style;
            if let Some(pn) = p_zero_nid {
                let (tt_ok, plain) = zero_tid_parent_clean_and_not_style(&view, pn);
                if !tt_ok {
                    return FusedAppendProbe::TtSlow;
                }
                if !plain {
                    parent_plain = false;
                }
            }
            if let Some(cn) = c_zero_nid
                && !zero_tid_child_clean(&view, cn)
            {
                return FusedAppendProbe::TtSlow;
            }

            let pid = diting_dom::NodeId::new(pnid as u32);
            let cid = diting_dom::NodeId::new(cnid as u32);
            let rp = view.root_of_fast(pid);
            let rc = view.root_of_fast(cid);
            let doc_id = view.document();
            let has_mo = core_g.has_mo.get()
                && (crate::dom_core::mo::mo_may_watch_node(
                    &core_g,
                    &view,
                    pid,
                    crate::dom_core::mo::MoKindMask::ChildList,
                ) || view.get(cid).and_then(|n| n.parent).is_some_and(|op| {
                    crate::dom_core::mo::mo_may_watch_node(
                        &core_g,
                        &view,
                        op,
                        crate::dom_core::mo::MoKindMask::ChildList,
                    )
                }));
            let c_is_doc_root = tbl.is_doc_root_nid(cnid);
            let has_templates = view.has_template_hosts();

            // 1. Detached HTML/SVG fast path (zero wasted checks when parent is connected).
            if !has_mo
                && !c_is_doc_root
                && rp != doc_id
                && rc != doc_id
                && p_detached_brand_ok
                && parent_plain
                && c_detached_brand_ok
            {
                let c_svg_style = c_is_svg
                    && view.get(cid).is_some_and(|n| {
                        matches!(
                            &n.data,
                            diting_dom::NodeData::Element { name, .. }
                                if name.local.as_str().eq_ignore_ascii_case("style")
                        )
                    });
                let p_in_iframe = doc_flags == 1 && tbl.is_iframe_root(rp.raw() as i32);
                let c_in_iframe = doc_flags == 1 && tbl.is_iframe_root(rc.raw() as i32);
                if !c_svg_style && !p_in_iframe && !c_in_iframe {
                    if doc_flags == 0 {
                        let has_gc = tbl.has_pending_gc_auto();
                        drop(view);
                        let host_g = st.layout_host.borrow();
                        if core_g.append_child_detached_fast(
                            dom,
                            host_g.as_deref(),
                            pnid,
                            cnid,
                            false,
                        ) {
                            return FusedAppendProbe::DoneDetached(has_gc);
                        }
                        // Fall through to connected/reparenting probe if child had an old parent.
                        let view2 = dom.read_view();
                        let (is_leaf, plain_leaf) =
                            probe_plain_leaf_child_in_view(&view2, cnid, cbrand);
                        let old_pid = view2
                            .get(cid)
                            .and_then(|n| n.parent)
                            .map_or(-1, |p| p.raw() as i32);
                        let can_anc = !is_leaf
                            || has_templates
                            || (view2.has_shadow_roots() && view2.shadow_root(cid).is_some());
                        drop(view2);
                        if c_is_elem
                            && can_anc
                            && dom.is_host_including_inclusive_ancestor(pid, cid)
                        {
                            return FusedAppendProbe::FallbackPacked;
                        }
                        return FusedAppendProbe::ConnectedFast {
                            old_pid,
                            c_plain_leaf: plain_leaf,
                            p_rid: 0,
                            c_rid: 0,
                            p_iframe_rid: None,
                            c_iframe_rid: None,
                            same_root: rp == rc,
                            has_templates,
                            c_is_doc_root: false,
                        };
                    }
                    let has_gc = tbl.has_pending_gc();
                    let p_rid = node_rid_in_borrow(&tbl, &view, pnid, rp);
                    let c_rid = node_rid_in_borrow(&tbl, &view, cnid, rc);
                    return FusedAppendProbe::DetachedIframe {
                        has_gc,
                        p_rid,
                        c_rid,
                        same_root: rp == rc,
                        has_templates,
                    };
                }
            }

            if !parent_plain {
                return FusedAppendProbe::FallbackPacked;
            }

            // 2. Connected / iframe / ShadowRoot / reparenting fast path.
            let (is_leaf, plain_leaf) = probe_plain_leaf_child_in_view(&view, cnid, cbrand);
            let old_pid = view
                .get(cid)
                .and_then(|n| n.parent)
                .map_or(-1, |p| p.raw() as i32);
            let can_anc = !is_leaf
                || has_templates
                || (view.has_shadow_roots() && view.shadow_root(cid).is_some());
            let same_root = rp == rc;
            let (p_rid, c_rid, p_iframe_rid, c_iframe_rid) = if doc_flags == 1 && !same_root {
                (
                    node_rid_in_borrow(&tbl, &view, pnid, rp),
                    node_rid_in_borrow(&tbl, &view, cnid, rc),
                    tbl.iframe_root_realm_cached(rp.raw() as i32),
                    tbl.iframe_root_realm_cached(rc.raw() as i32),
                )
            } else {
                (0, 0, None, None)
            };
            drop(view);
            if c_is_elem && can_anc && dom.is_host_including_inclusive_ancestor(pid, cid) {
                return FusedAppendProbe::FallbackPacked;
            }
            FusedAppendProbe::ConnectedFast {
                old_pid,
                c_plain_leaf: plain_leaf,
                p_rid,
                c_rid,
                p_iframe_rid,
                c_iframe_rid,
                same_root,
                has_templates,
                c_is_doc_root,
            }
        });

        match probe {
            Some(FusedAppendProbe::TtSlow) => return false,
            Some(FusedAppendProbe::DoneDetached(has_gc)) => {
                if has_gc {
                    drain_pending_gc(scope);
                }
                rv.set(arg0);
                return true;
            }
            Some(FusedAppendProbe::DetachedIframe {
                has_gc,
                p_rid,
                c_rid,
                same_root,
                has_templates,
            }) => {
                let same_doc = if same_root {
                    true
                } else if p_rid != 0 && p_rid == c_rid {
                    same_iframe_doc_fast_check(
                        scope,
                        this,
                        child_obj,
                        p_rid,
                        c_rid,
                        None,
                        None,
                        false,
                        has_templates,
                        false,
                    )
                } else {
                    same_owner_doc_pair_fast(scope, this, child_obj)
                };
                if same_doc
                    && with_dom_core_tree_host_fast(scope, |c, dom, h| {
                        c.append_child_detached_fast(dom, h, pnid, cnid, false)
                    }) == Some(true)
                {
                    if has_gc {
                        drain_pending_gc(scope);
                    }
                    rv.set(arg0);
                    return true;
                }
                node_append_child_packed(
                    scope, args, this, pnid, pbrand, child_obj, cnid, cbrand, rv,
                );
                return true;
            }
            Some(FusedAppendProbe::ConnectedFast {
                old_pid,
                c_plain_leaf,
                p_rid,
                c_rid,
                p_iframe_rid,
                c_iframe_rid,
                same_root,
                has_templates,
                c_is_doc_root,
            }) => {
                let global = crate::webidl::iframe::iframe_fast_apis::top_global_of(scope);
                let (sr_arr, ranges_map) = cached_sr_and_ranges(scope, global);
                let ranges_clear = if old_pid < 0 {
                    !ranges_map.is_some_and(|m| m.size() > 0)
                } else {
                    !needs_pre_remove_for_child_fast(scope, global, sr_arr, cnid)
                };
                if !ranges_clear {
                    node_append_child_packed(
                        scope, args, this, pnid, pbrand, child_obj, cnid, cbrand, rv,
                    );
                    return true;
                }
                if doc_flags == 1
                    && !same_iframe_doc_fast_check(
                        scope,
                        this,
                        child_obj,
                        p_rid,
                        c_rid,
                        p_iframe_rid,
                        c_iframe_rid,
                        same_root,
                        has_templates,
                        c_is_doc_root,
                    )
                {
                    note_cross_doc_move_fast(scope, global, this, child_obj);
                }
                let is_batch = nargs >= 2 && args.get(1).boolean_value(scope);
                let Some(Some(payload)) = run_scan_op_native(
                    scope,
                    global,
                    0,
                    pnid,
                    cnid,
                    is_batch,
                    Some((cnid, child_obj)),
                ) else {
                    return true;
                };
                finish_single_insert_fast_or_slow(
                    scope,
                    global,
                    sr_arr,
                    this,
                    child_obj,
                    cnid,
                    cbrand,
                    c_is_elem,
                    c_plain_leaf,
                    &payload,
                    0,
                );
                rv.set(arg0);
                return true;
            }
            Some(FusedAppendProbe::FallbackPacked) | None => {
                node_append_child_packed(
                    scope, args, this, pnid, pbrand, child_obj, cnid, cbrand, rv,
                );
                return true;
            }
        }
    }

    if (p_zero_nid.is_some() || c_zero_nid.is_some())
        && !tt_zero_tid_pair_clean(scope, p_zero_nid, c_zero_nid)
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

/// Zero-`CallbackScope` fast path for `Node.prototype.textContent = val` shared
/// by both V8 Fast API (`FAST_TT_NODE_TEXT_CONTENT_SET`) and the megamorphic
/// zero-TLS callback (`cb_tt_node_text_content_set`).
///
/// Returns `Some(needs_live_demote)` when mutation succeeded (`detached_out`
/// holds any detached Text node IDs), or `None` to fall back to the slow path.
#[inline]
pub(crate) fn try_fast_tt_node_text_content_set_iso(
    isolate: &v8::Isolate,
    recv: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    check_tc_install: bool,
    detached_out: &mut Vec<i32>,
) -> Option<bool> {
    // fast-path: non-element / script / style / textarea / non-ASCII falls back to caller's slow path.
    let (nid, brand) = dom_node_nid_and_brand_fast(recv)?;
    if (brand & DOM_BRAND_ELEMENT) == 0 || nid < 0 {
        return None;
    }
    let tid = dom_brand_tag_id(brand);
    if tid == HTML_TAG_SCRIPT
        || tid == HTML_TAG_STYLE
        || tid == crate::dom_wrapper::HTML_TAG_TEXTAREA
    {
        return None;
    }
    let mut small = [0u8; 256];
    let mut med = [0u8; 2048];
    let mut ibuf = [0u8; 16];
    let text_str: &str = if val.is_null_or_undefined() {
        ""
    } else if let Ok(s) = Local::<v8::String>::try_from(val) {
        let len = s.length();
        if len == 0 {
            ""
        } else if !s.is_onebyte() {
            return None;
        } else if len <= small.len() {
            crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut small)?
        } else if len <= med.len() {
            crate::dom_wrapper::v8_str_ascii_fast(isolate, s, &mut med)?
        } else {
            return None;
        }
    } else if let Ok(iv) = Local::<v8::Int32>::try_from(val) {
        crate::dom_core::mutate::fmt_i32_ascii(iv.value(), &mut ibuf)
    } else {
        return None;
    };

    let run = |c: &crate::dom_core::DomCore,
               dom: &diting_dom::DomTree,
               h: Option<&dyn crate::layout_host::LayoutStyleHost>,
               is_live: &dyn Fn(i32) -> bool,
               detached_out: &mut Vec<i32>|
     -> bool {
        if tid == 0
            && dom.with_node(diting_dom::NodeId::new(nid as u32), |n| {
                matches!(
                    &n.data,
                    diting_dom::NodeData::Element { name, .. }
                        if !name.local.as_str().eq_ignore_ascii_case("script")
                            && !name.local.as_str().eq_ignore_ascii_case("style")
                            && !name.local.as_str().eq_ignore_ascii_case("textarea")
                )
            }) != Some(true)
        {
            return false;
        }
        crate::webidl::dom::domcore_node::try_set_element_text_or_noop(
            c,
            dom,
            h,
            nid,
            tid,
            text_str,
            is_live,
            true,
            detached_out,
        )
        .0
    };

    if let Some(fp) = fast_ptrs_from_iso(isolate)
        && !fp.realm_state.get().is_null()
    {
        // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
        let st = unsafe { &*fp.realm_state.get() };
        let dom_g = st.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        let core_g = st.dom_core.borrow();
        let wrappers_g = st.dom_wrappers.borrow();
        if check_tc_install && wrappers_g.has_iframe_roots() {
            let rid = {
                let ov = wrappers_g.node_creation_realm_override(nid);
                if ov != 0 {
                    ov
                } else {
                    dom.read_view()
                        .effective_node_realm(diting_dom::NodeId::new(nid as u32))
                }
            };
            if rid != 0 && (rid >= 64 || (core_g.tc_fast_installed_mask.get() & (1u64 << rid)) == 0)
            {
                return None;
            }
        }
        let host_g = st.layout_host.borrow();
        let ok = run(
            core_g.as_ref(),
            dom,
            host_g.as_deref(),
            &|cid| wrappers_g.is_live_ref(cid),
            detached_out,
        );
        if !ok {
            return None;
        }
        let any_live =
            !detached_out.is_empty() && detached_out.iter().any(|&cid| wrappers_g.is_live_ref(cid));
        return Some(any_live);
    }
    if check_tc_install {
        return None;
    }
    let addr = diting_runtime::isolate_identity(isolate);
    let ok = crate::dom_core::with_dom_core_tree_host_by_addr(addr, |c, dom, h| {
        run(
            c,
            dom,
            h,
            &|cid| crate::dom_wrapper::wrapper_is_live_by_addr(addr, cid),
            detached_out,
        )
    })?;
    if !ok {
        return None;
    }
    let any_live = !detached_out.is_empty()
        && detached_out
            .iter()
            .any(|&cid| crate::dom_wrapper::wrapper_is_live_by_addr(addr, cid));
    Some(any_live)
}

/// Zero-`CallbackScope` fast path for detached main-doc (`foreign_doc_state == 0`)
/// plain HTML/SVG `appendChild` / `insertBefore(child, null)` / `append(child)`.
#[inline]
pub(crate) fn try_fast_tt_detached_append_zero_tls(
    isolate: &v8::Isolate,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
    set_rv: bool,
) -> bool {
    let fp = match fast_ptrs_from_iso(isolate) {
        Some(fp) if fp.foreign_doc_state.get() == 0 && !fp.realm_state.get().is_null() => fp,
        _ => return false,
    };
    let this = args.this();
    let arg0 = args.get(0);
    let Ok(child_obj) = Local::<v8::Object>::try_from(arg0) else {
        return false;
    };
    // fast-path: non-packed / proxy / special tags return false so caller runs CallbackScope path.
    let (Some((pnid, pbrand)), Some((cnid, cbrand))) = (
        dom_node_nid_and_brand_fast(this),
        dom_node_nid_and_brand_fast(child_obj),
    ) else {
        return false;
    };
    if pnid < 0
        || cnid < 0
        || pnid == cnid
        || (cbrand & (DOM_BRAND_SHADOW_ROOT | DOM_BRAND_FRAGMENT)) != 0
        || !is_plain_parent_for_fast_insert(pbrand)
    {
        return false;
    }
    let Some(p_zero) = classify_tt_clean_parent(pnid, pbrand) else {
        return false;
    };
    let c_is_svg = (cbrand & DOM_BRAND_SVG) != 0;
    let c_is_elem = (cbrand & DOM_BRAND_ELEMENT) != 0;
    let c_ok = if c_is_svg {
        true
    } else if c_is_elem {
        is_plain_html_detached_child_tag(dom_brand_tag_id(cbrand))
    } else {
        (cbrand & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT)) != 0
    };
    if !c_ok {
        return false;
    }
    // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
    let st = unsafe { &*fp.realm_state.get() };
    let tbl = st.dom_wrappers.borrow();
    if tbl.has_pending_gc_auto() || tbl.is_doc_root_nid(cnid) {
        return false;
    }
    drop(tbl);
    let dom_g = st.dom_tree.borrow();
    let Some(dom) = dom_g.as_ref() else {
        return false;
    };
    let core_g = st.dom_core.borrow();
    let pid = diting_dom::NodeId::new(pnid as u32);
    let cid = diting_dom::NodeId::new(cnid as u32);
    {
        let view = dom.read_view();
        if let Some(pn) = p_zero {
            let (tt_ok, plain) = zero_tid_parent_clean_and_not_style(&view, pn);
            if !tt_ok || !plain {
                return false;
            }
        }
        if c_is_svg {
            let clean = zero_tid_child_clean(&view, cnid)
                && !view.get(cid).is_some_and(|n| {
                    matches!(
                        &n.data,
                        diting_dom::NodeData::Element { name, .. }
                            if name.local.as_str().eq_ignore_ascii_case("style")
                    )
                });
            if !clean {
                return false;
            }
        }
        let doc_id = view.document();
        if view.root_of_fast(pid) == doc_id || view.root_of_fast(cid) == doc_id {
            return false;
        }
        if core_g.has_mo.get()
            && crate::dom_core::mo::mo_may_watch_node(
                &core_g,
                &view,
                pid,
                crate::dom_core::mo::MoKindMask::ChildList,
            )
        {
            return false;
        }
    }
    let host_g = st.layout_host.borrow();
    if core_g.append_child_detached_fast(dom, host_g.as_deref(), pnid, cnid, false) {
        if set_rv {
            rv.set(arg0);
        }
        return true;
    }
    false
}

/// Zero-`CallbackScope` fast entry for `cb_tt_head_insert_wrap` (`appendChild`,
/// `insertBefore`, `append`, `prepend`): handles 0-arg `append()`/`prepend()`,
/// empty `DocumentFragment` `insertBefore`, and detached `foreign_doc_state == 0`
/// appends without entering `v8::callback_scope!`.
#[inline]
pub(crate) fn try_fast_tt_head_insert_zero_tls(
    isolate: &v8::Isolate,
    args: &v8::FunctionCallbackArguments<'_>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
) -> bool {
    let Ok(tag_i) = Local::<v8::Int32>::try_from(args.data()) else {
        return false;
    };
    let tag = tag_i.value() >> 20;
    let nargs = args.length();
    match tag {
        1 if nargs == 1 => try_fast_tt_detached_append_zero_tls(isolate, args, rv, true),
        2 if nargs == 2 => {
            let ref_arg = args.get(1);
            if ref_arg.is_null_or_undefined()
                && try_fast_tt_detached_append_zero_tls(isolate, args, rv, true)
            {
                return true;
            }
            // Empty `DocumentFragment` insertBefore fast no-op (zero CallbackScope!).
            let this = args.this();
            let arg0 = args.get(0);
            let Ok(child_obj) = Local::<v8::Object>::try_from(arg0) else {
                return false;
            };
            // fast-path: non-packed/proxy falls back to slow path.
            let (Some((pnid, pbrand)), Some((cnid, cbrand))) = (
                dom_node_nid_and_brand_fast(this),
                dom_node_nid_and_brand_fast(child_obj),
            ) else {
                return false;
            };
            if pnid < 0
                || cnid < 0
                || pnid == cnid
                || (cbrand & DOM_BRAND_FRAGMENT) == 0
                || (cbrand & DOM_BRAND_SHADOW_ROOT) != 0
            {
                return false;
            }
            let Some(p_zero) = classify_tt_clean_parent(pnid, pbrand) else {
                return false;
            };
            let ref_nid_opt = if ref_arg.is_null_or_undefined() {
                None
            } else if let Ok(ro) = Local::<v8::Object>::try_from(ref_arg)
                && let Some((rnid, _)) = dom_node_nid_and_brand_fast(ro)
                && rnid >= 0
                && rnid != cnid
            {
                Some(rnid)
            } else {
                return false;
            };
            let Some(fp) = fast_ptrs_from_iso(isolate) else {
                return false;
            };
            let ptr = fp.realm_state.get();
            if ptr.is_null() {
                return false;
            }
            // SAFETY: `fp.alive && fp.active` guarantees `WebidlRealmState` is live.
            let st = unsafe { &*ptr };
            let dom_g = st.dom_tree.borrow();
            let Some(dom) = dom_g.as_ref() else {
                return false;
            };
            let view = dom.read_view();
            if let Some(pn) = p_zero
                && !zero_tid_parent_clean_and_not_style(&view, pn).0
            {
                return false;
            }
            let fid = diting_dom::NodeId::new(cnid as u32);
            let pid = diting_dom::NodeId::new(pnid as u32);
            let Some(fnod) = view.get(fid) else {
                return false;
            };
            if !matches!(fnod.data, diting_dom::NodeData::DocumentFragment)
                || fnod.first_child.is_some()
            {
                return false;
            }
            if let Some(rnid) = ref_nid_opt
                && view
                    .get(diting_dom::NodeId::new(rnid as u32))
                    .and_then(|n| n.parent)
                    != Some(pid)
            {
                return false;
            }
            rv.set(arg0);
            true
        }
        3 | 4 if nargs == 0 => {
            // fast-path: non-packed / <script> / <head> falls back to slow path.
            let Some((pnid, pbrand)) = dom_node_nid_and_brand_fast(args.this()) else {
                return false;
            };
            matches!(classify_tt_clean_parent(pnid, pbrand), Some(None))
        }
        3 if nargs == 1 => try_fast_tt_detached_append_zero_tls(isolate, args, rv, false),
        _ => false,
    }
}
