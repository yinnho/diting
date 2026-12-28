//! Additional top-realm retainer pruning and disposal-ordering helpers for
//! unloaded `<iframe>` browsing contexts (Track 2.2b).
//!
//! Split out of `iframe_cleanup.rs` and `htmlelem_iframe.rs` to keep both files
//! comfortably below the 1,500-line cap.

use std::collections::HashSet;

use v8::Local;

use super::iframe_cleanup::{is_node_in_unloaded_iframe, is_val_from_iframe};
use crate::webidl::core::v8_util::{
    as_arr, as_map, as_obj, as_set, idx_map, idx_obj, istr, priv_delete, priv_get, priv_get_arr,
    priv_set, prop_arr, prop_obj,
};
use crate::webidl::core::value_families::call_method;
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::perf::nav_core::PRIV_NAV_WRAPPER;

const PRIV_SCROLLED_ELS: &[u8] = b"diting#s:scrolled_els";

/// Remove elements belonging to an unloaded iframe from `diting#s:scrolled_els`.
pub(super) fn cleanup_scrolled_els(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    old_doc_opt: Option<Local<'_, v8::Object>>,
    subtree_nids: &HashSet<u32>,
) {
    if subtree_nids.is_empty() && old_doc_opt.is_none() {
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
            && is_node_in_unloaded_iframe(scope, el, subtree_nids, old_doc_opt)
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
) {
    if subtree_nids.is_empty() && old_doc_opt.is_none() {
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
            let dead = as_obj(v)
                .is_some_and(|el| is_node_in_unloaded_iframe(scope, el, subtree_nids, old_doc_opt));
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
            let nid_dead = key_v
                .int32_value(scope)
                .is_some_and(|n| n >= 0 && subtree_nids.contains(&(n as u32)));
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
                                    is_node_in_unloaded_iframe(scope, n, subtree_nids, old_doc_opt)
                                }) || prop_obj(scope, rng, "_ec").is_some_and(|n| {
                                    is_node_in_unloaded_iframe(scope, n, subtree_nids, old_doc_opt)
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
            } else if mo.size() > 0 && !subtree_nids.is_empty() {
                let mo_flat = mo.as_array(scope);
                let mut k = 0u32;
                while k < mo_flat.length() {
                    if let Some(kv) = mo_flat.get_index(scope, k)
                        && kv
                            .int32_value(scope)
                            .is_some_and(|n| n >= 0 && subtree_nids.contains(&(n as u32)))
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
                            is_node_in_unloaded_iframe(scope, n, subtree_nids, old_doc_opt)
                        }) || prop_obj(scope, st, "ref").is_some_and(|n| {
                            is_node_in_unloaded_iframe(scope, n, subtree_nids, old_doc_opt)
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

pub(crate) fn pre_replace_iframe_win(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    preserve_init_handlers: bool,
) -> (Option<v8::Global<v8::Object>>, SavedInitHandlers) {
    v8::scope!(let inner, scope);
    let mut saved_handlers: Vec<(&'static str, v8::Global<v8::Value>)> = Vec::new();
    if let Some(old_doc) = prop_obj(inner, el, "_iframeDoc") {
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
        crate::webidl::perf::dom_ua::revoke_blobs_for_window(inner, global, old_win);
        crate::webidl::perf::navigator_subs::release_locks_for_window(inner, global, old_win);
        crate::webidl::streams::websocket::close_iframe_owned_websockets(inner, old_win);
        let g = v8::Global::new(inner, old_win);
        let nl = v8::null(inner);
        crate::webidl::html::htmlelem_core::def_own_hidden(inner, el, "_iframeWin", nl.into());
        Some(g)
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

/// Dispose a replaced `old_win` AFTER `el._iframeDoc`, `el._iframeWin`, and
/// `_iframeWinProxy`'s `holder[2]` have been overwritten with the new document
/// and window, isolating `old_win` in an inner `v8::scope!` so GC runs with
/// zero `Local` handles pinning the disposed window or child context.
pub(crate) fn post_replace_dispose_old_win(
    scope: &mut v8::PinScope<'_, '_>,
    old_win_g: Option<v8::Global<v8::Object>>,
) {
    let Some(ow_g) = old_win_g else {
        return;
    };
    let should_gc = {
        v8::scope!(let inner, scope);
        let old_win = Local::new(inner, &ow_g);
        drop(ow_g);
        super::iframe_context::dispose_for_win_safe_no_gc(inner, old_win)
    };
    if should_gc {
        super::iframe_context::run_iframe_gc_pressure(scope);
    }
}
