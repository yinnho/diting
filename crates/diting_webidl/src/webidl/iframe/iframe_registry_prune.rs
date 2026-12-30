//! Frame-removal pruning and pure-Rust O(k * depth) subtree detection for
//! registered `<iframe>` / `<frame>` elements, split out of `iframe_registry.rs`
//! to keep both files well under the 1,500-line cap.

use crate::webidl::core::v8_util::{
    as_obj, idx_arr, idx_map, idx_obj, idx_set, priv_call, priv_get, prop_arr, prop_i32, prop_obj,
    webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_method, v8_str};
use v8::Local;

use super::super::iframe_context;
use super::{frame_id_of, ir_state, reindex_frames};

#[inline]
fn nid_is_in_subtree_view(
    view: &diting_dom::DomReadView<'_>,
    doc_id: diting_dom::NodeId,
    has_shadow: bool,
    fnid: i32,
    target: diting_dom::NodeId,
    removed_eids: Option<&[i32]>,
) -> bool {
    if fnid < 0 {
        return false;
    }
    let mut cur = diting_dom::NodeId::new(fnid as u32);
    let mut exceeded = true;
    for _ in 0..256 {
        if cur == target {
            return true;
        }
        if cur == doc_id {
            exceeded = false;
            break;
        }
        let Some(node) = view.get(cur) else {
            exceeded = false;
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
        exceeded = false;
        break;
    }
    exceeded && removed_eids.is_none_or(|eids| eids.contains(&fnid))
}

/// Pure-Rust O(1) / O(k * depth) check whether any registered `<iframe>`/`<frame>`
/// lives inside the removed subtree `root_nid` (or in `removed_eids`).
/// Returns `false` in O(1) without touching V8 or `DomTree` when no frames are
/// registered, or in <= 8 integer compares when `removed_eids` is tiny (`<= 8`),
/// or by walking UP from each registered frame's `NodeId` (~3 hops to root).
pub(crate) fn any_registered_frame_in_removed_subtree(
    scope: &v8::PinScope<'_, '_>,
    root_nid: Option<i32>,
    removed_eids: Option<&[i32]>,
) -> bool {
    let mut stack_nids = [0i32; 8];
    let mut overflow_nids: Vec<i32> = Vec::new();
    let (count, fast_hit) =
        match super::super::iframe_context::with_registered_frames_fast(scope, |nids, non_nid| {
            if nids.is_empty() && non_nid == 0 {
                return (0usize, Some(false));
            }
            if non_nid > 0 {
                return (0usize, Some(true));
            }
            if let Some(eids) = removed_eids {
                if eids.is_empty() {
                    return (0usize, Some(false));
                }
                if eids.len() == 1 {
                    let only = eids[0];
                    return (0usize, Some(nids.contains(&only)));
                }
                if eids.len() <= 8 {
                    return (0usize, Some(nids.iter().any(|fnid| eids.contains(fnid))));
                }
            }
            let len = nids.len();
            if len <= stack_nids.len() {
                stack_nids[..len].copy_from_slice(nids);
            } else {
                overflow_nids.extend_from_slice(nids);
            }
            (len, None)
        }) {
            Some(v) => v,
            None => return false,
        };
    if let Some(hit) = fast_hit {
        return hit;
    }
    let fnids: &[i32] = if count <= stack_nids.len() {
        &stack_nids[..count]
    } else {
        &overflow_nids
    };
    let Some(rnid) = root_nid.filter(|&n| n >= 0) else {
        return match removed_eids {
            Some(eids) => fnids.iter().any(|fnid| eids.contains(fnid)),
            None => true,
        };
    };
    if fnids.contains(&rnid) {
        return true;
    }
    let target = diting_dom::NodeId::new(rnid as u32);
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let view = h.0.read_view();
        let doc_id = view.document();
        let has_shadow = view.has_shadow_roots();
        for &fnid in fnids {
            if nid_is_in_subtree_view(&view, doc_id, has_shadow, fnid, target, removed_eids) {
                return true;
            }
        }
        false
    })
    .unwrap_or(true)
}

pub(crate) fn has_registered_frames_in_state(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
) -> bool {
    if idx_arr(scope, st, 0).is_some_and(|a| a.length() > 0) {
        return true;
    }
    let Some(fregs) = idx_set(scope, st, 1) else {
        return false;
    };
    if fregs.size() <= 1 {
        return false;
    }
    let regs_arr = fregs.as_array(scope);
    for i in 0..regs_arr.length() {
        if idx_arr(scope, regs_arr, i).is_some_and(|r| r.length() > 0) {
            return true;
        }
    }
    false
}

fn prune_frames_matching(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    mut is_frame_gone: impl FnMut(&mut v8::PinScope<'_, '_>, Local<'_, v8::Object>, Option<i32>) -> bool,
) {
    let (Some(fregs), Some(by_id)) = (idx_set(scope, st, 1), idx_map(scope, st, 2)) else {
        return;
    };
    let regs_arr = fregs.as_array(scope);
    let mut any = false;
    for i in 0..regs_arr.length() {
        if idx_arr(scope, regs_arr, i).is_some_and(|r| r.length() > 0) {
            any = true;
            break;
        }
    }
    if !any {
        return;
    }

    let mut need_gc = false;
    for ri in 0..regs_arr.length() {
        let Some(reg) = idx_arr(scope, regs_arr, ri) else {
            continue;
        };
        if reg.length() == 0 {
            continue;
        }
        let mut changed = false;
        let mut host: Option<Local<v8::Object>> = None;
        for i in (0..reg.length()).rev() {
            let Some(f) = idx_obj(scope, reg, i) else {
                continue;
            };
            let fnid_i32 = crate::dom_wrapper::dom_node_nid(scope, f);
            if !is_frame_gone(scope, f, fnid_i32) {
                continue;
            }
            host = Some(prop_obj(scope, f, "_parentWin").unwrap_or(global));
            {
                v8::scope!(let fscope, scope);
                iframe_context::set_registered_frame_nid(
                    fscope,
                    fnid_i32.filter(|&n| n >= 0),
                    false,
                );
                if let Some(old_win) = prop_obj(fscope, f, "_iframeWin") {
                    super::super::iframe_win::dispatch_win_unload_events(fscope, global, old_win);
                    super::super::iframe_nav_api::abort_frame_navigation(fscope, global, old_win);
                }
                let iv = v8::Integer::new_from_unsigned(fscope, i);
                let one = v8::Integer::new(fscope, 1);
                let _ = call_method(fscope, reg.into(), "splice", &[iv.into(), one.into()]);
                let fid = frame_id_of(fscope, f);
                if !fid.is_empty() {
                    let fv = v8_str(fscope, &fid);
                    let _ = by_id.delete(fscope, fv.into());
                }
                let fl = v8::Boolean::new(fscope, false);
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    fscope,
                    f,
                    "_iframeRegistered",
                    fl.into(),
                );
                let next_seq = prop_i32(fscope, f, "_iframeLoadSeq").unwrap_or(0) + 1;
                let sv = v8::Integer::new(fscope, next_seq);
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    fscope,
                    f,
                    "_iframeLoadSeq",
                    sv.into(),
                );
                let nv = v8::null(fscope);
                let old_proxy = prop_obj(fscope, f, "_iframeWinProxy");
                let old_win_opt = prop_obj(fscope, f, "_iframeWin");
                let old_doc_opt = prop_obj(fscope, f, "_iframeDoc");
                if let Some(old_win) = old_win_opt {
                    crate::webidl::fetch::xhr_helpers::terminate_window_xhrs(
                        fscope, global, old_win,
                    );
                }
                if let Some(old_doc) = old_doc_opt {
                    crate::webidl::dom::webmcp_api::on_iframe_doc_unload(
                        fscope, global, old_doc, true,
                    );
                    super::super::iframe_proto::cleanup_unloaded_iframe_doc(fscope, old_doc);
                }
                if let Some(old_win) = old_win_opt {
                    crate::webidl::perf::dom_ua::revoke_blobs_for_window(fscope, global, old_win);
                    crate::webidl::perf::navigator_subs::release_locks_for_window(
                        fscope, global, old_win,
                    );
                    crate::webidl::streams::websocket::close_iframe_owned_websockets(
                        fscope, old_win,
                    );
                    super::super::iframe_context::snapshot_user_props_before_dispose(
                        fscope, old_win,
                    );
                    crate::webidl::core::v8_util::set_prop_bool(fscope, old_win, "closed", true);
                }
                // Clear WindowProxy listeners and detach frame element references BEFORE
                // disposing, while preserving `holder[2]` so existing detached
                // `WindowProxy` references remain readable (`closed === true`, etc.).
                if let Some(proxy) = old_proxy {
                    super::super::iframe_proxy::clear_window_proxy_listeners(fscope, proxy);
                }
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    fscope,
                    f,
                    "_iframeLoadUrl",
                    nv.into(),
                );
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    fscope,
                    f,
                    "_iframeWinProxy",
                    nv.into(),
                );
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    fscope,
                    f,
                    "_iframeWin",
                    nv.into(),
                );
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    fscope,
                    f,
                    "_iframeDoc",
                    nv.into(),
                );
                if let Some(old_win) = old_win_opt
                    && super::super::iframe_context::dispose_for_win_safe_no_gc_ex(
                        fscope,
                        old_win,
                        old_doc_opt,
                    )
                {
                    need_gc = true;
                }
                changed = true;
                if priv_get(fscope, global, b"diting#g:frameEvent").is_some_and(|v| v.is_function())
                {
                    let dk = v8_str(fscope, "detached");
                    v8::tc_scope!(let tc, fscope);
                    let _ = priv_call(tc, global, b"diting#g:frameEvent", &[dk.into(), f.into()]);
                }
            }
        }
        if changed && let Some(h) = host {
            reindex_frames(scope, global, h, reg);
        }
    }
    if need_gc {
        super::super::iframe_context::run_iframe_gc_pressure(scope);
    }
}

/// Pure-Rust entry point for pruning removed frames directly from a native
/// `DomScanPayload.e` `&[i32]` slice without allocating a JS `e_arr` or
/// `std::collections::HashSet`.
pub(crate) fn prune_removed_frames_nids(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    root_nid: Option<i32>,
    removed_eids: &[i32],
) {
    if removed_eids.is_empty() {
        return;
    }
    let Some(st) = sr_arr.and_then(|a| idx_arr(scope, a, 5)).or_else(|| {
        crate::webidl::dom::domcore_node::sr_slot_arr(scope, global)
            .and_then(|a| idx_arr(scope, a, 5))
    }) else {
        return;
    };
    let mut stack_fnids = [0i32; 8];
    let mut over_fnids: Vec<i32> = Vec::new();
    let precheck =
        super::super::iframe_context::with_registered_frames_fast(scope, |nids, non_nid| {
            if nids.is_empty() && non_nid == 0 {
                return (0usize, true, false);
            }
            if non_nid > 0 {
                return (0usize, false, true);
            }
            let len = nids.len();
            if len <= stack_fnids.len() {
                stack_fnids[..len].copy_from_slice(nids);
            } else {
                over_fnids.extend_from_slice(nids);
            }
            (len, false, false)
        });
    match precheck {
        Some((_, true, _)) => {
            if !has_registered_frames_in_state(scope, st) {
                return;
            }
        }
        Some((count, false, false)) if count > 0 => {
            let fnids: &[i32] = if count <= stack_fnids.len() {
                &stack_fnids[..count]
            } else {
                &over_fnids
            };
            let mut matched = Vec::new();
            if removed_eids.len() <= 32 {
                for &fnid in fnids {
                    if removed_eids.contains(&fnid) {
                        matched.push(fnid);
                    }
                }
            } else if let Some(rnid) = root_nid.filter(|&n| n >= 0) {
                let target = diting_dom::NodeId::new(rnid as u32);
                let checked = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
                    let view = h.0.read_view();
                    let doc_id = view.document();
                    let has_shadow = view.has_shadow_roots();
                    for &fnid in fnids {
                        if fnid == rnid
                            || nid_is_in_subtree_view(
                                &view,
                                doc_id,
                                has_shadow,
                                fnid,
                                target,
                                Some(removed_eids),
                            )
                        {
                            matched.push(fnid);
                        }
                    }
                });
                if checked.is_none() {
                    for &fnid in fnids {
                        if removed_eids.contains(&fnid) {
                            matched.push(fnid);
                        }
                    }
                }
            } else {
                for &fnid in fnids {
                    if removed_eids.contains(&fnid) {
                        matched.push(fnid);
                    }
                }
            }
            if matched.is_empty() {
                return;
            }
            prune_frames_matching(scope, global, st, |_sc, _f, fnid_opt| {
                fnid_opt.is_some_and(|n| matched.contains(&n))
            });
            return;
        }
        _ => {}
    }

    if removed_eids.len() <= 32 {
        prune_frames_matching(scope, global, st, |_sc, _f, fnid_opt| {
            fnid_opt.is_some_and(|n| removed_eids.contains(&n))
        });
    } else {
        let hs: std::collections::HashSet<i32> = removed_eids.iter().copied().collect();
        prune_frames_matching(scope, global, st, |_sc, _f, fnid_opt| {
            fnid_opt.is_some_and(|n| hs.contains(&n))
        });
    }
}

/// Direct Rust entry point for pruning removed frames from a JS `scan` object
/// (avoids `priv_call` FFI).
pub(crate) fn prune_removed_frames_direct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    scan: Local<'_, v8::Object>,
) {
    let Some(st) = sr_arr.and_then(|a| idx_arr(scope, a, 5)).or_else(|| {
        crate::webidl::dom::domcore_node::sr_slot_arr(scope, global)
            .and_then(|a| idx_arr(scope, a, 5))
    }) else {
        return;
    };
    let Some(e_arr) = prop_arr(scope, scan, "e") else {
        return;
    };
    prune_removed_frames_impl(scope, global, st, e_arr);
}

pub(super) fn prune_removed_frames_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    e_arr: Local<'_, v8::Array>,
) {
    let e_len = e_arr.length();
    if e_len == 0 {
        return;
    }
    // Fast Rust pre-filter: skip `fregs.as_array()` and `HashSet` allocation
    // whenever no registered frame's NodeId appears in `e_arr`.
    let mut stack_fnids = [0i32; 8];
    let mut over_fnids: Vec<i32> = Vec::new();
    let precheck =
        super::super::iframe_context::with_registered_frames_fast(scope, |nids, non_nid| {
            if nids.is_empty() && non_nid == 0 {
                return (0usize, true, false);
            }
            if non_nid > 0 {
                return (0usize, false, true);
            }
            let len = nids.len();
            if len <= stack_fnids.len() {
                stack_fnids[..len].copy_from_slice(nids);
            } else {
                over_fnids.extend_from_slice(nids);
            }
            (len, false, false)
        });

    let mut gone_nids: Vec<i32> = Vec::new();
    let mut gone_set_opt: Option<std::collections::HashSet<i32>> = None;
    let mut has_non_int_e = false;

    match precheck {
        Some((_, true, _)) => {
            if !has_registered_frames_in_state(scope, st) {
                return;
            }
        }
        Some((count, false, false)) if count > 0 => {
            let fnids: &[i32] = if count <= stack_fnids.len() {
                &stack_fnids[..count]
            } else {
                &over_fnids
            };
            // Only collect the registered `fnids` that actually appear in `e_arr`,
            // avoiding any `HashSet` allocation regardless of `e_len`.
            for i in 0..e_len {
                if let Some(v) = e_arr.get_index(scope, i) {
                    if let Some(n) = v.int32_value(scope) {
                        if fnids.contains(&n) && !gone_nids.contains(&n) {
                            gone_nids.push(n);
                        }
                    } else {
                        has_non_int_e = true;
                        break;
                    }
                }
            }
            if !has_non_int_e && gone_nids.is_empty() {
                return;
            }
            if !has_non_int_e {
                prune_frames_matching(scope, global, st, |_sc, _f, fnid_opt| {
                    fnid_opt.is_some_and(|n| gone_nids.contains(&n))
                });
                return;
            }
        }
        _ => {}
    }

    if !has_non_int_e {
        if e_len <= 32 {
            gone_nids.reserve(e_len as usize);
            for i in 0..e_len {
                if let Some(v) = e_arr.get_index(scope, i) {
                    if let Some(n) = v.int32_value(scope) {
                        gone_nids.push(n);
                    } else {
                        has_non_int_e = true;
                        break;
                    }
                }
            }
        } else {
            let mut hs = std::collections::HashSet::with_capacity(e_len as usize);
            for i in 0..e_len {
                if let Some(v) = e_arr.get_index(scope, i) {
                    if let Some(n) = v.int32_value(scope) {
                        hs.insert(n);
                    } else {
                        has_non_int_e = true;
                        break;
                    }
                }
            }
            if !has_non_int_e {
                gone_set_opt = Some(hs);
            }
        }
    }

    if has_non_int_e {
        let gone = v8::Set::new(scope);
        for i in 0..e_len {
            if let Some(v) = e_arr.get_index(scope, i) {
                let _ = gone.add(scope, v);
            }
        }
        prune_frames_matching(scope, global, st, |sc, f, _fnid_opt| {
            crate::dom_wrapper::dom_node_nid_opt(sc, f)
                .is_some_and(|nid| gone.has(sc, nid).unwrap_or(false))
        });
    } else if let Some(hs) = gone_set_opt {
        prune_frames_matching(scope, global, st, |_sc, _f, fnid_opt| {
            fnid_opt.is_some_and(|n| hs.contains(&n))
        });
    } else {
        prune_frames_matching(scope, global, st, |_sc, _f, fnid_opt| {
            fnid_opt.is_some_and(|n| gone_nids.contains(&n))
        });
    }
}

webidl_cb!(pub(super) fn cb_prune_removed_frames(scope, args) -> Option<()> {
    let scan = as_obj(args.get(0))?;
    let e_arr = prop_arr(scope, scan, "e")?;
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let st = ir_state(scope, global, slot)?;
    prune_removed_frames_impl(scope, global, st, e_arr);
});

#[cfg(test)]
mod tests {
    use super::*;
    use diting_dom::DomTree;
    use diting_runtime::vm::Vm;

    #[test]
    fn any_registered_frame_in_removed_subtree_handles_direct_nested_shadow_and_disjoint() {
        let mut vm = Vm::new();
        let _realm = crate::attach_realm_state(&mut vm);
        let dom = DomTree::new();
        let dh = crate::dom_direct::DirectDom(&dom);
        let doc = dom.document();
        let html = dh.create_element("html", "http://www.w3.org/1999/xhtml");
        let body = dh.create_element("body", "http://www.w3.org/1999/xhtml");
        let runner_iframe = dh.create_element("iframe", "http://www.w3.org/1999/xhtml");
        let wrapper = dh.create_element("div", "http://www.w3.org/1999/xhtml");
        let nested_iframe = dh.create_element("iframe", "http://www.w3.org/1999/xhtml");
        let shadow_host = dh.create_element("div", "http://www.w3.org/1999/xhtml");
        let shadow_iframe = dh.create_element("iframe", "http://www.w3.org/1999/xhtml");
        let unrelated_root = dh.create_element("section", "http://www.w3.org/1999/xhtml");

        let id = |n: i32| diting_dom::NodeId::new(n as u32);
        dom.append_child(doc, id(html));
        dom.append_child(id(html), id(body));
        dom.append_child(id(body), id(runner_iframe));
        dom.append_child(id(body), id(wrapper));
        dom.append_child(id(wrapper), id(nested_iframe));
        dom.append_child(id(body), id(shadow_host));
        let sr = dh.shadow_attach(shadow_host as u32, "open");
        assert!(sr >= 0);
        dom.append_child(id(sr), id(shadow_iframe));

        // Build a large detached/iframe-style subtree (> 32 elements) completely disjoint from runner_iframe.
        let mut big_eids = vec![unrelated_root];
        for _ in 0..48 {
            let child = dh.create_element("span", "http://www.w3.org/1999/xhtml");
            dom.append_child(id(unrelated_root), id(child));
            big_eids.push(child);
        }

        crate::set_dom_tree(&mut vm, Some(dom));

        vm.with_scope(|scope| {
            crate::dom_wrapper::sync_isolate_fast_ptrs(scope);
            // 1. No frames registered -> always false.
            assert!(!any_registered_frame_in_removed_subtree(
                scope,
                Some(runner_iframe),
                Some(&[runner_iframe]),
            ));

            // 2. Register only the outer runner iframe.
            iframe_context::set_registered_frame_nid(scope, Some(runner_iframe), true);
            // Disjoint large subtree (>32 elems) -> O(depth) walk up from runner_iframe returns false.
            assert!(!any_registered_frame_in_removed_subtree(
                scope,
                Some(unrelated_root),
                Some(&big_eids),
            ));
            // Disjoint small subtree (<=8 elems) -> returns false.
            assert!(!any_registered_frame_in_removed_subtree(
                scope,
                Some(unrelated_root),
                Some(&big_eids[..4]),
            ));
            // Direct removal of runner_iframe -> true.
            assert!(any_registered_frame_in_removed_subtree(
                scope,
                Some(runner_iframe),
                Some(&[runner_iframe]),
            ));
            // Ancestor removal containing runner_iframe -> true.
            assert!(any_registered_frame_in_removed_subtree(
                scope,
                Some(body),
                None,
            ));

            // 3. Register nested iframe inside `wrapper` and shadow iframe inside `shadow_host`.
            iframe_context::set_registered_frame_nid(scope, Some(nested_iframe), true);
            iframe_context::set_registered_frame_nid(scope, Some(shadow_iframe), true);
            assert!(any_registered_frame_in_removed_subtree(
                scope,
                Some(wrapper),
                None,
            ));
            assert!(any_registered_frame_in_removed_subtree(
                scope,
                Some(shadow_host),
                None,
            ));
            // Disjoint large subtree STILL returns false even with 3 registered frames.
            assert!(!any_registered_frame_in_removed_subtree(
                scope,
                Some(unrelated_root),
                Some(&big_eids),
            ));

            // 4. Non-nid fallback frame registered -> conservatively returns true.
            iframe_context::set_registered_frame_nid(scope, None, true);
            assert!(any_registered_frame_in_removed_subtree(
                scope,
                Some(unrelated_root),
                Some(&big_eids),
            ));
            iframe_context::set_registered_frame_nid(scope, None, false);
            assert!(!any_registered_frame_in_removed_subtree(
                scope,
                Some(unrelated_root),
                Some(&big_eids),
            ));
        });
    }
}
