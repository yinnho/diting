//! Phase D1l: Native `srcdoc` / fetched `<iframe>` subdocument script runner
//! (`_runSrcdocScripts`, `eval_in_frame`, `finish_srcdoc`), split out of
//! `iframe_registry_d1l.rs`.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_wrap_sel_d1h::mk_fn;
use super::iframe_registry_d1l::{attach_frame_to, ir_state};

fn is_seq_live(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
) -> bool {
    if seq.is_undefined() {
        return true;
    }
    get_prop(scope, el, "_iframeLoadSeq").is_some_and(|v| v.strict_equals(seq))
}

fn adj_inflight_iframes(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    delta: i32,
) {
    let cur = get_prop(scope, global, "__diting_inflightIframes")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let next = (cur + delta).max(0);
    let nv = v8::Integer::new(scope, next);
    set_prop(scope, global, "__diting_inflightIframes", nv.into());
}

fn begin_srcdoc_inflight<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    adj_inflight_iframes(scope, global, 1);
    let g = v8::Array::new(scope, 1);
    let t = v8::Boolean::new(scope, true);
    g.set_index(scope, 0, t.into());
    g
}

fn end_srcdoc_inflight(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    guard: Option<Local<'_, v8::Array>>,
) {
    let Some(guard) = guard else {
        return;
    };
    if guard
        .get_index(scope, 0)
        .is_some_and(|v| v.boolean_value(scope))
    {
        let f = v8::Boolean::new(scope, false);
        guard.set_index(scope, 0, f.into());
        adj_inflight_iframes(scope, global, -1);
    }
}

fn dispatch_script_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    script_el: Local<'_, v8::Object>,
    ev_type: &str,
) {
    if let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ty = v8_str(scope, ev_type);
        v8::tc_scope!(let tc, scope);
        if let Some(ev) = ev_ctor.new_instance(tc, &[ty.into()]) {
            let _ = call_method(tc, script_el, "dispatchEvent", &[ev.into()]);
        }
    }
}

fn dispatch_frame_event(
    scope: &mut v8::PinScope<'_, '_>,
    ev_ctor: Local<'_, v8::Function>,
    target: Local<'_, v8::Object>,
    ev_type: &str,
    bubbles: bool,
) {
    let ty = v8_str(scope, ev_type);
    let init = v8::Object::new(scope);
    let b = v8::Boolean::new(scope, bubbles);
    let c = v8::Boolean::new(scope, false);
    set_prop(scope, init, "bubbles", b.into());
    set_prop(scope, init, "cancelable", c.into());
    v8::tc_scope!(let tc, scope);
    if let Some(ev) = ev_ctor.new_instance(tc, &[ty.into(), init.into()]) {
        let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
    }
}

fn finish_srcdoc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
) {
    if !is_seq_live(scope, el, seq) {
        return;
    }
    let ev_ctor =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let doc = get_prop(scope, el, "_iframeDoc").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let win = get_prop(scope, el, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let (Some(doc), Some(win), Some(ev_ctor)) = (doc, win, ev_ctor) {
        let saved_inc = super::iframe_nav_d1n::swap_incumbent_window(scope, global, win.into());
        let inter = v8_str(scope, "interactive");
        set_prop(scope, doc, "_readyState", inter.into());
        dispatch_frame_event(scope, ev_ctor, doc, "readystatechange", false);
        if is_seq_live(scope, el, seq) {
            dispatch_frame_event(scope, ev_ctor, doc, "DOMContentLoaded", true);
        }
        if is_seq_live(scope, el, seq) {
            let comp = v8_str(scope, "complete");
            set_prop(scope, doc, "_readyState", comp.into());
            dispatch_frame_event(scope, ev_ctor, doc, "readystatechange", false);
            if get_prop(scope, win, "onload").is_none_or(|v| v.is_null_or_undefined()) {
                let onload_k = v8_str(scope, "onload");
                if let Some(code) = get_prop(scope, doc, "body")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|b| call_method(scope, b, "getAttribute", &[onload_k.into()]))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .filter(|s| !s.trim().is_empty())
                {
                    let nl = v8::null(scope);
                    eval_in_frame(scope, global, el, doc, win, seq, nl.into(), &code);
                }
            }
            if is_seq_live(scope, el, seq) {
                dispatch_frame_event(scope, ev_ctor, win, "load", false);
            }
        }
        super::iframe_nav_d1n::restore_incumbent_window(scope, global, saved_inc);
    }
    if !is_seq_live(scope, el, seq) {
        return;
    }
    if get_prop(scope, global, "__diting_frameEvent").is_some_and(|v| v.is_function()) {
        let nk = v8_str(scope, "navigated");
        v8::tc_scope!(let tc, scope);
        let _ = call_global(tc, global, "__diting_frameEvent", &[nk.into(), el.into()]);
    }
    if let Some(ev_ctor) = ev_ctor {
        dispatch_frame_event(scope, ev_ctor, el, "load", false);
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_in_frame(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
    current_script: Local<'_, v8::Value>,
    code: &str,
) {
    if !is_seq_live(scope, el, seq) {
        return;
    }
    let code_s = v8_str(scope, code);
    let prev_cs = get_prop(scope, doc, "_currentScript").unwrap_or_else(|| v8::null(scope).into());
    let saved_inc = super::iframe_nav_d1n::swap_incumbent_window(scope, global, win.into());
    set_prop(scope, doc, "_currentScript", current_script);
    set_prop(scope, win, "frameElement", el.into());
    let caught = {
        v8::tc_scope!(let tc, scope);
        let _ = super::iframe_win_d1n::eval_code_in_iframe_window(tc, global, win, code_s.into());
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            ex
        } else {
            None
        }
    };
    set_prop(scope, doc, "_currentScript", prev_cs);
    super::iframe_nav_d1n::restore_incumbent_window(scope, global, saved_inc);
    if let Some(e) = caught {
        if get_prop(scope, global, "__diting_reportUncaughtError").is_some_and(|v| v.is_function())
        {
            let _ = call_global(scope, global, "__diting_reportUncaughtError", &[e]);
        }
    }
}

fn run_srcdoc_step(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rctx: Local<'_, v8::Array>,
) {
    // rctx: [0: kind, 1: slot, 2: el, 3: seq, 4: doc, 5: win, 6: base_str, 7: scripts_arr, 8: idx, 9: guard]
    let guard = rctx
        .get_index(scope, 9)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let (Some(el), Some(seq), Some(doc), Some(win), Some(scripts)) = (
        rctx.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        rctx.get_index(scope, 3),
        rctx.get_index(scope, 4)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        rctx.get_index(scope, 5)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        rctx.get_index(scope, 7)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        end_srcdoc_inflight(scope, global, guard);
        return;
    };
    if !is_seq_live(scope, el, seq) {
        end_srcdoc_inflight(scope, global, guard);
        return;
    }
    let slot = rctx
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let base = rctx
        .get_index(scope, 6)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let slen = get_prop(scope, scripts, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut idx = rctx
        .get_index(scope, 8)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);

    let k_type = v8_str(scope, "type");
    let k_nomod = v8_str(scope, "nomodule");
    let k_src = v8_str(scope, "src");

    while idx < slen {
        let cur_idx = idx;
        idx += 1;
        let iv = v8::Integer::new_from_unsigned(scope, idx);
        rctx.set_index(scope, 8, iv.into());
        let Some(s) = scripts
            .get_index(scope, cur_idx)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let ty = call_method(scope, s, "getAttribute", &[k_type.into()])
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_else(|| "text/javascript".to_string());
        if !matches!(
            ty.as_str(),
            "text/javascript" | "module" | "application/javascript" | "application/ecmascript"
        ) {
            continue;
        }
        if ty != "module"
            && call_method(scope, s, "hasAttribute", &[k_nomod.into()])
                .is_some_and(|v| v.boolean_value(scope))
        {
            continue;
        }
        let is_mod = ty == "module";
        let src_attr = call_method(scope, s, "getAttribute", &[k_src.into()])
            .filter(|v| v.boolean_value(scope))
            .map(|v| v8_str(scope, &v.to_rust_string_lossy(scope)));
        let Some(src_v) = src_attr else {
            let tc_str = get_prop(scope, s, "textContent")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let cs: Local<v8::Value> = if is_mod {
                v8::null(scope).into()
            } else {
                s.into()
            };
            eval_in_frame(scope, global, el, doc, win, seq, cs, &tc_str);
            continue;
        };
        let abs = {
            v8::tc_scope!(let tc, scope);
            get_prop(tc, global, "URL")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|u| {
                    let bv = v8_str(tc, &base);
                    u.new_instance(tc, &[src_v.into(), bv.into()])
                })
                .and_then(|u| get_prop(tc, u, "href"))
                .map(|v| v.to_rust_string_lossy(tc))
        };
        let Some(abs_s) = abs else {
            dispatch_script_event(scope, global, s, "error");
            continue;
        };
        let p_origin = {
            v8::tc_scope!(let tc, scope);
            get_prop(tc, global, "URL")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|u| {
                    let bv = v8_str(tc, &base);
                    u.new_instance(tc, &[bv.into()])
                })
                .and_then(|u| get_prop(tc, u, "origin"))
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_default()
        };
        if let Some(pctor) =
            get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(p0) = call_method(scope, pctor, "resolve", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let fctx = v8::Array::new(scope, 4);
                let k2 = v8::Integer::new(scope, 2);
                let sv = v8::Integer::new(scope, slot);
                let av = v8_str(scope, &abs_s);
                let ov = v8_str(scope, &p_origin);
                fctx.set_index(scope, 0, k2.into());
                fctx.set_index(scope, 1, sv.into());
                fctx.set_index(scope, 2, av.into());
                fctx.set_index(scope, 3, ov.into());
                let fetch_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, fctx.into());

                let ectx = v8::Array::new(scope, 4);
                let k3 = v8::Integer::new(scope, 3);
                let mv = v8::Boolean::new(scope, is_mod);
                ectx.set_index(scope, 0, k3.into());
                ectx.set_index(scope, 1, rctx.into());
                ectx.set_index(scope, 2, s.into());
                ectx.set_index(scope, 3, mv.into());
                let eval_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 1, ectx.into());

                let nctx = v8::Array::new(scope, 3);
                let k4 = v8::Integer::new(scope, 4);
                nctx.set_index(scope, 0, k4.into());
                nctx.set_index(scope, 1, rctx.into());
                nctx.set_index(scope, 2, s.into());
                let noop_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, nctx.into());

                let sctx = v8::Array::new(scope, 2);
                let k1 = v8::Integer::new(scope, 1);
                sctx.set_index(scope, 0, k1.into());
                sctx.set_index(scope, 1, rctx.into());
                let step_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, sctx.into());

                if let Some(p1) = call_method(scope, p0, "then", &[fetch_fn.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(p2) =
                        call_method(scope, p1, "then", &[eval_fn.into(), noop_fn.into()])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let _ = call_method(scope, p2, "then", &[step_fn.into()]);
                    }
                }
            }
        }
        return;
    }
    end_srcdoc_inflight(scope, global, guard);
    finish_srcdoc(scope, global, el, seq);
}

pub(super) unsafe extern "C" fn cb_run_srcdoc_cb(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);

    // Entry point: _runSrcdocScripts(el, seq) carries Smi slot in data
    if args.data().is_int32() {
        let slot = args.data().int32_value(scope).unwrap_or(-1);
        let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
            return;
        };
        let seq = args.get(1);
        let guard = begin_srcdoc_inflight(scope, global);
        let doc =
            get_prop(scope, el, "_iframeDoc").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let win =
            get_prop(scope, el, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let (Some(doc), Some(win)) = (doc, win) else {
            let mut scheduled = false;
            if let Some(pctor) = get_prop(scope, global, "Promise")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(p) = call_method(scope, pctor, "resolve", &[])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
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
            return;
        };
        let loading_s = v8_str(scope, "loading");
        set_prop(scope, doc, "_readyState", loading_s.into());
        let base = get_prop(scope, doc, "baseURI")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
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
        if let Some(root) =
            get_prop(scope, doc, "_root").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            v8::tc_scope!(let tc, scope);
            let mut roots_to_scan = vec![root];
            let mut r_idx = 0usize;
            let frame_sel = v8_str(tc, "iframe, frame");
            let all_sel = v8_str(tc, "*");
            while r_idx < roots_to_scan.len() && roots_to_scan.len() <= 64 {
                let cur_root = roots_to_scan[r_idx];
                r_idx += 1;
                if let Some(nested) =
                    call_method(tc, cur_root, "querySelectorAll", &[frame_sel.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let nlen = get_prop(tc, nested, "length")
                        .and_then(|v| v.uint32_value(tc))
                        .unwrap_or(0);
                    for i in 0..nlen {
                        if let Some(nf) = nested
                            .get_index(tc, i)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            attach_frame_to(tc, global, slot, nf, win);
                        }
                    }
                }
                if let Some(all_els) =
                    call_method(tc, cur_root, "querySelectorAll", &[all_sel.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let alen = get_prop(tc, all_els, "length")
                        .and_then(|v| v.uint32_value(tc))
                        .unwrap_or(0);
                    for i in 0..alen {
                        if let Some(sr) = all_els
                            .get_index(tc, i)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|e| {
                                get_prop(tc, e, "_shadowRoot")
                                    .filter(|v| v.is_object() && !v.is_null())
                                    .or_else(|| {
                                        get_prop(tc, e, "shadowRoot")
                                            .filter(|v| v.is_object() && !v.is_null())
                                    })
                            })
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            roots_to_scan.push(sr);
                        }
                    }
                }
            }
        }
        let scripts: Local<v8::Value> = get_prop(scope, doc, "_root")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|r| {
                let sel = v8_str(scope, "script");
                call_method(scope, r, "querySelectorAll", &[sel.into()])
            })
            .unwrap_or_else(|| v8::Array::new(scope, 0).into());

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
        if let Some(pctor) =
            get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(p) = call_method(scope, pctor, "resolve", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                scheduled = call_method(scope, p, "then", &[step_fn.into()]).is_some();
            }
        }
        if !scheduled {
            end_srcdoc_inflight(scope, global, Some(guard));
        }
        return;
    }

    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let kind = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    match kind {
        // 0: finish()
        0 => {
            let guard = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok());
            end_srcdoc_inflight(scope, global, guard);
            if let (Some(el), Some(seq)) = (
                ctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 2),
            ) {
                finish_srcdoc(scope, global, el, seq);
            }
        }
        // 1: step()
        1 => {
            if let Some(rctx) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                run_srcdoc_step(scope, global, rctx);
            }
        }
        // 2: op_fetch_url(...)
        2 => {
            let slot = ctx
                .get_index(scope, 1)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            let (Some(abs), Some(orig)) = (ctx.get_index(scope, 2), ctx.get_index(scope, 3)) else {
                return;
            };
            if let Some(ops) = ir_state(scope, global, slot)
                .and_then(|s| s.get_index(scope, 3))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let m = v8_str(scope, "GET");
                let h = v8_str(scope, "{}");
                let b = v8_str(scope, "");
                let mode = v8_str(scope, "no-cors");
                let cred = v8_str(scope, "include");
                let refp = v8_str(scope, "\0about:client");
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
                        mode.into(),
                        cred.into(),
                        refp.into(),
                    ],
                ) {
                    rv.set(res);
                }
            }
        }
        // 3: parse fetched script body and evalInFrame
        3 => {
            let Some(rctx) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let s_el = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let is_mod = ctx
                .get_index(scope, 3)
                .is_some_and(|v| v.boolean_value(scope));
            let (Some(el), Some(seq), Some(doc), Some(win)) = (
                rctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                rctx.get_index(scope, 3),
                rctx.get_index(scope, 4)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                rctx.get_index(scope, 5)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) else {
                return;
            };
            if !is_seq_live(scope, el, seq) {
                return;
            }
            let body_s = {
                v8::tc_scope!(let tc, scope);
                args.get(0)
                    .to_string(tc)
                    .and_then(|s| v8::json::parse(tc, s))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|p| {
                        let st = get_prop(tc, p, "status")
                            .and_then(|v| v.int32_value(tc))
                            .unwrap_or(0);
                        if (200..=299).contains(&st) {
                            get_prop(tc, p, "body")
                                .filter(|v| v.is_string())
                                .map(|v| v.to_rust_string_lossy(tc))
                        } else {
                            None
                        }
                    })
            };
            if let Some(body) = body_s {
                let cs: Local<v8::Value> = match (is_mod, s_el) {
                    (false, Some(s)) => s.into(),
                    _ => v8::null(scope).into(),
                };
                eval_in_frame(scope, global, el, doc, win, seq, cs, &body);
                if let Some(s) = s_el {
                    dispatch_script_event(scope, global, s, "load");
                }
            } else if let Some(s) = s_el {
                dispatch_script_event(scope, global, s, "error");
            }
        }
        // 4: fetch rejection -> dispatch 'error' on script element
        4 => {
            let Some(rctx) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let Some(s_el) = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            if let (Some(el), Some(seq)) = (
                rctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                rctx.get_index(scope, 3),
            ) {
                if is_seq_live(scope, el, seq) {
                    dispatch_script_event(scope, global, s_el, "error");
                }
            }
        }
        _ => {}
    }
}
