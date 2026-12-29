//! Native `cb_run_srcdoc_cb` step/fetch/barrier dispatcher split out of
//! [`super::iframe_runner`].

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_bool, idx_i32, idx_obj, idx_str, idx_str_lossy, prop_bool,
    prop_fn, prop_i32, prop_obj, prop_str, prop_u32, set_prop_str, webidl_cb,
};
use v8::Local;

use super::iframe_module::eval_module_in_frame;
use super::iframe_registry::{attach_frame_to, ir_state};
use super::iframe_runner::{
    attach_iframe_module_error_handler, begin_srcdoc_inflight, dispatch_script_event,
    end_srcdoc_inflight, eval_in_frame, exec_inline_srcdoc_script, finish_srcdoc_dcl,
    finish_srcdoc_load, is_seq_live, run_srcdoc_step,
};
use super::iframe_scripts as isc;
use crate::webidl::dom::dom_wrap_sel::mk_fn;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};

/// Detach a trailing ASCII-whitespace-only TextNode immediately following a
/// parser-blocking `<script>` so trailing bytes after `</script>` are not
/// prematurely visible in `documentElement.textContent` during the script's
/// execution / `load` / `error` handlers (`script-{onload,onerror}-insertion-point`).
fn detach_trailing_ws_after_script<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    script: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let parent = prop_obj(scope, script, "parentNode")?;
    let next = prop_obj(scope, script, "nextSibling")?;
    if prop_i32(scope, next, "nodeType") != Some(3) {
        return None;
    }
    if get_prop(scope, next, "nextSibling").is_some_and(|v| !v.is_null_or_undefined()) {
        return None;
    }
    let txt = get_prop(scope, next, "textContent")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))?;
    if txt.is_empty() || !txt.bytes().all(|b| b.is_ascii_whitespace()) {
        return None;
    }
    let _ = call_method(scope, parent, "removeChild", &[next.into()]);
    Some((parent, next))
}

/// If any preceding render-blocking `<link rel="stylesheet">` in tree order within
/// `doc` still has `_ditingLinkPending == true`, return a Promise that resolves
/// once all such stylesheets fire `load`/`error` (or after a 5s safety timeout).
pub(super) fn wait_preceding_stylesheets_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    script: Local<'_, v8::Object>,
    is_mod: bool,
) -> Option<Local<'s, v8::Object>> {
    let ak = v8_str(scope, "async");
    let sk = v8_str(scope, "src");
    let is_async = call_method(scope, script, "hasAttribute", &[ak.into()])
        .is_some_and(|v| v.boolean_value(scope))
        && (is_mod
            || call_method(scope, script, "hasAttribute", &[sk.into()])
                .is_some_and(|v| v.boolean_value(scope)));
    if is_async {
        return None;
    }
    let root = prop_obj(scope, doc, "_root")?;
    let sel = v8_str(scope, "link[href]");
    let list = call_method(scope, root, "querySelectorAll", &[sel.into()]).and_then(as_obj)?;
    let len = prop_u32(scope, list, "length").unwrap_or(0);
    if len == 0 {
        return None;
    }
    let rk = v8_str(scope, "rel");
    let dk = v8_str(scope, "disabled");
    let mk = v8_str(scope, "media");
    let mut pending_links: Vec<Local<v8::Object>> = Vec::new();
    for i in 0..len {
        let Some(link) = idx_obj(scope, list, i) else {
            continue;
        };
        if !prop_bool(scope, link, "_ditingLinkPending") {
            continue;
        }
        if call_method(scope, link, "hasAttribute", &[dk.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
            continue;
        }
        let rel = call_method(scope, link, "getAttribute", &[rk.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default();
        let is_sheet = rel.split_ascii_whitespace().any(|t| t == "stylesheet")
            && !rel.split_ascii_whitespace().any(|t| t == "alternate");
        if !is_sheet {
            continue;
        }
        let media_ok = call_method(scope, link, "getAttribute", &[mk.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope).trim().to_ascii_lowercase())
            .is_none_or(|m| m.is_empty() || m == "all" || m == "screen");
        if !media_ok {
            continue;
        }
        let precedes = call_method(scope, link, "compareDocumentPosition", &[script.into()])
            .and_then(|v| v.int32_value(scope))
            .is_some_and(|mask| (mask & 1) == 0 && (mask & 4) != 0);
        if precedes {
            pending_links.push(link);
        }
    }
    if pending_links.is_empty() {
        return None;
    }
    let resolver = v8::PromiseResolver::new(scope)?;
    let promise: Local<v8::Object> = resolver.get_promise(scope).into();
    // wctx: [0: remaining_i32, 1: resolved_bool, 2: resolver, 3: timer_id]
    let wctx = v8::Array::new(scope, 4);
    wctx.set_index(
        scope,
        0,
        v8::Integer::new(scope, pending_links.len() as i32).into(),
    );
    wctx.set_index(scope, 1, v8::Boolean::new(scope, false).into());
    wctx.set_index(scope, 2, resolver.into());
    wctx.set_index(scope, 3, v8::undefined(scope).into());
    let lk = v8_str(scope, "load");
    let ek = v8_str(scope, "error");
    for link in pending_links {
        let tctx = v8::Array::new(scope, 3);
        tctx.set_index(scope, 0, v8::Integer::new(scope, 16).into());
        tctx.set_index(scope, 1, wctx.into());
        tctx.set_index(scope, 2, v8::Boolean::new(scope, false).into());
        let tick = mk_fn(scope, cb_run_srcdoc_cb, "", 0, tctx.into());
        let _ = call_method(scope, link, "addEventListener", &[lk.into(), tick.into()]);
        let _ = call_method(scope, link, "addEventListener", &[ek.into(), tick.into()]);
    }
    if let Some(st_fn) = prop_fn(scope, global, "setTimeout") {
        let to_ctx = v8::Array::new(scope, 2);
        to_ctx.set_index(scope, 0, v8::Integer::new(scope, 17).into());
        to_ctx.set_index(scope, 1, wctx.into());
        let to_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, to_ctx.into());
        let ms = v8::Integer::new(scope, 5000);
        if let Some(tid) = st_fn.call(scope, global.into(), &[to_fn.into(), ms.into()]) {
            wctx.set_index(scope, 3, tid);
        }
    }
    Some(promise)
}

/// Discover nested `<iframe>`/`<frame>` elements in document order across
/// `root` and any shadow trees inside it, attaching frames that precede
/// `first_blocking_script` immediately and recording later ones on
/// `doc._ditingDeferredNestedFrames`.
///
/// Uses a zero-allocation pure-Rust `DomReadView` walk whenever `root` has a
/// native `NodeId` and `DomTree` is available (wrapping ONLY discovered frame
/// elements — zero V8 wrappers, zero `querySelectorAll`, zero `NodeList`s in
/// the 99% case with no nested frames). Falls back to JS `querySelectorAll`
/// only when `root` has no native `NodeId` or `DomTree` is unavailable.
#[allow(clippy::too_many_arguments)]
fn scan_nested_frames_in_srcdoc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    root: Local<'_, v8::Object>,
    first_blocking_script: Option<Local<'_, v8::Object>>,
) {
    let root_nid_opt = crate::dom_wrapper::dom_node_nid(scope, root).filter(|&n| n >= 0);
    if let Some(root_nid) = root_nid_opt {
        let fs_nid = first_blocking_script
            .and_then(|fs| crate::dom_wrapper::dom_node_nid(scope, fs))
            .filter(|&n| n >= 0)
            .map(|n| diting_dom::NodeId::new(n as u32));
        let has_fs = first_blocking_script.is_some();
        let rust_walk = crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
            let rv = h.0.read_view();
            let root_id = diting_dom::NodeId::new(root_nid as u32);
            let has_shadow = rv.has_shadow_roots();
            let max_steps = rv.node_slot_count().saturating_add(16);
            let mut found: Vec<(i32, Option<bool>)> = Vec::new();
            let mut extra_roots: Vec<diting_dom::NodeId> = Vec::new();
            let mut seen_fs = false;
            let mut r_idx = 0usize;
            loop {
                let is_light = r_idx == 0;
                let cur_root = if is_light {
                    root_id
                } else {
                    if r_idx > extra_roots.len() {
                        break;
                    }
                    extra_roots[r_idx - 1]
                };
                r_idx += 1;
                let mut steps = 0usize;
                let mut cur = rv.get(cur_root).and_then(|n| n.first_child);
                while let Some(id) = cur {
                    steps += 1;
                    if steps > max_steps {
                        break;
                    }
                    if is_light && fs_nid == Some(id) {
                        seen_fs = true;
                    }
                    let Some(node) = rv.get(id) else {
                        break;
                    };
                    if let Some(el) = node.as_element() {
                        let loc = el.local.as_str();
                        if loc.eq_ignore_ascii_case("iframe") || loc.eq_ignore_ascii_case("frame") {
                            let after_known = if !has_fs {
                                Some(false)
                            } else if is_light && fs_nid.is_some() {
                                Some(seen_fs)
                            } else {
                                None
                            };
                            found.push((id.raw() as i32, after_known));
                        }
                    }
                    if has_shadow
                        && extra_roots.len() < 63
                        && let Some(sr_id) = rv.shadow_root(id)
                    {
                        extra_roots.push(sr_id);
                    }
                    if let Some(fc) = node.first_child {
                        cur = Some(fc);
                    } else {
                        let mut next = None;
                        let mut climb = id;
                        let mut csteps = 0usize;
                        while climb != cur_root {
                            csteps += 1;
                            if csteps > max_steps {
                                break;
                            }
                            let Some(cn) = rv.get(climb) else {
                                break;
                            };
                            if let Some(ns) = cn.next_sibling {
                                next = Some(ns);
                                break;
                            }
                            let Some(p) = cn.parent else {
                                break;
                            };
                            climb = p;
                        }
                        cur = next;
                    }
                }
                if is_light {
                    if fs_nid.is_some() && !seen_fs {
                        for item in &mut found {
                            item.1 = None;
                        }
                    }
                    if extra_roots.is_empty() {
                        break;
                    }
                }
            }
            found
        });
        if let Some(found_frames) = rust_walk {
            if found_frames.is_empty() {
                return;
            }
            v8::tc_scope!(let tc, scope);
            let top_global =
                super::iframe_context::top_global_for_child_global(tc, global).unwrap_or(global);
            let mut deferred_frames: Option<Local<v8::Array>> = None;
            for (nid, after_known) in found_frames {
                let Some(nf) = crate::dom_wrapper::wrapper_get(tc, nid).or_else(|| {
                    as_obj(crate::webidl::dom::dom_wrap_sel::wrap_nid_fast(
                        tc, top_global, nid,
                    ))
                }) else {
                    continue;
                };
                let after_script = after_known.unwrap_or_else(|| {
                    first_blocking_script.is_some_and(|fs| {
                        call_method(tc, fs, "compareDocumentPosition", &[nf.into()])
                            .and_then(|v| v.int32_value(tc))
                            .is_some_and(|mask| (mask & 4) != 0)
                    })
                });
                if after_script {
                    let arr = *deferred_frames.get_or_insert_with(|| v8::Array::new(tc, 0));
                    let dlen = arr.length();
                    arr.set_index(tc, dlen, nf.into());
                } else {
                    attach_frame_to(tc, global, slot, nf, win);
                }
            }
            if let Some(arr) = deferred_frames {
                crate::webidl::fetch::blob_form::set_prop(
                    tc,
                    doc,
                    "_ditingDeferredNestedFrames",
                    arr.into(),
                );
                crate::webidl::core::v8_util::set_prop_i32(
                    tc,
                    doc,
                    "_ditingDeferredNestedSlot",
                    slot,
                );
            }
            return;
        }
    }

    // JS fallback when `root` has no native `nid` or `DomTree` is unavailable.
    v8::tc_scope!(let tc, scope);
    let mut roots_to_scan = vec![root];
    let mut r_idx = 0usize;
    let frame_sel = v8_str(tc, "iframe, frame");
    let all_sel = v8_str(tc, "*");
    let deferred_frames = v8::Array::new(tc, 0);
    while r_idx < roots_to_scan.len() && roots_to_scan.len() <= 64 {
        let cur_root = roots_to_scan[r_idx];
        r_idx += 1;
        if let Some(nested) =
            call_method(tc, cur_root, "querySelectorAll", &[frame_sel.into()]).and_then(as_obj)
        {
            let nlen = prop_u32(tc, nested, "length").unwrap_or(0);
            for i in 0..nlen {
                if let Some(nf) = idx_obj(tc, nested, i) {
                    let after_script = first_blocking_script.is_some_and(|fs| {
                        call_method(tc, fs, "compareDocumentPosition", &[nf.into()])
                            .and_then(|v| v.int32_value(tc))
                            .is_some_and(|mask| (mask & 4) != 0)
                    });
                    if after_script {
                        let dlen = deferred_frames.length();
                        deferred_frames.set_index(tc, dlen, nf.into());
                    } else {
                        attach_frame_to(tc, global, slot, nf, win);
                    }
                }
            }
        }
        if let Some(all_els) =
            call_method(tc, cur_root, "querySelectorAll", &[all_sel.into()]).and_then(as_obj)
        {
            let alen = prop_u32(tc, all_els, "length").unwrap_or(0);
            for i in 0..alen {
                if let Some(sr) = idx_obj(tc, all_els, i)
                    .and_then(|e| {
                        get_prop(tc, e, "_shadowRoot")
                            .filter(|v| v.is_object() && !v.is_null())
                            .or_else(|| {
                                get_prop(tc, e, "shadowRoot")
                                    .filter(|v| v.is_object() && !v.is_null())
                            })
                    })
                    .and_then(as_obj)
                {
                    roots_to_scan.push(sr);
                }
            }
        }
    }
    if deferred_frames.length() > 0 {
        crate::webidl::fetch::blob_form::set_prop(
            tc,
            doc,
            "_ditingDeferredNestedFrames",
            deferred_frames.into(),
        );
        crate::webidl::core::v8_util::set_prop_i32(tc, doc, "_ditingDeferredNestedSlot", slot);
    }
}

webidl_cb!(pub(crate) fn cb_run_srcdoc_cb(scope, global, args, mut rv) -> Option<()> {
    // Entry point: _runSrcdocScripts(el, seq) carries Smi slot in data
    if args.data().is_int32() {
        let slot = args.data().int32_value(scope).unwrap_or(-1);
        let el = as_obj(args.get(0))?;
        let seq = args.get(1);
        let guard = begin_srcdoc_inflight(scope, global);
        let doc = prop_obj(scope, el, "_iframeDoc");
        let win = prop_obj(scope, el, "_iframeWin");
        let (Some(doc), Some(win)) = (doc, win) else {
            let mut scheduled = false;
            if let Some(pctor) = prop_obj(scope, global, "Promise")
                && let Some(p) = call_method(scope, pctor, "resolve", &[]).and_then(as_obj) {
                    let fctx = v8::Array::new(scope, 4);
                    let k0 = v8::Integer::new(scope, 0);
                    fctx.set_index(scope, 0, k0.into());
                    fctx.set_index(scope, 1, el.into());
                    fctx.set_index(scope, 2, seq);
                    fctx.set_index(scope, 3, guard.into());
                    let f = mk_fn(scope, cb_run_srcdoc_cb, "", 0, fctx.into());
                    scheduled = call_method(scope, p, "then", &[f.into()]).is_some();
                }
            if !scheduled {
                end_srcdoc_inflight(scope, global, Some(guard));
            }
            return None;
        };
        set_prop_str(scope, doc, "_readyState", "loading");
        let base = prop_str(scope, doc, "baseURI")
            .filter(|s| !s.is_empty() && s.contains("://"))
            .unwrap_or_else(|| {
                let doc_url = get_prop(scope, doc, "_url")
                    .filter(|v| v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if doc_url == "about:srcdoc" || doc_url == "about:blank" || !doc_url.contains("://")
                {
                    call_global(scope, global, "_docBase", &[])
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default()
                } else {
                    doc_url
                }
            });
        let root_opt = prop_obj(scope, doc, "_root");
        let raw_scripts: Local<v8::Value> = root_opt
            .and_then(|r| {
                let sel = v8_str(scope, "script");
                call_method(scope, r, "querySelectorAll", &[sel.into()])
            })
            .unwrap_or_else(|| v8::Array::new(scope, 0).into());
        let ordered = isc::order_iframe_scripts(scope, raw_scripts);
        let first_blocking_script = (0..ordered.length()).find_map(|si| {
            let so = idx_obj(scope, ordered, si)?;
            let dk = v8_str(scope, "defer");
            let ak = v8_str(scope, "async");
            let is_deferred = call_method(scope, so, "hasAttribute", &[dk.into()])
                .is_some_and(|v| v.boolean_value(scope))
                || call_method(scope, so, "hasAttribute", &[ak.into()])
                    .is_some_and(|v| v.boolean_value(scope));
            (!is_deferred).then_some(so)
        });
        if let Some(root) = root_opt {
            scan_nested_frames_in_srcdoc(scope, global, slot, doc, win, root, first_blocking_script);
        }
        for si in 0..ordered.length() {
            if let Some(so) = idx_obj(scope, ordered, si) {
                isc::stamp_script_prep_doc(scope, global, so, Some(doc));
            }
        }
        let scripts: Local<v8::Value> = ordered.into();

        let rctx = v8::Array::new(scope, 10);
        let k1 = v8::Integer::new(scope, 1);
        let sv = v8::Integer::new(scope, slot);
        let bv = v8_str(scope, &base);
        let z = v8::Integer::new(scope, 0);
        rctx.set_index(scope, 0, k1.into());
        rctx.set_index(scope, 1, sv.into());
        rctx.set_index(scope, 2, el.into());
        rctx.set_index(scope, 3, seq);
        rctx.set_index(scope, 4, doc.into());
        rctx.set_index(scope, 5, win.into());
        rctx.set_index(scope, 6, bv.into());
        rctx.set_index(scope, 7, scripts);
        rctx.set_index(scope, 8, z.into());
        rctx.set_index(scope, 9, guard.into());

        let sctx = v8::Array::new(scope, 2);
        sctx.set_index(scope, 0, k1.into());
        sctx.set_index(scope, 1, rctx.into());
        let step_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, sctx.into());
        let mut scheduled = false;
        if let Some(pctor) = prop_obj(scope, global, "Promise")
            && let Some(p) = call_method(scope, pctor, "resolve", &[]).and_then(as_obj) {
                scheduled = call_method(scope, p, "then", &[step_fn.into()]).is_some();
            }
        if !scheduled {
            end_srcdoc_inflight(scope, global, Some(guard));
        }
        return None;
    }

    let ctx = as_arr(args.data())?;
    let kind = idx_i32(scope, ctx, 0).unwrap_or(-1);
    match kind {
        // 0: finish()
        0 => {
            let guard = idx_arr(scope, ctx, 3);
            if let (Some(el), Some(seq)) = (idx_obj(scope, ctx, 1), ctx.get_index(scope, 2)) {
                finish_srcdoc_dcl(scope, global, el, seq, guard);
            } else {
                end_srcdoc_inflight(scope, global, guard);
            }
        }
        // 1: step()
        1 => {
            if let Some(rctx) = idx_arr(scope, ctx, 1) {
                run_srcdoc_step(scope, global, rctx);
            }
        }
        // 2: op_fetch_url(...)
        2 => {
            let slot = idx_i32(scope, ctx, 1).unwrap_or(-1);
            let (Some(abs), Some(orig)) = (ctx.get_index(scope, 2), ctx.get_index(scope, 3)) else {
                return None;
            };
            if let Some(ops) = ir_state(scope, global, slot)
                .and_then(|s| s.get_index(scope, 3))
                .and_then(as_obj)
            {
                let m = v8_str(scope, "GET");
                let h = v8_str(scope, "{}");
                let b = v8_str(scope, "");
                let mode = ctx
                    .get_index(scope, 4)
                    .filter(|v| v.is_string())
                    .unwrap_or_else(|| v8_str(scope, "no-cors").into());
                let cred = ctx
                    .get_index(scope, 5)
                    .filter(|v| v.is_string())
                    .unwrap_or_else(|| v8_str(scope, "include").into());
                let refp = v8_str(scope, "\0about:client");
                let mode_s = mode.to_rust_string_lossy(scope);
                let abs_s = abs.to_rust_string_lossy(scope);
                if let Some((sw_entry, cid)) =
                    crate::webidl::worker::service_worker_fetch::sw_entry_for_element_or_incumbent(
                        scope, global, None,
                    )
                    && let Some(sw_p) =
                        crate::webidl::worker::service_worker_fetch::try_dispatch_sw_for_op_fetch(
                            scope, global, sw_entry, &abs_s, "GET", &mode_s, "script", false,
                            false, &cid,
                        )
                    {
                        rv.set(sw_p);
                        return None;
                    }
                if let Some(res) = call_method(
                    scope,
                    ops,
                    "op_fetch_url",
                    &[
                        abs,
                        m.into(),
                        h.into(),
                        b.into(),
                        orig,
                        mode,
                        cred,
                        refp.into(),
                    ],
                ) {
                    rv.set(res);
                }
            }
        }
        // 3: parse fetched script body and evalInFrame
        3 => {
            let rctx = idx_arr(scope, ctx, 1)?;
            let s_el = idx_obj(scope, ctx, 2);
            let is_mod = idx_bool(scope, ctx, 3);
            let (Some(el), Some(seq), Some(doc), Some(win)) = (
                idx_obj(scope, rctx, 2),
                rctx.get_index(scope, 3),
                idx_obj(scope, rctx, 4),
                idx_obj(scope, rctx, 5),
            ) else {
                return None;
            };
            if !is_seq_live(scope, el, seq)
                || s_el.is_some_and(|s| {
                    isc::is_script_moved_from_prep_doc(scope, global, s, Some(doc))
                })
            {
                return None;
            }
            let abs_url = idx_str(scope, ctx, 4).unwrap_or_default();
            let rt_t0 = ctx
                .get_index(scope, 5)
                .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
            let after_sheet_wait = idx_bool(scope, ctx, 6);
            let raw_resp = if after_sheet_wait {
                ctx.get_index(scope, 7)
                    .unwrap_or_else(|| v8::undefined(scope).into())
            } else {
                args.get(0)
            };
            let slot = idx_i32(scope, rctx, 1).unwrap_or(-1);
            let parsed_opt = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, raw_resp);
            if !after_sheet_wait && !abs_url.is_empty() && !abs_url.starts_with("data:") {
                let (tp, po, ph) =
                    crate::webidl::perf::perf_rt::owner_rt_context(scope, global, win);
                let opts = v8::Object::new(scope);
                crate::webidl::perf::perf_rt::apply_owner_rt_opts(scope, opts, tp, &po, &ph);
                let uv = v8_str(scope, &abs_url);
                let iv = v8_str(scope, "script");
                let pv: Local<v8::Value> = parsed_opt
                    .map(|p| p.into())
                    .unwrap_or_else(|| v8::null(scope).into());
                v8::tc_scope!(let tc, scope);
                let _ = call_global(
                    tc,
                    global,
                    "__recordFetchTiming",
                    &[rt_t0, uv.into(), iv.into(), pv, opts.into()],
                );
            }
            if !after_sheet_wait
                && let Some(s) = s_el
                && let Some(wait_p) =
                    wait_preceding_stylesheets_promise(scope, global, doc, s, is_mod)
            {
                let rctx2 = v8::Array::new(scope, 8);
                for ci in 0..6 {
                    if let Some(v) = ctx.get_index(scope, ci) {
                        rctx2.set_index(scope, ci, v);
                    }
                }
                rctx2.set_index(scope, 6, v8::Boolean::new(scope, true).into());
                rctx2.set_index(scope, 7, raw_resp);
                let resume_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, rctx2.into());
                rv_opt(
                    &mut rv,
                    call_method(scope, wait_p, "then", &[resume_fn.into()]),
                );
                return None;
            }
            let fetched_pair = parsed_opt.and_then(|p| {
                let st = prop_i32(scope, p, "status").unwrap_or(0);
                if (200..=299).contains(&st) {
                    let body = prop_str(scope, p, "body")?;
                    let final_u = prop_str(scope, p, "url")
                        .filter(|u| !u.is_empty())
                        .unwrap_or_else(|| abs_url.clone());
                    let ct = super::iframe_module::extract_response_content_type(scope, p);
                    if is_mod && !super::iframe_module::is_iframe_js_mime(&ct) {
                        None
                    } else {
                        Some((body, final_u))
                    }
                } else {
                    None
                }
            });
            if let Some((body, final_u)) = fetched_pair {
                if is_mod {
                    let mod_url = if final_u.is_empty() {
                        idx_str_lossy(scope, rctx, 6).unwrap_or_default()
                    } else {
                        final_u
                    };
                    let co_k = v8_str(scope, "crossorigin");
                    let cred_inc = s_el
                        .and_then(|s| call_method(scope, s, "getAttribute", &[co_k.into()]))
                        .filter(|v| v.is_string())
                        .is_some_and(|v| {
                            v.to_rust_string_lossy(scope)
                                .trim()
                                .eq_ignore_ascii_case("use-credentials")
                        });
                    if let Some(mod_p) = eval_module_in_frame(
                        scope,
                        global,
                        slot,
                        el,
                        doc,
                        win,
                        seq,
                        &mod_url,
                        &body,
                        Some(&mod_url),
                        cred_inc,
                    ) {
                        rv_opt(
                            &mut rv,
                            attach_iframe_module_error_handler(scope, mod_p, win, doc, s_el, true),
                        );
                    } else if let Some(s) = s_el {
                        dispatch_script_event(scope, global, s, "load");
                    }
                } else {
                    let trailing_ws = s_el.and_then(|s| detach_trailing_ws_after_script(scope, s));
                    let cs: Local<v8::Value> = match s_el {
                        Some(s) => s.into(),
                        None => v8::null(scope).into(),
                    };
                    let url_opt = (!final_u.is_empty()).then_some(final_u.as_str());
                    let post_wa = eval_in_frame(scope, global, el, doc, win, seq, cs, &body, url_opt);
                    if let Some(s) = s_el {
                        let prev_wa = get_prop(scope, doc, "_writeAnchor")
                            .unwrap_or_else(|| v8::null(scope).into());
                        let load_wa = post_wa.unwrap_or_else(|| s.into());
                        crate::webidl::fetch::blob_form::set_prop(
                            scope,
                            doc,
                            "_writeAnchor",
                            load_wa,
                        );
                        dispatch_script_event(scope, global, s, "load");
                        crate::webidl::fetch::blob_form::set_prop(scope, doc, "_writeAnchor", prev_wa);
                    }
                    if let Some((parent, ws_node)) = trailing_ws {
                        let _ = call_method(scope, parent, "appendChild", &[ws_node.into()]);
                    }
                }
            } else if let Some(s) = s_el {
                let trailing_ws = detach_trailing_ws_after_script(scope, s);
                let prev_wa = get_prop(scope, doc, "_writeAnchor")
                    .unwrap_or_else(|| v8::null(scope).into());
                crate::webidl::fetch::blob_form::set_prop(scope, doc, "_writeAnchor", s.into());
                dispatch_script_event(scope, global, s, "error");
                crate::webidl::fetch::blob_form::set_prop(scope, doc, "_writeAnchor", prev_wa);
                if let Some((parent, ws_node)) = trailing_ws {
                    let _ = call_method(scope, parent, "appendChild", &[ws_node.into()]);
                }
            }
        }
        // 4: fetch rejection -> dispatch 'error' on script element
        4 => {
            let rctx = idx_arr(scope, ctx, 1)?;
            let s_el = idx_obj(scope, ctx, 2)?;
            if let (Some(el), Some(seq)) = (idx_obj(scope, rctx, 2), rctx.get_index(scope, 3))
                && is_seq_live(scope, el, seq)
                    && !isc::is_script_moved_from_prep_doc(scope, global, s_el, None)
                {
                    if let Some(doc) = idx_obj(scope, rctx, 4) {
                        let trailing_ws = detach_trailing_ws_after_script(scope, s_el);
                        let prev_wa = get_prop(scope, doc, "_writeAnchor")
                            .unwrap_or_else(|| v8::null(scope).into());
                        crate::webidl::fetch::blob_form::set_prop(
                            scope,
                            doc,
                            "_writeAnchor",
                            s_el.into(),
                        );
                        dispatch_script_event(scope, global, s_el, "error");
                        crate::webidl::fetch::blob_form::set_prop(
                            scope,
                            doc,
                            "_writeAnchor",
                            prev_wa,
                        );
                        if let Some((parent, ws_node)) = trailing_ws {
                            let _ = call_method(scope, parent, "appendChild", &[ws_node.into()]);
                        }
                    } else {
                        dispatch_script_event(scope, global, s_el, "error");
                    }
                }
        }
        // 8: iframe `<script type="module">` settled successfully -> fire 'load'
        8 => {
            let fire_load = idx_bool(scope, ctx, 3);
            let doc = idx_obj(scope, ctx, 2);
            if fire_load
                && let Some(s) = idx_obj(scope, ctx, 1)
                    && !isc::is_script_moved_from_prep_doc(scope, global, s, doc) {
                        dispatch_script_event(scope, global, s, "load");
                    }
        }
        // 9: iframe `<script type="module">` rejected -> report uncaught error on iframe window
        9 => {
            let err = args.get(0);
            let s_el = idx_obj(scope, ctx, 1);
            let win = idx_obj(scope, ctx, 2);
            let doc = idx_obj(scope, ctx, 3);
            let fire_load = idx_bool(scope, ctx, 4);
            if s_el.is_some_and(|s| isc::is_script_moved_from_prep_doc(scope, global, s, doc)) {
                return None;
            }
            let is_fetch_err = as_obj(err)
                .and_then(|o| get_prop(scope, o, "_ditingModuleFetchError"))
                .is_some_and(|v| v.boolean_value(scope));
            if is_fetch_err {
                if let Some(s) = s_el {
                    dispatch_script_event(scope, global, s, "error");
                }
                return None;
            }
            if let Some(w) = win {
                isc::report_iframe_uncaught_error(scope, global, w, err);
            }
            if fire_load
                && let Some(s) = s_el {
                    dispatch_script_event(scope, global, s, "load");
                }
        }
        // 10/11: dynamic iframe `<script src>` fetch resolved / failed
        10 | 11 => {
            super::iframe_scripts::handle_dyn_iframe_script_fetch(
                scope,
                global,
                ctx,
                args.get(0),
                kind == 11,
            );
        }
        // 12: iframe subresource load barrier tick
        12 => {
            if idx_bool(scope, ctx, 2) {
                return None;
            }
            let rem = idx_i32(scope, ctx, 1).unwrap_or(1) - 1;
            ctx.set_index(scope, 1, v8::Integer::new(scope, rem).into());
            if rem <= 0 {
                ctx.set_index(scope, 2, v8::Boolean::new(scope, true).into());
                if let Some(tid) = ctx.get_index(scope, 6).filter(|v| !v.is_null_or_undefined())
                    && let Some(ct_fn) = prop_fn(scope, global, "clearTimeout")
                {
                    let _ = ct_fn.call(scope, global.into(), &[tid]);
                }
                let el = idx_obj(scope, ctx, 3);
                let seq = ctx.get_index(scope, 4);
                let guard = idx_arr(scope, ctx, 5);
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                ctx.set_index(scope, 3, undef);
                ctx.set_index(scope, 5, undef);
                ctx.set_index(scope, 6, undef);
                if let (Some(el), Some(seq)) = (el, seq) {
                    finish_srcdoc_load(scope, global, el, seq, guard);
                } else {
                    end_srcdoc_inflight(scope, global, guard);
                }
            }
        }
        // 13: `<meta http-equiv="refresh">` scheduled navigation
        13 => {
            if let (Some(el), Some(win), Some(seq)) = (
                idx_obj(scope, ctx, 1),
                idx_obj(scope, ctx, 2),
                ctx.get_index(scope, 3),
            )
                && is_seq_live(scope, el, seq) {
                    let target = idx_str_lossy(scope, ctx, 4).unwrap_or_default();
                    if !target.is_empty() {
                        super::iframe_nav::frame_loc_navigate(
                            scope,
                            global,
                            win,
                            Some(el),
                            &target,
                        );
                    }
                }
        }
        // 14: iframe subresource load barrier safety timeout
        14 => {
            if let Some(bctx) = idx_arr(scope, ctx, 1)
                && !idx_bool(scope, bctx, 2) {
                    bctx.set_index(scope, 2, v8::Boolean::new(scope, true).into());
                    let el = idx_obj(scope, bctx, 3);
                    let seq = bctx.get_index(scope, 4);
                    let guard = idx_arr(scope, bctx, 5);
                    let undef: Local<v8::Value> = v8::undefined(scope).into();
                    bctx.set_index(scope, 3, undef);
                    bctx.set_index(scope, 5, undef);
                    bctx.set_index(scope, 6, undef);
                    if let (Some(el), Some(seq)) = (el, seq) {
                        finish_srcdoc_load(scope, global, el, seq, guard);
                    } else {
                        end_srcdoc_inflight(scope, global, guard);
                    }
                }
        }
        // 15: resume deferred inline script after preceding stylesheets settle
        15 => {
            let rctx = idx_arr(scope, ctx, 1)?;
            let s = idx_obj(scope, ctx, 2)?;
            let is_mod = idx_bool(scope, ctx, 3);
            let guard = idx_arr(scope, rctx, 9);
            let (Some(el), Some(seq), Some(doc)) = (
                idx_obj(scope, rctx, 2),
                rctx.get_index(scope, 3),
                idx_obj(scope, rctx, 4),
            ) else {
                end_srcdoc_inflight(scope, global, guard);
                return None;
            };
            if !is_seq_live(scope, el, seq) {
                end_srcdoc_inflight(scope, global, guard);
                return None;
            }
            if !isc::is_script_moved_from_prep_doc(scope, global, s, Some(doc))
                && exec_inline_srcdoc_script(scope, global, rctx, s, is_mod)
            {
                return None;
            }
            run_srcdoc_step(scope, global, rctx);
        }
        // 16: preceding stylesheet barrier tick
        16 => {
            if idx_bool(scope, ctx, 2) {
                return None;
            }
            ctx.set_index(scope, 2, v8::Boolean::new(scope, true).into());
            let wctx = idx_arr(scope, ctx, 1)?;
            if idx_bool(scope, wctx, 1) {
                return None;
            }
            let rem = idx_i32(scope, wctx, 0).unwrap_or(1) - 1;
            wctx.set_index(scope, 0, v8::Integer::new(scope, rem).into());
            if rem <= 0 {
                wctx.set_index(scope, 1, v8::Boolean::new(scope, true).into());
                if let Some(tid) = wctx.get_index(scope, 3).filter(|v| !v.is_null_or_undefined())
                    && let Some(ct_fn) = prop_fn(scope, global, "clearTimeout")
                {
                    let _ = ct_fn.call(scope, global.into(), &[tid]);
                }
                let res_opt = wctx
                    .get_index(scope, 2)
                    .and_then(crate::webidl::crypto::crypto_keys::as_resolver);
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                wctx.set_index(scope, 2, undef);
                wctx.set_index(scope, 3, undef);
                if let Some(res) = res_opt {
                    let _ = res.resolve(scope, undef);
                }
            }
        }
        // 17: preceding stylesheet barrier safety timeout
        17 => {
            let wctx = idx_arr(scope, ctx, 1)?;
            if !idx_bool(scope, wctx, 1) {
                wctx.set_index(scope, 1, v8::Boolean::new(scope, true).into());
                let res_opt = wctx
                    .get_index(scope, 2)
                    .and_then(crate::webidl::crypto::crypto_keys::as_resolver);
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                wctx.set_index(scope, 2, undef);
                wctx.set_index(scope, 3, undef);
                if let Some(res) = res_opt {
                    let _ = res.resolve(scope, undef);
                }
            }
        }
        _ => {}
    }
});
