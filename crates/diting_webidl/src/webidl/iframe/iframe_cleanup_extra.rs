//! Additional top-realm retainer pruning and disposal-ordering helpers for
//! unloaded `<iframe>` browsing contexts (Track 2.2b).
//!
//! Split out of `iframe_cleanup.rs` and `htmlelem_iframe.rs` to keep both files
//! comfortably below the 1,500-line cap.

use std::collections::HashSet;

use v8::Local;

use super::iframe_cleanup::{
    is_node_in_unloaded_iframe, is_val_from_iframe, timer_handler_belongs_to_iframe,
};
use crate::webidl::anim::anim_api::PRIV_ANIM_CTX;
use crate::webidl::anim::anim_lifecycle::{
    ST_ANIM_TRACKED, ST_ANIM_WALK, ST_TRANS_TRACKED, st_arr, st_map,
};
use crate::webidl::core::v8_util::{
    as_arr, as_map, as_obj, as_set, idx_arr, idx_bool, idx_fn, idx_map, idx_obj, idx_set, istr,
    priv_delete, priv_get, priv_get_arr, priv_get_map, priv_get_obj, priv_get_set, priv_set,
    prop_arr, prop_map, prop_obj, prop_set, prop_str, prop_u32, set_prop_i32,
};
use crate::webidl::core::value_families::call_method;
use crate::webidl::dom::custom_elements_core::ST_REG_OBJECTS;
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::read_patch_slot;
use crate::webidl::perf::nav_core::PRIV_NAV_WRAPPER;
use crate::webidl::perf::timer_wheel::{ST_MT_QUEUE, ST_NOOP, ST_SCALARS};

const PRIV_SCROLLED_ELS: &[u8] = b"diting#s:scrolled_els";

/// Remove elements belonging to an unloaded iframe from `diting#s:scrolled_els`.
pub(super) fn cleanup_scrolled_els(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    subtree_nids: &HashSet<u32>,
    disposed_rid: u32,
) {
    if subtree_nids.is_empty() && old_doc_opt.is_none() && disposed_rid == 0 {
        return;
    }
    let Some(set) = priv_get(scope, top_global, PRIV_SCROLLED_ELS)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    if set.size() == 0 {
        return;
    }
    let arr = set.as_array(scope);
    for i in 0..arr.length() {
        if let Some(el) = idx_obj(scope, arr, i)
            && is_node_in_unloaded_iframe(scope, el, subtree_nids, old_doc_opt, disposed_rid)
        {
            let _ = set.delete(scope, el.into());
        }
    }
}

/// Remove `<dialog>` and `popover` elements belonging to an unloaded iframe
/// from `diting#g:modalDialogs` and `diting#g:openCloseables`.
pub(super) fn cleanup_modal_and_closeables(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    subtree_nids: &HashSet<u32>,
    disposed_rid: u32,
) {
    if subtree_nids.is_empty() && old_doc_opt.is_none() && disposed_rid == 0 {
        return;
    }
    for slot in [
        b"diting#g:modalDialogs" as &[u8],
        b"diting#g:openCloseables",
    ] {
        let Some(arr) = priv_get_arr(scope, top_global, slot) else {
            continue;
        };
        let len = arr.length();
        if len == 0 {
            continue;
        }
        let mut kept: Vec<Local<v8::Value>> = Vec::with_capacity(len as usize);
        let mut removed = false;
        for i in 0..len {
            let Some(v) = arr.get_index(scope, i) else {
                continue;
            };
            let dead = as_obj(v).is_some_and(|el| {
                is_node_in_unloaded_iframe(scope, el, subtree_nids, old_doc_opt, disposed_rid)
            });
            if dead {
                removed = true;
            } else {
                kept.push(v);
            }
        }
        if removed {
            let next = v8::Array::new(scope, kept.len() as i32);
            for (i, v) in kept.into_iter().enumerate() {
                next.set_index(scope, i as u32, v);
            }
            priv_set(scope, top_global, slot, next.into());
        }
    }
}

/// Purge unloaded-iframe and GC'd entries from the top-realm live `Range` map
/// (`sr_slot_arr[6]` + `diting::rngMaxOff`) and `diting#g:activeNodeIters` so
/// destroyed iframes (e.g. CodeMirror / TipTap) do not pin DOM nodes or poison
/// fast bulk-DOM / `innerHTML` paths across subsequent iterations.
pub(super) fn cleanup_live_ranges_and_node_iters(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    subtree_nids: &HashSet<u32>,
    disposed_rid: u32,
) {
    if let Some(map) = crate::webidl::dom::domcore_node::sr_slot_arr(scope, top_global)
        .and_then(|arr| idx_map(scope, arr, 6))
        && map.size() > 0
    {
        let mo_pk = {
            let ks = istr(scope, b"diting::rngMaxOff");
            v8::Private::for_api(scope, Some(ks))
        };
        let max_off_map = map.get_private(scope, mo_pk).and_then(as_map);
        let flat = map.as_array(scope);
        let mut i = 0u32;
        while i + 1 < flat.length() {
            let Some(key_v) = flat.get_index(scope, i) else {
                i += 2;
                continue;
            };
            let set_v = flat.get_index(scope, i + 1);
            i += 2;
            let nid_dead = key_v.int32_value(scope).is_some_and(|n| {
                n >= 0
                    && (subtree_nids.contains(&(n as u32))
                        || (disposed_rid != 0
                            && crate::dom_wrapper::node_creation_realm(scope, n) == disposed_rid))
            });
            if nid_dead {
                let _ = map.delete(scope, key_v);
                if let Some(mo) = max_off_map {
                    let _ = mo.delete(scope, key_v);
                }
                continue;
            }
            if let Some(set) = set_v.and_then(as_set) {
                let wrs = set.as_array(scope);
                for j in 0..wrs.length() {
                    let Some(wr_v) = wrs.get_index(scope, j) else {
                        continue;
                    };
                    let dead_wr = if let Some(wr_o) = as_obj(wr_v) {
                        match call_method(scope, wr_o, "deref", &[]).and_then(as_obj) {
                            None => true,
                            Some(rng) => {
                                is_val_from_iframe(
                                    scope,
                                    top_global,
                                    rng.into(),
                                    win_opt,
                                    child_ctx_opt,
                                ) || prop_obj(scope, rng, "_sc").is_some_and(|n| {
                                    is_node_in_unloaded_iframe(
                                        scope,
                                        n,
                                        subtree_nids,
                                        old_doc_opt,
                                        disposed_rid,
                                    )
                                }) || prop_obj(scope, rng, "_ec").is_some_and(|n| {
                                    is_node_in_unloaded_iframe(
                                        scope,
                                        n,
                                        subtree_nids,
                                        old_doc_opt,
                                        disposed_rid,
                                    )
                                })
                            }
                        }
                    } else {
                        true
                    };
                    if dead_wr {
                        let _ = set.delete(scope, wr_v);
                    }
                }
                if set.size() == 0 {
                    let _ = map.delete(scope, key_v);
                    if let Some(mo) = max_off_map {
                        let _ = mo.delete(scope, key_v);
                    }
                }
            }
        }
        if let Some(mo) = max_off_map {
            if map.size() == 0 {
                mo.clear();
            } else if mo.size() > 0 && (!subtree_nids.is_empty() || disposed_rid != 0) {
                let mo_flat = mo.as_array(scope);
                let mut k = 0u32;
                while k < mo_flat.length() {
                    if let Some(kv) = mo_flat.get_index(scope, k)
                        && kv.int32_value(scope).is_some_and(|n| {
                            n >= 0
                                && (subtree_nids.contains(&(n as u32))
                                    || (disposed_rid != 0
                                        && crate::dom_wrapper::node_creation_realm(scope, n)
                                            == disposed_rid))
                        })
                    {
                        let _ = mo.delete(scope, kv);
                    }
                    k += 2;
                }
            }
        }
    }

    if let Some(list) = priv_get_arr(scope, top_global, b"diting#g:activeNodeIters") {
        let len = list.length();
        if len > 0 {
            let mut kept: Vec<Local<v8::Value>> = Vec::with_capacity(len as usize);
            let mut removed = false;
            for i in 0..len {
                let Some(entry) = list.get_index(scope, i) else {
                    removed = true;
                    continue;
                };
                let Some(eo) = as_obj(entry) else {
                    removed = true;
                    continue;
                };
                let st_opt = if get_prop(scope, eo, "root").is_some() {
                    Some(eo)
                } else {
                    call_method(scope, eo, "deref", &[]).and_then(as_obj)
                };
                let dead = match st_opt {
                    None => true,
                    Some(st) => {
                        prop_obj(scope, st, "root").is_some_and(|n| {
                            is_node_in_unloaded_iframe(
                                scope,
                                n,
                                subtree_nids,
                                old_doc_opt,
                                disposed_rid,
                            )
                        }) || prop_obj(scope, st, "ref").is_some_and(|n| {
                            is_node_in_unloaded_iframe(
                                scope,
                                n,
                                subtree_nids,
                                old_doc_opt,
                                disposed_rid,
                            )
                        })
                    }
                };
                if dead {
                    removed = true;
                } else {
                    kept.push(entry);
                }
            }
            if removed {
                let next = v8::Array::new(scope, kept.len() as i32);
                for (idx, v) in kept.into_iter().enumerate() {
                    next.set_index(scope, idx as u32, v);
                }
                priv_set(scope, top_global, b"diting#g:activeNodeIters", next.into());
            }
        }
    }
}

/// Close and evict all `MessagePort` instances owned by an unloaded iframe
/// (including React/Next scheduler `new MessageChannel()` ports whose
/// `port1.onmessage` handler otherwise pins the entire `child_ctx`, React
/// Fiber tree, and DOM subtree in `diting:mp_slot`'s `port_reg` Set forever).
pub(super) fn cleanup_iframe_message_ports(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
) {
    let mp_pk = {
        let k = istr(scope, b"diting:mp_slot");
        v8::Private::for_api(scope, Some(k))
    };
    if let Some(slot_v) = top_global.get_private(scope, mp_pk)
        && slot_v.is_int32()
        && let Some(st) = read_patch_slot(scope, slot_v).and_then(as_arr)
        && let Some(reg) = idx_set(scope, st, 1)
        && reg.size() > 0
    {
        let arr = reg.as_array(scope);
        let nl: Local<v8::Value> = v8::null(scope).into();
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        for i in 0..arr.length() {
            let Some(port) = idx_obj(scope, arr, i) else {
                continue;
            };
            let rec_opt = priv_get_arr(scope, port, b"diting#mp_rec");
            let dead = is_val_from_iframe(scope, top_global, port.into(), win_opt, child_ctx_opt)
                || rec_opt.is_some_and(|rec| {
                    let win_dead = idx_obj(scope, rec, 10).is_some_and(|iw| {
                        win_opt.is_some_and(|w| iw.strict_equals(w.into()))
                            || !super::iframe_proxy::is_iframe_win_live(scope, iw)
                    });
                    let doc_dead = old_doc_opt.is_some_and(|od| {
                        idx_obj(scope, rec, 13).is_some_and(|id| id.strict_equals(od.into()))
                    });
                    let handler_dead = [1u32, 2, 12].into_iter().any(|idx| {
                        rec.get_index(scope, idx).is_some_and(|hv| {
                            is_val_from_iframe(scope, top_global, hv, win_opt, child_ctx_opt)
                        })
                    });
                    win_dead || doc_dead || handler_dead
                });
            if !dead {
                continue;
            }
            crate::webidl::streams::message_port::close_port_internal(scope, top_global, port);
            if let Some(rec) = rec_opt {
                let empty_q = v8::Array::new(scope, 0);
                rec.set_index(scope, 1, nl);
                rec.set_index(scope, 2, nl);
                rec.set_index(scope, 3, nl);
                rec.set_index(scope, 5, tv);
                rec.set_index(scope, 6, empty_q.into());
                if let Some(pend) = idx_arr(scope, rec, 7) {
                    set_prop_i32(scope, pend.into(), "length", 0);
                }
                rec.set_index(scope, 10, nl);
                rec.set_index(scope, 11, tv);
                rec.set_index(scope, 12, nl);
                rec.set_index(scope, 13, nl);
            }
            priv_delete(scope, port, b"diting#et-listeners");
            let _ = reg.delete(scope, port.into());
        }
        if reg.size() == 0 && idx_bool(scope, st, 2) {
            if let Some(tid) = st.get_index(scope, 5).filter(|v| !v.is_null_or_undefined()) {
                let _ = call_global(scope, top_global, "clearInterval", &[tid]);
            }
            let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
            st.set_index(scope, 2, fv);
            st.set_index(scope, 5, nl);
        }
    }

    if let Some(rmap) = priv_get_map(scope, top_global, b"diting#g:remotePorts")
        && rmap.size() > 0
    {
        let flat = rmap.as_array(scope);
        let mut dead_keys: Vec<Local<v8::Value>> = Vec::new();
        let mut i = 0u32;
        while i + 1 < flat.length() {
            let kv = flat.get_index(scope, i);
            let pv = flat.get_index(scope, i + 1);
            i += 2;
            let (Some(k), Some(port)) = (kv, pv.and_then(as_obj)) else {
                continue;
            };
            let dead = is_val_from_iframe(scope, top_global, port.into(), win_opt, child_ctx_opt)
                || priv_get_arr(scope, port, b"diting#mp_rec").is_some_and(|rec| {
                    idx_bool(scope, rec, 5)
                        || idx_obj(scope, rec, 10).is_some_and(|iw| {
                            win_opt.is_some_and(|w| iw.strict_equals(w.into()))
                                || !super::iframe_proxy::is_iframe_win_live(scope, iw)
                        })
                        || old_doc_opt.is_some_and(|od| {
                            idx_obj(scope, rec, 13).is_some_and(|id| id.strict_equals(od.into()))
                        })
                });
            if dead {
                dead_keys.push(k);
            }
        }
        for k in dead_keys {
            let _ = rmap.delete(scope, k);
        }
    }
}

/// Close and evict any unclosed `BroadcastChannel` instances owned by an
/// unloaded iframe from `diting#s:bc_reg`.
pub(super) fn cleanup_iframe_broadcast_channels(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
) {
    let Some(reg) = priv_get_map(scope, top_global, b"diting#s:bc_reg") else {
        return;
    };
    if reg.size() == 0 {
        return;
    }
    let flat = reg.as_array(scope);
    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let nl: Local<v8::Value> = v8::null(scope).into();
    let mut empty_buckets: Vec<Local<v8::Value>> = Vec::new();
    let mut i = 0u32;
    while i + 1 < flat.length() {
        let bk = flat.get_index(scope, i);
        let sv = flat.get_index(scope, i + 1);
        i += 2;
        let (Some(bucket_k), Some(set)) = (bk, sv.and_then(as_set)) else {
            continue;
        };
        let arr = set.as_array(scope);
        let bucket_rust = bucket_k.to_rust_string_lossy(scope);
        for j in 0..arr.length() {
            let Some(ch) = idx_obj(scope, arr, j) else {
                continue;
            };
            let win_dead = priv_get_obj(scope, ch, b"diting#bc:incWin").is_some_and(|iw| {
                win_opt.is_some_and(|w| iw.strict_equals(w.into()))
                    || !super::iframe_proxy::is_iframe_win_live(scope, iw)
            });
            let doc_dead = old_doc_opt.is_some_and(|od| {
                priv_get_obj(scope, ch, b"diting#bc:incDoc")
                    .is_some_and(|id| id.strict_equals(od.into()))
            });
            let realm_dead =
                is_val_from_iframe(scope, top_global, ch.into(), win_opt, child_ctx_opt);
            if win_dead || doc_dead || realm_dead {
                use crate::webidl::streams::broadcast_channel::PRIV_BC_DETACHED;
                let already = priv_get(scope, ch, b"diting#bc:closed")
                    .is_some_and(|v| v.boolean_value(scope))
                    || priv_get(scope, ch, PRIV_BC_DETACHED)
                        .is_some_and(|v| v.boolean_value(scope));
                priv_set(scope, ch, PRIV_BC_DETACHED, tv);
                priv_set(scope, ch, b"diting#bc:incWin", nl);
                priv_set(scope, ch, b"diting#bc:incDoc", nl);
                priv_delete(scope, ch, b"diting#et-listeners");
                if !already {
                    crate::webidl::worker::worker_port_bc::on_bc_close(scope, &bucket_rust);
                }
                let _ = set.delete(scope, ch.into());
            }
        }
        if set.size() == 0 {
            empty_buckets.push(bucket_k);
        }
    }
    for bk in empty_buckets {
        let _ = reg.delete(scope, bk);
    }
}

/// Replace any pending macrotask callbacks in `_mtQueue` owned by the unloaded
/// iframe with `ST_NOOP` so dead closures cannot fire or pin `child_ctx`.
pub(super) fn cleanup_iframe_macrotask_queue(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
) {
    if win_opt.is_none() && child_ctx_opt.is_none() {
        return;
    }
    let Some((_, st, sc)) = crate::webidl::perf::timer_belt::lookup_timer_belt(scope, top_global)
    else {
        return;
    };
    let Some(q) = idx_arr(scope, st, ST_MT_QUEUE) else {
        return;
    };
    let len = q.length();
    if len == 0 {
        return;
    }
    let head = idx_obj(scope, st, ST_SCALARS)
        .and_then(|s| prop_u32(scope, s, "mtHead"))
        .or_else(|| prop_u32(scope, sc, "mtHead"))
        .unwrap_or(0);
    if head >= len {
        return;
    }
    let Some(noop) = idx_fn(scope, st, ST_NOOP) else {
        return;
    };
    for i in head..len {
        if let Some(cb) = q.get_index(scope, i)
            && !cb.strict_equals(noop.into())
            && timer_handler_belongs_to_iframe(scope, top_global, cb, win_opt, child_ctx_opt)
        {
            q.set_index(scope, i, noop.into());
        }
    }
}

/// Prune remaining top-realm side containers (`diting:trans_seeded_els`,
/// `ST_ANIM_WALK`, `WebidlRealmState` animation/transition flags, `cdataNids`,
/// `pendingSlotChange`, `parserStyledNids`, `onStop`, `liveES`,
/// `lightDismissDownInfo`, `scriptPreloads`, and CSP response-header caches).
#[allow(clippy::too_many_arguments)]
pub(super) fn cleanup_iframe_misc_retainers(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    subtree_nids: &HashSet<u32>,
    disposed_rid: u32,
) {
    // 1. `diting:trans_seeded_els` (Set<Element>)
    if let Some(seeded) = priv_get_set(scope, top_global, b"diting:trans_seeded_els")
        && seeded.size() > 0
    {
        let arr = seeded.as_array(scope);
        for i in 0..arr.length() {
            if let Some(el) = idx_obj(scope, arr, i)
                && is_node_in_unloaded_iframe(scope, el, subtree_nids, old_doc_opt, disposed_rid)
            {
                let _ = seeded.delete(scope, el.into());
            }
        }
    }

    // 2. `ST_ANIM_WALK` + sync `WebidlRealmState` animation/transition fast flags
    let mut anim_tracked_empty = true;
    let mut trans_tracked_empty = true;
    if let Some(state) = priv_get_arr(scope, top_global, b"diting#g:anim_state") {
        if let Some(walk) = st_arr(scope, state, ST_ANIM_WALK)
            && walk.length() > 0
        {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            for i in 0..walk.length() {
                if let Some(el) = idx_obj(scope, walk, i)
                    && is_node_in_unloaded_iframe(
                        scope,
                        el,
                        subtree_nids,
                        old_doc_opt,
                        disposed_rid,
                    )
                {
                    walk.set_index(scope, i, undef);
                }
            }
        }
        anim_tracked_empty = st_map(scope, state, ST_ANIM_TRACKED).is_none_or(|m| m.size() == 0);
        trans_tracked_empty = st_map(scope, state, ST_TRANS_TRACKED).is_none_or(|m| m.size() == 0);
    }
    let waapi_live_empty = priv_get_arr(scope, top_global, PRIV_ANIM_CTX)
        .and_then(|a| idx_arr(scope, a, 5))
        .is_none_or(|l| l.length() == 0);
    let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
        if waapi_live_empty {
            st.live_anim_nids.borrow_mut().clear();
            st.live_anim_has_non_nid.set(false);
            st.has_live_custom_prop_anim.set(false);
        } else if !subtree_nids.is_empty() {
            let mut nids = st.live_anim_nids.borrow_mut();
            if !nids.is_empty() {
                for &raw in subtree_nids {
                    nids.remove(&(raw as i32));
                }
            }
        }
        if anim_tracked_empty {
            st.active_css_anims.set(0);
        }
        if trans_tracked_empty {
            st.has_css_transitions.borrow().set(false);
        }
    });

    // 3. Numeric NodeId Sets (`cdataNids`, `pendingSlotChange`, `parserStyledNids`)
    if !subtree_nids.is_empty() || disposed_rid != 0 {
        for slot in [
            b"diting#g:cdataNids" as &[u8],
            b"diting#g:pendingSlotChange",
            b"diting#g:parserStyledNids",
        ] {
            if let Some(set) = priv_get_set(scope, top_global, slot)
                && set.size() > 0
            {
                let arr = set.as_array(scope);
                for i in 0..arr.length() {
                    if let Some(v) = arr.get_index(scope, i)
                        && let Some(n) = v.int32_value(scope)
                        && n >= 0
                        && (subtree_nids.contains(&(n as u32))
                            || (disposed_rid != 0
                                && crate::dom_wrapper::node_creation_realm(scope, n)
                                    == disposed_rid))
                    {
                        let _ = set.delete(scope, v);
                    }
                }
            }
        }
    }

    // 4. `diting#g:onStop` (Set<Function> from XHR/fetch) and `diting#g:liveES` (Set<EventSource>)
    if win_opt.is_some() || child_ctx_opt.is_some() {
        if let Some(hooks) = priv_get_set(scope, top_global, b"diting#g:onStop")
            && hooks.size() > 0
        {
            let arr = hooks.as_array(scope);
            for i in 0..arr.length() {
                if let Some(cb) = arr.get_index(scope, i)
                    && is_val_from_iframe(scope, top_global, cb, win_opt, child_ctx_opt)
                {
                    let _ = hooks.delete(scope, cb);
                }
            }
        }
        if let Some(live_es) = priv_get_set(scope, top_global, b"diting#g:liveES")
            && live_es.size() > 0
        {
            let arr = live_es.as_array(scope);
            for i in 0..arr.length() {
                if let Some(es) = idx_obj(scope, arr, i)
                    && is_val_from_iframe(scope, top_global, es.into(), win_opt, child_ctx_opt)
                {
                    {
                        v8::tc_scope!(let tc, scope);
                        let _ = call_method(tc, es, "close", &[]);
                        if tc.has_caught() {
                            crate::webidl::core::v8_util::tc_reset_safe!(tc);
                        }
                    }
                    let _ = live_es.delete(scope, es.into());
                }
            }
        }
    }

    // 5. `diting#g:lightDismissDownInfo` (Array holding last pointerdown target)
    if let Some(info) = priv_get_arr(scope, top_global, b"diting#g:lightDismissDownInfo") {
        let mut dead = false;
        for i in 0..info.length() {
            if let Some(el) = idx_obj(scope, info, i)
                && is_node_in_unloaded_iframe(scope, el, subtree_nids, old_doc_opt, disposed_rid)
            {
                dead = true;
                break;
            }
        }
        if dead {
            let nl: Local<v8::Value> = v8::null(scope).into();
            priv_set(scope, top_global, b"diting#g:lightDismissDownInfo", nl);
        }
    }

    // 6. Per-URL CSP / `scriptPreloads` / `pendingElemMeta`
    let old_url_opt = old_doc_opt
        .and_then(|d| prop_str(scope, d, "_url"))
        .filter(|u| !u.is_empty() && u != "about:blank" && u != "about:srcdoc");
    if let Some(ref old_url) = old_url_opt
        && !super::iframe_proto_scrub::is_iframe_url_still_active(
            scope,
            top_global,
            old_doc_opt,
            win_opt,
            old_url,
        )
    {
        let uv = v8_str(scope, old_url);
        for slot in [
            b"diting#g:iframeRespHeaders" as &[u8],
            b"diting#g:pendingIframeCsp",
        ] {
            if let Some(m) = priv_get_map(scope, top_global, slot)
                && m.size() > 0
            {
                let _ = m.delete(scope, uv.into());
            }
        }
    }
    if let Some(preloads) = priv_get_map(scope, top_global, b"diting#g:scriptPreloads")
        && preloads.size() > 0
    {
        let main_url = crate::document::document_url(scope);
        let sub_dir = old_url_opt
            .as_deref()
            .and_then(|u| crate::document::iframe_sub_dir_prefix(u, main_url.as_deref()));
        let flat = preloads.as_array(scope);
        let mut i = 0u32;
        while i + 1 < flat.length() {
            if let (Some(kv), Some(vv)) = (flat.get_index(scope, i), flat.get_index(scope, i + 1)) {
                let dead = is_val_from_iframe(scope, top_global, vv, win_opt, child_ctx_opt)
                    || ((old_url_opt.is_some() || sub_dir.is_some()) && {
                        let ks = kv.to_rust_string_lossy(scope);
                        let ku = ks.split('\0').next().unwrap_or(&ks);
                        old_url_opt.as_deref().is_some_and(|u| ku == u)
                            || sub_dir.is_some_and(|d| ku.starts_with(d))
                    });
                if dead {
                    let _ = preloads.delete(scope, kv);
                }
            }
            i += 2;
        }
        let excess = preloads.size().saturating_sub(64);
        if excess > 0 {
            let rem = preloads.as_array(scope);
            for idx in 0..excess {
                if let Some(kv) = rem.get_index(scope, (idx * 2) as u32) {
                    let _ = preloads.delete(scope, kv);
                }
            }
        }
    }
    if let Some(pm) = priv_get_map(scope, top_global, b"diting#g:pendingElemMeta")
        && pm.size() > 0
    {
        let flat = pm.as_array(scope);
        let mut dead_keys: Vec<Local<v8::Value>> = Vec::new();
        let mut i = 0u32;
        while i + 1 < flat.length() {
            let kv = flat.get_index(scope, i);
            let vv = flat.get_index(scope, i + 1);
            i += 2;
            let (Some(k), Some(v)) = (kv, vv) else {
                continue;
            };
            let is_meta_dead =
                |sc: &mut v8::PinScope<'_, '_>, meta: Local<'_, v8::Object>| -> bool {
                    if prop_obj(sc, meta, "ownerWin").is_some_and(|ow| {
                        win_opt.is_some_and(|w| ow.strict_equals(w.into()))
                            || !super::iframe_proxy::is_iframe_win_live(sc, ow)
                    }) {
                        return true;
                    }
                    if old_doc_opt.is_some_and(|od| {
                        prop_obj(sc, meta, "ownerDoc").is_some_and(|d| d.strict_equals(od.into()))
                    }) {
                        return true;
                    }
                    if prop_obj(sc, meta, "el").is_some_and(|el| {
                        is_node_in_unloaded_iframe(sc, el, subtree_nids, old_doc_opt, disposed_rid)
                            || is_val_from_iframe(sc, top_global, el.into(), win_opt, child_ctx_opt)
                    }) {
                        return true;
                    }
                    is_node_in_unloaded_iframe(sc, meta, subtree_nids, old_doc_opt, disposed_rid)
                        || is_val_from_iframe(sc, top_global, meta.into(), win_opt, child_ctx_opt)
                };
            if let Some(q) = as_arr(v) {
                let len = q.length();
                let mut write_i = 0u32;
                for j in 0..len {
                    let Some(item) = q.get_index(scope, j) else {
                        continue;
                    };
                    if as_obj(item).is_some_and(|meta| is_meta_dead(scope, meta)) {
                        continue;
                    }
                    if write_i != j {
                        q.set_index(scope, write_i, item);
                    }
                    write_i += 1;
                }
                if write_i == 0 {
                    dead_keys.push(k);
                } else if write_i < len {
                    set_prop_i32(scope, q.into(), "length", write_i as i32);
                }
            } else if as_obj(v).is_some_and(|meta| is_meta_dead(scope, meta))
                || as_obj(k).is_some_and(|ko| {
                    is_node_in_unloaded_iframe(scope, ko, subtree_nids, old_doc_opt, disposed_rid)
                })
            {
                dead_keys.push(k);
            }
        }
        for k in dead_keys {
            let _ = pm.delete(scope, k);
        }
    }
}

/// Resolve an unloaded iframe's `<link href>` URLs against its document base URL
/// and collect any still-referenced `<link href>` URLs from other live iframes,
/// so `purge_iframe_dom_side_tables` can evict orphaned iframe external
/// stylesheets from `core.ext_sheets` and `global._extSheetsMap` without
/// touching stylesheets still used by the main document or other live iframes.
pub(super) fn collect_dead_iframe_sheet_urls(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    win_opt: Option<Local<'_, v8::Object>>,
    iframe_link_hrefs: &[String],
) -> HashSet<String> {
    let mut dead: HashSet<String> = HashSet::new();
    if iframe_link_hrefs.is_empty() {
        return dead;
    }
    let base_url = old_doc_opt
        .and_then(|d| prop_str(scope, d, "_url"))
        .filter(|u| !u.is_empty() && u != "about:blank" && u != "about:srcdoc")
        .or_else(|| crate::document::document_url(scope));
    let base_parsed = base_url.as_deref().and_then(|b| url::Url::parse(b).ok());
    for raw in iframe_link_hrefs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(ref b) = base_parsed
            && let Ok(resolved) = b.join(trimmed)
        {
            dead.insert(resolved.to_string());
        } else if url::Url::parse(trimmed).is_ok() {
            dead.insert(trimmed.to_string());
        }
    }
    if dead.is_empty() {
        return dead;
    }
    // Preserve any URL still referenced by another live iframe.
    if let Some(ir_st) = crate::webidl::dom::domcore_node::sr_slot_arr(scope, top_global)
        .and_then(|a| idx_arr(scope, a, 5))
        && let Some(fregs) = idx_set(scope, ir_st, 1)
        && fregs.size() > 0
    {
        let regs_arr = fregs.as_array(scope);
        let mut live_roots: Vec<(i32, Option<url::Url>)> = Vec::new();
        for ri in 0..regs_arr.length() {
            let Some(reg) = idx_arr(scope, regs_arr, ri) else {
                continue;
            };
            for fi in 0..reg.length() {
                let Some(fe) = idx_obj(scope, reg, fi) else {
                    continue;
                };
                let Some(fdoc) = prop_obj(scope, fe, "_iframeDoc") else {
                    continue;
                };
                if old_doc_opt.is_some_and(|od| fdoc.strict_equals(od.into())) {
                    continue;
                }
                if let Some(fwin) = prop_obj(scope, fe, "_iframeWin")
                    && win_opt.is_some_and(|w| fwin.strict_equals(w.into()))
                {
                    continue;
                }
                if let Some(root) = prop_obj(scope, fdoc, "_root")
                    && let Some(rnid) = crate::dom_wrapper::dom_node_nid(scope, root)
                    && rnid >= 0
                {
                    let fbase =
                        prop_str(scope, fdoc, "_url").and_then(|u| url::Url::parse(&u).ok());
                    live_roots.push((rnid, fbase));
                }
            }
        }
        if !live_roots.is_empty() {
            let _ = crate::dom_direct::with_dom_tree_ref(scope, |dom| {
                let view = dom.0.read_view();
                for (rnid, fbase) in live_roots {
                    let mut stack = vec![diting_dom::NodeId::new(rnid as u32)];
                    let mut steps = 0usize;
                    while let Some(id) = stack.pop() {
                        steps += 1;
                        if steps > 50_000 {
                            break;
                        }
                        let Some(node) = view.get(id) else {
                            continue;
                        };
                        if let diting_dom::NodeData::Element { name, attrs, .. } = &node.data
                            && str::eq_ignore_ascii_case(&name.local, "link")
                            && let Some(href) = attrs
                                .iter()
                                .find(|a| str::eq_ignore_ascii_case(&a.name.local, "href"))
                                .map(|a| a.value.trim())
                            && !href.is_empty()
                        {
                            dead.remove(href);
                            if let Some(ref fb) = fbase
                                && let Ok(abs) = fb.join(href)
                            {
                                dead.remove(abs.as_str());
                            }
                        } else if let diting_dom::NodeData::Element { name, .. } = &node.data
                            && str::eq_ignore_ascii_case(&name.local, "style")
                        {
                            let mut imps = Vec::new();
                            let mut tc = node.first_child;
                            while let Some(tid) = tc {
                                let Some(tn) = view.get(tid) else { break };
                                if let diting_dom::NodeData::Text { contents: s } = &tn.data {
                                    crate::document::extract_css_import_urls(s, &mut imps);
                                }
                                tc = tn.next_sibling;
                            }
                            for imp in imps {
                                dead.remove(&imp);
                                if let Some(ref fb) = fbase
                                    && let Ok(abs) = fb.join(&imp)
                                {
                                    dead.remove(abs.as_str());
                                }
                            }
                        }
                        let mut c = node.first_child;
                        while let Some(cid) = c {
                            if cid == id {
                                break;
                            }
                            stack.push(cid);
                            c = view.get(cid).and_then(|cn| cn.next_sibling);
                        }
                    }
                }
            });
        }
    }
    dead
}

/// Remove evicted external stylesheet URLs from `global._extSheetsMap` and
/// `diting#g:scriptPreloads` (cached preload `Promise`s).
pub(super) fn evict_js_ext_sheets_map(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    dead_urls: &HashSet<String>,
) {
    if dead_urls.is_empty() {
        return;
    }
    if let Some(map_obj) = prop_obj(scope, top_global, "_extSheetsMap") {
        if let Some(m) = as_map(map_obj) {
            for url in dead_urls {
                let k = v8_str(scope, url);
                let _ = m.delete(scope, k.into());
            }
        } else {
            for url in dead_urls {
                let k = v8_str(scope, url);
                let _ = map_obj.delete(scope, k.into());
            }
        }
    }
    if let Some(preloads) = priv_get_map(scope, top_global, b"diting#g:scriptPreloads")
        && preloads.size() > 0
    {
        let flat = preloads.as_array(scope);
        let mut dead_keys: Vec<Local<v8::Value>> = Vec::new();
        let mut i = 0u32;
        while i < flat.length() {
            if let Some(kv) = flat.get_index(scope, i) {
                let ks = kv.to_rust_string_lossy(scope);
                if dead_urls
                    .iter()
                    .any(|u| ks == *u || ks.ends_with(u.as_str()) || ks.contains(u.as_str()))
                {
                    dead_keys.push(kv);
                }
            }
            i += 2;
        }
        for k in dead_keys {
            let _ = preloads.delete(scope, k);
        }
    }
}

/// Remove unloaded iframe owners (documents & shadow roots) from
/// `diting#g:adoptedState`, resetting global `\0adopted` and
/// `has_adopted_sheets` cleanly when no owners remain.
pub(super) fn cleanup_adopted_stylesheets(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    subtree_nids: &HashSet<u32>,
    shadow_host_nids: &[u32],
    disposed_rid: u32,
) {
    let Some(state) = priv_get_obj(scope, top_global, b"diting#g:adoptedState") else {
        return;
    };
    let mut dead_owners: Vec<Local<v8::Object>> = Vec::new();
    let mut removed_shadow_owner = false;
    let mut owners_empty = true;
    if let Some(owners) = prop_set(scope, state, "owners")
        && owners.size() > 0
    {
        let arr = owners.as_array(scope);
        for i in 0..arr.length() {
            let Some(owner) = idx_obj(scope, arr, i) else {
                continue;
            };
            if is_node_in_unloaded_iframe(scope, owner, subtree_nids, old_doc_opt, disposed_rid) {
                if prop_obj(scope, owner, "host").is_some() {
                    removed_shadow_owner = true;
                }
                dead_owners.push(owner);
            }
        }
        for &owner in &dead_owners {
            let _ = owners.delete(scope, owner.into());
        }
        owners_empty = owners.size() == 0;
    }
    if !dead_owners.is_empty() && owners_empty {
        // `__adoptedResync` is a no-op when `owners.size === 0`; reset all maps,
        // sets, and `\0adopted` / `\0adopted_shadow:*` entries in one batched pass
        // instead of O(sheets * dead_owners) deletes and N layout invalidations.
        for map_k in ["sheetOwners", "lastShadowByHost", "hostGroupTokens"] {
            if let Some(m) = prop_map(scope, state, map_k) {
                m.clear();
            }
        }
        for set_k in ["activeDocSheets", "activeShadowSheets", "emittedHostTokens"] {
            if let Some(s) = prop_set(scope, state, set_k) {
                s.clear();
            }
        }
        let empty = v8::String::empty(scope);
        set_prop(scope, state, "lastText", empty.into());
        set_prop_i32(scope, state, "hostSeq", 0);
        let changed = crate::realm_state::with_active_realm_ref(scope, |st| {
            let core = st.dom_core.borrow();
            let mut sheets = core.ext_sheets.borrow_mut();
            let prev_rev = sheets.rev();
            sheets.retain(|k, _| k != "\u{0}adopted" && !k.starts_with("\u{0}adopted_shadow:"));
            let changed = sheets.rev() != prev_rev;
            if changed {
                core.bump_mutation_epoch();
            }
            st.has_adopted_sheets.set(false);
            changed
        })
        .unwrap_or(false);
        if changed {
            let _ = crate::layout_host::with_layout_host_ref(scope, |h| {
                h.invalidate_layout(true);
            });
        }
        return;
    }
    if !dead_owners.is_empty()
        && let Some(sheet_owners) = prop_map(scope, state, "sheetOwners")
        && sheet_owners.size() > 0
    {
        let active_doc = prop_set(scope, state, "activeDocSheets");
        let active_shadow = prop_set(scope, state, "activeShadowSheets");
        let flat = sheet_owners.as_array(scope);
        let mut i = 0u32;
        while i + 1 < flat.length() {
            let sh_v = flat.get_index(scope, i);
            let oset_v = flat.get_index(scope, i + 1);
            i += 2;
            let (Some(sh), Some(oset)) = (sh_v, oset_v.and_then(as_set)) else {
                continue;
            };
            let mut touched = false;
            for &owner in &dead_owners {
                if oset.delete(scope, owner.into()).unwrap_or(false) {
                    touched = true;
                }
            }
            if touched && oset.size() == 0 {
                let _ = sheet_owners.delete(scope, sh);
                if let Some(s) = active_doc {
                    let _ = s.delete(scope, sh);
                }
                if let Some(s) = active_shadow {
                    let _ = s.delete(scope, sh);
                }
            }
        }
    }
    let mut dead_shadow_keys: Vec<String> = Vec::new();
    if let Some(last_shadow) = prop_map(scope, state, "lastShadowByHost")
        && last_shadow.size() > 0
    {
        for &hnid in shadow_host_nids {
            let hk: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, hnid).into();
            let _ = last_shadow.delete(scope, hk);
        }
        for &owner in &dead_owners {
            if let Some(host) = prop_obj(scope, owner, "host")
                && let Some(hnid) = crate::dom_wrapper::dom_node_nid(scope, host)
                && hnid >= 0
            {
                let hk: Local<v8::Value> =
                    v8::Integer::new_from_unsigned(scope, hnid as u32).into();
                let _ = last_shadow.delete(scope, hk);
                dead_shadow_keys.push(format!("\u{0}adopted_shadow:{hnid}"));
            }
        }
        if disposed_rid != 0 && last_shadow.size() > 0 {
            let flat = last_shadow.as_array(scope);
            let mut i = 0u32;
            while i < flat.length() {
                if let Some(hk) = flat.get_index(scope, i)
                    && let Some(hnid) = hk.int32_value(scope)
                    && hnid >= 0
                    && crate::dom_wrapper::node_creation_realm(scope, hnid) == disposed_rid
                {
                    let _ = last_shadow.delete(scope, hk);
                    dead_shadow_keys.push(format!("\u{0}adopted_shadow:{hnid}"));
                }
                i += 2;
            }
        }
    }
    if !dead_shadow_keys.is_empty() {
        let changed = crate::realm_state::with_active_realm_ref(scope, |st| {
            let core = st.dom_core.borrow();
            let mut sheets = core.ext_sheets.borrow_mut();
            let prev_rev = sheets.rev();
            for key in &dead_shadow_keys {
                let _ = sheets.remove(key.as_str());
            }
            let changed = sheets.rev() != prev_rev;
            if changed {
                core.bump_mutation_epoch();
            }
            changed
        })
        .unwrap_or(false);
        if changed {
            let _ = crate::layout_host::with_layout_host_ref(scope, |h| {
                h.invalidate_layout(true);
            });
        }
    }
    if removed_shadow_owner || !dead_owners.is_empty() {
        v8::tc_scope!(let tc, scope);
        let _ = call_global(tc, top_global, "__adoptedResync", &[]);
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
        }
    }
}

/// Remove unloaded iframe `CustomElementRegistry` instances and their
/// registered constructor classes from `diting#g:ceState` and `diting#g:ceDefsMap`.
pub(super) fn cleanup_iframe_custom_elements(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    child_ctx_opt: Option<Local<'_, v8::Context>>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
) -> Vec<u32> {
    let mut dead_rids: Vec<u32> = Vec::new();
    let mut dead_regs: Vec<Local<v8::Object>> = Vec::new();
    let main_ce = prop_obj(scope, top_global, "customElements");
    let main_rid = main_ce
        .and_then(|c| get_prop(scope, c, "_ceRid"))
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let win_ce = win_opt.and_then(|w| prop_obj(scope, w, "customElements"));
    if let Some(wce) = win_ce
        && main_ce.is_none_or(|mc| !wce.strict_equals(mc.into()))
        && let Some(rid) = get_prop(scope, wce, "_ceRid").and_then(|v| v.uint32_value(scope))
        && rid != 0
        && rid != main_rid
    {
        dead_rids.push(rid);
        dead_regs.push(wce);
    }
    if let Some(st) = priv_get_arr(scope, top_global, b"diting#g:ceState")
        && let Some(reg_map) = idx_obj(scope, st, ST_REG_OBJECTS).and_then(as_map)
        && reg_map.size() > 0
    {
        let flat = reg_map.as_array(scope);
        let mut to_delete: Vec<Local<v8::Value>> = Vec::new();
        let mut i = 0u32;
        while i + 1 < flat.length() {
            let rid_v = flat.get_index(scope, i);
            let reg_v = flat.get_index(scope, i + 1);
            i += 2;
            let (Some(rid_v), Some(reg_o)) = (rid_v, reg_v.and_then(as_obj)) else {
                continue;
            };
            if main_ce.is_some_and(|mc| reg_o.strict_equals(mc.into())) {
                continue;
            }
            let rid_u = rid_v.uint32_value(scope).unwrap_or(0);
            if rid_u != 0 && rid_u == main_rid {
                continue;
            }
            let owner_doc_hit = old_doc_opt.is_some_and(|od| {
                prop_obj(scope, reg_o, "_ownerDoc").is_some_and(|d| d.strict_equals(od.into()))
            });
            let hit = win_ce.is_some_and(|wc| reg_o.strict_equals(wc.into()))
                || owner_doc_hit
                || is_val_from_iframe(scope, top_global, reg_o.into(), win_opt, child_ctx_opt);
            if hit {
                to_delete.push(rid_v);
                dead_regs.push(reg_o);
                if rid_u != 0 && !dead_rids.contains(&rid_u) {
                    dead_rids.push(rid_u);
                }
            }
        }
        for key in to_delete {
            let _ = reg_map.delete(scope, key);
        }
    }
    if let Some(defs_map) = priv_get(scope, top_global, b"diting#g:ceDefsMap").and_then(as_map)
        && defs_map.size() > 0
    {
        let flat = defs_map.as_array(scope);
        let mut dead_cls: Vec<Local<v8::Value>> = Vec::new();
        let mut i = 0u32;
        while i + 1 < flat.length() {
            if let Some(cls) = flat.get_index(scope, i)
                && is_val_from_iframe(scope, top_global, cls, win_opt, child_ctx_opt)
            {
                dead_cls.push(cls);
            }
            i += 2;
        }
        for cls in dead_cls {
            let _ = defs_map.delete(scope, cls);
        }
    }
    let _ = dead_regs;
    dead_rids
}

/// Clear `PRIV_NAV_WRAPPER` on every session history stack entry (except an
/// optional `keep_idx`) so stale `NavigationHistoryEntry` wrappers do not pin
/// previous `fnav` state arrays and their disposed `_IframeWindow`s.
pub(crate) fn clear_hist_stack_nav_wrappers(
    scope: &mut v8::PinScope<'_, '_>,
    stack: Local<'_, v8::Array>,
    keep_idx: Option<u32>,
) {
    for i in 0..stack.length() {
        if keep_idx == Some(i) {
            continue;
        }
        if let Some(entry) = idx_obj(scope, stack, i) {
            priv_delete(scope, entry, PRIV_NAV_WRAPPER);
        }
    }
}

/// Sever `diting.frameNavState` (`st[0]` -> `old_win`) and cached
/// `PRIV_NAV_WRAPPER` entries on the iframe's session history stack.
pub(super) fn cleanup_iframe_nav_state(
    scope: &mut v8::PinScope<'_, '_>,
    win_opt: Option<Local<'_, v8::Object>>,
) {
    let Some(win) = win_opt else {
        return;
    };
    let nl: Local<v8::Value> = v8::null(scope).into();
    let pk_s = v8_str(scope, "diting.frameNavState");
    let pk = v8::Private::for_api(scope, Some(pk_s));
    if let Some(st) = win.get_private(scope, pk).and_then(as_arr) {
        if let Some(hst) = idx_obj(scope, st, 1)
            && prop_obj(scope, hst, "win").is_some_and(|w| w.strict_equals(win.into()))
        {
            if let Some(stack) = prop_arr(scope, hst, "stack") {
                clear_hist_stack_nav_wrappers(scope, stack, None);
            }
            set_prop(scope, hst, "win", nl);
        }
        for idx in [0u32, 2, 5, 6, 8] {
            let _ = st.set_index(scope, idx, nl);
        }
        let _ = win.delete_private(scope, pk);
    }
    if let Some(fe) = super::iframe_nav::frame_el_of_win(scope, win) {
        let spk_s = v8_str(scope, "diting.iframeSessionHist");
        let spk = v8::Private::for_api(scope, Some(spk_s));
        if let Some(hst) = fe.get_private(scope, spk).and_then(as_obj)
            && prop_obj(scope, hst, "win").is_some_and(|w| w.strict_equals(win.into()))
        {
            if let Some(stack) = prop_arr(scope, hst, "stack") {
                clear_hist_stack_nav_wrappers(scope, stack, None);
            }
            set_prop(scope, hst, "win", nl);
        }
    }
}

/// Pre-replacement teardown for `build_iframe_doc_win_ct`: runs inside an inner
/// `v8::scope!` so no `Local` handles to `old_doc` or `old_win` remain pinned
/// on the outer `HandleScope` when post-replacement disposal & GC run.
///
/// Leaves `el._iframeDoc` intact until the new `_IframeWindow` constructs its
/// session history (which snapshots `old_doc.__diting_iframeCsp`), then returns
/// `(old_win_global, saved_init_handlers)` for post-replacement disposal.
pub(crate) type SavedInitHandlers = Vec<(&'static str, v8::Global<v8::Value>)>;

pub(crate) type ReplacedIframeWin = (v8::Global<v8::Object>, Option<v8::Global<v8::Object>>);

pub(crate) fn pre_replace_iframe_win(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    preserve_init_handlers: bool,
) -> (Option<ReplacedIframeWin>, SavedInitHandlers) {
    v8::scope!(let inner, scope);
    let mut saved_handlers: Vec<(&'static str, v8::Global<v8::Value>)> = Vec::new();
    let cleaned_doc_opt = prop_obj(inner, el, "_iframeDoc");
    if let Some(old_doc) = cleaned_doc_opt {
        crate::webidl::dom::webmcp_api::on_iframe_doc_unload(inner, global, old_doc, false);
        super::iframe_proto::cleanup_unloaded_iframe_doc(inner, old_doc);
    }
    let old_win_g = if let Some(old_win) = prop_obj(inner, el, "_iframeWin") {
        if preserve_init_handlers {
            for k in ["onload", "onscroll"] {
                if let Some(v) = get_prop(inner, old_win, k).filter(|v| v.is_function()) {
                    saved_handlers.push((k, v8::Global::new(inner, v)));
                }
            }
        }
        crate::webidl::fetch::xhr_helpers::terminate_window_xhrs_silent(inner, global, old_win);
        crate::webidl::perf::dom_ua::revoke_blobs_for_window(inner, global, old_win);
        crate::webidl::perf::navigator_subs::release_locks_for_window(inner, global, old_win);
        crate::webidl::streams::websocket::close_iframe_owned_websockets(inner, old_win);
        let g = v8::Global::new(inner, old_win);
        let dg = cleaned_doc_opt.map(|d| v8::Global::new(inner, d));
        let nl = v8::null(inner);
        crate::webidl::html::htmlelem_core::def_own_hidden(inner, el, "_iframeWin", nl.into());
        Some((g, dg))
    } else {
        None
    };
    let keep_init_listeners = preserve_init_handlers || {
        let old_is_init_blank = prop_obj(inner, el, "_iframeDoc")
            .and_then(|d| crate::webidl::core::v8_util::prop_str(inner, d, "_url"))
            .is_some_and(|u| u == "about:blank");
        let load_url =
            crate::webidl::core::v8_util::prop_str(inner, el, "_iframeLoadUrl").unwrap_or_default();
        let page_orig = super::iframe_nav::page_origin(inner, global, "");
        let target_same_origin = !page_orig.is_empty()
            && url::Url::parse(&load_url)
                .ok()
                .is_some_and(|u| u.origin().ascii_serialization() == page_orig);
        old_is_init_blank
            && target_same_origin
            && !super::iframe_nav::is_sandboxed_opaque(inner, el)
    };
    if !keep_init_listeners && let Some(proxy) = prop_obj(inner, el, "_iframeWinProxy") {
        super::iframe_proxy::clear_window_proxy_listeners(inner, proxy);
    }
    (old_win_g, saved_handlers)
}

#[inline]
pub(super) fn dom_tree_len(scope: &v8::PinScope<'_, '_>) -> usize {
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.0.len()).unwrap_or(0)
}

#[inline]
pub(super) fn detached_shadow_root_count(scope: &v8::PinScope<'_, '_>) -> usize {
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let n = h.0.shadow_root_count();
        if n > 0 && !h.0.has_connected_shadow_roots() {
            n
        } else {
            0
        }
    })
    .unwrap_or(0)
}

/// Tiered V8 GC + `DomTree::free_subtree` drain after an inner `HandleScope`
/// drops. Normal DOM/shadow reclamation uses a non-reducing Mark-Compact
/// (preserving V8's `CompilationCache` and JIT code); `Critical` /
/// `low_memory_notification` run only on true high memory or severe DOM leaks.
pub(crate) fn run_iframe_gc_pressure(scope: &mut v8::PinScope<'_, '_>) {
    use super::iframe_context::{
        GC_CRITICAL, GC_MEM_DRIVEN, GC_NODE_CRIT, GC_NODE_DRIVEN, GC_SHADOW,
    };
    const CRIT_MEM: usize = 160 * 1024 * 1024;
    const NODE_ESC: usize = 1_500;
    const NODE_CRIT: usize = 25_000;
    let reg_opt = super::iframe_context::iframe_ctx_reg(scope);
    let (flags, cur, base) = reg_opt
        .as_ref()
        .map(|reg| {
            let mut b = reg.borrow_mut();
            (
                std::mem::take(&mut b.gc.pending_flags),
                b.gc.pending_cur_nodes,
                b.gc.base_dom_len.unwrap_or(0),
            )
        })
        .unwrap_or_default();
    let drain = |scope: &mut v8::PinScope<'_, '_>| {
        let ok = crate::dom_wrapper::prune_dead_doc_root_nids_and_drain(scope, -1);
        crate::dom_wrapper::iframe_fast_prune_dead(scope);
        ok
    };
    let finish_pressure = |scope: &mut v8::PinScope<'_, '_>| {
        let _ = drain(scope);
        let _ = crate::layout_host::with_layout_host_ref(scope, |h| h.release_allocator_memory());
        if let Some(ref reg) = reg_opt {
            let (after_c, mut b) = (dom_tree_len(scope), reg.borrow_mut());
            if b.contexts.is_empty() {
                b.gc.base_dom_len = Some(after_c);
            }
            b.gc.disposed_dom_nodes = 0;
        }
    };
    if flags & GC_CRITICAL != 0 {
        scope.low_memory_notification();
        return finish_pressure(scope);
    }
    let (node_driven, mem_driven, shadow) = (
        flags & GC_NODE_DRIVEN != 0,
        flags & GC_MEM_DRIVEN != 0,
        flags & GC_SHADOW != 0,
    );
    let pre_drained = drain(scope);
    if !mem_driven
        && (!shadow || detached_shadow_root_count(scope) == 0)
        && (!node_driven
            || (pre_drained
                && dom_tree_len(scope).saturating_sub(base.saturating_add(cur)) < NODE_ESC))
    {
        return;
    }
    let before = dom_tree_len(scope);
    let before_sh = if shadow {
        detached_shadow_root_count(scope)
    } else {
        0
    };
    let ran_mc = super::iframe_context::trigger_normal_major_gc(scope);
    let _ = drain(scope);
    let after = dom_tree_len(scope);
    if before.saturating_sub(after) >= 4_096 || mem_driven || before_sh > 0 {
        let _ = crate::layout_host::with_layout_host_ref(scope, |h| h.release_allocator_memory());
    }
    if let Some(ref reg) = reg_opt {
        let sh = shadow.then(|| (before_sh, detached_shadow_root_count(scope)));
        reg.borrow_mut().note_gc_after(sh, before, after, cur);
    }
    let hs = scope.get_heap_statistics();
    let live_after = hs.used_heap_size().saturating_add(hs.external_memory());
    let severe_dom =
        flags & GC_NODE_CRIT != 0 && after.saturating_sub(base.saturating_add(cur)) >= NODE_CRIT;
    if (mem_driven && live_after > CRIT_MEM) || severe_dom || !ran_mc {
        if severe_dom {
            scope.low_memory_notification();
        } else {
            scope.memory_pressure_notification(v8::MemoryPressureLevel::Critical);
        }
        finish_pressure(scope);
    }
}

/// Dispose a replaced `old_win` AFTER `el._iframeDoc`, `el._iframeWin`, and
/// `_iframeWinProxy`'s `holder[2]` have been overwritten with the new document
/// and window, isolating `old_win` in an inner `v8::scope!` so GC runs with
/// zero `Local` handles pinning the disposed window or child context.
pub(crate) fn post_replace_dispose_old_win(
    scope: &mut v8::PinScope<'_, '_>,
    old_win_g: Option<ReplacedIframeWin>,
) {
    let Some((ow_g, od_g)) = old_win_g else {
        return;
    };
    let should_gc = {
        v8::scope!(let inner, scope);
        let old_win = Local::new(inner, &ow_g);
        let old_doc = od_g.as_ref().map(|d| Local::new(inner, d));
        drop(ow_g);
        drop(od_g);
        super::iframe_context::dispose_for_win_safe_no_gc_ex(inner, old_win, old_doc)
    };
    if should_gc {
        super::iframe_context::run_iframe_gc_pressure(scope);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::rc::Rc;

    use diting_dom::DomTree;
    use diting_runtime::vm::Vm;

    use crate::layout_host::{
        DomFallbackBoxGeom, DomFontCssRule, DomInnerTextStyle, DomIoStyleProps, DomSyncedFontFace,
        LayoutStyleHost, RegisteredPropReply, WritePlacement,
    };
    use crate::webidl::core::v8_util::{
        as_arr, idx_bool, idx_set, istr, priv_get_map, priv_get_obj, prop_map, prop_set,
    };
    use crate::webidl::finalize::finalize_window::read_patch_slot;

    struct DummyLayoutHost;

    impl LayoutStyleHost for DummyLayoutHost {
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
            "https://speedometer.test/".to_string()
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

    fn boot_iframe_vm() -> (Vm, DomTree, Rc<crate::DomCore>) {
        boot_iframe_vm_with_host(Rc::new(DummyLayoutHost))
    }

    pub(crate) fn boot_iframe_vm_with_host(
        host: Rc<dyn LayoutStyleHost>,
    ) -> (Vm, DomTree, Rc<crate::DomCore>) {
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
        let doc = crate::Document::new();
        doc.set_url("https://speedometer.test/index.html");
        crate::set_document_ref(&vm, doc);
        let core = Rc::new(crate::DomCore::new());
        crate::set_dom_tree(&mut vm, Some(dom.clone()));
        crate::set_dom_core(&mut vm, Rc::clone(&core));
        crate::set_layout_host(&mut vm, host);
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::native::install(scope, g);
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
        (vm, dom, core)
    }

    #[test]
    fn speedometer_multi_suite_iframe_retainers_fully_reclaim_across_iterations() {
        let (mut vm, dom, core) = boot_iframe_vm();
        let baseline_nodes = dom.len();

        for iter in 0..8 {
            let css_url = format!("https://speedometer.test/suite-{iter}.css");
            core.ext_sheets
                .borrow_mut()
                .insert(css_url.clone(), format!(".s{iter} {{ color: red; }}"));
            let js = format!(
                r#"
                (() => {{
                    const f = document.createElement('iframe');
                    document.body.appendChild(f);
                    const fw = f.contentWindow;
                    const fd = f.contentDocument;
                    const lnk = fd.createElement('link');
                    lnk.setAttribute('rel', 'stylesheet');
                    lnk.setAttribute('href', '../suite-{iter}.css');
                    fd.head.appendChild(lnk);
                    // Simulate React MessageChannel + Angular zone.js prototype patch +
                    // Lit adoptedStyleSheets + CustomElement + BroadcastChannel all inside child_ctx.
                    fw.eval(`
                        globalThis.__big = new Uint8Array(512 * 1024);
                        // 1. React scheduler unclosed MessageChannel with onmessage closure
                        const mc = new MessageChannel();
                        mc.port1.onmessage = () => globalThis.__big.length;
                        mc.port2.postMessage('react-work');

                        // 2. Angular zone.js prototype patching on EventTarget / Node / HTMLElement
                        const etProto = Object.getPrototypeOf(Object.getPrototypeOf(Object.getPrototypeOf(Object.getPrototypeOf(document.createElement('div')))));
                        if (typeof EventTarget !== 'undefined') {{
                            const origAdd = EventTarget.prototype.addEventListener;
                            EventTarget.prototype.addEventListener = function(t, fn, o) {{
                                return origAdd.call(this, t, fn, o);
                            }};
                            EventTarget.prototype.__zone_symbol__big = () => globalThis.__big;
                        }}
                        etProto.__zone_symbol__et = () => globalThis.__big;
                        Node.prototype.__zone_symbol__node = () => globalThis.__big;
                        HTMLElement.prototype.__zone_symbol__el = () => globalThis.__big;

                        // 3. Lit custom element + ShadowRoot.adoptedStyleSheets + detached shadow host
                        class LitCard extends HTMLElement {{}}
                        customElements.define('x-lit-{iter}', LitCard);
                        const sheet = new CSSStyleSheet();
                        sheet.replaceSync(':host {{ display: block; color: rgb(1,2,3); }} .row {{ padding: 4px; }}');
                        for (let i = 0; i < 40; i++) {{
                            const card = document.createElement('x-lit-{iter}');
                            const sr = card.attachShadow({{ mode: 'open' }});
                            sr.adoptedStyleSheets = [sheet];
                            const sp = document.createElement('span');
                            sp.textContent = 'item-' + i;
                            sr.appendChild(sp);
                            document.body.appendChild(card);
                            if (i === 0) card.remove(); // detached before unload
                        }}

                        // 4. Unclosed BroadcastChannel
                        const bc = new BroadcastChannel('sp3-chan-{iter}');
                        bc.onmessage = () => globalThis.__big.length;

                        // 5. Focused element + ResizeObserver created inside iframe
                        const btn = document.createElement('button');
                        document.body.appendChild(btn);
                        btn.focus();
                        const ro = new ResizeObserver(() => globalThis.__big.length);
                        ro.observe(btn);
                    `);
                    globalThis.__curIframe = f;
                    globalThis.__curDoc = fd;
                    return 'ok';
                }})()
                "#
            );
            let out = vm.eval_string(&js).expect("iteration script must succeed");
            assert_eq!(out, "ok");
            vm.with_scope(|scope| {
                let g = scope.get_current_context().global(scope);
                if let Some(fd) = super::prop_obj(scope, g, "__curDoc") {
                    let u = super::v8_str(
                        scope,
                        &format!("https://speedometer.test/suite-{iter}/index.html"),
                    );
                    super::set_prop(scope, fd, "_url", u.into());
                }
            });
            vm.eval_string(
                "(() => { const f = globalThis.__curIframe; delete globalThis.__curIframe; delete globalThis.__curDoc; f.remove(); })()",
            )
            .expect("iframe detach must succeed");
        }

        vm.with_scope(|scope| {
            diting_runtime::vm::perform_current_microtask_checkpoint(scope);
        });
        for _ in 0..3 {
            vm.with_scope(|scope| {
                scope.low_memory_notification();
                crate::dom_wrapper::drain_pending_gc(scope);
            });
        }

        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            // 1. MessagePort registry must be completely empty and sweep timer disarmed.
            let mp_pk = {
                let k = istr(scope, b"diting:mp_slot");
                v8::Private::for_api(scope, Some(k))
            };
            if let Some(slot_v) = g.get_private(scope, mp_pk)
                && let Some(st) = read_patch_slot(scope, slot_v).and_then(as_arr)
            {
                let reg_sz = idx_set(scope, st, 1).map(|s| s.size()).unwrap_or(0);
                assert_eq!(reg_sz, 0, "MessagePort port_reg leaked across iterations");
                assert!(
                    !idx_bool(scope, st, 2),
                    "MessagePort sweep interval must disarm when port_reg is empty"
                );
            }
            // 2. BroadcastChannel registry must be empty.
            if let Some(bc_reg) = priv_get_map(scope, g, b"diting#s:bc_reg") {
                assert_eq!(
                    bc_reg.size(),
                    0,
                    "BroadcastChannel registry leaked across iterations"
                );
            }
            // 3. adoptedStyleSheets state & realm flag must be fully reset.
            if let Some(ast) = priv_get_obj(scope, g, b"diting#g:adoptedState") {
                assert_eq!(
                    prop_set(scope, ast, "owners").map(|s| s.size()).unwrap_or(0),
                    0
                );
                assert_eq!(
                    prop_map(scope, ast, "sheetOwners")
                        .map(|m| m.size())
                        .unwrap_or(0),
                    0
                );
                assert_eq!(
                    prop_map(scope, ast, "lastShadowByHost")
                        .map(|m| m.size())
                        .unwrap_or(0),
                    0
                );
            }
            let has_adopted =
                crate::realm_state::with_active_realm_ref(scope, |st| st.has_adopted_sheets.get())
                    .unwrap_or(true);
            assert!(
                !has_adopted,
                "realm.has_adopted_sheets must reset to false once all owners unload"
            );
            // 4. CreationRealmRegistry must drop to 0 active realms & 0 tracked nodes.
            let (active_realms, tracked_nodes) = crate::dom_wrapper::creation_realm_stats(scope);
            assert_eq!(
                active_realms, 0,
                "CreationRealmRegistry leaked disposed RealmProtoEntry (active={active_realms}, nodes={tracked_nodes})"
            );
            assert_eq!(
                tracked_nodes, 0,
                "CreationRealmRegistry leaked tracked nodes"
            );
            // 5. All iframe V8 contexts must be disposed.
            assert_eq!(
                crate::webidl::iframe::iframe_context::live_context_count(scope),
                0
            );
        });

        // 6. DomCore & DomTree must be completely clean.
        assert!(
            !core.has_ce.get(),
            "DomCore::has_ce must reset to false when all iframe CEs unload"
        );
        assert!(core.ce_state.borrow().is_empty());
        assert!(core.ce_observed.borrow().is_empty());
        assert!(
            core.ext_sheets.borrow().is_empty(),
            "ext_sheets leaked iframe/adopted CSS: {:?}",
            core.ext_sheets.borrow().keys().collect::<Vec<_>>()
        );
        assert_eq!(dom.shadow_root_count(), 0);
        assert!(
            dom.len() <= baseline_nodes + 4,
            "DomTree leaked nodes: baseline={baseline_nodes}, now={}",
            dom.len()
        );
    }

    #[test]
    fn iframe_repeated_cycles_reclaim_dom_nodes_without_manual_gc() {
        let (mut vm, dom, _core) = boot_iframe_vm();
        let baseline_nodes = dom.len();

        for iter in 0..12 {
            let js = format!(
                r#"
                (() => {{
                    const f = document.createElement('iframe');
                    document.body.appendChild(f);
                    const fw = f.contentWindow;
                    fw.eval(`
                        const wrap = document.createElement('div');
                        document.body.appendChild(wrap);
                        for (let i = 0; i < 500; i++) {{
                            const d = document.createElement('div');
                            d.className = 'row';
                            d.id = 'r-{iter}-' + i;
                            if (i < 5) {{
                                const sr = d.attachShadow({{ mode: 'open' }});
                                sr.appendChild(document.createElement('span'));
                            }}
                            wrap.appendChild(d);
                        }}
                    `);
                    f.remove();
                    return 'ok';
                }})()
                "#
            );
            assert_eq!(vm.eval_string(&js).unwrap(), "ok");
        }

        // NO manual low_memory_notification() here: tiered iframe GC pressure must
        // keep DomTree nodes & shadow roots bounded automatically across 12 x ~515 nodes!
        let live_nodes = dom.len();
        let live_shadows = dom.shadow_root_count();
        assert!(
            live_nodes < baseline_nodes + 2_200,
            "automatic iframe GC pressure did not reclaim DOM nodes across 12 cycles: baseline={baseline_nodes}, live={live_nodes}"
        );
        assert!(
            live_shadows <= 20,
            "automatic iframe GC pressure did not reclaim shadow roots across 12 cycles: live_shadows={live_shadows}"
        );
        let live_ctxs =
            vm.with_scope(|s| crate::webidl::iframe::iframe_context::live_context_count(s));
        assert_eq!(live_ctxs, 0);
    }

    #[test]
    fn cross_suite_html_iframe_shadow_and_ce_keep_fast_paths_and_clean_imports() {
        let (mut vm, _dom, core) = boot_iframe_vm();

        // Populate a linked stylesheet + nested @import child sheet for suite 1
        // and a shared main-doc sheet that must survive iframe unload.
        core.ext_sheets.borrow_mut().insert(
            "https://speedometer.test/suite1/app.css".to_string(),
            "@import url('./theme.css'); .a { color: red; }".to_string(),
        );
        core.ext_sheets.borrow_mut().insert(
            "https://speedometer.test/suite1/theme.css".to_string(),
            "@import './base.css'; .t { color: blue; }".to_string(),
        );
        core.ext_sheets.borrow_mut().insert(
            "https://speedometer.test/suite1/base.css".to_string(),
            ".b { color: green; }".to_string(),
        );
        core.ext_sheets.borrow_mut().insert(
            "https://speedometer.test/main.css".to_string(),
            ".main { color: black; }".to_string(),
        );

        let js = r#"
        (() => {
            const mainLink = document.createElement('link');
            mainLink.setAttribute('rel', 'stylesheet');
            mainLink.setAttribute('href', '/main.css');
            document.head.appendChild(mainLink);

            // Suite 1: WebComponents + ShadowRoot + FACE + @import stylesheet inside HTML iframe
            const f1 = document.createElement('iframe');
            document.body.appendChild(f1);
            const fd1 = f1.contentDocument;
            const fw1 = f1.contentWindow;
            const l1 = fd1.createElement('link');
            l1.setAttribute('rel', 'stylesheet');
            l1.setAttribute('href', 'app.css');
            fd1.head.appendChild(l1);
            fw1.eval(`
                class FaceWidget extends HTMLElement {
                    static formAssociated = true;
                    constructor() {
                        super();
                        const sr = this.attachShadow({ mode: 'open' });
                        const d = document.createElement('div');
                        sr.appendChild(d);
                    }
                }
                customElements.define('x-face-widget', FaceWidget);
                for (let i = 0; i < 10; i++) {
                    const w = document.createElement('x-face-widget');
                    document.body.appendChild(w);
                    const plain = document.createElement('span');
                    if (plain.tagName !== 'SPAN' || plain.customElementRegistry !== customElements) {
                        throw new Error('suite1 plain elem mismatch');
                    }
                    document.body.appendChild(plain);
                }
            `);
            globalThis.__f1 = f1;
            globalThis.__fd1 = fd1;
            return 'suite1-ok';
        })()
        "#;
        assert_eq!(vm.eval_string(js).unwrap(), "suite1-ok");

        // Verify HTML iframe ShadowRoot kept foreign_doc_state <= FOREIGN_DOC_DETACHED (1)
        // AND plain iframe elements did NOT pollute DomCore::ce_node_reg!
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            if let Some(fd1) = super::prop_obj(scope, g, "__fd1") {
                let u = super::v8_str(scope, "https://speedometer.test/suite1/index.html");
                super::set_prop(scope, fd1, "_url", u.into());
            }
            let fstate = crate::webidl::dom::domcore_node::foreign_doc_state(scope, g);
            assert_eq!(
                fstate,
                Some(crate::webidl::dom::domcore_node::FOREIGN_DOC_DETACHED),
                "HTML iframe ShadowRoot must NOT poison foreign_doc_state to FOREIGN_DOC_NATIVE (2)"
            );
            assert!(
                core.ce_node_reg.borrow().is_empty(),
                "plain/global-registry iframe elements must not pollute ce_node_reg"
            );
            assert!(
                crate::webidl::core::v8_util::priv_get_bool(scope, g, b"diting#g:faceEver"),
                "FACE widget should set faceEver while alive"
            );
        });

        // Tear down Suite 1 iframe and check sticky-latch resets + @import sheet cleanup.
        vm.eval_string("(() => { const f = globalThis.__f1; delete globalThis.__f1; delete globalThis.__fd1; f.remove(); })()").unwrap();

        assert!(
            !core
                .ext_sheets
                .borrow()
                .contains_key("https://speedometer.test/suite1/app.css"),
            "iframe link sheet must be evicted"
        );
        assert!(
            !core
                .ext_sheets
                .borrow()
                .contains_key("https://speedometer.test/suite1/theme.css"),
            "iframe @import child sheet must be evicted"
        );
        assert!(
            !core
                .ext_sheets
                .borrow()
                .contains_key("https://speedometer.test/suite1/base.css"),
            "iframe nested @import child sheet must be evicted"
        );
        assert!(
            core.ext_sheets
                .borrow()
                .contains_key("https://speedometer.test/main.css"),
            "main doc stylesheet must be preserved"
        );

        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            assert!(
                !crate::webidl::core::v8_util::priv_get_bool(scope, g, b"diting#g:faceEver"),
                "faceEver must reset once all iframe FACE elements unload"
            );
            assert!(
                !crate::webidl::core::v8_util::priv_get_bool(scope, g, b"diting#g:ceEver"),
                "ceEver must reset once all iframe CEs unload"
            );
            assert_eq!(
                crate::webidl::dom::domcore_node::foreign_doc_state(scope, g),
                Some(crate::webidl::dom::domcore_node::FOREIGN_DOC_DETACHED),
            );
        });

        // Suite 2: subsequent iframe after a `new Document()` (which DOES call ce_bind)
        // must still create plain HTML elements via fast path AND preserve new Document() null registry.
        let js2 = r#"
        (() => {
            const detached = new Document();
            const dEl = detached.createElement('div');
            if (dEl.customElementRegistry !== null) throw new Error('detached doc must have null registry');
            const f2 = document.createElement('iframe');
            document.body.appendChild(f2);
            const ok = f2.contentWindow.eval(`
                const el = document.createElement('div');
                const svg = document.createElementNS('http://www.w3.org/2000/svg', 'rect');
                el.tagName === 'DIV'
                    && el instanceof HTMLDivElement
                    && el.customElementRegistry === customElements
                    && svg.tagName === 'rect'
                    && svg.customElementRegistry === customElements
            `);
            f2.remove();
            return ok ? 'suite2-ok' : 'suite2-bad';
        })()
        "#;
        assert_eq!(vm.eval_string(js2).unwrap(), "suite2-ok");
    }

    #[test]
    fn evict_sw_iframe_client_reclaims_immediately_on_iframe_unload() {
        let (mut vm, _dom, _core) = boot_iframe_vm();
        let setup = r#"
        (() => {
            const f = document.createElement('iframe');
            document.body.appendChild(f);
            void f.contentWindow;
            globalThis.__swFrame = f;
            return 'ok';
        })()
        "#;
        assert_eq!(vm.eval_string(setup).unwrap(), "ok");

        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let el = super::prop_obj(scope, g, "__swFrame").expect("iframe element");
            let iwin = super::prop_obj(scope, el, "_iframeWin").expect("_iframeWin");
            crate::webidl::worker::service_worker_clients::attach_iframe_sw_controller(
                scope,
                g,
                el,
                iwin,
                "https://speedometer.test/sub/index.html",
                None,
            );
            let before = super::priv_get_arr(scope, g, b"diting#swIframeClients")
                .map(|a| a.length())
                .unwrap_or(0);
            assert_eq!(
                before, 1,
                "HTTP iframe should register one entry in diting#swIframeClients"
            );
            // Also seed incumbentWindow with the iframe's WindowProxy to verify unload clears it.
            let proxy = super::priv_get_obj(scope, el, b"diting#iframeWinProxy")
                .or_else(|| super::prop_obj(scope, el, "_iframeWinProxy"))
                .unwrap_or(iwin);
            super::priv_set(scope, g, b"diting#g:incumbentWindow", proxy.into());
        });

        vm.eval_string(
            "(() => { const f = globalThis.__swFrame; delete globalThis.__swFrame; f.remove(); })()",
        )
        .expect("iframe removal must succeed");

        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let after = super::priv_get_arr(scope, g, b"diting#swIframeClients")
                .map(|a| a.length())
                .unwrap_or(0);
            assert_eq!(
                after, 0,
                "removing iframe must immediately evict its diting#swIframeClients entry without waiting for 32"
            );
            assert!(
                super::priv_get_obj(scope, g, b"diting#g:incumbentWindow").is_none(),
                "unloading iframe must clear stale diting#g:incumbentWindow pointing to its window/proxy"
            );
            assert!(
                crate::webidl::core::v8_util::priv_get_fn(scope, g, b"diting#g:hitTarget")
                    .is_some(),
                "diting#g:hitTarget CDP helper function must remain intact"
            );
        });
    }

    #[test]
    fn detached_shadow_and_template_coexistence_preserves_stamping_gc_and_events() {
        let (mut vm, dom, _core) = boot_iframe_vm();

        // Keep an unrelated detached shadow host and detached <template> alive so
        // `has_shadow_roots() && has_template_hosts()` stay true globally.
        let seed = r#"
        (() => {
            const shHost = document.createElement('div');
            const sr = shHost.attachShadow({ mode: 'open' });
            sr.appendChild(document.createElement('span'));
            globalThis.__unrelatedShadowHost = shHost;

            const tpl = document.createElement('template');
            tpl.innerHTML = '<i>seed</i>';
            globalThis.__unrelatedTmpl = tpl;
            return 'seeded';
        })()
        "#;
        assert_eq!(vm.eval_string(seed).unwrap(), "seeded");
        {
            let rv = dom.read_view();
            assert!(
                rv.has_shadow_roots(),
                "precondition: unrelated shadow root must exist"
            );
            assert!(
                rv.has_template_hosts(),
                "precondition: unrelated template host must exist"
            );
        }

        // 1. Creation-realm stamping on plain, shadow, and <template> subtrees
        //    under global has_shadow && has_tmpl (including include_root=false).
        let stamp_js = r#"
        (() => {
            const f = document.createElement('iframe');
            document.body.appendChild(f);
            const fw = f.contentWindow;
            const ok = fw.eval(`
                const plain = document.createElement('div');
                plain.innerHTML = '<section><span class="p">hi</span><b>ok</b></section>';
                const tplWrap = document.createElement('div');
                tplWrap.innerHTML = '<template><p class="in-tpl">t</p></template>';
                const tpl = tplWrap.firstChild;
                const tplP = tpl.content.querySelector('p');
                const shHost = document.createElement('div');
                const sr = shHost.attachShadow({ mode: 'open' });
                sr.innerHTML = '<em class="in-sr">s</em>';
                const srEm = sr.querySelector('em');
                plain.querySelector('span') instanceof HTMLSpanElement
                    && tpl instanceof HTMLTemplateElement
                    && tpl.content instanceof DocumentFragment
                    && tplP instanceof HTMLParagraphElement
                    && srEm instanceof HTMLElement
            `);
            globalThis.__stampIframe = f;
            // Build a host with both a shadow root and a <template> child on the
            // main document to verify stamp_subtree_creation_realm(..., false).
            const probe = document.createElement('div');
            const probeSr = probe.attachShadow({ mode: 'open' });
            const probeSrChild = document.createElement('span');
            probeSr.appendChild(probeSrChild);
            const probeTpl = document.createElement('template');
            const probeTplChild = document.createElement('p');
            probeTpl.content.appendChild(probeTplChild);
            probe.appendChild(probeTpl);
            globalThis.__probeHost = probe;
            globalThis.__probeSr = probeSr;
            globalThis.__probeSrChild = probeSrChild;
            globalThis.__probeTpl = probeTpl;
            globalThis.__probeTplContent = probeTpl.content;
            globalThis.__probeTplChild = probeTplChild;
            return ok ? 'stamp-ok' : 'stamp-bad';
        })()
        "#;
        assert_eq!(vm.eval_string(stamp_js).unwrap(), "stamp-ok");

        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let f = super::prop_obj(scope, g, "__stampIframe").expect("iframe");
            let iwin = super::prop_obj(scope, f, "_iframeWin").expect("_iframeWin");
            let rid = crate::webidl::iframe::iframe_proto::win_realm_id(scope, iwin);
            assert_ne!(rid, 0, "iframe must have a nonzero creation-realm ID");
            let nid_of = |sc: &mut v8::PinScope<'_, '_>, key: &str| -> i32 {
                let o = super::prop_obj(sc, g, key).expect(key);
                crate::dom_wrapper::dom_node_nid(sc, o).expect("nid")
            };
            let host_nid = nid_of(scope, "__probeHost");
            let sr_nid = nid_of(scope, "__probeSr");
            let sr_child_nid = nid_of(scope, "__probeSrChild");
            let tpl_nid = nid_of(scope, "__probeTpl");
            let tpl_content_nid = nid_of(scope, "__probeTplContent");
            let tpl_child_nid = nid_of(scope, "__probeTplChild");
            crate::dom_wrapper::stamp_subtree_creation_realm(scope, host_nid, rid, false);
            assert_eq!(
                crate::dom_wrapper::node_creation_realm(scope, host_nid),
                0,
                "include_root=false must leave root_nid unstamped"
            );
            for (label, nid) in [
                ("shadowRoot", sr_nid),
                ("shadowChild", sr_child_nid),
                ("template", tpl_nid),
                ("templateContent", tpl_content_nid),
                ("templateChild", tpl_child_nid),
            ] {
                assert_eq!(
                    crate::dom_wrapper::node_creation_realm(scope, nid),
                    rid,
                    "stamp_subtree_creation_realm must stamp {label}"
                );
            }
        });
        vm.eval_string(concat!(
            "(() => { ",
            "const f = globalThis.__stampIframe; ",
            "for (const k of ['__stampIframe','__probeHost','__probeSr','__probeSrChild','__probeTpl','__probeTplContent','__probeTplChild']) delete globalThis[k]; ",
            "f.remove(); ",
            "})()",
        ))
        .unwrap();
        for _ in 0..3 {
            vm.with_scope(|scope| {
                scope.low_memory_notification();
                crate::dom_wrapper::drain_pending_gc(scope);
            });
        }

        // 2. Plain detached leaves & subtrees reclaim under global has_shadow && has_tmpl,
        //    while detached shadow/template subtrees with a live descendant stay retained.
        let nodes_before_churn = dom.len();
        let gc_setup = r#"
        (() => {
            const churn = [];
            for (let i = 0; i < 200; i++) {
                churn.push(document.createElement('div'));
            }
            for (let i = 0; i < 50; i++) {
                const d = document.createElement('div');
                d.innerHTML = '<ul><li>a</li><li>b</li><li>c</li></ul>';
                churn.push(d);
            }
            globalThis.__churn = churn;
            // Keep ONLY inner descendants of a detached shadow host and detached <template>.
            const pinHost = document.createElement('div');
            const pinSr = pinHost.attachShadow({ mode: 'open' });
            const pinSrSpan = document.createElement('span');
            pinSr.appendChild(pinSrSpan);
            globalThis.__pinSrSpan = pinSrSpan;

            const pinTpl = document.createElement('template');
            const pinTplP = document.createElement('p');
            pinTpl.content.appendChild(pinTplP);
            globalThis.__pinTplP = pinTplP;
            return 'churn-done';
        })()
        "#;
        assert_eq!(vm.eval_string(gc_setup).unwrap(), "churn-done");
        let nodes_after_churn = dom.len();
        assert!(
            nodes_after_churn >= nodes_before_churn + 500,
            "expected detached churn nodes before GC"
        );
        vm.eval_string("delete globalThis.__churn").unwrap();
        for _ in 0..3 {
            vm.with_scope(|scope| {
                scope.low_memory_notification();
                crate::dom_wrapper::drain_pending_gc(scope);
            });
        }
        let nodes_after_gc = dom.len();
        assert!(
            nodes_after_gc <= nodes_before_churn + 24,
            "plain detached leaves/subtrees must reclaim under global shadow+template: before={nodes_before_churn}, after_gc={nodes_after_gc}"
        );
        let pin_check = r#"
        (() => {
            const okSr = globalThis.__pinSrSpan.getRootNode().host.tagName === 'DIV';
            const okTpl = globalThis.__pinTplP.parentNode && globalThis.__pinTplP.parentNode.nodeType === 11;
            delete globalThis.__pinSrSpan;
            delete globalThis.__pinTplP;
            return (okSr && okTpl) ? 'retained-ok' : 'retained-bad';
        })()
        "#;
        assert_eq!(vm.eval_string(pin_check).unwrap(), "retained-ok");
        for _ in 0..3 {
            vm.with_scope(|scope| {
                scope.low_memory_notification();
                crate::dom_wrapper::drain_pending_gc(scope);
            });
        }
        assert_eq!(
            dom.shadow_root_count(),
            1,
            "dropped detached shadow subtree must reclaim leaving only the unrelated shadow root"
        );

        // 3. Plain light-DOM and Shadow DOM event dispatch (composed, non-composed,
        //    slotted, direct ShadowRoot target, and closed shadow root) under global has_any_sr.
        let ev_js = r#"
        (() => {
            // (a) Plain light-DOM dispatch (path never touches shadow)
            const lp = document.createElement('div');
            const lc = document.createElement('button');
            lp.appendChild(lc);
            document.body.appendChild(lp);
            const lightLog = [];
            lc.addEventListener('plain-ev', e => lightLog.push('c:' + (e.target === lc) + ':' + (e.composedPath()[0] === lc && e.composedPath()[1] === lp)));
            lp.addEventListener('plain-ev', e => lightLog.push('p:' + (e.target === lc)));
            lc.dispatchEvent(new CustomEvent('plain-ev', { bubbles: true }));

            // (b) Open shadow DOM: composed retargeting, non-composed containment,
            //     slotted light child, and direct ShadowRoot dispatch.
            const host = document.createElement('div');
            const sr = host.attachShadow({ mode: 'open' });
            const slot = document.createElement('slot');
            const inner = document.createElement('span');
            sr.appendChild(slot);
            sr.appendChild(inner);
            const slotted = document.createElement('b');
            host.appendChild(slotted);
            document.body.appendChild(host);

            const compLog = [];
            inner.addEventListener('c-ev', e => compLog.push('in:' + (e.target === inner)));
            host.addEventListener('c-ev', e => compLog.push('host:' + (e.target === host)));
            inner.dispatchEvent(new CustomEvent('c-ev', { bubbles: true, composed: true }));

            const nonCompLog = [];
            inner.addEventListener('nc-ev', () => nonCompLog.push('in'));
            sr.addEventListener('nc-ev', () => nonCompLog.push('sr'));
            host.addEventListener('nc-ev', () => nonCompLog.push('host'));
            inner.dispatchEvent(new CustomEvent('nc-ev', { bubbles: true, composed: false }));

            const slotLog = [];
            slot.addEventListener('sl-ev', () => slotLog.push('slot'));
            host.addEventListener('sl-ev', () => slotLog.push('host'));
            slotted.dispatchEvent(new CustomEvent('sl-ev', { bubbles: true, composed: true }));

            const directSrLog = [];
            sr.addEventListener('sr-ev', e => directSrLog.push('sr:' + (e.target === sr)));
            host.addEventListener('sr-ev', e => directSrLog.push('host:' + (e.target === host)));
            sr.dispatchEvent(new CustomEvent('sr-ev', { bubbles: true, composed: true }));

            // (c) Closed shadow root hides internal nodes from host's composedPath()
            const chost = document.createElement('div');
            const csr = chost.attachShadow({ mode: 'closed' });
            const cinner = document.createElement('span');
            csr.appendChild(cinner);
            document.body.appendChild(chost);
            let closedOk = false;
            chost.addEventListener('cl-ev', e => {
                const p = e.composedPath();
                closedOk = e.target === chost && !p.includes(csr) && !p.includes(cinner);
            });
            cinner.dispatchEvent(new CustomEvent('cl-ev', { bubbles: true, composed: true }));

            lp.remove();
            host.remove();
            chost.remove();
            delete globalThis.__unrelatedShadowHost;
            delete globalThis.__unrelatedTmpl;

            return JSON.stringify({ lightLog, compLog, nonCompLog, slotLog, directSrLog, closedOk });
        })()
        "#;
        let ev_out = vm
            .eval_string(ev_js)
            .expect("event dispatch test must succeed");
        assert_eq!(
            ev_out,
            "{\"lightLog\":[\"c:true:true\",\"p:true\"],\"compLog\":[\"in:true\",\"host:true\"],\"nonCompLog\":[\"in\",\"sr\"],\"slotLog\":[\"slot\",\"host\"],\"directSrLog\":[\"sr:true\",\"host:true\"],\"closedOk\":true}"
        );
    }

    #[test]
    fn iframe_with_stylesheet_link_does_not_leak_ghost_v8_context() {
        let (mut vm, _dom, core) = boot_iframe_vm();
        core.ext_sheets.borrow_mut().insert(
            "https://example.test/a.css".to_string(),
            ".x { color: red; }".to_string(),
        );
        let before = vm.with_scope(|scope| super::super::iframe_context::live_context_count(scope));
        assert_eq!(before, 0);

        let js = r#"
        (() => {
            const f = document.createElement('iframe');
            f.srcdoc = '<!doctype html><html><head><link rel="stylesheet" href="https://example.test/a.css"></head><body><script>window.__ok = 42;</script></body></html>';
            document.body.appendChild(f);
            globalThis.__testF = f;
            return 'appended';
        })()
        "#;
        assert_eq!(vm.eval_string(js).unwrap(), "appended");
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        for _ in 0..8 {
            let _ = vm.poll_event_loop(&mut cx);
        }
        let check_and_remove = r#"
        (() => {
            const f = globalThis.__testF;
            const ok = f.contentWindow && f.contentWindow.__ok === 42;
            delete globalThis.__testF;
            f.remove();
            return ok ? 'ok' : 'bad';
        })()
        "#;
        assert_eq!(vm.eval_string(check_and_remove).unwrap(), "ok");
        let after = vm.with_scope(|scope| super::super::iframe_context::live_context_count(scope));
        assert_eq!(
            after, 0,
            "removing an iframe with <link rel=\"stylesheet\"> must not leak a ghost about:blank v8::Context"
        );
    }

    #[test]
    fn wave7c_frame_registry_fast_paths_and_cached_win_ctor_parity() {
        let (mut vm, _dom, _core) = boot_iframe_vm();
        // Zero registered frames initially -> O(1) fast-exit path.
        assert!(!vm.with_scope(|s| super::super::iframe_context::has_registered_frames_fast(s)));

        let setup_js = r#"
        (() => {
            const f1 = document.createElement('iframe');
            f1.srcdoc = '<!doctype html><html><head><title>F1</title></head><body><div id="a">hi</div><script>window.v = 11;</script></body></html>';
            document.body.appendChild(f1);

            const f2 = document.createElement('iframe');
            f2.srcdoc = '<!doctype html><html><head></head><body><div id="b">yo</div><script>window.v = 22;</script></body></html>';
            document.body.appendChild(f2);
            globalThis.__f1 = f1;
            globalThis.__f2 = f2;
            return 'ready';
        })()
        "#;
        assert_eq!(vm.eval_string(setup_js).unwrap(), "ready");
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        for _ in 0..8 {
            let _ = vm.poll_event_loop(&mut cx);
        }

        let js = r#"
        (() => { try {
            const f1 = globalThis.__f1;
            const f2 = globalThis.__f2;

            // Removing non-iframe subtrees while iframes are registered must not prune f1/f2.
            const box = document.createElement('div');
            for (let i = 0; i < 40; i++) {
                const p = document.createElement('p');
                p.id = 'p-' + i;
                p.textContent = 'row ' + i;
                box.appendChild(p);
            }
            document.body.appendChild(box);
            box.remove();

            // Verify fast-path defaultView, location, activeElement, ownerDocument,
            // cached census parity (`on*`, `crossOriginIsolated`, `scrollX`), and hidden `_` props.
            const d1 = f1.contentDocument;
            const d2 = f2.contentDocument;
            const w1 = f1.contentWindow;
            const w2 = f2.contentWindow;
            const dvOk = d1.defaultView === w1 && d2.defaultView === w2;
            const locOk = d1.location === w1.location && typeof d1.location.href === 'string';
            const aeOk = d1.activeElement === d1.body && d2.activeElement === d2.body;
            const titleOk = d1.title === 'F1' && d2.title === '';
            const frag = d1.createDocumentFragment();
            const child = d1.createElement('span');
            frag.appendChild(child);
            d1.body.appendChild(frag);
            const ownerOk = child.ownerDocument === d1 && d1.getElementById('a').ownerDocument === d1;

            // `on*` handlers must stay isolated per iframe despite cached census getters/setters.
            const fn1 = () => 1;
            const fn2 = () => 2;
            w1.onclick = fn1;
            w2.onclick = fn2;
            const onOk = w1.onclick === fn1 && w2.onclick === fn2 && w1.onload === null;
            const forcedOk = typeof w1.isSecureContext === 'boolean'
                && typeof w1.crossOriginIsolated === 'boolean'
                && w1.scrollX === 0 && w2.scrollY === 0;
            const enumUnderscoreWin = Object.keys(w1).filter(k => k.startsWith('_'));
            const enumUnderscoreDoc = Object.keys(d1).filter(k => k.startsWith('_') && k !== '_writeAnchor');

            // Nested iframe inside f1 must also unregister when f1 is removed.
            const nested = d1.createElement('iframe');
            nested.srcdoc = '<!doctype html><html><body>nested</body></html>';
            d1.body.appendChild(nested);
            const nestedOk = Boolean(nested.contentWindow && nested.contentDocument.body.textContent === 'nested');

            // Sandbox dynamic mutation must invalidate WindowProxy same-origin fast path.
            const w1v = w1.v;
            const w2v = w2.v;
            f2.setAttribute('sandbox', '');
            let blockedAfterSandbox = false;
            try { void w2.document; } catch (e) { blockedAfterSandbox = Boolean(e && e.name === 'SecurityError'); }

            return JSON.stringify({
                dvOk, locOk, aeOk, titleOk, ownerOk, onOk, forcedOk, nestedOk,
                blockedAfterSandbox,
                w1v, w2v,
                enumUnderscoreWin, enumUnderscoreDoc,
            });
        } catch (err) {
            return 'ERR:' + String(err) + ' | ' + (err && err.stack);
        } })()
        "#;
        let out = vm.eval_string(js).expect("wave7c js check must succeed");
        assert_eq!(
            out,
            "{\"dvOk\":true,\"locOk\":true,\"aeOk\":true,\"titleOk\":true,\"ownerOk\":true,\"onOk\":true,\"forcedOk\":true,\"nestedOk\":true,\"blockedAfterSandbox\":true,\"w1v\":11,\"w2v\":22,\"enumUnderscoreWin\":[],\"enumUnderscoreDoc\":[]}"
        );
        assert!(vm.with_scope(|s| super::super::iframe_context::has_registered_frames_fast(s)));

        let teardown = r#"
        (() => {
            globalThis.__f1.remove();
            globalThis.__f2.remove();
            delete globalThis.__f1;
            delete globalThis.__f2;
            return 'done';
        })()
        "#;
        assert_eq!(vm.eval_string(teardown).unwrap(), "done");
        assert!(
            !vm.with_scope(|s| super::super::iframe_context::has_registered_frames_fast(s)),
            "all registered frames (including nested) must be unnoted after parent removal"
        );
        assert_eq!(
            vm.with_scope(|s| super::super::iframe_context::live_context_count(s)),
            0
        );
    }

    #[test]
    fn wave8a_srcdoc_pure_rust_nested_frames_and_iframe_code_cache() {
        let (mut vm, _dom, _core) = boot_iframe_vm();
        let mut big_body = String::from("window.__sum = (function() { let s = 0;\n");
        let mut idx = 0;
        while big_body.len() < 2600 {
            big_body.push_str(&format!(
                "function f_{idx}(x) {{ return (x + {idx}) & 255; }}\n"
            ));
            idx += 1;
        }
        big_body.push_str("s = f_0(10) + f_1(20); return s; })();");

        let before = diting_runtime::vm::code_cache::stats();
        let html = format!(
            concat!(
                "<!doctype html><html><body>",
                "<iframe id=\"before\" srcdoc=\"<!doctype html><body>B</body>\"></iframe>",
                "<div id=\"pad\"><p><span>a</span><b>b</b></p></div>",
                "<script>{big_body}</script>",
                "<iframe id=\"after\" srcdoc=\"<!doctype html><body>A</body>\"></iframe>",
                "</body></html>"
            ),
            big_body = big_body
        );
        let html_json = serde_json::to_string(&html).unwrap();

        for iter in 0..2 {
            let js = format!(
                r#"
                (() => {{
                    const f = document.createElement('iframe');
                    f.srcdoc = {html_json};
                    document.body.appendChild(f);
                    globalThis.__w8f = f;
                    return 'iter-{iter}';
                }})()
                "#
            );
            assert_eq!(vm.eval_string(&js).unwrap(), format!("iter-{iter}"));
            let waker = std::task::Waker::noop();
            let mut cx = std::task::Context::from_waker(waker);
            for _ in 0..10 {
                let _ = vm.poll_event_loop(&mut cx);
            }
            let check = r#"
            (() => {
                const f = globalThis.__w8f;
                const d = f.contentDocument;
                const w = f.contentWindow;
                const b = d.getElementById('before');
                const a = d.getElementById('after');
                const res = JSON.stringify({
                    sum: w.__sum,
                    framesLen: w.length,
                    bTxt: b && b.contentDocument && b.contentDocument.body && b.contentDocument.body.textContent,
                    aTxt: a && a.contentDocument && a.contentDocument.body && a.contentDocument.body.textContent,
                });
                delete globalThis.__w8f;
                f.remove();
                return res;
            })()
            "#;
            assert_eq!(
                vm.eval_string(check).unwrap(),
                "{\"sum\":31,\"framesLen\":2,\"bTxt\":\"B\",\"aTxt\":\"A\"}"
            );
        }

        let after = diting_runtime::vm::code_cache::stats();
        assert!(
            after.hits > before.hits,
            "second iframe load with same >=2KiB classic script must hit code cache (before={}, after={})",
            before.hits,
            after.hits
        );
    }

    #[test]
    fn iframe_gc_pressure_preserves_compilation_cache_and_bounds_dom_without_reduce_gc() {
        #[derive(Default)]
        struct GcAudit {
            mc_count: usize,
            all_avail_count: usize,
        }

        unsafe extern "C" fn gc_epilogue_audit(
            _isolate: v8::UnsafeRawIsolatePtr,
            gc_type: v8::GCType,
            flags: v8::GCCallbackFlags,
            data: *mut std::ffi::c_void,
        ) {
            let st = unsafe { &mut *(data as *mut GcAudit) };
            if gc_type == v8::GCType::kGCTypeMarkSweepCompact {
                st.mc_count += 1;
            }
            if (flags & v8::GCCallbackFlags::kGCCallbackFlagCollectAllAvailableGarbage).0 != 0 {
                st.all_avail_count += 1;
            }
        }

        let (mut vm, dom, _core) = boot_iframe_vm();
        let baseline_nodes = dom.len();
        let script_src =
            "(() => { let sum = 0; for (let i = 0; i < 128; i++) sum += i; return sum; })()";

        let compile_script_id = |vm: &mut Vm| -> i32 {
            vm.with_scope(|scope| {
                let src = v8::String::new(scope, script_src).unwrap();
                let script = v8::Script::compile(scope, src, None).unwrap();
                let id = script.get_unbound_script(scope).script_id();
                let _ = script.run(scope);
                id
            })
        };

        let id_before = compile_script_id(&mut vm);
        let ext_before = vm.with_scope(|scope| scope.get_heap_statistics().external_memory());

        let mut audit = GcAudit::default();
        let audit_ptr = (&mut audit as *mut GcAudit).cast::<std::ffi::c_void>();
        vm.with_scope(|scope| {
            scope.add_gc_epilogue_callback(
                gc_epilogue_audit,
                audit_ptr,
                v8::GCType::kGCTypeMarkSweepCompact,
            );
        });

        // 1. Plain-DOM iframe cycling (12 x 500 nodes, no shadows): must trigger normal
        //    non-reducing Mark-Compact without Critical / low_memory_notification.
        for iter in 0..12 {
            let js = format!(
                r#"
                (() => {{
                    const f = document.createElement('iframe');
                    document.body.appendChild(f);
                    f.contentWindow.eval(`
                        const wrap = document.createElement('div');
                        document.body.appendChild(wrap);
                        for (let i = 0; i < 500; i++) {{
                            const d = document.createElement('div');
                            d.id = 'n-{iter}-' + i;
                            wrap.appendChild(d);
                        }}
                    `);
                    f.remove();
                    return 'ok';
                }})()
                "#
            );
            assert_eq!(vm.eval_string(&js).unwrap(), "ok");
        }
        let mc_after_plain = audit.mc_count;
        assert!(
            (1..=6).contains(&mc_after_plain),
            "expected 1..=6 normal Mark-Compacts across 12x500-node cycles (no paired GCs), got {mc_after_plain}"
        );
        assert_eq!(
            audit.all_avail_count, 0,
            "normal iframe DOM reclamation must NEVER trigger Critical / low_memory_notification"
        );
        assert!(
            dom.len() < baseline_nodes + 2_200,
            "normal iframe GC must keep DomTree bounded: baseline={baseline_nodes}, live={}",
            dom.len()
        );

        // 2. Shadow-root iframe teardown: must reclaim detached shadow roots via normal MC.
        let shadow_js = r#"
        (() => {
            const f = document.createElement('iframe');
            document.body.appendChild(f);
            f.contentWindow.eval(`
                for (let i = 0; i < 8; i++) {
                    const host = document.createElement('div');
                    const sr = host.attachShadow({ mode: 'open' });
                    sr.appendChild(document.createElement('span'));
                    document.body.appendChild(host);
                }
            `);
            f.remove();
            return 'ok';
        })()
        "#;
        // 2. Shadow-root iframe teardown: a first cycle whose IIFE still holds
        //    `f.contentWindow` on the JS stack during `f.remove()` leaves its own
        //    8 shadows until return, then a subsequent plain iframe disposal MUST
        //    reclaim all 8 detached shadow roots to 0 via a single normal MC!
        assert_eq!(vm.eval_string(shadow_js).unwrap(), "ok");
        let plain_followup = r#"
        (() => {
            const f = document.createElement('iframe');
            document.body.appendChild(f);
            f.contentWindow.eval('document.body.appendChild(document.createElement("div"));');
            f.remove();
            return 'ok';
        })()
        "#;
        assert_eq!(vm.eval_string(plain_followup).unwrap(), "ok");
        assert_eq!(
            dom.shadow_root_count(),
            0,
            "shadow_cleanup normal MC must reclaim detached iframe shadow roots to 0 once prior JS frame unwinds"
        );
        assert_eq!(
            audit.all_avail_count, 0,
            "shadow_cleanup must NEVER trigger Critical / low_memory_notification"
        );

        // 3. Grow main-document DOM by +2,000 live elements and dispose 2 small iframes:
        //    base_dom_len accounting must NOT trigger spurious or paired GCs.
        let mc_before_main_growth = audit.mc_count;
        let main_grow_js = r#"
        (() => {
            const host = document.createElement('div');
            for (let i = 0; i < 2000; i++) host.appendChild(document.createElement('span'));
            document.body.appendChild(host);
            for (let k = 0; k < 2; k++) {
                const f = document.createElement('iframe');
                document.body.appendChild(f);
                f.contentWindow.eval('for (let i = 0; i < 40; i++) document.body.appendChild(document.createElement("p"));');
                f.remove();
            }
            return 'ok';
        })()
        "#;
        assert_eq!(vm.eval_string(main_grow_js).unwrap(), "ok");
        assert_eq!(
            audit.mc_count, mc_before_main_growth,
            "main-document live DOM growth + 2 small iframe disposals must not trigger spurious GC"
        );
        assert_eq!(audit.all_avail_count, 0);

        vm.with_scope(|scope| {
            scope.remove_gc_epilogue_callback(gc_epilogue_audit, audit_ptr);
        });

        // 4. Verify external_memory probe restored cleanly to net-zero AND V8's
        //    CompilationCache hit the exact same Script ID after all iframe GCs!
        let ext_after = vm.with_scope(|scope| scope.get_heap_statistics().external_memory());
        assert_eq!(
            ext_after, ext_before,
            "trigger_normal_major_gc external_memory probe must restore cleanly (before={ext_before}, after={ext_after})"
        );
        let id_after_iframe_gc = compile_script_id(&mut vm);
        assert_eq!(
            id_after_iframe_gc, id_before,
            "V8 CompilationCache must survive normal iframe GC pressure (before={id_before}, after={id_after_iframe_gc})"
        );

        // 5. Positive control: verify MemoryPressureLevel::Moderate DOES wipe
        //    CompilationCache (proving our script_id check genuinely detects eviction).
        vm.with_scope(|scope| {
            scope.memory_pressure_notification(v8::MemoryPressureLevel::Moderate);
        });
        let id_after_pressure = compile_script_id(&mut vm);
        assert_ne!(
            id_after_pressure, id_before,
            "sanity control: MemoryPressureLevel::Moderate should evict CompilationCache"
        );
    }

    #[test]
    #[ignore = "Wave 17C diagnostic benchmark for 15-cycle jQuery + Stockcharts-SVG iframe churn"]
    fn diag_wave17c_15cycle_jquery_and_svg_cliff_probe() {
        #[derive(Default)]
        struct GcCounts {
            scavenge: usize,
            mc: usize,
        }
        unsafe extern "C" fn on_gc(
            _: v8::UnsafeRawIsolatePtr,
            ty: v8::GCType,
            _: v8::GCCallbackFlags,
            data: *mut std::ffi::c_void,
        ) {
            let c = unsafe { &mut *(data as *mut GcCounts) };
            if ty == v8::GCType::kGCTypeScavenge {
                c.scavenge += 1;
            } else if ty == v8::GCType::kGCTypeMarkSweepCompact {
                c.mc += 1;
            }
        }

        let (mut vm, dom, _core) = boot_iframe_vm();
        let mut gcs = GcCounts::default();
        let gc_ptr = (&mut gcs as *mut GcCounts).cast::<std::ffi::c_void>();
        vm.with_scope(|s| {
            s.add_gc_epilogue_callback(on_gc, gc_ptr, v8::GCType::kGCTypeAll);
        });

        eprintln!("=== 15-cycle TodoMVC-jQuery-style iframe churn ===");
        for iter in 0..15 {
            let sc0 = gcs.scavenge;
            let mc0 = gcs.mc;
            let t0 = std::time::Instant::now();
            let js = r#"
            (() => {
                const f = document.createElement('iframe');
                document.body.appendChild(f);
                const fw = f.contentWindow;
                fw.eval(`
                    const ul = document.createElement('ul');
                    ul.id = 'todo-list';
                    document.body.appendChild(ul);
                    const scratch = document.createElement('div');
                    let todos = [];
                    function render() {
                        // jQuery cleanData(elem.getElementsByTagName('*')) wraps all existing nodes
                        const all = ul.getElementsByTagName('*');
                        let sum = 0;
                        for (let i = 0; i < all.length; i++) {
                            sum += all[i].nodeType;
                        }
                        let html = '';
                        for (let i = 0; i < todos.length; i++) {
                            const t = todos[i];
                            html += '<li data-id="' + t.id + '"' + (t.done ? ' class="completed"' : '') + '>'
                                + '<div class="view"><input class="toggle" type="checkbox"' + (t.done ? ' checked' : '') + '>'
                                + '<label>' + t.title + '</label><button class="destroy"></button></div>'
                                + '<input class="edit" value="' + t.title + '"></li>';
                        }
                        ul.innerHTML = html;
                        // Detached fragment parse (like jQuery template/selector helper)
                        scratch.innerHTML = '<span class="cnt"><strong>' + todos.length + '</strong> items left</span>';
                        const cnt = scratch.firstChild;
                        if (cnt) sum += cnt.childNodes.length;
                        return sum;
                    }
                    let acc = 0;
                    for (let i = 0; i < 60; i++) {
                        todos.push({ id: i, title: 'Something to do ' + i, done: false });
                        acc += render();
                    }
                    for (let i = 0; i < 60; i++) {
                        todos[i].done = true;
                        acc += render();
                    }
                    for (let i = 0; i < 60; i++) {
                        todos.pop();
                        acc += render();
                    }
                    globalThis.__acc = acc;
                `);
                const acc = fw.__acc;
                f.remove();
                return acc;
            })()
            "#;
            let _ = vm.eval_string(js).unwrap();
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            let (diag, hs_mb, det_ctx, act_realms, tracked) = vm.with_scope(|s| {
                diting_runtime::vm::perform_current_microtask_checkpoint(s);
                let d = crate::dom_wrapper::with_fast_realm(s, |st| {
                    st.dom_wrappers.borrow().diag_summary()
                })
                .unwrap();
                let hs = s.get_heap_statistics();
                let (ar, tr) = crate::dom_wrapper::creation_realm_stats(s);
                (
                    d,
                    hs.used_heap_size() as f64 / (1024.0 * 1024.0),
                    hs.number_of_detached_contexts(),
                    ar,
                    tr,
                )
            });
            eprintln!(
                "iter={iter:2} time={dt:6.2}ms dom_len={:5} slots={:6} dense={:6} strong={:4} wlive={:5} wdead={:5} alive={:4} adead={:4} uw={:4} q={:4} wrap_gen={:4} heap={hs_mb:5.1}MB det_ctx={det_ctx} realms={act_realms}/{tracked} gc=S{}/M{}",
                dom.len(),
                dom.node_slot_count(),
                diag.0,
                diag.1,
                diag.2,
                diag.3,
                diag.4,
                diag.5,
                diag.6,
                diag.7,
                diag.8,
                gcs.scavenge - sc0,
                gcs.mc - mc0,
            );
        }

        eprintln!("=== 15-cycle React-Stockcharts-SVG-style iframe churn ===");
        for iter in 0..15 {
            let sc0 = gcs.scavenge;
            let mc0 = gcs.mc;
            let t0 = std::time::Instant::now();
            let js = r#"
            (() => {
                const f = document.createElement('iframe');
                document.body.appendChild(f);
                const fw = f.contentWindow;
                fw.eval(`
                    const NS = 'http://www.w3.org/2000/svg';
                    const svg = document.createElementNS(NS, 'svg');
                    svg.setAttribute('width', '800');
                    svg.setAttribute('height', '400');
                    document.body.appendChild(svg);
                    let acc = 0;
                    for (let step = 0; step < 12; step++) {
                        while (svg.firstChild) svg.removeChild(svg.firstChild);
                        const g = document.createElementNS(NS, 'g');
                        for (let i = 0; i < 300; i++) {
                            const r = document.createElementNS(NS, 'rect');
                            r.setAttribute('x', String(i * 2));
                            r.setAttribute('y', String((i * 7 + step) % 300));
                            r.setAttribute('width', '2');
                            r.setAttribute('height', '40');
                            r.setAttribute('fill', i & 1 ? '#6BA583' : '#FF0000');
                            g.appendChild(r);
                            const l = document.createElementNS(NS, 'line');
                            l.setAttribute('x1', String(i * 2));
                            l.setAttribute('y1', '0');
                            l.setAttribute('x2', String(i * 2));
                            l.setAttribute('y2', '400');
                            g.appendChild(l);
                            acc += r.childNodes.length + l.nodeType;
                        }
                        svg.appendChild(g);
                    }
                    globalThis.__acc = acc;
                `);
                const acc = fw.__acc;
                f.remove();
                return acc;
            })()
            "#;
            let _ = vm.eval_string(js).unwrap();
            let dt = t0.elapsed().as_secs_f64() * 1000.0;
            let (diag, hs_mb, det_ctx, act_realms, tracked) = vm.with_scope(|s| {
                diting_runtime::vm::perform_current_microtask_checkpoint(s);
                let d = crate::dom_wrapper::with_fast_realm(s, |st| {
                    st.dom_wrappers.borrow().diag_summary()
                })
                .unwrap();
                let hs = s.get_heap_statistics();
                let (ar, tr) = crate::dom_wrapper::creation_realm_stats(s);
                (
                    d,
                    hs.used_heap_size() as f64 / (1024.0 * 1024.0),
                    hs.number_of_detached_contexts(),
                    ar,
                    tr,
                )
            });
            eprintln!(
                "svg iter={iter:2} time={dt:6.2}ms dom_len={:5} slots={:6} dense={:6} strong={:4} wlive={:5} wdead={:5} alive={:4} adead={:4} uw={:4} q={:4} wrap_gen={:4} heap={hs_mb:5.1}MB det_ctx={det_ctx} realms={act_realms}/{tracked} gc=S{}/M{}",
                dom.len(),
                dom.node_slot_count(),
                diag.0,
                diag.1,
                diag.2,
                diag.3,
                diag.4,
                diag.5,
                diag.6,
                diag.7,
                diag.8,
                gcs.scavenge - sc0,
                gcs.mc - mc0,
            );
        }

        vm.with_scope(|s| {
            s.remove_gc_epilogue_callback(on_gc, gc_ptr);
        });
    }

    #[test]
    fn wave17c_15cycle_jquery_and_svg_no_cliff_or_leak() {
        let (mut vm, dom, _core) = boot_iframe_vm();
        let baseline_nodes = dom.len();

        // 15 cycles of jQuery-style innerHTML + getElementsByTagName('*') + detached scratch
        // parsing inside recreated iframes, followed by 15 cycles of SVG element churn.
        let mut max_dom_after_gc = 0usize;
        let mut max_weak_armed = 0usize;
        for iter in 0..15 {
            let js = r#"
            (() => {
                const f = document.createElement('iframe');
                document.body.appendChild(f);
                const fw = f.contentWindow;
                fw.eval(`
                    const ul = document.createElement('ul');
                    document.body.appendChild(ul);
                    const scratch = document.createElement('div');
                    let todos = [];
                    function render() {
                        const all = ul.getElementsByTagName('*');
                        let sum = 0;
                        for (let i = 0; i < all.length; i++) sum += all[i].nodeType;
                        let html = '';
                        for (let i = 0; i < todos.length; i++) {
                            html += '<li data-id="' + i + '"><div class="view"><input type="checkbox"><label>' + todos[i] + '</label></div></li>';
                        }
                        ul.innerHTML = html;
                        scratch.innerHTML = '<span><strong>' + todos.length + '</strong></span>';
                        if (scratch.firstChild) sum += scratch.firstChild.childNodes.length;
                        return sum;
                    }
                    let acc = 0;
                    for (let i = 0; i < 20; i++) { todos.push('t' + i); acc += render(); }
                    for (let i = 0; i < 20; i++) { todos.pop(); acc += render(); }
                    globalThis.__acc = acc;
                `);
                const acc = fw.__acc;
                f.remove();
                return acc;
            })()
            "#;
            let _ = vm.eval_string(js).unwrap();
            let (diag, act_realms, tracked) = vm.with_scope(|s| {
                diting_runtime::vm::perform_current_microtask_checkpoint(s);
                super::run_iframe_gc_pressure(s);
                let d = crate::dom_wrapper::with_fast_realm(s, |st| {
                    st.dom_wrappers.borrow().diag_summary()
                })
                .unwrap();
                let (ar, tr) = crate::dom_wrapper::creation_realm_stats(s);
                (d, ar, tr)
            });
            // Direct-mapped 16,384-bit watch bitset must never saturate & falsely bump wrap_gen.
            assert_eq!(
                diag.8, 0,
                "iter {iter}: detached_child_wrap_gen must stay 0 (no WatchRootBloom saturation)"
            );
            // Minor Scavenge must never prematurely arm Old-Gen wrappers into WeakArmed.
            max_weak_armed = max_weak_armed.max(diag.4);
            assert!(
                diag.4 <= 8,
                "iter {iter}: WeakArmed count must stay near 0 without Scavenge arming churn, got {}",
                diag.4
            );
            assert!(
                act_realms <= 16 && tracked <= 200,
                "iter {iter}: iframe creation realms must stay bounded before major GC: active={act_realms}, tracked={tracked}"
            );
            max_dom_after_gc = max_dom_after_gc.max(dom.len());
        }

        // 15 cycles of Stockcharts-SVG-style createElementNS + removeChild churn
        for iter in 0..15 {
            let js = r#"
            (() => {
                const f = document.createElement('iframe');
                document.body.appendChild(f);
                const fw = f.contentWindow;
                fw.eval(`
                    const NS = 'http://www.w3.org/2000/svg';
                    const svg = document.createElementNS(NS, 'svg');
                    document.body.appendChild(svg);
                    let acc = 0;
                    for (let step = 0; step < 4; step++) {
                        while (svg.firstChild) svg.removeChild(svg.firstChild);
                        const g = document.createElementNS(NS, 'g');
                        for (let i = 0; i < 80; i++) {
                            const r = document.createElementNS(NS, 'rect');
                            r.setAttribute('x', String(i));
                            g.appendChild(r);
                            acc += r.nodeType;
                        }
                        svg.appendChild(g);
                    }
                    globalThis.__acc = acc;
                `);
                const acc = fw.__acc;
                f.remove();
                return acc;
            })()
            "#;
            let _ = vm.eval_string(js).unwrap();
            let diag = vm.with_scope(|s| {
                diting_runtime::vm::perform_current_microtask_checkpoint(s);
                super::run_iframe_gc_pressure(s);
                crate::dom_wrapper::with_fast_realm(s, |st| st.dom_wrappers.borrow().diag_summary())
                    .unwrap()
            });
            assert_eq!(
                diag.8, 0,
                "svg iter {iter}: detached_child_wrap_gen must stay 0"
            );
            max_dom_after_gc = max_dom_after_gc.max(dom.len());
        }

        // Final normal major GCs (NOT low_memory_notification) must reclaim synchronously
        // via IsolateGcEpochs epilogue with zero leftover dead weak handles and >99% nodes freed.
        // Two passes flush any concurrent incremental-marking floating garbage from the last cycle.
        for _ in 0..2 {
            vm.with_scope(|s| {
                diting_runtime::vm::perform_current_microtask_checkpoint(s);
                crate::dom_wrapper::drain_pending_gc(s);
                let _ = super::super::iframe_context::trigger_normal_major_gc(s);
                crate::dom_wrapper::drain_pending_gc(s);
            });
        }
        let diag_after_mc = vm.with_scope(|s| {
            crate::dom_wrapper::with_fast_realm(s, |st| st.dom_wrappers.borrow().diag_summary())
                .unwrap()
        });
        assert_eq!(
            diag_after_mc.3, 0,
            "synchronous GC epilogue drain must leave 0 dead weak handles, got {}",
            diag_after_mc.3
        );
        assert!(
            dom.len() <= baseline_nodes + 128,
            "normal major GC must reclaim >99% of 30 iframe cycles synchronously: baseline={baseline_nodes}, after_mc={}",
            dom.len()
        );
        assert!(
            max_dom_after_gc < 25_000,
            "peak DOM size across 30 cycles must stay well below NODE_CRIT (25,000), got {max_dom_after_gc}"
        );
        // Clearing V8 IC/compilation caches must bring remaining nodes and realms all the way to 0.
        for _ in 0..2 {
            vm.with_scope(|s| {
                s.low_memory_notification();
                crate::dom_wrapper::drain_pending_gc(s);
            });
        }
        let (act_realms, tracked) = vm.with_scope(|s| crate::dom_wrapper::creation_realm_stats(s));
        let (diag_end, live_info) = vm.with_scope(|s| {
            crate::dom_wrapper::with_fast_realm(s, |st| {
                let t = st.dom_wrappers.borrow();
                (t.diag_summary(), t.diag_live_slots(&dom))
            })
            .unwrap()
        });
        assert!(
            dom.len() <= baseline_nodes + 16,
            "all 30 iframe cycles must fully reclaim DOM nodes: baseline={baseline_nodes}, final={}, diag={diag_end:?}, slots={live_info:?}",
            dom.len()
        );
        assert_eq!(
            act_realms, 0,
            "zero active iframe creation realms after final GC (tracked={tracked}, max_weak_armed={max_weak_armed})"
        );
    }

    #[test]
    fn navigated_or_detached_iframe_inflight_xhr_releases_stop_hook_and_realm() {
        let (mut vm, dom, _core) = boot_iframe_vm();
        let baseline_nodes = dom.len();

        // Mock `_OPS.op_fetch_url` with a never-settling promise so every iframe
        // XHR remains genuinely in-flight across iframe navigation replacement
        // (`pre_replace_iframe_win`) and detachment (`f.remove()`).
        let setup = r#"
            (() => {
                globalThis._OPS = { op_fetch_url: () => new Promise(() => {}) };
                globalThis.__xhrErrorCount = 0;
                globalThis.__xhrLoadEndCount = 0;
                globalThis.__xhrWrefs = [];
                return true;
            })()
        "#;
        assert_eq!(vm.eval_string(setup).unwrap(), "true");

        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);

        for iter in 0..8 {
            let step1 = format!(
                r#"
                (() => {{
                    const f = document.createElement('iframe');
                    document.body.appendChild(f);
                    const fw1 = f.contentWindow;
                    const fd1 = f.contentDocument;
                    globalThis.__xhrWrefs.push(new WeakRef(fd1), new WeakRef(fw1.Object));
                    fw1.eval(`
                        const xhr = new XMLHttpRequest();
                        xhr.addEventListener('error', () => {{ parent.__xhrErrorCount++; }});
                        xhr.addEventListener('loadend', () => {{ parent.__xhrLoadEndCount++; }});
                        xhr.open('GET', 'https://speedometer.test/pending-{iter}.json', true);
                        xhr.send();
                    `);
                    globalThis.__xhrTestF = f;
                    return true;
                }})()
                "#
            );
            assert_eq!(vm.eval_string(&step1).unwrap(), "true");
            let in_flight_stop = vm.with_scope(|s| {
                let g = s.get_current_context().global(s);
                super::priv_get_set(s, g, b"diting#g:onStop").map_or(0, |set| set.size())
            });
            assert_eq!(
                in_flight_stop, 1,
                "iter {iter}: in-flight iframe XHR must register 1 stop hook"
            );

            // Replace the browsing context via srcdoc navigation (`pre_replace_iframe_win`)
            // while the XHR is still in-flight, and pump the event loop so navigation commits.
            let step2 = format!(
                r#"
                (() => {{
                    globalThis.__xhrTestF.srcdoc = '<!doctype html><html><body><p>nav-{iter}</p></body></html>';
                    return true;
                }})()
                "#
            );
            assert_eq!(vm.eval_string(&step2).unwrap(), "true");
            for _ in 0..8 {
                let _ = vm.poll_event_loop(&mut cx);
            }
            let after_nav_stop = vm.with_scope(|s| {
                let g = s.get_current_context().global(s);
                super::priv_get_set(s, g, b"diting#g:onStop").map_or(0, |set| set.size())
            });
            assert_eq!(
                after_nav_stop, 0,
                "iter {iter}: navigating away from an iframe must clear its in-flight XHR stop hook"
            );

            // Start a second in-flight XHR in the navigated document, then detach the iframe.
            let step3 = format!(
                r#"
                (() => {{
                    const f = globalThis.__xhrTestF;
                    delete globalThis.__xhrTestF;
                    const fw2 = f.contentWindow;
                    const fd2 = f.contentDocument;
                    globalThis.__xhrWrefs.push(new WeakRef(fd2), new WeakRef(fw2.Object));
                    fw2.eval(`
                        const xhr2 = new XMLHttpRequest();
                        xhr2.open('GET', 'https://speedometer.test/pending-detach-{iter}.json', true);
                        xhr2.send();
                    `);
                    f.remove();
                    return true;
                }})()
                "#
            );
            assert_eq!(vm.eval_string(&step3).unwrap(), "true");
            vm.with_scope(|s| {
                diting_runtime::vm::perform_current_microtask_checkpoint(s);
            });
        }

        // Verify `diting#g:onStop` was completely cleared (no dangling XHR stop hooks
        // pinning dead iframe `_IframeWindow`s).
        let on_stop_size = vm.with_scope(|s| {
            let g = s.get_current_context().global(s);
            super::priv_get_set(s, g, b"diting#g:onStop").map_or(0, |set| set.size())
        });
        assert_eq!(
            on_stop_size, 0,
            "diting#g:onStop must have 0 entries after iframe navigation + detach, got {on_stop_size}"
        );

        let err_count: i32 = vm
            .eval_string("String(__xhrErrorCount)")
            .unwrap()
            .parse()
            .unwrap();
        let le_count: i32 = vm
            .eval_string("String(__xhrLoadEndCount)")
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(
            err_count, 0,
            "navigated iframe in-flight XHR must NOT fire error (HTML §7.4.6.4)"
        );
        assert_eq!(
            le_count, 0,
            "navigated iframe in-flight XHR must NOT fire loadend (HTML §7.4.6.4)"
        );

        for _ in 0..3 {
            vm.with_scope(|s| {
                diting_runtime::vm::perform_current_microtask_checkpoint(s);
                s.low_memory_notification();
                crate::dom_wrapper::drain_pending_gc(s);
            });
        }
        let alive_refs: usize = vm
            .eval_string("String(__xhrWrefs.filter(r => r.deref() !== undefined).length)")
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(
            alive_refs, 0,
            "all navigated & detached iframe windows/documents with in-flight XHRs must be GC'd, {alive_refs} still alive"
        );
        let (act_realms, tracked) = vm.with_scope(|s| crate::dom_wrapper::creation_realm_stats(s));
        assert_eq!(
            act_realms, 0,
            "zero active iframe creation realms after XHR navigation/detach GC (tracked={tracked})"
        );
        assert!(
            dom.len() <= baseline_nodes + 16,
            "DOM nodes must be reclaimed: baseline={baseline_nodes}, final={}",
            dom.len()
        );
    }

    #[test]
    fn detached_iframe_broadcast_channel_post_message_ignores_silently_without_leak() {
        let (mut vm, _dom, _core) = boot_iframe_vm();
        let out = vm
            .eval_string(
                r#"
                (() => {
                    let received = 0;
                    const parentBc = new BroadcastChannel('detached-test');
                    parentBc.onmessage = () => { received++; };
                    const f = document.createElement('iframe');
                    document.body.appendChild(f);
                    const fw = f.contentWindow;
                    const bc1 = new fw.BroadcastChannel('detached-test');
                    const bc2 = new fw.BroadcastChannel('detached-test');
                    bc2.onmessage = () => { received++; };
                    f.remove();
                    // Detaching makes the channel's document not fully active:
                    // postMessage must be a silent no-op (NOT throw InvalidStateError).
                    bc1.postMessage('from-detached');
                    // Explicit close() must still transition to closed and throw.
                    bc1.close();
                    let closedErr = '';
                    try { bc1.postMessage('after-close'); } catch (e) { closedErr = e.name; }
                    parentBc.close();
                    return received + ':' + closedErr;
                })()
                "#,
            )
            .unwrap();
        assert_eq!(out, "0:InvalidStateError");
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            if let Some(bc_reg) = priv_get_map(scope, g, b"diting#s:bc_reg") {
                assert_eq!(
                    bc_reg.size(),
                    0,
                    "BroadcastChannel registry must stay empty after detach + parent close"
                );
            }
        });
    }

    #[test]
    fn same_url_iframe_replacement_preserves_csp_resp_headers_until_unload() {
        let (mut vm, _dom, _core) = boot_iframe_vm();
        let url = "https://speedometer.test/svg-csp-test/scripted.svg";
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let uv = super::v8_str(scope, url);
            let rec = v8::Object::new(scope);
            for slot in [
                b"diting#g:iframeRespHeaders" as &[u8],
                b"diting#g:pendingIframeCsp",
            ] {
                let m = priv_get_map(scope, g, slot).unwrap_or_else(|| {
                    let nm = v8::Map::new(scope);
                    super::priv_set(scope, g, slot, nm.into());
                    nm
                });
                let _ = m.set(scope, uv.into(), rec.into());
            }
        });
        let setup = vm
            .eval_string(
                r#"
                (() => {
                    const f = document.createElement('iframe');
                    f.setAttribute('name', 'svg_target');
                    document.body.appendChild(f);
                    // Trigger lazy pair creation like named access does.
                    void f.contentWindow;
                    globalThis.__svgF = f;
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(setup, "ok");

        // Simulate same-URL transition (lazy doc -> fetched SVG doc): CSP header map must survive.
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let f = super::prop_obj(scope, g, "__svgF").unwrap();
            let uv = super::v8_str(scope, url);
            if let Some(old_doc) = super::prop_obj(scope, f, "_iframeDoc") {
                super::set_prop(scope, old_doc, "_url", uv.into());
            }
            super::set_prop(scope, f, "_iframeLoadUrl", uv.into());
            crate::webidl::html::htmlelem_iframe::build_iframe_doc_win_ct(
                scope,
                g,
                f,
                "<svg xmlns='http://www.w3.org/2000/svg'></svg>",
                url,
                false,
                "image/svg+xml",
            );
            let kept = priv_get_map(scope, g, b"diting#g:iframeRespHeaders")
                .is_some_and(|m| m.has(scope, uv.into()).unwrap_or(false));
            assert!(
                kept,
                "same-URL lazy->real iframe replacement must preserve diting#g:iframeRespHeaders"
            );
        });

        // Removing the iframe must evict the URL from CSP header maps cleanly.
        assert_eq!(
            vm.eval_string(
                "(() => { globalThis.__svgF.remove(); delete globalThis.__svgF; return 'ok'; })()"
            )
            .unwrap(),
            "ok"
        );
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            let uv = super::v8_str(scope, url);
            let still_present = priv_get_map(scope, g, b"diting#g:iframeRespHeaders")
                .is_some_and(|m| m.has(scope, uv.into()).unwrap_or(false));
            assert!(
                !still_present,
                "detaching the last iframe for a URL must evict diting#g:iframeRespHeaders"
            );
        });
    }

    #[test]
    fn child_window_named_access_wraps_dialog_with_valid_prototype() {
        let (mut vm, _dom, _core) = boot_iframe_vm();
        let out = vm
            .eval_string(
                r#"
                (() => {
                    const f = document.createElement('iframe');
                    document.body.appendChild(f);
                    f.contentDocument.body.innerHTML = '<div id="wrapper"><dialog id="dlg"></dialog></div>';
                    const fw = f.contentWindow;
                    // Access via Window named access BEFORE document.getElementById!
                    const dlg = fw.dlg;
                    const wrap = fw.wrapper;
                    const ok = typeof dlg.showModal === 'function'
                        && dlg instanceof fw.Node
                        && wrap instanceof fw.Node;
                    f.remove();
                    return String(ok);
                })()
                "#,
            )
            .unwrap();
        assert_eq!(out, "true");
    }
}
