//! Native pure-Rust `DocumentFragment` insertion, single-borrow cross-document
//! resolution, foreign-doc custom-element connection, and fused `importNode`
//! clone+scan helpers split out of `domcore_scan.rs` to stay below the
//! production-line ceiling.

use diting_dom::diting_html5ever::{local_name, ns};
use v8::Local;

use crate::dom_wrapper::{
    DOM_BRAND_DOCUMENT, DOM_BRAND_ELEMENT, DOM_BRAND_FRAGMENT, DOM_BRAND_SHADOW_ROOT,
    cached_main_doc_fast, dom_node_nid_and_brand_fast, iframe_fast_doc_for_rid,
    node_creation_realm, with_fast_dom_tree, with_fast_realm, with_fast_realm_mut,
    wrapper_get_fast, wrapper_get_from_tbl,
};
use crate::layout_host::DomScanPayload;
use crate::webidl::core::v8_util::{as_obj, owner_doc_get, priv_get_bool, prop_bool};
use crate::webidl::fetch::blob_form::get_prop;

use super::super::domcore_move_before::{
    finish_fragment_insert_reactions, notify_frag_insert, pre_remove_for_move_or_insert,
};
use super::super::domcore_node::{
    ELEM_KIND_OTHER, ELEM_KIND_SCRIPT, ELEM_KIND_STYLE, FOREIGN_DOC_NONE, foreign_doc_state,
    maybe_mark_parser_script_started_before_mutation, notify_element_children_changed,
};
use super::{
    IframeInsertClass, ce_ever_fast, has_iframe_docs_fast, needs_pre_remove_for_child_fast,
    note_cross_doc_move_fast,
};

/// Per-TreeScope `MutationObserver` `childList` check for V8-scope mutators
/// taking native DOM node IDs (falls back to `global.__moCount` only when the
/// fast realm is unavailable or any node lacks a native `DomTree` ID).
#[inline]
pub(crate) fn mo_may_watch_child_list_v8(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nids: &[i32],
) -> bool {
    if nids.is_empty() {
        return false;
    }
    let mut ids = [diting_dom::NodeId::new(0); 4];
    if nids.len() <= ids.len() && nids.iter().all(|&n| n >= 0) {
        for (slot, &n) in ids.iter_mut().zip(nids.iter()) {
            *slot = diting_dom::NodeId::new(n as u32);
        }
        if let Some(res) = with_fast_realm(scope, |st| {
            let core_g = st.dom_core.borrow();
            if !core_g.has_mo.get() {
                return Some(false);
            }
            let dom_g = st.dom_tree.borrow();
            let dom = dom_g.as_ref()?;
            Some(crate::dom_core::mo::mo_may_watch_nodes_in_dom(
                &core_g,
                dom,
                &ids[..nids.len()],
                crate::dom_core::mo::MoKindMask::ChildList,
            ))
        })
        .flatten()
        {
            return res;
        }
    }
    prop_bool(scope, global, "__moCount")
}

/// Convenience variant of [`mo_may_watch_child_list_v8`] accepting JS `Node`
/// objects (uses `dom_node_nid_and_brand_fast` with `dom_node_nid` fallback).
#[inline]
pub(crate) fn mo_may_watch_child_list_objs(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    objs: &[Local<'_, v8::Object>],
) -> bool {
    if objs.is_empty() {
        return false;
    }
    if with_fast_realm(scope, |st| !st.dom_core.borrow().has_mo.get()) == Some(true) {
        return false;
    }
    let mut nids = [0i32; 4];
    if objs.len() <= nids.len() {
        let mut all_ok = true;
        for (slot, &obj) in nids.iter_mut().zip(objs.iter()) {
            match dom_node_nid_and_brand_fast(obj)
                .map(|(n, _)| n)
                .or_else(|| crate::dom_wrapper::dom_node_nid(scope, obj))
            {
                Some(n) if n >= 0 => *slot = n,
                _ => {
                    all_ok = false;
                    break;
                }
            }
        }
        if all_ok {
            return mo_may_watch_child_list_v8(scope, global, &nids[..objs.len()]);
        }
    }
    prop_bool(scope, global, "__moCount")
}

#[inline]
pub(crate) fn mo_may_watch_child_list_pair(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    a: Local<'_, v8::Object>,
    b: Option<Local<'_, v8::Object>>,
) -> bool {
    match b {
        Some(other) => mo_may_watch_child_list_objs(scope, global, &[a, other]),
        None => mo_may_watch_child_list_objs(scope, global, &[a]),
    }
}

/// Fast single-borrow same-iframe cross-doc check for `DocumentFragment`
/// insertion (`doc_flags == 1`), skipping `resolve_owning_doc_fast` and
/// `priv_get` on `parent` when `parent` is connected to the iframe root and
/// `frag` + any live wrapped children share that iframe's `ownerDocument`.
#[inline]
fn same_iframe_frag_doc_no_cross_doc(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    p_nid: i32,
    frag: Local<'_, v8::Object>,
    f_nid: i32,
) -> Option<bool> {
    if p_nid < 0 || f_nid < 0 || this.is_proxy() || frag.is_proxy() {
        return None;
    }
    let (p_rid, f_rid, p_iframe_rid, has_templates, live_kids) = with_fast_realm(scope, |st| {
        let tbl = st.dom_wrappers.borrow();
        let dom_g = st.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        let view = dom.read_view();
        let pid = diting_dom::NodeId::new(p_nid as u32);
        let fid = diting_dom::NodeId::new(f_nid as u32);
        let rp = view.root_of_fast(pid);
        let p_ov = tbl.node_creation_realm_override(p_nid);
        let p_rid = if p_ov != 0 {
            p_ov
        } else {
            view.effective_node_realm_with_root(pid, rp)
        };
        let f_ov = tbl.node_creation_realm_override(f_nid);
        let f_rid = if f_ov != 0 {
            f_ov
        } else {
            view.effective_node_realm_with_root(fid, fid)
        };
        if p_rid == 0 || p_rid != f_rid {
            return Some((0, 0, None, true, Vec::new()));
        }
        let p_if = tbl.iframe_root_realm_cached(rp.raw() as i32);
        let mut live_kids = Vec::new();
        let mut cur = view.get(fid).and_then(|n| n.first_child);
        let cap = view.node_slot_count().min(65_536);
        let mut steps = 0usize;
        while let Some(cid) = cur {
            steps += 1;
            if steps > cap {
                return None;
            }
            let raw = cid.raw() as i32;
            if tbl.is_live_ref(raw) {
                live_kids.push(raw);
            }
            cur = view.get(cid).and_then(|n| n.next_sibling);
        }
        Some((p_rid, f_rid, p_if, view.has_template_hosts(), live_kids))
    })
    .flatten()?;
    if p_rid == 0 || p_rid != f_rid || p_iframe_rid != Some(p_rid) {
        return Some(false);
    }
    let dest_doc = iframe_fast_doc_for_rid(scope, p_rid)?;
    let pk = crate::webidl::core::v8_util::priv_key_bytes(
        scope,
        crate::webidl::core::v8_util::PRIV_OWNER_DOC,
    );
    let frag_ok = match frag.get_private(scope, pk).filter(|v| !v.is_undefined()) {
        None => !has_templates,
        Some(v) => dest_doc.strict_equals(v),
    };
    if !frag_ok {
        return Some(false);
    }
    for k_nid in live_kids {
        if let Some(w) = wrapper_get_fast(scope, k_nid)
            && !w.is_proxy()
            && let Some(od) = w.get_private(scope, pk).filter(|v| !v.is_undefined())
            && !dest_doc.strict_equals(od)
        {
            return Some(false);
        }
    }
    Some(true)
}

/// Blink `ContainerNode::InsertBefore(DocumentFragment)` single-borrow bulk
/// fast path called directly from `try_fast_tt_node_insert_before` and
/// `try_insert_fragment_native_fast`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_insert_fragment_bulk_before_packed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    this: Local<'_, v8::Object>,
    p_nid: i32,
    p_brand: i32,
    frag: Local<'_, v8::Object>,
    f_nid: i32,
    f_brand: i32,
    ref_nid: Option<i32>,
) -> bool {
    if p_nid < 0
        || f_nid < 0
        || p_nid == f_nid
        || (p_brand & (DOM_BRAND_ELEMENT | DOM_BRAND_FRAGMENT)) == 0
        || (f_brand & DOM_BRAND_FRAGMENT) == 0
        || (f_brand & DOM_BRAND_SHADOW_ROOT) != 0
    {
        return false;
    }
    if ref_nid.is_some_and(|r| r < 0 || r == f_nid) {
        return false;
    }
    let Some((doc_flags @ (0 | 1), _)) = crate::dom_wrapper::cached_realm_doc_flags(scope) else {
        return false;
    };
    if super::has_live_range_entries(scope, sr_arr) {
        return false;
    }
    if doc_flags == 1
        && same_iframe_frag_doc_no_cross_doc(scope, this, p_nid, frag, f_nid) != Some(true)
    {
        return false;
    }

    let check_ce = doc_flags != 0 && ce_ever_fast(scope, global);
    let check_is = check_ce && super::super::custom_elements_core::ce_extends_ever(scope, global);
    let bulk_res = with_fast_realm(scope, |st| {
        let dom_g = st.dom_tree.borrow();
        let dom = dom_g.as_ref()?;
        let core_g = st.dom_core.borrow();
        let host_g = st.layout_host.borrow();
        let tbl = st.dom_wrappers.borrow();
        let p_in_iframe = doc_flags == 1 && tbl.has_iframe_roots() && {
            let rv = dom.read_view();
            let rp = rv.root_of_fast(diting_dom::NodeId::new(p_nid as u32));
            tbl.is_iframe_root(rp.raw() as i32)
        };
        let has_gc = tbl.has_pending_gc_auto();
        drop(tbl);
        let outcome = core_g.bulk_insert_fragment_before(
            dom,
            host_g.as_deref(),
            p_nid,
            f_nid,
            ref_nid,
            crate::dom_core::mutate_bulk::BulkFragInsertConfig {
                check_ce,
                check_is,
                need_promote_nids: p_in_iframe,
                emit_mo: true,
            },
        )?;
        Some((outcome, p_in_iframe, has_gc))
    })
    .flatten();

    let Some((outcome, p_in_iframe, has_gc)) = bulk_res else {
        return false;
    };
    if !outcome.moved_any {
        return true;
    }
    if !outcome.promote_nids.is_empty() {
        crate::dom_wrapper::wrapper_promote_nids(scope, &outcome.promote_nids, None);
    }
    if outcome.mo_armed {
        let _ = crate::webidl::fetch::blob_form::call_global(scope, global, "__moArm", &[]);
    }
    if !outcome.nd.is_empty() {
        let arr = v8::Array::new(scope, outcome.nd.len() as i32);
        for (i, name) in outcome.nd.iter().enumerate() {
            let s = crate::webidl::fetch::blob_form::v8_str(scope, name);
            arr.set_index(scope, i as u32, s.into());
        }
        let _ = crate::webidl::fetch::blob_form::call_global(
            scope,
            global,
            "_namedDelta",
            &[arr.into()],
        );
    }
    if outcome.all_conn {
        let anim_st = sr_arr
            .and_then(|a| a.get_index(scope, 4))
            .and_then(crate::webidl::core::v8_util::as_arr);
        crate::webidl::anim::anim_lifecycle::schedule_anim_insert_direct(
            scope,
            global,
            anim_st,
            this.into(),
            (p_brand & DOM_BRAND_ELEMENT) != 0,
        );
    } else if !outcome.ce_kid_nids.is_empty()
        && let Some(doc) = foreign_connected_doc_fast(scope, global, this)
    {
        if let Some(cer_obj) = get_prop(scope, doc, "_customElementRegistry").and_then(as_obj) {
            for &knid in &outcome.ce_kid_nids {
                if let Some(k_obj) = wrap_nid_obj_fast(scope, global, knid) {
                    super::super::custom_elements::upgrade_or_connect_foreign_ce_subtree(
                        scope, global, k_obj, cer_obj,
                    );
                }
            }
        } else {
            for &knid in &outcome.ce_kid_nids {
                if let Some(k_obj) = wrap_nid_obj_fast(scope, global, knid) {
                    crate::webidl::window::face::connect_upgraded_ces_in_foreign_doc(
                        scope, global, k_obj,
                    );
                }
            }
        }
    }
    if priv_get_bool(scope, global, b"diting#g:faceEver") {
        for &(k_nid, _) in &outcome.kids_meta {
            if let Some(k_obj) = wrap_nid_obj_fast(scope, global, k_nid) {
                crate::webidl::window::face::sync_face_after_dom_mutation(
                    scope,
                    global,
                    k_obj.into(),
                );
            }
        }
    }
    for &r_nid in &outcome.radio_input_nids {
        if let Some(k_obj) = wrap_nid_obj_fast(scope, global, r_nid) {
            crate::webidl::html::forms_act::enforce_radio_group_exclusivity_on_insert(scope, k_obj);
        }
    }
    if outcome.has_doc_named {
        let mut kid_objs: Vec<Local<v8::Object>> = Vec::with_capacity(outcome.kids_meta.len());
        for &(k_nid, _) in &outcome.kids_meta {
            if let Some(o) = wrap_nid_obj_fast(scope, global, k_nid) {
                kid_objs.push(o);
            }
        }
        super::super::named_access::sync_node_non_main_doc_for_children(scope, this, &kid_objs);
    }
    if has_gc || p_in_iframe {
        crate::dom_wrapper::drain_pending_gc(scope);
    }
    true
}

/// Pure-Rust single-borrow lookup of the owning `Document` for a live foreign
/// (iframe) connected node, walking both `parent` and `shadow_host` links so
/// elements inside iframe ShadowRoots resolve directly to `_IframeDocument`
/// without JS `parentNode`/`host` getter loops.
pub(super) fn foreign_connected_doc_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    start: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    // fast-path: non-packed / proxy nodes fall back to `face::foreign_connected_doc`.
    if let Some((nid, _)) = dom_node_nid_and_brand_fast(start)
        && nid >= 0
    {
        enum Probe<'a> {
            Hit(Option<Local<'a, v8::Object>>),
            Fallback,
        }
        let probe = with_fast_realm_mut(scope, |scope, st| {
            let (top_nid, top_is_frag, top_is_doc) = {
                let dom_g = st.dom_tree.borrow();
                let Some(dom) = dom_g.as_ref() else {
                    return Probe::Fallback;
                };
                let rv = dom.read_view();
                let has_shadow = rv.has_shadow_roots();
                let mut cur = diting_dom::NodeId::new(nid as u32);
                for _ in 0..256 {
                    let next = rv
                        .get(cur)
                        .and_then(|n| n.parent)
                        .or_else(|| has_shadow.then(|| rv.shadow_host(cur)).flatten());
                    match next {
                        Some(p) if p != cur => cur = p,
                        _ => break,
                    }
                }
                let Some(tn) = rv.get(cur) else {
                    return Probe::Hit(None);
                };
                (
                    cur.raw() as i32,
                    matches!(tn.data, diting_dom::NodeData::DocumentFragment),
                    matches!(tn.data, diting_dom::NodeData::Document),
                )
            };
            if top_is_frag {
                return Probe::Hit(None);
            }
            if top_is_doc {
                return Probe::Fallback;
            }
            let (is_if_root, is_doc_root, if_doc) = {
                let tbl = st.dom_wrappers.borrow();
                let is_if = tbl.is_iframe_root(top_nid);
                let doc = if is_if {
                    tbl.iframe_fast.doc_for_root_nid(scope, top_nid)
                } else {
                    None
                };
                (is_if, tbl.is_doc_root_nid(top_nid), doc)
            };
            if let Some(doc) = if_doc {
                return Probe::Hit(Some(doc));
            }
            if is_if_root || is_doc_root {
                return Probe::Fallback;
            }
            let top_w = wrapper_get_from_tbl(scope, &st.dom_wrappers, top_nid);
            if top_w.is_none_or(|w| owner_doc_get(scope, w.into()).is_none()) {
                return Probe::Hit(None);
            }
            Probe::Fallback
        });
        if let Some(Probe::Hit(res)) = probe {
            return res;
        }
    }
    crate::webidl::window::face::foreign_connected_doc(scope, global, start)
}

/// Pure-Rust single-borrow owning-document resolver covering explicit
/// `PRIV_OWNER_DOC`, main document, live iframe trees (including nested
/// ShadowRoots via `shadow_host`), and freshly cloned detached subtrees
/// (via root `PRIV_OWNER_DOC` or creation realm). Falls back to
/// `iframe_scripts::node_owning_doc` for proxies or non-native docs.
pub(super) fn resolve_owning_doc_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    // fast-path: non-packed / proxy nodes fall back to `node_owning_doc`.
    if let Some((nid, brand)) = dom_node_nid_and_brand_fast(node) {
        if (brand & DOM_BRAND_DOCUMENT) != 0 {
            return Some(Local::new(scope, node));
        }
        if let Some(od) = owner_doc_get(scope, node.into()).and_then(as_obj) {
            return Some(od);
        }
        if nid >= 0 {
            let fstate = foreign_doc_state(scope, global);
            enum OwnProbe<'a> {
                MainDoc,
                Doc(Local<'a, v8::Object>),
                CheckRid(i32),
                Miss,
            }
            let probe = with_fast_realm_mut(scope, |scope, st| {
                let (doc_nid, top_nid, saw_doc) = {
                    let dom_g = st.dom_tree.borrow();
                    let Some(dom) = dom_g.as_ref() else {
                        return OwnProbe::Miss;
                    };
                    let rv = dom.read_view();
                    let doc_nid = rv.document().raw() as i32;
                    let has_shadow = rv.has_shadow_roots();
                    let mut cur = diting_dom::NodeId::new(nid as u32);
                    let mut saw_doc = false;
                    for _ in 0..256 {
                        let raw = cur.raw() as i32;
                        if raw == doc_nid {
                            return if fstate == Some(1) {
                                OwnProbe::MainDoc
                            } else {
                                OwnProbe::Miss
                            };
                        }
                        let Some(nd) = rv.get(cur) else {
                            break;
                        };
                        if matches!(nd.data, diting_dom::NodeData::Document) {
                            saw_doc = true;
                            break;
                        }
                        let next = nd
                            .parent
                            .or_else(|| has_shadow.then(|| rv.shadow_host(cur)).flatten());
                        match next {
                            Some(p) if p != cur => cur = p,
                            _ => break,
                        }
                    }
                    (doc_nid, cur.raw() as i32, saw_doc)
                };
                if top_nid == doc_nid {
                    return if fstate == Some(1) {
                        OwnProbe::MainDoc
                    } else {
                        OwnProbe::Miss
                    };
                }
                let (if_doc, skip_slow_top) = {
                    let tbl = st.dom_wrappers.borrow();
                    if tbl.is_iframe_root(top_nid) {
                        (tbl.iframe_fast.doc_for_root_nid(scope, top_nid), true)
                    } else {
                        (None, saw_doc || tbl.is_doc_root_nid(nid))
                    }
                };
                if let Some(doc) = if_doc {
                    return OwnProbe::Doc(doc);
                }
                if !skip_slow_top {
                    if top_nid != nid
                        && let Some(top_w) = wrapper_get_from_tbl(scope, &st.dom_wrappers, top_nid)
                        && let Some(od) = owner_doc_get(scope, top_w.into()).and_then(as_obj)
                    {
                        return OwnProbe::Doc(od);
                    }
                    return OwnProbe::CheckRid(top_nid);
                }
                OwnProbe::Miss
            });
            match probe {
                Some(OwnProbe::MainDoc) => {
                    if let Some(md) = cached_main_doc_fast(scope) {
                        return Some(md);
                    }
                }
                Some(OwnProbe::Doc(doc)) => return Some(doc),
                Some(OwnProbe::CheckRid(top_nid)) => {
                    let rid = node_creation_realm(scope, top_nid);
                    if rid != 0
                        && let Some(doc) = iframe_fast_doc_for_rid(scope, rid)
                    {
                        return Some(doc);
                    }
                }
                _ => {}
            }
        }
    }
    crate::webidl::iframe::iframe_scripts::node_owning_doc(scope, global, node)
}

/// Cross-document adoption check executed ONCE for an entire `DocumentFragment`
/// insertion instead of per child.
pub(super) fn note_cross_doc_move_fragment_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    parent: Local<'_, v8::Object>,
    frag: Local<'_, v8::Object>,
    kids_meta: &[(i32, bool)],
) {
    let fstate = crate::dom_wrapper::cached_realm_doc_flags(scope);
    if matches!(fstate, Some((0, _))) {
        return;
    }
    if fstate.is_none()
        && !priv_get_bool(scope, global, b"diting#g:hasForeignDoc")
        && !has_iframe_docs_fast(scope, global)
    {
        return;
    }
    let Some(dest_doc) = resolve_owning_doc_fast(scope, global, parent) else {
        return;
    };
    if let Some(frag_doc) = resolve_owning_doc_fast(scope, global, frag)
        && frag_doc.strict_equals(dest_doc.into())
    {
        for &(k_nid, _) in kids_meta {
            if let Some(w) = wrapper_get_fast(scope, k_nid)
                && let Some(od) = owner_doc_get(scope, w.into()).and_then(as_obj)
                && !od.strict_equals(dest_doc.into())
            {
                crate::webidl::iframe::iframe_scripts::mark_subtree_moved_between_docs(
                    scope, global, w, od, dest_doc,
                );
            }
        }
        return;
    }
    for &(k_nid, _) in kids_meta {
        let Some(k_obj) = wrap_nid_obj_fast(scope, global, k_nid) else {
            continue;
        };
        note_cross_doc_move_fast(scope, global, parent, k_obj);
    }
}

#[inline]
fn wrap_nid_obj_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    nid: i32,
) -> Option<Local<'s, v8::Object>> {
    if let Some(obj) = wrapper_get_fast(scope, nid) {
        return Some(obj);
    }
    as_obj(super::super::dom_wrap_sel::wrap_nid_fast(
        scope, global, nid,
    ))
}

pub(super) struct FragmentInsertScan {
    pub(super) cls: IframeInsertClass,
    pub(super) ce_kids: Vec<usize>,
    pub(super) input_kids: Vec<usize>,
    pub(super) has_doc_named: bool,
}

/// Single-`DomReadView` classification of all spliced fragment root NIDs
/// (light children + shadow roots), checking iframe-special tags, shadow
/// scripts, custom-element candidates, direct `<input>` children, and HTML
/// document named-item candidates in one pass.
pub(super) fn classify_iframe_insert_nids(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    kids_meta: &[(i32, bool)],
    all_conn: bool,
) -> FragmentInsertScan {
    let fstate = foreign_doc_state(scope, global);
    let check_iframe_side = !all_conn && fstate != Some(FOREIGN_DOC_NONE);
    let check_frames = check_iframe_side && has_iframe_docs_fast(scope, global);
    let check_ce = check_iframe_side && ce_ever_fast(scope, global);
    let check_is = check_ce && super::super::custom_elements_core::ce_extends_ever(scope, global);
    let check_shadow_scripts =
        check_iframe_side && priv_get_bool(scope, global, b"diting#g:shadowEver");

    with_fast_dom_tree(scope, |h| {
        let rv = h.0.read_view();
        let has_shadow = rv.has_shadow_roots();
        let cap = rv.node_slot_count().min(65_536);
        let mut ce_kids = Vec::new();
        let mut input_kids = Vec::new();
        let mut has_doc_named = false;
        let mut stack: Vec<(diting_dom::NodeId, bool)> = Vec::new();
        let mut total_steps = 0usize;

        for (idx, &(k_nid, k_is_elem)) in kids_meta.iter().enumerate() {
            if k_nid < 0 {
                return FragmentInsertScan {
                    cls: IframeInsertClass::NeedsFullScan,
                    ce_kids: Vec::new(),
                    input_kids: Vec::new(),
                    has_doc_named: true,
                };
            }
            let root = diting_dom::NodeId::new(k_nid as u32);
            let Some(rn) = rv.get(root) else {
                continue;
            };
            if k_is_elem
                && let diting_dom::NodeData::Element { name, .. } = &rn.data
                && name.local == local_name!("input")
                && name.ns == ns!(html)
            {
                input_kids.push(idx);
            }
            if !k_is_elem
                && rn.first_child.is_none()
                && !(has_shadow && rv.shadow_root(root).is_some())
            {
                continue;
            }
            let mut kid_has_ce = false;
            stack.clear();
            stack.push((root, false));
            while let Some((id, in_shadow)) = stack.pop() {
                total_steps += 1;
                if total_steps > cap {
                    return FragmentInsertScan {
                        cls: IframeInsertClass::NeedsFullScan,
                        ce_kids: Vec::new(),
                        input_kids: Vec::new(),
                        has_doc_named: true,
                    };
                }
                if let Some(node) = rv.get(id) {
                    if let diting_dom::NodeData::Element { name, attrs, .. } = &node.data {
                        let loc = name.local.as_str();
                        if check_frames
                            && (loc.eq_ignore_ascii_case("iframe")
                                || loc.eq_ignore_ascii_case("frame")
                                || loc.eq_ignore_ascii_case("script")
                                || loc.eq_ignore_ascii_case("link")
                                || loc.eq_ignore_ascii_case("style")
                                || loc.eq_ignore_ascii_case("object")
                                || loc.eq_ignore_ascii_case("embed"))
                        {
                            return FragmentInsertScan {
                                cls: IframeInsertClass::NeedsFullScan,
                                ce_kids: Vec::new(),
                                input_kids: Vec::new(),
                                has_doc_named: true,
                            };
                        }
                        if check_shadow_scripts && in_shadow && loc.eq_ignore_ascii_case("script") {
                            return FragmentInsertScan {
                                cls: IframeInsertClass::NeedsFullScan,
                                ce_kids: Vec::new(),
                                input_kids: Vec::new(),
                                has_doc_named: true,
                            };
                        }
                        if check_ce
                            && !kid_has_ce
                            && (loc.contains('-')
                                || (check_is
                                    && attrs.iter().any(|a| a.name.local.as_str() == "is")))
                        {
                            kid_has_ce = true;
                        }
                        if !has_doc_named
                            && matches!(loc, "embed" | "form" | "iframe" | "img" | "object")
                            && attrs.iter().any(|a| {
                                a.name.ns.is_empty()
                                    && matches!(a.name.local.as_str(), "name" | "id")
                                    && !a.value.is_empty()
                            })
                        {
                            has_doc_named = true;
                        }
                    }
                    let mut ch = node.first_child;
                    while let Some(cid) = ch {
                        if cid == id {
                            break;
                        }
                        stack.push((cid, in_shadow));
                        ch = rv.get(cid).and_then(|n| n.next_sibling);
                    }
                }
                if has_shadow && let Some(sr) = rv.shadow_root(id) {
                    stack.push((sr, true));
                }
            }
            if kid_has_ce {
                ce_kids.push(idx);
            }
        }
        let cls = if !ce_kids.is_empty() {
            IframeInsertClass::CeOnly
        } else {
            IframeInsertClass::Plain
        };
        FragmentInsertScan {
            cls,
            ce_kids,
            input_kids,
            has_doc_named,
        }
    })
    .unwrap_or(FragmentInsertScan {
        cls: IframeInsertClass::NeedsFullScan,
        ce_kids: Vec::new(),
        input_kids: Vec::new(),
        has_doc_named: true,
    })
}

/// Native pure-Rust `DocumentFragment` insertion pipeline for both
/// `Node.prototype.insertBefore(fragment, ref)` and `Node.prototype.appendChild(fragment)`:
/// - Validates & collects child NIDs in one `DomReadView` borrow (no `childNodes` wrapper).
/// - Runs cross-doc & pre-remove checks once for the whole fragment.
/// - Splices via `run_scan_op_native` (zero V8 `DomScanPayload` allocations).
/// - Runs 3-way `IframeInsertClass::{Plain, CeOnly, NeedsFullScan}` + direct Rust
///   `upgrade_or_connect_foreign_ce_subtree`, bypassing `post_insert_scan_reactions_ex_opts`,
///   `run_scan_op(3)`, and JS `__upgradeCustomElementsIn`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_insert_fragment_native_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    this: Local<'_, v8::Object>,
    p_nid: i32,
    p_brand: i32,
    frag: Local<'_, v8::Object>,
    f_nid: i32,
    f_brand: i32,
    ref_opt: Option<(Local<'_, v8::Object>, i32)>,
) -> bool {
    if p_nid < 0
        || f_nid < 0
        || (p_brand & (DOM_BRAND_ELEMENT | DOM_BRAND_FRAGMENT)) == 0
        || (f_brand & DOM_BRAND_FRAGMENT) == 0
        || (f_brand & DOM_BRAND_SHADOW_ROOT) != 0
    {
        return false;
    }
    if ref_opt.is_some_and(|(_, r_nid)| r_nid < 0) {
        return false;
    }
    if try_insert_fragment_bulk_before_packed(
        scope,
        global,
        sr_arr,
        this,
        p_nid,
        p_brand,
        frag,
        f_nid,
        f_brand,
        ref_opt.map(|(_, r)| r),
    ) {
        return true;
    }
    let Some(kids_meta) = with_fast_dom_tree(scope, |h| {
        let p_id = diting_dom::NodeId::new(p_nid as u32);
        let f_id = diting_dom::NodeId::new(f_nid as u32);
        if p_id == f_id {
            return None;
        }
        let rv = h.0.read_view();
        let f_node = rv.get(f_id)?;
        if !matches!(f_node.data, diting_dom::NodeData::DocumentFragment) {
            return None;
        }
        // Host-including inclusive ancestor check: since every child `k` of
        // `f_id` has `parent(k) == Some(f_id)`, `k` is a host-including
        // inclusive ancestor of `p_id` iff walking `parent`/`shadow_host`/
        // `template_host` upward from `p_id` reaches `f_id`.
        let has_shadow = rv.has_shadow_roots();
        let has_tpl = rv.has_template_hosts();
        let mut anc = p_id;
        for _ in 0..4096 {
            let next = rv
                .get(anc)
                .and_then(|n| n.parent)
                .or_else(|| has_shadow.then(|| rv.shadow_host(anc)).flatten())
                .or_else(|| has_tpl.then(|| rv.template_host(anc)).flatten());
            match next {
                Some(p) if p == f_id => return None,
                Some(p) if p != anc => anc = p,
                _ => break,
            }
        }
        let mut out: Vec<(i32, bool)> = Vec::new();
        let mut cur = f_node.first_child;
        let cap = rv.node_slot_count().min(65_536);
        let mut steps = 0usize;
        while let Some(cid) = cur {
            steps += 1;
            if steps > cap {
                return None;
            }
            let cn = rv.get(cid)?;
            let is_elem = match cn.data {
                diting_dom::NodeData::Element { .. } => true,
                diting_dom::NodeData::Text { .. }
                | diting_dom::NodeData::Comment { .. }
                | diting_dom::NodeData::ProcessingInstruction { .. } => false,
                _ => return None,
            };
            out.push((cid.raw() as i32, is_elem));
            cur = cn.next_sibling;
        }
        Some(out)
    })
    .flatten() else {
        return false;
    };
    if kids_meta.is_empty() {
        return true;
    }

    let this_is_elem = (p_brand & DOM_BRAND_ELEMENT) != 0;
    let this_kind = if this_is_elem {
        super::super::domcore_node_tree::resolve_elem_kind_from_brand(
            scope, global, sr_arr, this, p_brand,
        )
    } else {
        ELEM_KIND_OTHER
    };
    if this_kind == ELEM_KIND_SCRIPT {
        maybe_mark_parser_script_started_before_mutation(scope, global, this);
    }

    note_cross_doc_move_fragment_fast(scope, global, this, frag, &kids_meta);

    let need_pre_remove = needs_pre_remove_for_child_fast(scope, global, sr_arr, f_nid);
    let (op_kind, anchor_nid, ref_obj_opt) = match ref_opt {
        Some((ro, r_nid)) => (1, r_nid, Some(ro)),
        None => (0, p_nid, None),
    };
    let mut payloads: Vec<(i32, bool, DomScanPayload)> = Vec::with_capacity(kids_meta.len());
    let mut any_post = false;
    for &(k_nid, k_is_elem) in &kids_meta {
        let mut wrapped_opt = wrapper_get_fast(scope, k_nid);
        if need_pre_remove {
            if wrapped_opt.is_none() {
                wrapped_opt = wrap_nid_obj_fast(scope, global, k_nid);
            }
            if let Some(k_obj) = wrapped_opt {
                let knid_v: Local<v8::Value> = v8::Integer::new(scope, k_nid).into();
                pre_remove_for_move_or_insert(scope, global, this, k_obj, knid_v, ref_obj_opt);
            }
        }
        let hint = wrapped_opt.map(|o| (k_nid, o));
        let (a0, a1) = if op_kind == 1 {
            (k_nid, anchor_nid)
        } else {
            (anchor_nid, k_nid)
        };
        let Some(Some(payload)) = super::super::dom_tokens_life::run_scan_op_native(
            scope, global, op_kind, a0, a1, true, hint,
        ) else {
            return true;
        };
        any_post |= payload.has_post_reactions();
        payloads.push((k_nid, k_is_elem, payload));
    }

    let has_mo = mo_may_watch_child_list_v8(scope, global, &[p_nid, f_nid]);
    if has_mo {
        let mut kid_objs: Vec<Local<v8::Object>> = Vec::with_capacity(kids_meta.len());
        for &(k_nid, _) in &kids_meta {
            if let Some(o) = wrap_nid_obj_fast(scope, global, k_nid) {
                kid_objs.push(o);
            }
        }
        notify_frag_insert(scope, global, this, Some(frag), &kid_objs);
    }
    if this_kind == ELEM_KIND_SCRIPT || this_kind == ELEM_KIND_STYLE {
        notify_element_children_changed(scope, global, this);
    }

    let all_conn = payloads.iter().all(|(_, _, p)| p.conn);
    let any_conn = all_conn || payloads.iter().any(|(_, _, p)| p.conn);
    if !any_post && all_conn == any_conn {
        let scan = classify_iframe_insert_nids(scope, global, &kids_meta, all_conn);
        if scan.cls != IframeInsertClass::NeedsFullScan {
            if all_conn {
                let anim_st = sr_arr
                    .and_then(|a| a.get_index(scope, 4))
                    .and_then(crate::webidl::core::v8_util::as_arr);
                for (k_nid, k_is_elem, payload) in &payloads {
                    let Some(k_obj) = wrap_nid_obj_fast(scope, global, *k_nid) else {
                        continue;
                    };
                    super::super::domhit_subres::on_connected_fast_insert(
                        scope, global, k_obj, *k_is_elem,
                    );
                    if *k_is_elem && payload.has_sc_opt {
                        crate::webidl::html::html_selectedcontent::run_post_connect_subtree_sc(
                            scope, global, k_obj,
                        );
                    }
                    crate::webidl::anim::anim_lifecycle::schedule_anim_insert_direct(
                        scope,
                        global,
                        anim_st,
                        k_obj.into(),
                        *k_is_elem,
                    );
                }
            } else if scan.cls == IframeInsertClass::CeOnly
                && let Some(doc) = foreign_connected_doc_fast(scope, global, this)
            {
                if let Some(cer_obj) =
                    get_prop(scope, doc, "_customElementRegistry").and_then(as_obj)
                {
                    for &idx in &scan.ce_kids {
                        if let Some(k_obj) = wrap_nid_obj_fast(scope, global, kids_meta[idx].0) {
                            super::super::custom_elements::upgrade_or_connect_foreign_ce_subtree(
                                scope, global, k_obj, cer_obj,
                            );
                        }
                    }
                } else {
                    for &idx in &scan.ce_kids {
                        if let Some(k_obj) = wrap_nid_obj_fast(scope, global, kids_meta[idx].0) {
                            crate::webidl::window::face::connect_upgraded_ces_in_foreign_doc(
                                scope, global, k_obj,
                            );
                        }
                    }
                }
            }
            if priv_get_bool(scope, global, b"diting#g:faceEver") {
                for &(k_nid, _) in &kids_meta {
                    if let Some(k_obj) = wrap_nid_obj_fast(scope, global, k_nid) {
                        crate::webidl::window::face::sync_face_after_dom_mutation(
                            scope,
                            global,
                            k_obj.into(),
                        );
                    }
                }
            }
            for &idx in &scan.input_kids {
                if let Some(k_obj) = wrap_nid_obj_fast(scope, global, kids_meta[idx].0) {
                    crate::webidl::html::forms_act::enforce_radio_group_exclusivity_on_insert(
                        scope, k_obj,
                    );
                }
            }
            if scan.has_doc_named {
                let mut kid_objs: Vec<Local<v8::Object>> = Vec::with_capacity(kids_meta.len());
                for &(k_nid, _) in &kids_meta {
                    if let Some(o) = wrap_nid_obj_fast(scope, global, k_nid) {
                        kid_objs.push(o);
                    }
                }
                super::super::named_access::sync_node_non_main_doc_for_children(
                    scope, this, &kid_objs,
                );
            }
            return true;
        }
    }

    // Fallback: encode payloads and run full fragment reaction pipeline.
    let mut inserted: Vec<(Local<v8::Value>, Local<v8::Value>, bool)> =
        Vec::with_capacity(payloads.len());
    let mut kid_objs: Vec<Local<v8::Object>> = Vec::with_capacity(payloads.len());
    for (k_nid, k_is_elem, payload) in &payloads {
        let Some(k_obj) = wrap_nid_obj_fast(scope, global, *k_nid) else {
            continue;
        };
        let scan_v =
            super::super::dom_tokens_life::encode_dom_scan_payload(scope, payload, op_kind);
        inserted.push((k_obj.into(), scan_v, *k_is_elem));
        kid_objs.push(k_obj);
    }
    let g_s = Local::new(scope, global);
    let sr_s = sr_arr.map(|a| Local::new(scope, a));
    let t_s = Local::new(scope, this);
    finish_fragment_insert_reactions(scope, g_s, sr_s, t_s, inserted);
    super::super::named_access::sync_node_non_main_doc_for_children(scope, this, &kid_objs);
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn try_insert_fragment_before_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    this: Local<'_, v8::Object>,
    p_nb: Option<(i32, i32)>,
    frag: Local<'_, v8::Object>,
    f_nb: Option<(i32, i32)>,
    ref_o: Local<'_, v8::Object>,
) -> bool {
    let (Some((p_id, p_b)), Some((f_id, f_b))) = (p_nb, f_nb) else {
        return false;
    };
    let Some(r_id) = dom_node_nid_and_brand_fast(ref_o)
        .map(|(id, _)| id)
        .or_else(|| super::super::domcore_node::nid_i32(scope, ref_o))
    else {
        return false;
    };
    try_insert_fragment_native_fast(
        scope,
        global,
        sr_arr,
        this,
        p_id,
        p_b,
        frag,
        f_id,
        f_b,
        Some((ref_o, r_id)),
    )
}

/// Fused single-borrow clone + script-propagation + custom-element scan for
/// `Document.prototype.importNode` on non-ShadowRoot `DocumentFragment`s and
/// plain `Text`/`Comment` leaves. Skips `propagate_script_start_state` when
/// the cloned subtree contains zero `<script>`/`<template>` elements.
pub(crate) fn clone_and_scan_import_node(
    scope: &v8::PinScope<'_, '_>,
    src_nid: i32,
    deep_frag: bool,
    scan_ce: bool,
    check_is: bool,
) -> Option<(i32, Vec<i32>)> {
    if src_nid < 0 {
        return None;
    }
    crate::dom_wrapper::with_fast_dom_core_tree(scope, |c, dom, _| {
        let src_id = diting_dom::NodeId::new(src_nid as u32);
        let cloned = dom.clone_node(src_id, deep_frag)?;
        let check_scripts = deep_frag && !c.already_started_scripts.borrow().is_empty();
        if !scan_ce && !check_scripts {
            return Some((cloned.raw() as i32, Vec::new()));
        }
        let (has_script, ce_nids) = {
            let rv = dom.read_view();
            let has_shadow = rv.has_shadow_roots();
            let mut has_script = false;
            let mut ce_nids = Vec::new();
            let mut inline_stack = [cloned; 32];
            let mut inline_len = 1usize;
            let mut overflow: Vec<diting_dom::NodeId> = Vec::new();
            let mut steps = 0usize;
            loop {
                let id = if let Some(v) = overflow.pop() {
                    v
                } else if inline_len > 0 {
                    inline_len -= 1;
                    inline_stack[inline_len]
                } else {
                    break;
                };
                steps += 1;
                if steps > 100_000 {
                    has_script = check_scripts;
                    break;
                }
                let Some(node) = rv.get(id) else {
                    continue;
                };
                if id != cloned
                    && let diting_dom::NodeData::Element {
                        name,
                        attrs,
                        template_contents,
                        ..
                    } = &node.data
                {
                    if check_scripts
                        && !has_script
                        && (template_contents.is_some()
                            || name
                                .local
                                .as_str()
                                .rsplit(':')
                                .next()
                                .is_some_and(|l| l.eq_ignore_ascii_case("script")))
                    {
                        has_script = true;
                    }
                    if scan_ce
                        && name.ns == ns!(html)
                        && (name.local.as_bytes().contains(&b'-')
                            || (check_is && attrs.iter().any(|a| a.name.local.as_str() == "is")))
                    {
                        ce_nids.push(id.raw() as i32);
                    }
                }
                let mut ch = node.last_child;
                while let Some(cid) = ch {
                    if cid == id {
                        break;
                    }
                    if overflow.is_empty() && inline_len < inline_stack.len() {
                        inline_stack[inline_len] = cid;
                        inline_len += 1;
                    } else {
                        overflow.push(cid);
                    }
                    ch = rv.get(cid).and_then(|n| n.prev_sibling);
                }
                if has_shadow && let Some(sr) = rv.shadow_root(id) {
                    if overflow.is_empty() && inline_len < inline_stack.len() {
                        inline_stack[inline_len] = sr;
                        inline_len += 1;
                    } else {
                        overflow.push(sr);
                    }
                }
            }
            (has_script, ce_nids)
        };
        if has_script {
            crate::dom_core::mutate::propagate_script_start_state(c, dom, src_id, cloned);
        }
        Some((cloned.raw() as i32, ce_nids))
    })
    .flatten()
}

/// Fast single-borrow `Document.prototype.importNode` path for non-ShadowRoot
/// `DocumentFragment`s and plain `Text`/`Comment` leaves: skips
/// `propagate_script_start_state` when no `<script>`/`<template>` exists and
/// replaces full 6-call `owner_doc_set` with direct `PRIV_OWNER_DOC` stamping
/// for registered live `_IframeDocument`s.
#[allow(clippy::too_many_arguments)]
pub(crate) fn try_import_node_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this_doc: Local<'_, v8::Object>,
    src_nid: i32,
    nt: i32,
    deep_frag: bool,
    is_main_doc: bool,
    target_rid: u32,
) -> Option<Local<'s, v8::Value>> {
    let scan_ce = deep_frag && ce_ever_fast(scope, global);
    let check_is = scan_ce && super::super::custom_elements_core::ce_extends_ever(scope, global);
    let (cn_nid, ce_nids) =
        clone_and_scan_import_node(scope, src_nid, deep_frag, scan_ce, check_is)?;
    if target_rid != 0 {
        crate::dom_wrapper::stamp_subtree_creation_realm(scope, cn_nid, target_rid, true);
    }
    let c = super::super::domcore_sub::wrap_cloned_frag_or_leaf(
        scope,
        global,
        (!is_main_doc).then_some(this_doc),
        target_rid,
        cn_nid,
        nt,
    );
    let co = as_obj(c)?;
    let fast_od = !is_main_doc
        && target_rid != 0
        && matches!(
            crate::dom_wrapper::cached_realm_doc_flags(scope),
            Some((1 | 2, _))
        )
        && crate::dom_wrapper::iframe_fast_doc_for_rid(scope, target_rid)
            .is_some_and(|d| d.strict_equals(this_doc.into()));
    if !is_main_doc {
        if fast_od {
            crate::webidl::core::v8_util::priv_set(
                scope,
                co,
                crate::webidl::core::v8_util::PRIV_OWNER_DOC,
                this_doc.into(),
            );
        } else {
            crate::webidl::core::v8_util::owner_doc_set(scope, global, co.into(), this_doc.into());
        }
    }
    if !ce_nids.is_empty() {
        let reg_opt = if is_main_doc {
            super::super::custom_elements_core::fast_prop(scope, global, b"customElements")
                .and_then(as_obj)
        } else {
            super::super::custom_elements_core::fast_prop(
                scope,
                this_doc,
                b"_customElementRegistry",
            )
            .and_then(as_obj)
        };
        if let Some(reg_obj) = reg_opt {
            let od_stamp = if fast_od
                && !super::super::custom_elements_core::ce_binds_active_fast(scope)
                && super::super::custom_elements_core::cer_has_defs(scope, reg_obj)
            {
                for &nid_i in &ce_nids {
                    if let Some(el) = wrap_nid_obj_fast(scope, global, nid_i) {
                        crate::webidl::core::v8_util::priv_set(
                            scope,
                            el,
                            crate::webidl::core::v8_util::PRIV_OWNER_DOC,
                            this_doc.into(),
                        );
                    }
                }
                None
            } else {
                (!is_main_doc).then_some(this_doc.into())
            };
            super::super::custom_elements_core::upgrade_ce_nids_direct(
                scope, global, &ce_nids, reg_opt, od_stamp, true,
            );
        }
    }
    Some(c)
}
