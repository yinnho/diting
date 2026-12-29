//! Centralized, idempotent runtime teardown for unloaded / navigated /
//! detached `<iframe>` browsing contexts (Track 2.2).
//!
//! Severs all strong top-realm V8 retainers (`MutationObserver`,
//! `ResizeObserver`, `IntersectionObserver`, `PerformanceObserver`,
//! `MediaQueryList`, `adoptedStyleSheets`, CSS Animations / Transitions, WAAPI,
//! nested `frameRegs`, CustomElementRegistry table, pending timers & rAF) and
//! purges dead per-node Rust side-tables (`DomCore`, `ext_sheets`, canvas
//! bitmaps) so disposed iframe realms and orphan DOM subtrees become
//! immediately reclaimable by V8 GC + `DomTree::free_subtree`.

use std::collections::HashSet;

use diting_dom::{NodeData, NodeId};
use v8::Local;

use crate::dom_direct::with_dom_tree_ref;
use crate::webidl::anim::anim_api::PRIV_ANIM_CTX;
use crate::webidl::anim::anim_lifecycle::{
    ST_ANIM_CAPPED_TAIL, ST_ANIM_DEFERRED, ST_ANIM_PENDING, ST_ANIM_SWEEP_WORK, ST_ANIM_TRACKED,
    ST_TRANS_PENDING, ST_TRANS_TRACKED, st_arr, st_map, st_set,
};
use crate::webidl::anim::anim_state::eff_slot_of;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_bool, idx_f64, idx_map, idx_obj, idx_set, priv_delete, priv_get,
    priv_get_arr, priv_get_map, priv_get_obj, priv_get_val_obj, priv_has, priv_set, prop_arr,
    prop_fn, prop_map, prop_obj, prop_set, set_prop_bool, set_prop_i32,
};
use crate::webidl::core::value_families::call_method;
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::perf::perf_entries::{ST_PO_LIVE, read_st as read_perf_st};
use crate::webidl::perf::timer_wheel::{
    ST_CLEARED, ST_HEAP, ST_INTERVALS, timer_arm_next, timer_push,
};

const PRIV_IFRAME_DOM_PURGED: &[u8] = b"diting#iframeDomPurged";

/// Collected `NodeId` metadata for an unloaded iframe's orphan DOM subtree.
#[derive(Default)]
struct SubtreeInfo {
    all_nids: HashSet<u32>,
    shadow_host_nids: Vec<u32>,
    link_hrefs: Vec<String>,
}

fn collect_iframe_subtree_info(scope: &v8::PinScope<'_, '_>, root_nid: i32) -> SubtreeInfo {
    let mut info = SubtreeInfo::default();
    if root_nid < 0 {
        return info;
    }
    let _ = with_dom_tree_ref(scope, |dom| {
        let view = dom.0.read_view();
        let mut stack: Vec<NodeId> = vec![NodeId::new(root_nid as u32)];
        while let Some(id) = stack.pop() {
            if !info.all_nids.insert(id.raw()) || info.all_nids.len() > 200_000 {
                continue;
            }
            if let Some(node) = view.get(id) {
                let mut child = node.first_child;
                while let Some(cid) = child {
                    if cid == id {
                        break;
                    }
                    stack.push(cid);
                    child = view.get(cid).and_then(|c| c.next_sibling);
                }
                if let NodeData::Element {
                    name,
                    attrs,
                    template_contents,
                    ..
                } = &node.data
                {
                    if let Some(tc) = template_contents {
                        stack.push(*tc);
                    }
                    if str::eq_ignore_ascii_case(&name.local, "link")
                        && let Some(href) = attrs
                            .iter()
                            .find(|a| str::eq_ignore_ascii_case(&a.name.local, "href"))
                            .map(|a| a.value.trim())
                        && !href.is_empty()
                    {
                        info.link_hrefs.push(href.to_string());
                    } else if str::eq_ignore_ascii_case(&name.local, "style") {
                        let mut tc = node.first_child;
                        while let Some(tid) = tc {
                            let Some(tn) = view.get(tid) else { break };
                            if let NodeData::Text { contents: s } = &tn.data {
                                crate::document::extract_css_import_urls(s, &mut info.link_hrefs);
                            }
                            tc = tn.next_sibling;
                        }
                    }
                }
            }
            if let Some(sr) = view.shadow_root(id) {
                info.shadow_host_nids.push(id.raw());
                stack.push(sr);
            }
        }
    });
    info
}

pub(super) fn is_val_from_iframe<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    win_opt: Option<Local<'_, v8::Object>>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
) -> bool {
    let Some(obj) = as_obj(val) else {
        return false;
    };
    if let Some(win) = win_opt {
        if obj.strict_equals(win.into()) {
            return true;
        }
        if priv_get_obj(scope, obj, super::iframe_win_native::PRIV_FN_REALM_WIN).is_some_and(|w| {
            w.strict_equals(win.into())
                || priv_get(scope, w, super::iframe_context::PRIV_IFRAME_DISPOSED)
                    .is_some_and(|v| v.boolean_value(scope))
        }) {
            return true;
        }
    }
    if let Some(child_ctx) = child_ctx_opt
        && obj
            .get_creation_context(scope)
            .is_some_and(|c| c == child_ctx)
    {
        return true;
    }
    if let Some(win) = win_opt
        && super::iframe_context::object_iframe_win(scope, top_global, obj)
            .is_some_and(|w| w.strict_equals(win.into()))
    {
        return true;
    }
    false
}

pub(super) fn is_node_in_unloaded_iframe(
    scope: &mut v8::PinScope<'_, '_>,
    node_obj: Local<'_, v8::Object>,
    subtree_nids: &HashSet<u32>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    disposed_rid: u32,
) -> bool {
    if (!subtree_nids.is_empty() || disposed_rid != 0)
        && let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, node_obj)
        && nid >= 0
    {
        if !subtree_nids.is_empty() && subtree_nids.contains(&(nid as u32)) {
            return true;
        }
        if disposed_rid != 0 && crate::dom_wrapper::node_creation_realm(scope, nid) == disposed_rid
        {
            return true;
        }
    }
    if let Some(old_doc) = old_doc_opt {
        if node_obj.strict_equals(old_doc.into()) {
            return true;
        }
        if prop_obj(scope, node_obj, "_ownerDoc")
            .or_else(|| prop_obj(scope, node_obj, "ownerDocument"))
            .is_some_and(|d| d.strict_equals(old_doc.into()))
        {
            return true;
        }
    }
    if let Some(host) = prop_obj(scope, node_obj, "host") {
        if (!subtree_nids.is_empty() || disposed_rid != 0)
            && let Some(hnid) = crate::dom_wrapper::dom_node_nid(scope, host)
            && hnid >= 0
        {
            if !subtree_nids.is_empty() && subtree_nids.contains(&(hnid as u32)) {
                return true;
            }
            if disposed_rid != 0
                && crate::dom_wrapper::node_creation_realm(scope, hnid) == disposed_rid
            {
                return true;
            }
        }
        if let Some(old_doc) = old_doc_opt
            && prop_obj(scope, host, "_ownerDoc")
                .or_else(|| prop_obj(scope, host, "ownerDocument"))
                .is_some_and(|d| d.strict_equals(old_doc.into()))
        {
            return true;
        }
    }
    false
}

fn cleanup_mutation_observers(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
    subtree_nids: &HashSet<u32>,
) {
    let by_id = prop_map(scope, top_global, "__moById");
    let mut dead_moids: HashSet<u32> = HashSet::new();
    if let Some(map) = by_id
        && map.size() > 0
        && (win_opt.is_some() || child_ctx_opt.is_some())
    {
        let flat = map.as_array(scope);
        let mut i = 0u32;
        while i + 1 < flat.length() {
            let moid_v = flat.get_index(scope, i);
            let obs_v = flat.get_index(scope, i + 1);
            i += 2;
            let (Some(moid_u), Some(obs)) = (
                moid_v.and_then(|v| v.uint32_value(scope)),
                obs_v.and_then(as_obj),
            ) else {
                continue;
            };
            let cb_dead = priv_get(scope, obs, b"diting:mo_cb").is_some_and(|cb| {
                is_val_from_iframe(scope, top_global, cb, win_opt, child_ctx_opt)
            });
            let obs_dead =
                is_val_from_iframe(scope, top_global, obs.into(), win_opt, child_ctx_opt);
            if cb_dead || obs_dead {
                dead_moids.insert(moid_u);
            }
        }
    }
    if dead_moids.is_empty() && subtree_nids.is_empty() {
        return;
    }
    let Some((removed_moids, remaining_cnt)) = crate::dom_core::with_dom_core_ref(scope, |c| {
        c.mo_prune_subtree_and_ids(subtree_nids, &dead_moids)
    }) else {
        return;
    };
    let mut all_removed = dead_moids;
    all_removed.extend(removed_moids);
    if all_removed.is_empty() {
        return;
    }
    for moid_u in all_removed {
        let moid_v: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, moid_u).into();
        if let Some(map) = by_id {
            let _ = map.delete(scope, moid_v);
        }
        crate::webidl::dom::intersection_api::observer_cache::mo_full_set_update(
            scope, top_global, moid_v, false,
        );
    }
    let cnt_v: Local<v8::Value> = v8::Integer::new(scope, remaining_cnt).into();
    set_prop(scope, top_global, "__moCount", cnt_v);
    crate::dom_wrapper::requeue_deferred_mo_gc(scope);
}

fn cleanup_resize_observers(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    subtree_nids: &HashSet<u32>,
    disposed_rid: u32,
) {
    let Some(ctx) = priv_get_arr(scope, top_global, b"diting#g:ro_ctx") else {
        return;
    };
    let Some(live) = idx_arr(scope, ctx, 4) else {
        return;
    };
    let len = live.length();
    if len == 0 {
        return;
    }
    let mut write_i = 0u32;
    for i in 0..len {
        let Some(ro) = idx_obj(scope, live, i) else {
            continue;
        };
        let owned_by_iframe =
            prop_fn(scope, ro, "_callback").is_some_and(|cb| {
                is_val_from_iframe(scope, top_global, cb.into(), win_opt, child_ctx_opt)
            }) || is_val_from_iframe(scope, top_global, ro.into(), win_opt, child_ctx_opt);
        if owned_by_iframe {
            set_prop_bool(scope, ro, "_connected", false);
            if let Some(s) = prop_set(scope, ro, "_targets") {
                s.clear();
            }
            if let Some(s) = prop_set(scope, ro, "_pending") {
                s.clear();
            }
            if let Some(m) = prop_map(scope, ro, "_sent") {
                m.clear();
            }
            if let Some(m) = prop_map(scope, ro, "_boxes") {
                m.clear();
            }
            continue;
        }
        let mut drop_ro = false;
        if (!subtree_nids.is_empty() || old_doc_opt.is_some() || disposed_rid != 0)
            && let Some(targets) = prop_set(scope, ro, "_targets")
            && targets.size() > 0
        {
            let tarr = targets.as_array(scope);
            let mut dead_els: Vec<Local<v8::Value>> = Vec::new();
            for j in 0..tarr.length() {
                if let Some(el) = idx_obj(scope, tarr, j)
                    && is_node_in_unloaded_iframe(
                        scope,
                        el,
                        subtree_nids,
                        old_doc_opt,
                        disposed_rid,
                    )
                {
                    dead_els.push(el.into());
                }
            }
            if !dead_els.is_empty() {
                let pending = prop_set(scope, ro, "_pending");
                let sent = prop_map(scope, ro, "_sent");
                let boxes = prop_map(scope, ro, "_boxes");
                for el in dead_els {
                    let _ = targets.delete(scope, el);
                    if let Some(p) = pending {
                        let _ = p.delete(scope, el);
                    }
                    if let Some(m) = sent {
                        let _ = m.delete(scope, el);
                    }
                    if let Some(m) = boxes {
                        let _ = m.delete(scope, el);
                    }
                }
                if targets.size() == 0 {
                    drop_ro = true;
                }
            }
        }
        if !drop_ro {
            if write_i != i {
                live.set_index(scope, write_i, ro.into());
            }
            write_i += 1;
        }
    }
    if write_i < len {
        set_prop_i32(scope, live.into(), "length", write_i as i32);
    }
    if write_i == 0 {
        disconnect_top_doc_wired_mo(scope, top_global, b"diting#ro_wired");
    }
}

fn disconnect_top_doc_wired_mo(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    slot_key: &[u8],
) {
    let Some(doc) = prop_obj(scope, top_global, "document") else {
        return;
    };
    let Some(root_node) =
        prop_obj(scope, doc, "documentElement").or_else(|| prop_obj(scope, doc, "body"))
    else {
        return;
    };
    let root_raw =
        crate::webidl::core::dispatch::unwrap_platform_proxy(scope, root_node).unwrap_or(root_node);
    if let Some(mo) = priv_get_obj(scope, root_raw, slot_key) {
        let _ = call_method(scope, mo, "disconnect", &[]);
        priv_delete(scope, root_raw, slot_key);
    }
}

fn cleanup_intersection_observers(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    subtree_nids: &HashSet<u32>,
    disposed_rid: u32,
) {
    let Some(ctx_arr) = priv_get_arr(scope, top_global, b"diting#g:io_ctx") else {
        return;
    };
    let Some(live_arr) = idx_arr(scope, ctx_arr, 0) else {
        return;
    };
    let len = live_arr.length();
    if len == 0 {
        return;
    }
    let nul: Local<v8::Value> = v8::null(scope).into();
    let mut write_i = 0u32;
    for i in 0..len {
        let Some(obs) = idx_obj(scope, live_arr, i) else {
            continue;
        };
        let Some(st) = priv_get_obj(scope, obs, b"diting:io_st") else {
            if write_i != i {
                live_arr.set_index(scope, write_i, obs.into());
            }
            write_i += 1;
            continue;
        };
        let owner_matches = win_opt.is_some_and(|w| {
            prop_obj(scope, st, "ownerWin").is_some_and(|ow| ow.strict_equals(w.into()))
        });
        let cb_matches = prop_fn(scope, st, "callback").is_some_and(|cb| {
            is_val_from_iframe(scope, top_global, cb.into(), win_opt, child_ctx_opt)
        });
        let obs_matches = is_val_from_iframe(scope, top_global, obs.into(), win_opt, child_ctx_opt);
        let root_matches = prop_obj(scope, st, "root").is_some_and(|r| {
            is_node_in_unloaded_iframe(scope, r, subtree_nids, old_doc_opt, disposed_rid)
        });
        if owner_matches || cb_matches || obs_matches || root_matches {
            set_prop_bool(scope, st, "connected", false);
            set_prop_bool(scope, st, "queued", false);
            set_prop_bool(scope, st, "hasIframeTarget", false);
            set_prop(scope, st, "root", nul);
            set_prop(scope, st, "ownerWin", nul);
            if let Some(s) = prop_set(scope, st, "targets") {
                s.clear();
            }
            if let Some(s) = prop_set(scope, st, "pending") {
                s.clear();
            }
            if let Some(m) = prop_map(scope, st, "sent") {
                m.clear();
            }
            if let Some(m) = prop_map(scope, st, "lastTimes") {
                m.clear();
            }
            continue;
        }
        let mut drop_io = false;
        if (!subtree_nids.is_empty() || old_doc_opt.is_some() || disposed_rid != 0)
            && let Some(tset) = prop_set(scope, st, "targets")
            && tset.size() > 0
        {
            let tarr = tset.as_array(scope);
            let mut dead_els: Vec<Local<v8::Value>> = Vec::new();
            for j in 0..tarr.length() {
                if let Some(el) = idx_obj(scope, tarr, j)
                    && is_node_in_unloaded_iframe(
                        scope,
                        el,
                        subtree_nids,
                        old_doc_opt,
                        disposed_rid,
                    )
                {
                    dead_els.push(el.into());
                }
            }
            if !dead_els.is_empty() {
                let pset = prop_set(scope, st, "pending");
                let sent = prop_map(scope, st, "sent");
                let ltimes = prop_map(scope, st, "lastTimes");
                for el in dead_els {
                    let _ = tset.delete(scope, el);
                    if let Some(p) = pset {
                        let _ = p.delete(scope, el);
                    }
                    if let Some(m) = sent {
                        let _ = m.delete(scope, el);
                    }
                    if let Some(m) = ltimes {
                        let _ = m.delete(scope, el);
                    }
                }
                if tset.size() == 0 {
                    set_prop_bool(scope, st, "queued", false);
                    set_prop_bool(scope, st, "hasIframeTarget", false);
                    drop_io = true;
                }
            }
        }
        if !drop_io {
            if write_i != i {
                live_arr.set_index(scope, write_i, obs.into());
            }
            write_i += 1;
        }
    }
    if write_i < len {
        set_prop_i32(scope, live_arr.into(), "length", write_i as i32);
    }
    if write_i == 0 {
        disconnect_top_doc_wired_mo(scope, top_global, b"diting:io_wired");
    }
}

fn cleanup_perf_observers(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
) {
    if win_opt.is_none() && child_ctx_opt.is_none() {
        return;
    }
    let Some(slot_v) = priv_get(scope, top_global, b"diting:perf_slot") else {
        return;
    };
    let Some(st) = read_perf_st(scope, top_global, slot_v) else {
        return;
    };
    let Some(live) = idx_arr(scope, st, ST_PO_LIVE) else {
        return;
    };
    let len = live.length();
    if len == 0 {
        return;
    }
    let top_perf = prop_obj(scope, top_global, "performance");
    let mut target_perfs: Vec<Local<v8::Object>> = Vec::with_capacity(4);
    if let Some(win) = win_opt {
        if let Some(bp) = super::iframe_runner::iframe_backing_perf(scope, win)
            && !top_perf.is_some_and(|tp| bp.strict_equals(tp.into()))
        {
            target_perfs.push(bp);
        }
        if let Some(wp) = prop_obj(scope, win, "performance") {
            if let Some(raw) = priv_get_obj(scope, wp, b"diting#rawPerf")
                && !top_perf.is_some_and(|tp| raw.strict_equals(tp.into()))
            {
                target_perfs.push(raw);
            }
            if !top_perf.is_some_and(|tp| wp.strict_equals(tp.into())) {
                target_perfs.push(wp);
            }
        }
    }
    if let Some(child_ctx) = child_ctx_opt
        && let Some(cp) = prop_obj(scope, child_ctx.global(scope), "performance")
    {
        if let Some(raw) = priv_get_obj(scope, cp, b"diting#rawPerf")
            && !top_perf.is_some_and(|tp| raw.strict_equals(tp.into()))
        {
            target_perfs.push(raw);
        }
        if !top_perf.is_some_and(|tp| cp.strict_equals(tp.into())) {
            target_perfs.push(cp);
        }
    }

    let mut write_i = 0u32;
    for i in 0..len {
        let Some(obs) = live.get_index(scope, i) else {
            continue;
        };
        let Some(rec) = priv_get_val_obj(scope, obs, b"diting#po_rec") else {
            if write_i != i {
                live.set_index(scope, write_i, obs);
            }
            write_i += 1;
            continue;
        };
        let cb_matches = prop_fn(scope, rec, "cb").is_some_and(|cb| {
            is_val_from_iframe(scope, top_global, cb.into(), win_opt, child_ctx_opt)
        });
        let obs_matches = is_val_from_iframe(scope, top_global, obs, win_opt, child_ctx_opt);
        let perf_matches = prop_obj(scope, rec, "targetPerf")
            .is_some_and(|tp| target_perfs.iter().any(|p| p.strict_equals(tp.into())));
        if cb_matches || obs_matches || perf_matches {
            if let Some(ts) = prop_set(scope, rec, "types") {
                ts.clear();
            }
            if let Some(q) = prop_arr(scope, rec, "queue") {
                set_prop_i32(scope, q.into(), "length", 0);
            }
            set_prop_bool(scope, rec, "forceKick", false);
            continue;
        }
        if write_i != i {
            live.set_index(scope, write_i, obs);
        }
        write_i += 1;
    }
    if write_i < len {
        set_prop_i32(scope, live.into(), "length", write_i as i32);
    }
}

fn compact_mql_array(
    scope: &mut v8::PinScope<'_, '_>,
    arr: Local<'_, v8::Array>,
    win_opt: Option<Local<'_, v8::Object>>,
) {
    let len = arr.length();
    if len == 0 {
        return;
    }
    let mut write_i = 0u32;
    for i in 0..len {
        let Some(mq) = idx_obj(scope, arr, i) else {
            continue;
        };
        let dead = priv_get_obj(scope, mq, b"diting#mql:ownerWin").is_some_and(|ow| {
            win_opt.is_some_and(|w| ow.strict_equals(w.into()))
                || !super::iframe_proxy::is_iframe_win_live(scope, ow)
        });
        if dead {
            continue;
        }
        if write_i != i {
            arr.set_index(scope, write_i, mq.into());
        }
        write_i += 1;
    }
    if write_i < len {
        set_prop_i32(scope, arr.into(), "length", write_i as i32);
    }
}

fn cleanup_media_query_lists(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
) {
    let Some(st) = priv_get_arr(scope, top_global, b"diting#g:mq_state") else {
        return;
    };
    let reg_empty = idx_arr(scope, st, 1).is_none_or(|reg| {
        compact_mql_array(scope, reg, win_opt);
        reg.length() == 0
    });
    let pend_empty = idx_arr(scope, st, 4).is_none_or(|pending| {
        compact_mql_array(scope, pending, win_opt);
        pending.length() == 0
    });
    if reg_empty
        && pend_empty
        && let Some(mo) = idx_obj(scope, st, 2)
    {
        let _ = call_method(scope, mo, "disconnect", &[]);
        let fv = v8::Boolean::new(scope, false);
        st.set_index(scope, 2, fv.into());
    }
}

fn cleanup_animations_and_transitions(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    win_opt: Option<Local<'_, v8::Object>>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
    subtree_nids: &HashSet<u32>,
    disposed_rid: u32,
) {
    if let Some(state) = priv_get_arr(scope, top_global, b"diting#g:anim_state") {
        // 1. ST_ANIM_TRACKED (Map<nid, entry>)
        if let Some(tracked) = st_map(scope, state, ST_ANIM_TRACKED)
            && tracked.size() > 0
        {
            let flat = tracked.as_array(scope);
            let mut i = 0u32;
            while i + 1 < flat.length() {
                let nid_v = flat.get_index(scope, i);
                let ent_v = flat.get_index(scope, i + 1);
                i += 2;
                let (Some(nid_v), Some(entry)) = (nid_v, ent_v.and_then(as_obj)) else {
                    continue;
                };
                let hit = nid_v
                    .uint32_value(scope)
                    .is_some_and(|n| subtree_nids.contains(&n))
                    || prop_obj(scope, entry, "el").is_some_and(|el| {
                        is_node_in_unloaded_iframe(
                            scope,
                            el,
                            subtree_nids,
                            old_doc_opt,
                            disposed_rid,
                        )
                    });
                if !hit {
                    continue;
                }
                for tk in ["endTimer", "iterTimer"] {
                    if let Some(tid) =
                        get_prop(scope, entry, tk).filter(|v| !v.is_null_or_undefined())
                    {
                        let _ = call_global(scope, top_global, "clearTimeout", &[tid]);
                    }
                }
                let _ = tracked.delete(scope, nid_v);
            }
        }

        // 2. ST_TRANS_TRACKED (Map<nid, tr>)
        if let Some(tracked) = st_map(scope, state, ST_TRANS_TRACKED)
            && tracked.size() > 0
        {
            let flat = tracked.as_array(scope);
            let mut i = 0u32;
            while i + 1 < flat.length() {
                let nid_v = flat.get_index(scope, i);
                let tr_v = flat.get_index(scope, i + 1);
                i += 2;
                let (Some(nid_v), Some(tr)) = (nid_v, tr_v.and_then(as_obj)) else {
                    continue;
                };
                let hit = nid_v
                    .uint32_value(scope)
                    .is_some_and(|n| subtree_nids.contains(&n))
                    || prop_obj(scope, tr, "el").is_some_and(|el| {
                        is_node_in_unloaded_iframe(
                            scope,
                            el,
                            subtree_nids,
                            old_doc_opt,
                            disposed_rid,
                        )
                    });
                if !hit {
                    continue;
                }
                if let Some(timers) = prop_map(scope, tr, "timers") {
                    let tflat = timers.as_array(scope);
                    let mut j = 0u32;
                    while j + 1 < tflat.length() {
                        if let Some(t) = idx_obj(scope, tflat, j + 1) {
                            for k in ["run", "start", "end"] {
                                if let Some(tid) =
                                    get_prop(scope, t, k).filter(|v| !v.is_null_or_undefined())
                                {
                                    let _ = call_global(scope, top_global, "clearTimeout", &[tid]);
                                }
                            }
                            if let Some(ao) = prop_obj(scope, t, "animObj") {
                                crate::webidl::anim::anim_trans_flush::remove_native_css_transition(
                                    scope, ao,
                                );
                                let nv: Local<v8::Value> = v8::null(scope).into();
                                set_prop(scope, t, "animObj", nv);
                            }
                        }
                        j += 2;
                    }
                    timers.clear();
                }
                let _ = tracked.delete(scope, nid_v);
            }
        }

        let detached_frame_el = old_doc_opt
            .and_then(|d| prop_obj(scope, d, "_iframeEl"))
            .filter(|fe| !crate::webidl::core::v8_util::prop_bool(scope, *fe, "isConnected"));

        // 3. Pending / Deferred / Capped-tail Sets
        for slot_idx in [
            ST_ANIM_DEFERRED,
            ST_ANIM_PENDING,
            ST_TRANS_PENDING,
            ST_ANIM_CAPPED_TAIL,
        ] {
            if let Some(set) = st_set(scope, state, slot_idx)
                && set.size() > 0
            {
                if let Some(fe) = detached_frame_el {
                    let _ = set.delete(scope, fe.into());
                }
                if set.size() > 0 {
                    let arr = set.as_array(scope);
                    for i in 0..arr.length() {
                        if let Some(el) = idx_obj(scope, arr, i)
                            && is_node_in_unloaded_iframe(
                                scope,
                                el,
                                subtree_nids,
                                old_doc_opt,
                                disposed_rid,
                            )
                        {
                            let _ = set.delete(scope, el.into());
                        }
                    }
                }
            }
        }

        // 4. ST_ANIM_SWEEP_WORK (Array of Element or `{ _animSolo: Element }`)
        if let Some(work) = st_arr(scope, state, ST_ANIM_SWEEP_WORK)
            && work.length() > 0
        {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            for i in 0..work.length() {
                let Some(item) = idx_obj(scope, work, i) else {
                    continue;
                };
                let target = prop_obj(scope, item, "_animSolo").unwrap_or(item);
                let is_detached_fe =
                    detached_frame_el.is_some_and(|fe| target.strict_equals(fe.into()));
                if is_detached_fe
                    || is_node_in_unloaded_iframe(
                        scope,
                        target,
                        subtree_nids,
                        old_doc_opt,
                        disposed_rid,
                    )
                {
                    work.set_index(scope, i, undef);
                }
            }
        }
    }

    // 5. WAAPI `PRIV_ANIM_CTX` (`actx[5]` live Array)
    if let Some(actx) = priv_get_arr(scope, top_global, PRIV_ANIM_CTX)
        && let Some(live) = idx_arr(scope, actx, 5)
        && live.length() > 0
    {
        let len = live.length();
        let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        let mut write_i = 0u32;
        for i in 0..len {
            let Some(a) = idx_obj(scope, live, i) else {
                continue;
            };
            let target_dead = eff_slot_of(scope, actx, a)
                .and_then(|es| prop_obj(scope, es, "target"))
                .is_some_and(|el| {
                    is_node_in_unloaded_iframe(scope, el, subtree_nids, old_doc_opt, disposed_rid)
                });
            let self_dead = prop_obj(scope, a, "self").is_some_and(|s| {
                is_val_from_iframe(scope, top_global, s.into(), win_opt, child_ctx_opt)
            });
            if target_dead || self_dead {
                for tk in ["frame", "timer"] {
                    if let Some(tid) = get_prop(scope, a, tk)
                        .filter(|v| v.int32_value(scope).is_some_and(|n| n != 0))
                    {
                        let _ = call_global(scope, top_global, "clearTimeout", &[tid]);
                        set_prop(scope, a, tk, zero);
                    }
                }
                continue;
            }
            if write_i != i {
                live.set_index(scope, write_i, a.into());
            }
            write_i += 1;
        }
        if write_i < len {
            set_prop_i32(scope, live.into(), "length", write_i as i32);
        }
    }
}

pub(super) fn cleanup_nested_frame_regs(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
) {
    let Some(win) = win_opt else {
        return;
    };
    let Some(child_frames) = prop_arr(scope, win, "__ditingFrames") else {
        return;
    };
    let ir_st = crate::webidl::dom::domcore_node::sr_slot_arr(scope, top_global)
        .and_then(|a| idx_arr(scope, a, 5));
    if ir_st
        .and_then(|st| idx_arr(scope, st, 0))
        .is_some_and(|top_reg| child_frames.strict_equals(top_reg.into()))
    {
        return;
    }
    let len = child_frames.length().min(256);
    let by_id = ir_st.and_then(|st| idx_map(scope, st, 2));
    let mut sub_wins: Vec<Local<v8::Object>> = Vec::new();
    for i in 0..len {
        if let Some(f) = idx_obj(scope, child_frames, i) {
            let fnid = crate::dom_wrapper::dom_node_nid(scope, f);
            super::iframe_context::set_registered_frame_nid(scope, fnid.filter(|&n| n >= 0), false);
            if let Some(by_id) = by_id
                && let Some(nid) = fnid
                && nid >= 0
            {
                let fk = v8_str(scope, &format!("iframe-{nid}"));
                let _ = by_id.delete(scope, fk.into());
            }
            if let Some(cw) = prop_obj(scope, f, "_iframeWin")
                && !cw.strict_equals(win.into())
            {
                sub_wins.push(cw);
            }
        }
    }
    set_prop_i32(scope, child_frames.into(), "length", 0);
    if let Some(fregs) = ir_st.and_then(|st| idx_set(scope, st, 1)) {
        let _ = fregs.delete(scope, child_frames.into());
    }
    for cw in sub_wins {
        cleanup_nested_frame_regs(scope, top_global, Some(cw));
    }
}

pub(super) fn timer_handler_belongs_to_iframe(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    handler: Local<'_, v8::Value>,
    win_opt: Option<Local<'_, v8::Object>>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
) -> bool {
    let Some(ho) = as_obj(handler) else {
        return false;
    };
    if let Some(win) = win_opt {
        for slot in [
            super::iframe_win::PRIV_TIMER_OWNER_WIN,
            super::iframe_win::PRIV_TIMER_REALM_WIN,
        ] {
            if priv_get_obj(scope, ho, slot).is_some_and(|w| w.strict_equals(win.into())) {
                return true;
            }
        }
    }
    is_val_from_iframe(scope, top_global, handler, win_opt, child_ctx_opt)
}

fn cleanup_iframe_timers_and_raf(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
) {
    if win_opt.is_none() && child_ctx_opt.is_none() {
        return;
    }
    // 1. Timer heap & ST_INTERVALS
    if let Some((slot_v, st, _sc)) =
        crate::webidl::perf::timer_belt::lookup_timer_belt(scope, top_global)
        && let Some(heap) = idx_arr(scope, st, ST_HEAP)
        && heap.length() > 0
    {
        let intervals = idx_set(scope, st, ST_INTERVALS);
        let cleared = idx_set(scope, st, ST_CLEARED);
        let len = heap.length();
        let mut kept: Vec<(Local<v8::Object>, f64, f64)> = Vec::new();
        let mut removed_any = false;
        let k_d = v8_str(scope, "d");
        for i in 0..len {
            let Some(entry) = idx_obj(scope, heap, i) else {
                continue;
            };
            let is_dead = entry.get_index(scope, 3).is_some_and(|fv| {
                if let Some(fcfg) = as_arr(fv) {
                    let is_iv = idx_bool(scope, fcfg, 1);
                    let id_v_opt = fcfg.get_index(scope, 2);
                    let already_cleared = if let Some(id_v) = id_v_opt {
                        if is_iv {
                            intervals.and_then(|s| s.has(scope, id_v)) != Some(true)
                        } else {
                            let cl = cleared.and_then(|s| s.has(scope, id_v)) == Some(true);
                            if cl && let Some(cs) = cleared {
                                let _ = cs.delete(scope, id_v);
                            }
                            cl
                        }
                    } else {
                        false
                    };
                    let hit = already_cleared
                        || fcfg.get_index(scope, 4).is_some_and(|h| {
                            timer_handler_belongs_to_iframe(
                                scope,
                                top_global,
                                h,
                                win_opt,
                                child_ctx_opt,
                            )
                        });
                    if hit
                        && is_iv
                        && let (Some(iv_set), Some(id_v)) = (intervals, id_v_opt)
                    {
                        let _ = iv_set.delete(scope, id_v);
                    }
                    hit
                } else {
                    timer_handler_belongs_to_iframe(scope, top_global, fv, win_opt, child_ctx_opt)
                }
            });
            if is_dead {
                removed_any = true;
            } else {
                let d = entry
                    .get(scope, k_d.into())
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let s = idx_f64(scope, entry, 2).unwrap_or(0.0);
                kept.push((entry, d, s));
            }
        }
        if removed_any {
            set_prop_i32(scope, heap.into(), "length", 0);
            for (entry, d, s) in kept {
                timer_push(scope, heap, entry, d, s);
            }
            timer_arm_next(scope, top_global, slot_v, st);
        }
    }

    // 2. Pending requestAnimationFrame callbacks (`diting#s:raf_ctx`[2])
    if let Some(rctx) = priv_get_arr(scope, top_global, b"diting#s:raf_ctx")
        && let Some(pending) = idx_map(scope, rctx, 2)
        && pending.size() > 0
    {
        let flat = pending.as_array(scope);
        let mut dead_keys: Vec<Local<v8::Value>> = Vec::new();
        let mut i = 0u32;
        while i + 1 < flat.length() {
            let k = flat.get_index(scope, i);
            let cb = flat.get_index(scope, i + 1);
            i += 2;
            if let (Some(k), Some(cb)) = (k, cb)
                && timer_handler_belongs_to_iframe(scope, top_global, cb, win_opt, child_ctx_opt)
            {
                dead_keys.push(k);
            }
        }
        for k in dead_keys {
            let _ = pending.delete(scope, k);
        }
    }
}

fn cleanup_iframe_threaded_workers(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
) {
    if win_opt.is_none() && child_ctx_opt.is_none() {
        return;
    }
    let Some(map) = priv_get_map(scope, top_global, b"diting#g:threadedWorkers") else {
        return;
    };
    if map.size() == 0 {
        return;
    }
    let flat = map.as_array(scope);
    let mut to_terminate: Vec<Local<v8::Object>> = Vec::new();
    let mut i = 0u32;
    while i + 1 < flat.length() {
        let worker_v = flat.get_index(scope, i + 1);
        i += 2;
        let Some(worker) = worker_v.and_then(as_obj) else {
            continue;
        };
        let owner_matches = win_opt.is_some_and(|w| {
            priv_get_obj(
                scope,
                worker,
                crate::webidl::worker::worker_threaded::PRIV_WORKER_OWNER_WIN,
            )
            .is_some_and(|ow| ow.strict_equals(w.into()))
        });
        let realm_matches =
            is_val_from_iframe(scope, top_global, worker.into(), win_opt, child_ctx_opt);
        if owner_matches || realm_matches {
            to_terminate.push(worker);
        }
    }
    for worker in to_terminate {
        let _ = crate::webidl::worker::worker_threaded::try_threaded_worker_terminate(
            scope, top_global, worker,
        );
    }
}

fn ext_sheet_key_node_id(key: &str) -> Option<u32> {
    if !key.starts_with('\0') {
        return None;
    }
    let rest = key
        .strip_prefix("\0style:")
        .or_else(|| key.strip_prefix("\0style_imp:"))
        .or_else(|| key.strip_prefix("\0link:"))
        .or_else(|| key.strip_prefix("\0link_en:"))
        .or_else(|| key.strip_prefix("\0adopted_shadow:"))
        .or_else(|| key.strip_prefix("\0iframe_base:"))
        .or_else(|| key.strip_prefix("\0adopted_iframe:"))?;
    rest.parse::<u32>().ok()
}

/// Purge dead per-node Rust side-tables (`DomCore` maps, `ext_sheets` per-node
/// keys & unreferenced iframe stylesheet URLs including `@import` children,
/// GPU canvas textures, and `LayoutStyleHost` canvas pixel buffers).
fn purge_iframe_dom_side_tables_with_urls(
    scope: &v8::PinScope<'_, '_>,
    subtree_nids: &HashSet<u32>,
    dead_rids: &[u32],
    extra_dead_urls: &HashSet<String>,
    disposed_rid: u32,
) -> HashSet<String> {
    let mut evicted_urls: HashSet<String> = HashSet::new();
    if !subtree_nids.is_empty() || !dead_rids.is_empty() || !extra_dead_urls.is_empty() {
        let _ = crate::dom_core::with_dom_core_ref(scope, |core| {
            if !subtree_nids.is_empty() || !extra_dead_urls.is_empty() {
                if !subtree_nids.is_empty() || !dead_rids.is_empty() {
                    {
                        let mut ce_state = core.ce_state.borrow_mut();
                        if !ce_state.is_empty() {
                            for &raw in subtree_nids {
                                ce_state.remove(&NodeId::new(raw));
                            }
                            if !dead_rids.is_empty() {
                                ce_state.retain(|_, st| !dead_rids.contains(&st.registry));
                            }
                        }
                        core.has_ce.set(!ce_state.is_empty());
                    }
                    {
                        let mut ce_node_reg = core.ce_node_reg.borrow_mut();
                        if !ce_node_reg.is_empty() {
                            for &raw in subtree_nids {
                                ce_node_reg.remove(&NodeId::new(raw));
                            }
                            if !dead_rids.is_empty() {
                                ce_node_reg.retain(|_, rid| !dead_rids.contains(rid));
                            }
                        }
                    }
                    if !subtree_nids.is_empty() {
                        let mut started = core.already_started_scripts.borrow_mut();
                        if !started.is_empty() {
                            for &raw in subtree_nids {
                                started.remove(&NodeId::new(raw));
                            }
                        }
                    }
                }
                let mut dead_sheet_urls: HashSet<String> = extra_dead_urls.clone();
                let mut active_claim_urls: HashSet<String> = HashSet::new();
                {
                    let mut claims = core.sheet_link_claims.borrow_mut();
                    if !claims.is_empty() {
                        for &raw in subtree_nids {
                            if let Some(url) = claims.remove(&NodeId::new(raw))
                                && !url.is_empty()
                            {
                                dead_sheet_urls.insert(url);
                            }
                        }
                        if !dead_sheet_urls.is_empty() {
                            for active_url in claims.values() {
                                dead_sheet_urls.remove(active_url);
                                active_claim_urls.insert(active_url.clone());
                            }
                        }
                    }
                }
                let main_doc_url = crate::document::document_url(scope);
                let main_base = main_doc_url
                    .as_deref()
                    .and_then(|b| url::Url::parse(b).ok());
                let main_hrefs: Vec<String> = if !dead_sheet_urls.is_empty() {
                    crate::dom_direct::with_dom_tree_ref(scope, |dom| {
                        let mut out = Vec::new();
                        if let Ok(links) = dom.0.query_selector_all("link[href]") {
                            for lid in links {
                                if dom.0.is_connected(lid)
                                    && let Some(href) = dom
                                        .0
                                        .with_node(lid, |n| {
                                            n.get_attribute("href").map(str::to_string)
                                        })
                                        .flatten()
                                    && !href.is_empty()
                                {
                                    out.push(href);
                                }
                            }
                        }
                        if let Ok(styles) = dom.0.query_selector_all("style") {
                            for sid in styles {
                                if dom.0.is_connected(sid) {
                                    crate::document::extract_css_import_urls(
                                        &dom.0.text_content(sid),
                                        &mut out,
                                    );
                                }
                            }
                        }
                        out
                    })
                    .unwrap_or_default()
                } else {
                    Vec::new()
                };
                {
                    let mut sheets = core.ext_sheets.borrow_mut();
                    if !sheets.is_empty() {
                        if !dead_sheet_urls.is_empty() {
                            crate::document::expand_css_imports_in_sheets(
                                &mut dead_sheet_urls,
                                &sheets,
                            );
                            for h in &main_hrefs {
                                let ht = h.trim();
                                if let Some(ref b) = main_base
                                    && let Ok(abs) = b.join(ht)
                                {
                                    active_claim_urls.insert(abs.to_string());
                                } else if !ht.is_empty() {
                                    active_claim_urls.insert(ht.to_string());
                                }
                            }
                            if !active_claim_urls.is_empty() {
                                crate::document::expand_css_imports_in_sheets(
                                    &mut active_claim_urls,
                                    &sheets,
                                );
                                dead_sheet_urls.retain(|u| !active_claim_urls.contains(u));
                            }
                            if !main_hrefs.is_empty() {
                                dead_sheet_urls.retain(|u| {
                                    !main_hrefs.iter().any(|h| {
                                        let ht = h.trim();
                                        u == ht
                                            || (!ht.is_empty()
                                                && u.ends_with(ht.trim_start_matches('.')))
                                    })
                                });
                            }
                        }
                        sheets.retain(|k, _| {
                            if !dead_sheet_urls.is_empty() {
                                if dead_sheet_urls.contains(k) {
                                    return false;
                                }
                                if let Some(u) = k
                                    .strip_prefix("\0dirty_sheet:")
                                    .or_else(|| k.strip_prefix("\0rejected_sheet:"))
                                    && dead_sheet_urls.contains(u)
                                {
                                    return false;
                                }
                            }
                            ext_sheet_key_node_id(k).is_none_or(|nid| !subtree_nids.contains(&nid))
                        });
                    }
                }
                evicted_urls = dead_sheet_urls;
            }
            if !dead_rids.is_empty() {
                let mut obs = core.ce_observed.borrow_mut();
                for rid in dead_rids {
                    obs.remove(rid);
                }
            }
        });
    }
    if !subtree_nids.is_empty() || disposed_rid != 0 {
        crate::webidl::canvas::canvas2d_gpu::purge_gpu_canvases_for_iframe(
            scope,
            subtree_nids,
            disposed_rid,
        );
    }
    if !subtree_nids.is_empty() {
        let dead_c2d_nids: Vec<i32> = subtree_nids.iter().map(|&n| n as i32).collect();
        crate::webidl::canvas::canvas2d_raster::purge_c2d_native_for_nids(&dead_c2d_nids);
        crate::webidl::cssom::computed_style::cs_cache_evict_nids(scope, subtree_nids);
        let _ = crate::layout_host::with_layout_host_ref(scope, |h| {
            h.purge_dead_canvas_nodes(Some(subtree_nids));
        });
    }
    evicted_urls
}

fn cleanup_iframe_runtime_in_top_ctx(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    old_root_opt: Option<Local<'_, v8::Object>>,
) -> usize {
    let win_opt =
        win_opt.map(|w| super::iframe_context::unwrap_iframe_win(scope, Local::new(scope, w)));
    let child_ctx_opt =
        win_opt.and_then(|w| super::iframe_context::existing_child_context_for_win(scope, w));
    let disposed_rid = win_opt
        .map(|w| super::iframe_proto::win_realm_id(scope, w))
        .filter(|&r| r != 0)
        .or_else(|| {
            old_doc_opt
                .map(|d| super::iframe_proto::doc_realm_id(scope, d))
                .filter(|&r| r != 0)
        })
        .unwrap_or(0);

    let already_purged_dom =
        old_root_opt.is_some_and(|r| priv_has(scope, r, PRIV_IFRAME_DOM_PURGED));
    let subtree = if !already_purged_dom {
        old_root_opt
            .and_then(|r| crate::dom_wrapper::dom_node_nid(scope, r))
            .map(|rnid| collect_iframe_subtree_info(scope, rnid))
            .unwrap_or_default()
    } else {
        SubtreeInfo::default()
    };

    cleanup_mutation_observers(scope, top_global, win_opt, child_ctx_opt, &subtree.all_nids);
    cleanup_resize_observers(
        scope,
        top_global,
        win_opt,
        child_ctx_opt,
        old_doc_opt,
        &subtree.all_nids,
        disposed_rid,
    );
    cleanup_intersection_observers(
        scope,
        top_global,
        win_opt,
        child_ctx_opt,
        old_doc_opt,
        &subtree.all_nids,
        disposed_rid,
    );
    cleanup_perf_observers(scope, top_global, win_opt, child_ctx_opt);
    cleanup_media_query_lists(scope, top_global, win_opt);
    super::iframe_cleanup_extra::cleanup_adopted_stylesheets(
        scope,
        top_global,
        old_doc_opt,
        &subtree.all_nids,
        &subtree.shadow_host_nids,
        disposed_rid,
    );
    cleanup_animations_and_transitions(
        scope,
        top_global,
        old_doc_opt,
        win_opt,
        child_ctx_opt,
        &subtree.all_nids,
        disposed_rid,
    );
    cleanup_nested_frame_regs(scope, top_global, win_opt);
    let dead_rids = super::iframe_cleanup_extra::cleanup_iframe_custom_elements(
        scope,
        top_global,
        win_opt,
        child_ctx_opt,
        old_doc_opt,
    );
    cleanup_iframe_timers_and_raf(scope, top_global, win_opt, child_ctx_opt);
    cleanup_iframe_threaded_workers(scope, top_global, win_opt, child_ctx_opt);
    super::iframe_cleanup_extra::cleanup_iframe_message_ports(
        scope,
        top_global,
        win_opt,
        child_ctx_opt,
        old_doc_opt,
    );
    super::iframe_cleanup_extra::cleanup_iframe_broadcast_channels(
        scope,
        top_global,
        win_opt,
        child_ctx_opt,
        old_doc_opt,
    );
    super::iframe_cleanup_extra::cleanup_iframe_macrotask_queue(
        scope,
        top_global,
        win_opt,
        child_ctx_opt,
    );
    super::iframe_cleanup_extra::cleanup_scrolled_els(
        scope,
        top_global,
        old_doc_opt,
        &subtree.all_nids,
        disposed_rid,
    );
    super::iframe_cleanup_extra::cleanup_modal_and_closeables(
        scope,
        top_global,
        old_doc_opt,
        &subtree.all_nids,
        disposed_rid,
    );
    super::iframe_cleanup_extra::cleanup_live_ranges_and_node_iters(
        scope,
        top_global,
        win_opt,
        child_ctx_opt,
        old_doc_opt,
        &subtree.all_nids,
        disposed_rid,
    );
    super::iframe_cleanup_extra::cleanup_iframe_misc_retainers(
        scope,
        top_global,
        win_opt,
        child_ctx_opt,
        old_doc_opt,
        &subtree.all_nids,
        disposed_rid,
    );
    super::iframe_cleanup_extra::cleanup_iframe_nav_state(scope, win_opt);
    crate::webidl::worker::service_worker_clients::evict_sw_iframe_client(
        scope, top_global, win_opt,
    );

    let extra_dead_urls = super::iframe_cleanup_extra::collect_dead_iframe_sheet_urls(
        scope,
        top_global,
        old_doc_opt,
        win_opt,
        &subtree.link_hrefs,
    );
    let disposed_nodes = subtree.all_nids.len();
    if !already_purged_dom || !dead_rids.is_empty() || !extra_dead_urls.is_empty() {
        let evicted = purge_iframe_dom_side_tables_with_urls(
            scope,
            &subtree.all_nids,
            &dead_rids,
            &extra_dead_urls,
            disposed_rid,
        );
        super::iframe_cleanup_extra::evict_js_ext_sheets_map(scope, top_global, &evicted);
        if let Some(root) = old_root_opt
            && !already_purged_dom
        {
            let tv = v8::Boolean::new(scope, true);
            priv_set(scope, root, PRIV_IFRAME_DOM_PURGED, tv.into());
        }
    }
    crate::webidl::dom::custom_elements_core::reset_ce_binds_ever_if_empty(scope, top_global);
    let old_url =
        old_doc_opt.and_then(|d| crate::webidl::core::v8_util::prop_str(scope, d, "_url"));
    crate::document::prune_script_ctx_for_iframe(scope, &[], old_url.as_deref());
    crate::dom_wrapper::reap_stale_disposed_creation_realms(scope);
    if let Some(rnid) = old_root_opt
        .and_then(|r| crate::dom_wrapper::dom_node_nid(scope, r))
        .filter(|&n| n >= 0)
    {
        let _ = crate::layout_host::with_layout_host_ref(scope, |h| {
            h.purge_iframe_layout_caches(rnid);
        });
    }
    disposed_nodes
}

/// Centralized, idempotent teardown for an unloaded, navigated-away, or
/// detached `<iframe>` browsing context.
///
/// Switches into `top_global`'s V8 context if `scope` is currently entered in
/// a child iframe context so no temporary V8 values ever pin the dying child
/// context. Returns the number of newly purged orphan DOM nodes.
pub(crate) fn cleanup_iframe_runtime(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    old_root_opt: Option<Local<'_, v8::Object>>,
) -> usize {
    let cur_g = scope.get_current_context().global(scope);
    if !cur_g.strict_equals(top_global.into())
        && let Some(top_ctx) = top_global.get_creation_context(scope)
    {
        let top_scope = &mut v8::ContextScope::new(scope, top_ctx);
        return cleanup_iframe_runtime_in_top_ctx(
            top_scope,
            top_global,
            win_opt,
            old_doc_opt,
            old_root_opt,
        );
    }
    cleanup_iframe_runtime_in_top_ctx(scope, top_global, win_opt, old_doc_opt, old_root_opt)
}
