//! Native `cb_run_srcdoc_cb` step/fetch/barrier dispatcher split out of
//! [`super::iframe_runner`].

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_bool, idx_i32, idx_obj, idx_str, idx_str_lossy, prop_i32,
    prop_obj, prop_str, prop_u32, set_prop_str, webidl_cb,
};
use v8::Local;

use super::iframe_module::eval_module_in_frame;
use super::iframe_registry::{attach_frame_to, ir_state};
use super::iframe_runner::{
    attach_iframe_module_error_handler, begin_srcdoc_inflight, dispatch_script_event,
    end_srcdoc_inflight, eval_in_frame, finish_srcdoc_dcl, finish_srcdoc_load, is_seq_live,
    run_srcdoc_step,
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
            if let Some(pctor) = prop_obj(scope, global, "Promise") {
                if let Some(p) = call_method(scope, pctor, "resolve", &[]).and_then(as_obj) {
                    let fctx = v8::Array::new(scope, 4);
                    let k0 = v8::Integer::new(scope, 0);
                    fctx.set_index(scope, 0, k0.into());
                    fctx.set_index(scope, 1, el.into());
                    fctx.set_index(scope, 2, seq);
                    fctx.set_index(scope, 3, guard.into());
                    let f = mk_fn(scope, cb_run_srcdoc_cb, "", 0, fctx.into());
                    scheduled = call_method(scope, p, "then", &[f.into()]).is_some();
                }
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
        let raw_scripts: Local<v8::Value> = prop_obj(scope, doc, "_root")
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
        if let Some(root) = prop_obj(scope, doc, "_root") {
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
                    call_method(tc, cur_root, "querySelectorAll", &[frame_sel.into()])
                        .and_then(as_obj)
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
                    call_method(tc, cur_root, "querySelectorAll", &[all_sel.into()])
                        .and_then(as_obj)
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
                crate::webidl::core::v8_util::set_prop_i32(
                    tc,
                    doc,
                    "_ditingDeferredNestedSlot",
                    slot,
                );
            }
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
        if let Some(pctor) = prop_obj(scope, global, "Promise") {
            if let Some(p) = call_method(scope, pctor, "resolve", &[]).and_then(as_obj) {
                scheduled = call_method(scope, p, "then", &[step_fn.into()]).is_some();
            }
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
                {
                    if let Some(sw_p) =
                        crate::webidl::worker::service_worker_fetch::try_dispatch_sw_for_op_fetch(
                            scope, global, sw_entry, &abs_s, "GET", &mode_s, "script", false,
                            false, &cid,
                        )
                    {
                        rv.set(sw_p);
                        return None;
                    }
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
            let slot = idx_i32(scope, rctx, 1).unwrap_or(-1);
            let parsed_opt = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0));
            if !abs_url.is_empty() && !abs_url.starts_with("data:") {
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
            if let (Some(el), Some(seq)) = (idx_obj(scope, rctx, 2), rctx.get_index(scope, 3)) {
                if is_seq_live(scope, el, seq)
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
        }
        // 8: iframe `<script type="module">` settled successfully -> fire 'load'
        8 => {
            let fire_load = idx_bool(scope, ctx, 3);
            let doc = idx_obj(scope, ctx, 2);
            if fire_load {
                if let Some(s) = idx_obj(scope, ctx, 1) {
                    if !isc::is_script_moved_from_prep_doc(scope, global, s, doc) {
                        dispatch_script_event(scope, global, s, "load");
                    }
                }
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
            if fire_load {
                if let Some(s) = s_el {
                    dispatch_script_event(scope, global, s, "load");
                }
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
                let guard = idx_arr(scope, ctx, 5);
                if let (Some(el), Some(seq)) = (idx_obj(scope, ctx, 3), ctx.get_index(scope, 4)) {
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
            ) {
                if is_seq_live(scope, el, seq) {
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
        }
        // 14: iframe subresource load barrier safety timeout
        14 => {
            if let Some(bctx) = idx_arr(scope, ctx, 1) {
                if !idx_bool(scope, bctx, 2) {
                    bctx.set_index(scope, 2, v8::Boolean::new(scope, true).into());
                    let guard = idx_arr(scope, bctx, 5);
                    if let (Some(el), Some(seq)) =
                        (idx_obj(scope, bctx, 3), bctx.get_index(scope, 4))
                    {
                        finish_srcdoc_load(scope, global, el, seq, guard);
                    } else {
                        end_srcdoc_inflight(scope, global, guard);
                    }
                }
            }
        }
        _ => {}
    }
});
