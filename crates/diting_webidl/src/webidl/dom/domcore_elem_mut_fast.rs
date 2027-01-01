//! Direct pure-Rust fast paths for `ParentNode.prototype.{append, prepend}`
//! (including `ShadowRoot` and `DocumentFragment`) and single-node
//! `ChildNode.prototype.{before, after}` mutations.
//!
//! Split out of `domcore_elem_mut.rs` to keep both modules well below the
//! 1,500-line production ceiling.

use v8::{FunctionCallbackArguments, Local};

#[cfg(test)]
pub(super) static DIRECT_APPEND_HITS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[inline]
fn note_direct_append_hit() {
    #[cfg(test)]
    DIRECT_APPEND_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

#[inline]
fn classify_clean_parent(nid: i32, brand: i32) -> Option<Option<i32>> {
    use crate::dom_wrapper::{
        DOM_BRAND_ELEMENT, DOM_BRAND_FRAGMENT, HTML_TAG_HEAD, HTML_TAG_SCRIPT, dom_brand_tag_id,
    };
    if nid < 0 {
        return None;
    }
    if (brand & DOM_BRAND_FRAGMENT) != 0 {
        return Some(None);
    }
    if (brand & DOM_BRAND_ELEMENT) != 0 {
        let tid = dom_brand_tag_id(brand);
        return if tid != 0 {
            (tid != HTML_TAG_SCRIPT && tid != HTML_TAG_HEAD).then_some(None)
        } else {
            Some(Some(nid))
        };
    }
    None
}

#[inline]
fn classify_clean_child(nid: i32, brand: i32) -> Option<Option<i32>> {
    use crate::dom_wrapper::{
        DOM_BRAND_COMMENT, DOM_BRAND_ELEMENT, DOM_BRAND_FRAGMENT, DOM_BRAND_SHADOW_ROOT,
        DOM_BRAND_TEXT, HTML_TAG_IFRAME, HTML_TAG_LINK, HTML_TAG_SCRIPT, dom_brand_tag_id,
    };
    if nid < 0 || (brand & DOM_BRAND_SHADOW_ROOT) != 0 {
        return None;
    }
    if (brand & DOM_BRAND_ELEMENT) != 0 {
        let tid = dom_brand_tag_id(brand);
        return if tid != 0 {
            (tid != HTML_TAG_SCRIPT && tid != HTML_TAG_IFRAME && tid != HTML_TAG_LINK)
                .then_some(None)
        } else {
            Some(Some(nid))
        };
    }
    ((brand & (DOM_BRAND_TEXT | DOM_BRAND_COMMENT | DOM_BRAND_FRAGMENT)) != 0).then_some(None)
}

#[inline]
fn zero_tid_elem_clean(
    view: &diting_dom::DomReadView<'_>,
    p_zero: Option<i32>,
    c_zero: Option<i32>,
) -> bool {
    if let Some(pnid) = p_zero {
        let ok = view
            .get(diting_dom::NodeId::new(pnid as u32))
            .is_some_and(|n| {
                matches!(
                    &n.data,
                    diting_dom::NodeData::Element { name, .. }
                        if !name.local.as_str().eq_ignore_ascii_case("script")
                            && !name.local.as_str().eq_ignore_ascii_case("head")
                )
            });
        if !ok {
            return false;
        }
    }
    if let Some(cnid) = c_zero {
        return view
            .get(diting_dom::NodeId::new(cnid as u32))
            .is_some_and(|n| {
                matches!(
                    &n.data,
                    diting_dom::NodeData::Element { name, .. }
                        if !name.local.as_str().eq_ignore_ascii_case("script")
                            && !name.local.as_str().eq_ignore_ascii_case("iframe")
                            && !name.local.as_str().eq_ignore_ascii_case("link")
                )
            });
    }
    true
}

#[inline]
fn zero_tid_pair_clean_borrow(
    scope: &v8::PinScope<'_, '_>,
    p_zero: Option<i32>,
    c_zero: Option<i32>,
) -> bool {
    (p_zero.is_none() && c_zero.is_none())
        || crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            zero_tid_elem_clean(&h.0.read_view(), p_zero, c_zero)
        })
        .unwrap_or(false)
}

#[derive(Clone, Copy)]
enum DirectMutItem<'s> {
    Node(Local<'s, v8::Object>, i32, i32, bool),
    Prim(Local<'s, v8::Value>),
}

#[allow(clippy::too_many_arguments)]
fn try_direct_frag_insert<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Object>,
    pnid: i32,
    pbrand: i32,
    frag: Local<'_, v8::Object>,
    cnid: i32,
    cbrand: i32,
    ref_fc: Option<i32>,
) -> bool {
    if pnid == cnid || ref_fc == Some(cnid) {
        return false;
    }
    let is_anc = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        h.0.is_host_including_inclusive_ancestor(
            diting_dom::NodeId::new(pnid as u32),
            diting_dom::NodeId::new(cnid as u32),
        )
    })
    .unwrap_or(true);
    if is_anc {
        return false;
    }
    let this = Local::new(scope, this);
    let frag = Local::new(scope, frag);
    let global = scope.get_current_context().global(scope);
    let sr_arr = super::super::domcore_node::sr_slot_arr(scope, global);
    let ref_opt = match ref_fc {
        Some(fc) => {
            let Ok(ro) = Local::<v8::Object>::try_from(super::super::dom_wrap_sel::wrap_nid_fast(
                scope, global, fc,
            )) else {
                return false;
            };
            Some((ro, fc))
        }
        None => None,
    };
    let ok = if ref_opt.is_none()
        && super::super::domcore_move_before::try_append_fragment_bulk(
            scope, global, sr_arr, this, pnid, pbrand, cnid, cbrand,
        ) {
        true
    } else {
        super::super::domcore_scan::frag_fast::try_insert_fragment_native_fast(
            scope, global, sr_arr, this, pnid, pbrand, frag, cnid, cbrand, ref_opt,
        )
    };
    if ok {
        note_direct_append_hit();
    }
    ok
}

#[allow(clippy::too_many_arguments)]
fn try_direct_single_insert_native(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    pnid: i32,
    child_obj: Local<'_, v8::Object>,
    cnid: i32,
    c_is_elem: bool,
    rnid: i32,
    old_pid: i32,
    doc_flags: i8,
) -> bool {
    let global = scope.get_current_context().global(scope);
    let sr_arr = super::super::domcore_node::sr_slot_arr(scope, global);
    let ranges_clear = if old_pid < 0 {
        !super::super::domcore_scan::has_live_range_entries(scope, sr_arr)
    } else {
        !super::super::domcore_scan::needs_pre_remove_for_child_fast(scope, global, sr_arr, cnid)
    };
    if !ranges_clear {
        return false;
    }
    if doc_flags != 0 {
        super::super::domcore_scan::note_cross_doc_move_fast(scope, global, this, child_obj);
    }
    let (kind, n0, n1) = if rnid >= 0 {
        (1, cnid, rnid)
    } else {
        (0, pnid, cnid)
    };
    if let Some(Some(payload)) = super::super::dom_tokens_life::run_scan_op_native(
        scope,
        global,
        kind,
        n0,
        n1,
        false,
        Some((cnid, child_obj)),
    ) {
        super::super::domcore_move_before::finish_single_insert_native(
            scope, global, sr_arr, this, child_obj, c_is_elem, &payload, kind,
        );
        if doc_flags != 0 || c_is_elem {
            super::super::named_access::sync_node_non_main_doc_for_children(
                scope,
                this,
                &[child_obj],
            );
        }
    }
    note_direct_append_hit();
    true
}

/// Direct native Rust path for `ParentNode.prototype.{append, prepend}` (including
/// `ShadowRoot` & `DocumentFragment`): eliminates JS `call_method(this, "appendChild")`
/// and throwaway `DocumentFragment` wrappers while preserving TT/CSP/CE/iframe semantics.
pub(super) fn try_el_append_prepend_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &FunctionCallbackArguments<'s>,
    rv: &mut v8::ReturnValue<'_, v8::Value>,
    is_prepend: bool,
) -> bool {
    use crate::dom_wrapper::{
        DOM_BRAND_ELEMENT, DOM_BRAND_FRAGMENT, DOM_BRAND_SHADOW_ROOT, HTML_TAG_SELECT,
        HTML_TAG_STYLE, HTML_TAG_TEMPLATE, cached_realm_doc_flags, dom_brand_tag_id,
        dom_node_nid_and_brand, dom_node_nid_and_brand_fast, with_fast_dom_core_tree,
        with_fast_dom_tree,
    };
    let this = args.this();
    // fast-path: non-packed / proxy / <script> / <head> / Document parents fall back to slow path.
    let Some((pnid, pbrand)) =
        dom_node_nid_and_brand_fast(this).or_else(|| dom_node_nid_and_brand(scope, this))
    else {
        return false;
    };
    let Some(p_zero) = classify_clean_parent(pnid, pbrand) else {
        return false;
    };
    let nargs = args.length();
    if nargs == 0 {
        if zero_tid_pair_clean_borrow(scope, p_zero, None) {
            note_direct_append_hit();
            return true;
        }
        return false;
    }
    if nargs == 1 {
        let arg0 = args.get(0);
        if let Ok(child_obj) = Local::<v8::Object>::try_from(arg0) {
            let Some((cnid, cbrand)) = dom_node_nid_and_brand_fast(child_obj)
                .or_else(|| dom_node_nid_and_brand(scope, child_obj))
            else {
                return false;
            };
            let Some(c_zero) = classify_clean_child(cnid, cbrand) else {
                return false;
            };
            if !zero_tid_pair_clean_borrow(scope, p_zero, c_zero) {
                return false;
            }
            let fc = if is_prepend {
                with_fast_dom_tree(scope, |h| h.first_child(pnid)).unwrap_or(-2)
            } else {
                -1
            };
            if !is_prepend || fc == -1 {
                if (cbrand & DOM_BRAND_FRAGMENT) != 0 {
                    return try_direct_frag_insert(
                        scope, this, pnid, pbrand, child_obj, cnid, cbrand, None,
                    );
                }
                if super::super::dom_tokens_life::try_append_child_detached_packed(
                    scope, this, pnid, pbrand, child_obj, cnid, cbrand,
                ) {
                    note_direct_append_hit();
                    return true;
                }
                super::super::domcore_node_tree::node_append_child_packed(
                    scope, args, this, pnid, pbrand, child_obj, cnid, cbrand, rv,
                );
                rv.set_undefined();
                note_direct_append_hit();
                return true;
            }
            if fc >= 0 && (cbrand & DOM_BRAND_FRAGMENT) != 0 {
                return try_direct_frag_insert(
                    scope,
                    this,
                    pnid,
                    pbrand,
                    child_obj,
                    cnid,
                    cbrand,
                    Some(fc),
                );
            }
            if fc >= 0
                && cnid != pnid
                && cnid != fc
                && let Some((doc_flags @ (0 | 1), _)) = cached_realm_doc_flags(scope)
                && !((pbrand & DOM_BRAND_ELEMENT) != 0
                    && dom_brand_tag_id(pbrand) == HTML_TAG_STYLE)
            {
                let c_is_elem = (cbrand & DOM_BRAND_ELEMENT) != 0;
                let probe = with_fast_dom_tree(scope, |h| {
                    if let Some(pn) = p_zero
                        && matches!(
                            h.0.read_view()
                                .get(diting_dom::NodeId::new(pn as u32))
                                .map(|n| &n.data),
                            Some(diting_dom::NodeData::Element { name, .. })
                                if name.local.as_str().eq_ignore_ascii_case("style")
                        )
                    {
                        return (false, -1i32);
                    }
                    if c_is_elem
                        && h.0.is_host_including_inclusive_ancestor(
                            diting_dom::NodeId::new(pnid as u32),
                            diting_dom::NodeId::new(cnid as u32),
                        )
                    {
                        return (false, -1i32);
                    }
                    (true, h.parent_node(cnid))
                });
                if let Some((true, old_pid)) = probe {
                    return try_direct_single_insert_native(
                        scope, this, pnid, child_obj, cnid, c_is_elem, fc, old_pid, doc_flags,
                    );
                }
            }
            return false;
        }
        if !arg0.is_symbol() && matches!(cached_realm_doc_flags(scope), Some((0, _))) {
            let p_plain = (pbrand & DOM_BRAND_ELEMENT) == 0
                || !matches!(
                    dom_brand_tag_id(pbrand),
                    HTML_TAG_STYLE | HTML_TAG_SELECT | HTML_TAG_TEMPLATE
                );
            if p_plain && zero_tid_pair_clean_borrow(scope, p_zero, None) {
                let global = scope.get_current_context().global(scope);
                let sr_arr = super::super::domcore_node::sr_slot_arr(scope, global);
                if !super::super::domcore_scan::has_live_range_entries(scope, sr_arr) {
                    let Some(sv) = arg0.to_string(scope) else {
                        return true;
                    };
                    let mut s_buf = [std::mem::MaybeUninit::<u8>::uninit(); 256];
                    let s_cow = sv.to_rust_cow_lossy(scope, &mut s_buf);
                    let fc = if is_prepend {
                        with_fast_dom_tree(scope, |h| h.first_child(pnid)).unwrap_or(-2)
                    } else {
                        -1
                    };
                    if !is_prepend || fc >= -1 {
                        let Some(cnid) =
                            super::super::dom_tokens_life::with_dom_tree_fast(scope, |h| {
                                h.create_text_node(&s_cow)
                            })
                        else {
                            return false;
                        };
                        let (kind, n0, n1) = if is_prepend && fc >= 0 {
                            (1, cnid, fc)
                        } else {
                            (0, pnid, cnid)
                        };
                        if let Some(Some(payload)) =
                            super::super::dom_tokens_life::run_scan_op_native(
                                scope, global, kind, n0, n1, false, None,
                            )
                            && payload.has_post_reactions()
                            && let Ok(c_obj) = Local::<v8::Object>::try_from(
                                super::super::dom_wrap_sel::wrap_nid_fast(scope, global, cnid),
                            )
                        {
                            super::super::domcore_move_before::finish_single_insert_native(
                                scope, global, sr_arr, this, c_obj, false, &payload, kind,
                            );
                        }
                        note_direct_append_hit();
                        return true;
                    }
                }
            }
        }
        return false;
    }

    // Multi-arg direct path (2..=64 clean nodes / primitives) for both main doc & iframes.
    let Some((doc_flags @ (0 | 1), _)) = cached_realm_doc_flags(scope) else {
        return false;
    };
    if nargs > 64
        || ((pbrand & DOM_BRAND_ELEMENT) != 0
            && matches!(
                dom_brand_tag_id(pbrand),
                HTML_TAG_STYLE | HTML_TAG_SELECT | HTML_TAG_TEMPLATE
            ))
    {
        return false;
    }
    let mut items: Vec<DirectMutItem<'s>> = Vec::with_capacity(nargs as usize);
    let mut has_prim = false;
    for i in 0..nargs {
        let v = args.get(i);
        if let Ok(o) = Local::<v8::Object>::try_from(v) {
            let Some((cnid, cbrand)) =
                dom_node_nid_and_brand_fast(o).or_else(|| dom_node_nid_and_brand(scope, o))
            else {
                return false;
            };
            if (cbrand & (DOM_BRAND_FRAGMENT | DOM_BRAND_SHADOW_ROOT)) != 0 {
                return false;
            }
            let Some(c_zero) = classify_clean_child(cnid, cbrand) else {
                return false;
            };
            items.push(DirectMutItem::Node(o, cnid, cbrand, c_zero.is_some()));
        } else if !v.is_symbol() && doc_flags == 0 {
            has_prim = true;
            items.push(DirectMutItem::Prim(v));
        } else {
            return false;
        }
    }
    let global = scope.get_current_context().global(scope);
    let sr_arr = super::super::domcore_node::sr_slot_arr(scope, global);
    if super::super::domcore_scan::has_live_range_entries(scope, sr_arr) {
        return false;
    }
    let Some(fc) = with_fast_dom_core_tree(scope, |c, dom, _| {
        let has_mo_any = c.has_mo.get();
        let view = dom.read_view();
        let p_id = diting_dom::NodeId::new(pnid as u32);
        if has_mo_any
            && crate::dom_core::mo::mo_may_watch_node(
                c,
                &view,
                p_id,
                crate::dom_core::mo::MoKindMask::ChildList,
            )
        {
            return None;
        }
        if let Some(pn) = p_zero
            && (!zero_tid_elem_clean(&view, Some(pn), None)
                || matches!(
                    view.get(diting_dom::NodeId::new(pn as u32))
                        .map(|n| &n.data),
                    Some(diting_dom::NodeData::Element { name, .. })
                        if name.local.as_str().eq_ignore_ascii_case("style")
                ))
        {
            return None;
        }
        let fc = if is_prepend {
            crate::dom_direct::DirectDom(dom).first_child(pnid)
        } else {
            -1
        };
        for item in &items {
            if let DirectMutItem::Node(_, cnid, cbrand, is_zero) = *item {
                let c_id = diting_dom::NodeId::new(cnid as u32);
                if cnid == pnid
                    || (is_prepend && fc >= 0 && cnid == fc)
                    || (is_zero && !zero_tid_elem_clean(&view, None, Some(cnid)))
                    || (has_mo_any
                        && view.get(c_id).and_then(|n| n.parent).is_some_and(|op| {
                            crate::dom_core::mo::mo_may_watch_node(
                                c,
                                &view,
                                op,
                                crate::dom_core::mo::MoKindMask::ChildList,
                            )
                        }))
                    || ((cbrand & DOM_BRAND_ELEMENT) != 0
                        && dom.is_host_including_inclusive_ancestor(p_id, c_id))
                {
                    return None;
                }
            }
        }
        Some(fc)
    })
    .flatten() else {
        return false;
    };

    let mut prim_strs: Vec<String> = Vec::new();
    if has_prim {
        for item in &items {
            if let DirectMutItem::Prim(v) = *item {
                let Some(sv) = v.to_string(scope) else {
                    return true;
                };
                prim_strs.push(sv.to_rust_string_lossy(scope));
            }
        }
    }
    let use_ib = is_prepend && fc >= 0;
    let (mut prim_idx, mut node_objs) = (0usize, Vec::new());
    for item in items {
        match item {
            DirectMutItem::Node(child_obj, cnid, cbrand, _) => {
                let c_is_elem = (cbrand & DOM_BRAND_ELEMENT) != 0;
                if doc_flags != 0 {
                    super::super::domcore_scan::note_cross_doc_move_fast(
                        scope, global, this, child_obj,
                    );
                }
                let (kind, n0, n1) = if use_ib {
                    (1, cnid, fc)
                } else {
                    (0, pnid, cnid)
                };
                if let Some(Some(payload)) = super::super::dom_tokens_life::run_scan_op_native(
                    scope,
                    global,
                    kind,
                    n0,
                    n1,
                    false,
                    Some((cnid, child_obj)),
                ) {
                    super::super::domcore_move_before::finish_single_insert_native(
                        scope, global, sr_arr, this, child_obj, c_is_elem, &payload, kind,
                    );
                    if doc_flags != 0 || c_is_elem {
                        node_objs.push(child_obj);
                    }
                }
            }
            DirectMutItem::Prim(_) => {
                let s = &prim_strs[prim_idx];
                prim_idx += 1;
                let Some(cnid) = super::super::dom_tokens_life::with_dom_tree_fast(scope, |h| {
                    h.create_text_node(s)
                }) else {
                    continue;
                };
                let (kind, n0, n1) = if use_ib {
                    (1, cnid, fc)
                } else {
                    (0, pnid, cnid)
                };
                if let Some(Some(payload)) = super::super::dom_tokens_life::run_scan_op_native(
                    scope, global, kind, n0, n1, false, None,
                ) && payload.has_post_reactions()
                    && let Ok(c_obj) = Local::<v8::Object>::try_from(
                        super::super::dom_wrap_sel::wrap_nid_fast(scope, global, cnid),
                    )
                {
                    super::super::domcore_move_before::finish_single_insert_native(
                        scope, global, sr_arr, this, c_obj, false, &payload, kind,
                    );
                }
            }
        }
    }
    if !node_objs.is_empty() {
        super::super::named_access::sync_node_non_main_doc_for_children(scope, this, &node_objs);
    }
    note_direct_append_hit();
    true
}

// mode: 0 = before, 1 = after
pub(super) fn try_before_after_single_direct(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    child_obj: Local<'_, v8::Object>,
    mode: i32,
) -> bool {
    use crate::dom_wrapper::{
        DOM_BRAND_ELEMENT, DOM_BRAND_FRAGMENT, DOM_BRAND_SHADOW_ROOT, cached_realm_doc_flags,
        dom_node_nid_and_brand_fast, with_fast_dom_tree,
    };
    let Some((doc_flags @ (0 | 1), _)) = cached_realm_doc_flags(scope) else {
        return false;
    };
    // fast-path: non-packed / proxy / fragment / special tags fall back to JS slow path.
    let (Some((tnid, _)), Some((cnid, cbrand))) = (
        dom_node_nid_and_brand_fast(this),
        dom_node_nid_and_brand_fast(child_obj),
    ) else {
        return false;
    };
    if tnid < 0 || (cbrand & (DOM_BRAND_FRAGMENT | DOM_BRAND_SHADOW_ROOT)) != 0 {
        return false;
    }
    let Some(c_zero) = classify_clean_child(cnid, cbrand) else {
        return false;
    };
    let c_is_elem = (cbrand & DOM_BRAND_ELEMENT) != 0;
    let Some((pnid, rnid, old_pid)) = with_fast_dom_tree(scope, |h| {
        let pnid = h.parent_node(tnid);
        if pnid < 0 {
            return Some((-2i32, -1i32, -1i32));
        }
        let view = h.0.read_view();
        if let Some(cz) = c_zero
            && !zero_tid_elem_clean(&view, None, Some(cz))
        {
            return None;
        }
        match &view.get(diting_dom::NodeId::new(pnid as u32))?.data {
            diting_dom::NodeData::DocumentFragment => {}
            diting_dom::NodeData::Element { name, .. }
                if !matches!(name.local.as_str(), "script" | "head" | "style")
                    && !name.local.as_str().eq_ignore_ascii_case("script")
                    && !name.local.as_str().eq_ignore_ascii_case("head")
                    && !name.local.as_str().eq_ignore_ascii_case("style") => {}
            _ => return None,
        }
        if cnid == pnid
            || cnid == tnid
            || (c_is_elem
                && h.0.is_host_including_inclusive_ancestor(
                    diting_dom::NodeId::new(pnid as u32),
                    diting_dom::NodeId::new(cnid as u32),
                ))
        {
            return None;
        }
        let rnid = if mode == 0 {
            tnid
        } else {
            let ns = h.next_sibling(tnid);
            if ns == cnid { h.next_sibling(ns) } else { ns }
        };
        Some((pnid, rnid, h.parent_node(cnid)))
    })
    .flatten() else {
        return false;
    };
    if pnid == -2 {
        return true;
    }
    let global = scope.get_current_context().global(scope);
    let Ok(parent_obj) = Local::<v8::Object>::try_from(super::super::dom_wrap_sel::wrap_nid_fast(
        scope, global, pnid,
    )) else {
        return false;
    };
    try_direct_single_insert_native(
        scope, parent_obj, pnid, child_obj, cnid, c_is_elem, rnid, old_pid, doc_flags,
    )
}

const PRIV_IFRAME_TC_FAST: &[u8] = b"diting#iframe_tc_fast";

/// Upgrade a same-origin iframe's `Node.prototype.textContent` setter to a
/// `child_ctx`-instantiated V8 158 Fast API function ONCE per iframe so
/// TurboFan lowers `el.textContent = str` inside iframe realms (`Perf-Dashboard`).
/// On iframe disposal, `iframe_proto::scrub_child_proto_iframe_props` detects
/// `creation_context == child_ctx` and restores `host_node_proto`'s descriptor.
#[inline(never)]
pub(crate) fn maybe_install_child_node_tc_fast(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    data_v: Local<'_, v8::Value>,
    cb: crate::webidl::finalize::finalize_window::RawCb,
    fast_cf: &'static crate::webidl::finalize::finalize_window::SyncCFunction,
) {
    use crate::webidl::core::v8_util::{as_obj, istr, priv_get_bool, priv_set, prop_obj};
    use crate::webidl::fetch::blob_form::get_prop;

    let cur_g = scope.get_current_context().global(scope);
    if crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, cur_g).is_some() {
        return;
    }
    let rid = crate::webidl::iframe::iframe_proto::receiver_realm_id(scope, this);
    if rid == 0 {
        return;
    }
    let Some((_, Some(win))) = crate::dom_wrapper::lookup_creation_realm(scope, rid) else {
        return;
    };
    if crate::webidl::iframe::iframe_context::is_win_xo_or_sb(scope, win) {
        return;
    }
    let Some(child_ctx) =
        crate::webidl::iframe::iframe_context::existing_child_context_for_win(scope, win)
    else {
        return;
    };
    let Some(host_np) = prop_obj(scope, cur_g, "Node")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    else {
        return;
    };
    let child_np = crate::webidl::iframe::iframe_proto::win_child_proto(scope, cur_g, win, host_np);
    if priv_get_bool(scope, child_np, PRIV_IFRAME_TC_FAST) {
        if rid < 64 {
            let _ = crate::dom_wrapper::with_fast_realm(scope, |st| {
                let c = st.dom_core.borrow();
                c.tc_fast_installed_mask
                    .set(c.tc_fast_installed_mask.get() | (1u64 << rid));
            });
        }
        return;
    }
    priv_set(
        scope,
        child_np,
        PRIV_IFRAME_TC_FAST,
        v8::Boolean::new(scope, true).into(),
    );
    if rid < 64 {
        let _ = crate::dom_wrapper::with_fast_realm(scope, |st| {
            let c = st.dom_core.borrow();
            c.tc_fast_installed_mask
                .set(c.tc_fast_installed_mask.get() | (1u64 << rid));
        });
    }
    let data_i = data_v.int32_value(scope).unwrap_or(0);
    let cscope = &mut v8::ContextScope::new(scope, child_ctx);
    let kn: Local<v8::Name> = istr(cscope, b"textContent").into();
    let k_get = istr(cscope, b"get");
    let k_set = istr(cscope, b"set");
    let (Some(hd), Some(cd)) = (
        host_np
            .get_own_property_descriptor(cscope, kn)
            .and_then(as_obj),
        child_np
            .get_own_property_descriptor(cscope, kn)
            .and_then(as_obj),
    ) else {
        return;
    };
    let (Some(hs), Some(cs), Some(cg)) = (
        hd.get(cscope, k_set.into()),
        cd.get(cscope, k_set.into()),
        cd.get(cscope, k_get.into()),
    ) else {
        return;
    };
    if !hs.strict_equals(cs) {
        return;
    }
    let dv: Local<v8::Value> = v8::Integer::new(cscope, data_i).into();
    if let Some(sf) = crate::webidl::finalize::finalize_window::make_native_fn_fast(
        cscope,
        cb,
        fast_cf.as_slice(),
        "set textContent",
        1,
        Some(dv),
    ) {
        crate::webidl::core::bootstrap::mark_native_direct(cscope, sf.into(), None);
        let mut desc = v8::PropertyDescriptor::new_from_get_set(cg, sf.into());
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let _ = child_np.define_property(cscope, kn, &desc);
    }
}
