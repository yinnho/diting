//! Unified `javascript:` URL navigation (`<a/area href>`, `window.location`,
//! `location.{href,assign,replace}`, `window.open`, and `iframe.src`) with
//! W3C Trusted Types Pre-Navigation Check, CSP3 `'unsafe-hashes'` /
//! `script-src-elem` `"navigation"` inline enforcement, disconnect-abort
//! semantics, string-result document replacement, `frame-ancestors` report-only
//! delivery hook, and deferred media `src` CSP checks.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::csp_report_d2::{check_element_csp_target, flush_csp_violations_with_target};
use super::domcore_node_d2::ops_obj;
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use super::trusted_types_d2::{
    capture_js_callsite, decode_js_url_body, eval_iframe_csp_action,
    invoke_default_policy_on_factory, invoke_default_policy_raw, queue_iframe_csp_violations,
    record_tt_violation_with_callsite, tt_sink_flags, EvalDefaultPolicyResult,
};
use super::worker_d1m::call_method;

pub(crate) fn js_nav_d2_external_refs() -> [RawCb; 7] {
    [
        cb_js_nav_microtask,
        cb_loc_nav_js_wrap,
        cb_click_js_wrap,
        cb_open_js_wrap,
        cb_iframe_js_wrap,
        cb_record_timing_fa_wrap,
        cb_media_src_csp_microtask,
    ]
}

const TARGET_SELF: i32 = 0;
const TARGET_BLANK_NOOPENER: i32 = 1;
const TARGET_BLANK_OPENER: i32 = 2;
const TARGET_IFRAME: i32 = 3;

fn is_js_url(raw: &str) -> bool {
    let trimmed = raw.trim_start_matches(|c: char| c <= '\u{0020}');
    trimmed
        .as_bytes()
        .get(..11)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"javascript:"))
}

fn is_connected(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope))
}

fn queue_js_nav(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw_url: &str,
    target_kind: i32,
    target_obj: Option<Local<'_, v8::Object>>,
    connected_el: Option<Local<'_, v8::Object>>,
) {
    let (file, line, col) = capture_js_callsite(scope);
    let inc_win: Local<v8::Value> = super::iframe_nav_d1n::active_incumbent_window(scope, global)
        .filter(|w| !w.strict_equals(global.into()))
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    let payload = v8::Array::new(scope, 8);
    let tk = v8::Integer::new(scope, target_kind);
    let rv = v8_str(scope, raw_url);
    let to: Local<v8::Value> = target_obj
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    let ce: Local<v8::Value> = connected_el
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    let fv = v8_str(scope, &file);
    let lv = v8::Integer::new_from_unsigned(scope, line);
    let cv = v8::Integer::new_from_unsigned(scope, col);
    payload.set_index(scope, 0, tk.into());
    payload.set_index(scope, 1, rv.into());
    payload.set_index(scope, 2, to);
    payload.set_index(scope, 3, ce);
    payload.set_index(scope, 4, fv.into());
    payload.set_index(scope, 5, lv.into());
    payload.set_index(scope, 6, cv.into());
    payload.set_index(scope, 7, inc_win);
    if let Some(cb) = make_native_fn(scope, cb_js_nav_microtask, "", 0, Some(payload.into())) {
        let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
    }
}

pub(crate) fn schedule_js_url_nav_current(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw_url: &str,
) {
    queue_js_nav(scope, global, raw_url, TARGET_SELF, None, None);
}

fn stamp_inherited_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target_obj: Local<'_, v8::Object>,
) {
    if let Some(ser) = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_csp_get_serialized", &[]))
        .filter(|v| v.is_string() && !v.to_rust_string_lossy(scope).is_empty())
    {
        let k = v8_str(scope, "__diting_inheritedCsp");
        let _ = target_obj.define_own_property(scope, k.into(), ser, PropertyAttribute::DONT_ENUM);
    }
}

fn eval_in_current_window(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    code: &str,
) {
    let str_res = {
        v8::tc_scope!(let tc, scope);
        let src_s = v8_str(tc, code);
        let compiled = v8::Script::compile(tc, src_s, None);
        let res = compiled.and_then(|sc| sc.run(tc));
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            res.filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(tc))
        }
    };
    if let Some(html) = str_res {
        if let Some(doc) =
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, doc, "open", &[]);
            let hv = v8_str(tc, &html);
            let _ = call_method(tc, doc, "write", &[hv.into()]);
            let _ = call_method(tc, doc, "close", &[]);
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
}

fn eval_in_blank_popup(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    code: &str,
    opener_enabled: bool,
) {
    let main_ctx = scope.get_current_context();
    let tok = main_ctx.get_security_token(scope);
    let mq = main_ctx
        .get_microtask_queue()
        .map(|q| (q as *const v8::MicrotaskQueue).cast_mut());
    let global_tmpl = v8::ObjectTemplate::new(scope);
    let pctx = v8::Context::new(
        scope,
        v8::ContextOptions {
            global_template: Some(global_tmpl),
            microtask_queue: mq,
            ..Default::default()
        },
    );
    if let Some(parent_slots) = main_ctx.get_slot::<crate::vm::RealmSlots>() {
        pctx.set_slot(parent_slots);
    }
    pctx.set_security_token(tok);
    let pctx_g = v8::Global::new(scope, pctx);
    let global_g = v8::Global::new(scope, global);
    let console_g = get_prop(scope, global, "console").map(|v| v8::Global::new(scope, v));
    let inherited_csp_g = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_csp_get_serialized", &[]))
        .filter(|v| v.is_string() && !v.to_rust_string_lossy(scope).is_empty())
        .map(|v| v8::Global::new(scope, v));

    v8::scope!(let hs, scope);
    let pctx_l = Local::new(hs, pctx_g);
    let pscope = &mut v8::ContextScope::new(hs, pctx_l);
    let pg = pctx_l.global(pscope);
    set_prop(pscope, pg, "window", pg.into());
    set_prop(pscope, pg, "self", pg.into());
    set_prop(pscope, pg, "globalThis", pg.into());
    let opener_v: Local<v8::Value> = if opener_enabled {
        Local::new(pscope, global_g).into()
    } else {
        v8::null(pscope).into()
    };
    set_prop(pscope, pg, "opener", opener_v);
    if let Some(cg) = console_g {
        let cv = Local::new(pscope, cg);
        set_prop(pscope, pg, "console", cv);
    }
    if let Some(icg) = inherited_csp_g {
        let icv = Local::new(pscope, icg);
        let k = v8_str(pscope, "__diting_inheritedCsp");
        let _ = pg.define_own_property(pscope, k.into(), icv, PropertyAttribute::DONT_ENUM);
    }
    v8::tc_scope!(let tc, pscope);
    let src_s = v8_str(tc, code);
    if let Some(sc) = v8::Script::compile(tc, src_s, None) {
        let _ = sc.run(tc);
    }
    if tc.has_caught() {
        tc.reset();
    }
    // Clear `ContextAnnex` slots on the ephemeral popup context before it drops
    // so it cannot pin the parent `RealmSlots` until V8 GCs `pctx_l`.
    pctx_l.clear_all_slots();
}

fn eval_in_iframe(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iframe_el: Local<'_, v8::Object>,
    code: &str,
) {
    if !is_connected(scope, iframe_el) {
        return;
    }
    let cwin = get_prop(scope, iframe_el, "_iframeWin")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, iframe_el, "contentWindow")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });
    let str_res = if let Some(cw) = cwin {
        v8::tc_scope!(let tc, scope);
        let src_s = v8_str(tc, code);
        let prev_js_eval = get_prop(tc, global, "__diting_inJsUrlEval")
            .unwrap_or_else(|| v8::Boolean::new(tc, false).into());
        let tr = v8::Boolean::new(tc, true);
        set_prop(tc, global, "__diting_inJsUrlEval", tr.into());
        let res = crate::vm::with_internal_codegen_allowed(tc, |s| {
            call_method(s, cw, "eval", &[src_s.into()])
        });
        set_prop(tc, global, "__diting_inJsUrlEval", prev_js_eval);
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            res.filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(tc))
        }
    } else {
        None
    };
    if let Some(html) = str_res {
        if let Some(cdoc) = get_prop(scope, iframe_el, "contentDocument")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            v8::tc_scope!(let tc, scope);
            super::trusted_types_d2::with_skip_attr_tt_check(|| {
                let _ = call_method(tc, cdoc, "open", &[]);
                let hv = v8_str(tc, &html);
                let _ = call_method(tc, cdoc, "write", &[hv.into()]);
                let _ = call_method(tc, cdoc, "close", &[]);
            });
            if tc.has_caught() {
                tc.reset();
            }
            stamp_inherited_csp(tc, global, cdoc);
        }
    }
    if let Some(cw) = cwin {
        stamp_inherited_csp(scope, global, cw);
    }
    if is_connected(scope, iframe_el) {
        if let Some(ev_ctor) =
            get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let lv = v8_str(scope, "load");
            if let Some(ev) = ev_ctor.new_instance(scope, &[lv.into()]) {
                let _ = call_method(scope, iframe_el, "dispatchEvent", &[ev.into()]);
            }
        }
    }
}

unsafe extern "C" fn cb_js_nav_microtask(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(payload) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let target_kind = payload
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(TARGET_SELF);
    let raw_url = payload
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let target_obj = payload
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let connected_el = payload
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let file = payload
        .get_index(scope, 4)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let line = payload
        .get_index(scope, 5)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let col = payload
        .get_index(scope, 6)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let inc_win = payload
        .get_index(scope, 7)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());

    if target_kind == TARGET_IFRAME {
        if let Some(el) = target_obj {
            let pk = v8_str(scope, "diting:pending_js_nav");
            let priv_k = v8::Private::for_api(scope, Some(pk));
            let _ = el.delete_private(scope, priv_k);
        }
    }
    if let Some(el) = connected_el {
        if !is_connected(scope, el) {
            return;
        }
    }
    let trimmed = raw_url.trim_start_matches(|c: char| c <= '\u{0020}');
    let Some(body) = decode_js_url_body(trimmed) else {
        return;
    };

    let inc_iframe_csp = inc_win.and_then(|w| {
        get_prop(scope, w, "__diting_iframeCsp")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .map(|csp| {
                let doc = get_prop(scope, w, "document")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .unwrap_or(w);
                (csp, doc, w)
            })
    });

    let mut final_body = body.clone();
    if let Some((iframe_csp, inc_doc, inc_w)) = inc_iframe_csp {
        // 1. Iframe W3C Trusted Types Pre-Navigation Check (`"Location href"`).
        let q_opts = v8::Object::new(scope);
        let tk = v8_str(scope, "tt-sink");
        let fv = v8::Boolean::new(scope, false);
        set_prop(scope, q_opts, "kind", tk.into());
        set_prop(scope, q_opts, "recordViolation", fv.into());
        let q_res =
            eval_iframe_csp_action(scope, global, iframe_csp, inc_doc, inc_w, inc_doc, q_opts);
        let tt_enforced = q_res
            .and_then(|o| get_prop(scope, o, "ttEnforced"))
            .is_some_and(|v| v.boolean_value(scope));
        let tt_ro = q_res
            .and_then(|o| get_prop(scope, o, "ttReportOnly"))
            .is_some_and(|v| v.boolean_value(scope));
        if tt_enforced || tt_ro {
            let outcome = {
                v8::tc_scope!(let tc, scope);
                let win_tt = get_prop(tc, inc_w, "trustedTypes")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                let r = match win_tt {
                    Some(tt) => invoke_default_policy_on_factory(tc, tt, 1, &body, "Location href"),
                    None => EvalDefaultPolicyResult::Rejected,
                };
                if tc.has_caught() {
                    tc.reset();
                    EvalDefaultPolicyResult::Threw
                } else {
                    r
                }
            };
            if let Some(el) = connected_el {
                if !is_connected(scope, el) {
                    return;
                }
            }
            let record_iframe_tt = |scope: &mut v8::PinScope<'_, '_>| {
                let r_opts = v8::Object::new(scope);
                let tv = v8::Boolean::new(scope, true);
                let sk = v8_str(scope, "Location href");
                let sm = v8_str(scope, &body);
                let sf = v8_str(scope, &file);
                let ln = v8::Integer::new_from_unsigned(scope, line);
                let cn = v8::Integer::new_from_unsigned(scope, col);
                set_prop(scope, r_opts, "kind", tk.into());
                set_prop(scope, r_opts, "recordViolation", tv.into());
                set_prop(scope, r_opts, "sinkName", sk.into());
                set_prop(scope, r_opts, "sample", sm.into());
                set_prop(scope, r_opts, "sourceFile", sf.into());
                set_prop(scope, r_opts, "lineNumber", ln.into());
                set_prop(scope, r_opts, "columnNumber", cn.into());
                if let Some(r_res) = eval_iframe_csp_action(
                    scope, global, iframe_csp, inc_doc, inc_w, inc_doc, r_opts,
                ) {
                    queue_iframe_csp_violations(scope, global, inc_doc, inc_w, inc_doc, r_res);
                }
            };
            match outcome {
                EvalDefaultPolicyResult::Allowed(new_body) => {
                    if url::Url::parse(&format!("javascript:{new_body}")).is_err() {
                        record_iframe_tt(scope);
                        if tt_enforced {
                            return;
                        }
                    } else {
                        final_body = new_body;
                    }
                }
                EvalDefaultPolicyResult::Threw | EvalDefaultPolicyResult::Rejected => {
                    record_iframe_tt(scope);
                    if tt_enforced {
                        return;
                    }
                }
            }
        }
        if let Some(el) = connected_el {
            if !is_connected(scope, el) {
                return;
            }
        }
        // 2. Iframe CSP3 §4.2.2 inline `"navigation"` check.
        let full_sample = format!("javascript:{final_body}");
        let nav_opts = v8::Object::new(scope);
        let nk = v8_str(scope, "navigation");
        let tv = v8::Boolean::new(scope, true);
        let ic = v8_str(scope, &full_sample);
        let sf = v8_str(scope, &file);
        let ln = v8::Integer::new_from_unsigned(scope, line);
        let cn = v8::Integer::new_from_unsigned(scope, col);
        set_prop(scope, nav_opts, "kind", nk.into());
        set_prop(scope, nav_opts, "isInline", tv.into());
        set_prop(scope, nav_opts, "inlineCode", ic.into());
        set_prop(scope, nav_opts, "sourceFile", sf.into());
        set_prop(scope, nav_opts, "lineNumber", ln.into());
        set_prop(scope, nav_opts, "columnNumber", cn.into());
        if let Some(nav_res) =
            eval_iframe_csp_action(scope, global, iframe_csp, inc_doc, inc_w, inc_doc, nav_opts)
        {
            queue_iframe_csp_violations(scope, global, inc_doc, inc_w, inc_doc, nav_res);
            if get_prop(scope, nav_res, "blocked").is_some_and(|v| v.boolean_value(scope)) {
                return;
            }
        }
    } else {
        // 1. W3C Trusted Types Pre-Navigation Check (`"Location href"`).
        let flags = tt_sink_flags(scope, global);
        if flags != 0 {
            let enforced = (flags & 1) != 0;
            let outcome = {
                v8::tc_scope!(let tc, scope);
                let r = invoke_default_policy_raw(tc, global, 1, &body, "Location href");
                if tc.has_caught() {
                    tc.reset();
                    EvalDefaultPolicyResult::Threw
                } else {
                    r
                }
            };
            // Abort if the default policy removed the anchor/iframe element!
            if let Some(el) = connected_el {
                if !is_connected(scope, el) {
                    return;
                }
            }
            match outcome {
                EvalDefaultPolicyResult::Allowed(new_body) => {
                    // W3C Trusted Types §4.2.1 Pre-Navigation Check: re-parse
                    // `"javascript:" + result` as a URL; failure reports a TT
                    // violation and aborts (when enforced) without rethrowing.
                    if url::Url::parse(&format!("javascript:{new_body}")).is_err() {
                        let cs = (!file.is_empty() || line > 0 || col > 0).then_some((
                            file.as_str(),
                            line,
                            col,
                        ));
                        record_tt_violation_with_callsite(
                            scope,
                            global,
                            "Location href",
                            &body,
                            cs,
                        );
                        if enforced {
                            return;
                        }
                    } else {
                        final_body = new_body;
                    }
                }
                EvalDefaultPolicyResult::Threw | EvalDefaultPolicyResult::Rejected => {
                    let cs = (!file.is_empty() || line > 0 || col > 0).then_some((
                        file.as_str(),
                        line,
                        col,
                    ));
                    record_tt_violation_with_callsite(scope, global, "Location href", &body, cs);
                    if enforced {
                        return;
                    }
                }
            }
        }

        if let Some(el) = connected_el {
            if !is_connected(scope, el) {
                return;
            }
        }

        // 2. CSP3 §4.2.2 inline `"navigation"` check (`script-src-elem`, `'unsafe-hashes'`).
        let full_sample = format!("javascript:{final_body}");
        let spv_target = connected_el.filter(|el| is_connected(scope, *el));
        let csp_allowed = if !file.is_empty() || line > 0 || col > 0 {
            let framed = format!("\0{file}\0{line}\0{col}\0{full_sample}");
            let allowed = ops_obj(scope, global)
                .and_then(|ops| {
                    let kv = v8_str(scope, "navigation");
                    let uv = v8_str(scope, "");
                    let sv = v8_str(scope, &framed);
                    call_method(
                        scope,
                        ops,
                        "op_csp_check_element",
                        &[kv.into(), uv.into(), sv.into()],
                    )
                })
                .is_none_or(|v| v.boolean_value(scope));
            flush_csp_violations_with_target(scope, global, spv_target);
            allowed
        } else {
            check_element_csp_target(scope, global, "navigation", "", &full_sample, spv_target)
        };
        if !csp_allowed {
            return;
        }
    }

    // 3. Evaluate decoded script body in target browsing context.
    match target_kind {
        TARGET_BLANK_OPENER => eval_in_blank_popup(scope, global, &final_body, true),
        TARGET_BLANK_NOOPENER => eval_in_blank_popup(scope, global, &final_body, false),
        TARGET_IFRAME => {
            if let Some(iframe_el) = target_obj {
                eval_in_iframe(scope, global, iframe_el, &final_body);
            }
        }
        _ => eval_in_current_window(scope, global, &final_body),
    }
}

unsafe extern "C" fn cb_loc_nav_js_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    if let Some(s) = args.get(0).to_string(scope) {
        let raw = s.to_rust_string_lossy(scope);
        if is_js_url(&raw) {
            let this_obj = args.this();
            if let Some(el) = get_prop(scope, this_obj, "_iframeEl")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                queue_js_nav(scope, global, &raw, TARGET_IFRAME, Some(el), Some(el));
            } else {
                queue_js_nav(scope, global, &raw, TARGET_SELF, None, None);
            }
            return;
        }
    }
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if let Some(res) = orig.call(scope, args.this().into(), &fwd) {
        rv.set(res);
    }
}

fn find_anchor_ancestor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    start: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let mut cur = Some(start);
    for _ in 0..64 {
        let el = cur?;
        let tag = get_prop(scope, el, "tagName")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if tag.eq_ignore_ascii_case("A") || tag.eq_ignore_ascii_case("AREA") {
            let hk = v8_str(scope, "href");
            if call_method(scope, el, "hasAttribute", &[hk.into()])
                .is_some_and(|v| v.boolean_value(scope))
            {
                return Some(el);
            }
        }
        cur = get_prop(scope, el, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    None
}

fn resolve_named_iframe<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let doc =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let sel = v8_str(scope, "iframe[name],frame[name]");
    let list = call_method(scope, doc, "querySelectorAll", &[sel.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let len = get_prop(scope, list, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let nk = v8_str(scope, "name");
    for i in 0..len {
        let Some(f) = list
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let fnm = call_method(scope, f, "getAttribute", &[nk.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if fnm == name {
            return Some(f);
        }
    }
    None
}

unsafe extern "C" fn cb_click_js_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    if let Ok(target_el) = Local::<v8::Object>::try_from(args.get(0)) {
        if let Some(anchor) = find_anchor_ancestor(scope, target_el) {
            let hk = v8_str(scope, "href");
            let href = call_method(scope, anchor, "getAttribute", &[hk.into()])
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if is_js_url(&href) {
                let tk = v8_str(scope, "target");
                let tgt = call_method(scope, anchor, "getAttribute", &[tk.into()])
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let rk = v8_str(scope, "rel");
                let rel = call_method(scope, anchor, "getAttribute", &[rk.into()])
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let tgt_trim = tgt.trim();
                let (tkind, tobj) = if tgt_trim.eq_ignore_ascii_case("_blank") {
                    let has_opener = rel
                        .split_ascii_whitespace()
                        .any(|t| t.eq_ignore_ascii_case("opener"));
                    let kind = if has_opener {
                        TARGET_BLANK_OPENER
                    } else {
                        TARGET_BLANK_NOOPENER
                    };
                    (kind, None)
                } else if !tgt_trim.is_empty()
                    && !tgt_trim.eq_ignore_ascii_case("_self")
                    && !tgt_trim.eq_ignore_ascii_case("_parent")
                    && !tgt_trim.eq_ignore_ascii_case("_top")
                {
                    if let Some(f) = resolve_named_iframe(scope, global, tgt_trim) {
                        (TARGET_IFRAME, Some(f))
                    } else {
                        (TARGET_BLANK_OPENER, None)
                    }
                } else {
                    (TARGET_SELF, None)
                };
                queue_js_nav(scope, global, &href, tkind, tobj, Some(anchor));
                return;
            }
        }
    }
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if let Some(res) = orig.call(scope, args.this().into(), &fwd) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_open_js_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    if args.length() >= 1 && !args.get(0).is_null_or_undefined() {
        if let Some(s) = args.get(0).to_string(scope) {
            let raw = s.to_rust_string_lossy(scope);
            if is_js_url(&raw) {
                let target = if args.length() >= 2 && !args.get(1).is_null_or_undefined() {
                    args.get(1)
                        .to_string(scope)
                        .map(|s| s.to_rust_string_lossy(scope))
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                let features = if args.length() >= 3 && !args.get(2).is_null_or_undefined() {
                    args.get(2)
                        .to_string(scope)
                        .map(|s| s.to_rust_string_lossy(scope))
                        .unwrap_or_default()
                } else {
                    String::new()
                };
                let ttrim = target.trim();
                let noopener = features.to_ascii_lowercase().contains("noopener");
                let (tkind, tobj) = if ttrim.eq_ignore_ascii_case("_self") {
                    (TARGET_SELF, None)
                } else if !ttrim.is_empty() && !ttrim.eq_ignore_ascii_case("_blank") {
                    if let Some(f) = resolve_named_iframe(scope, global, ttrim) {
                        (TARGET_IFRAME, Some(f))
                    } else if noopener {
                        (TARGET_BLANK_NOOPENER, None)
                    } else {
                        (TARGET_BLANK_OPENER, None)
                    }
                } else if noopener {
                    (TARGET_BLANK_NOOPENER, None)
                } else {
                    (TARGET_BLANK_OPENER, None)
                };
                queue_js_nav(scope, global, &raw, tkind, tobj, None);
                if tkind == TARGET_SELF {
                    rv.set(global.into());
                } else {
                    rv.set(v8::null(scope).into());
                }
                return;
            }
        }
    }
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if let Some(res) = orig.call(scope, args.this().into(), &fwd) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_iframe_js_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    if let (Ok(el), Some(s)) = (
        Local::<v8::Object>::try_from(args.get(0)),
        args.get(1).to_string(scope),
    ) {
        let raw = s.to_rust_string_lossy(scope);
        if is_js_url(&raw) {
            let from_loc = args.get(2).boolean_value(scope);
            let pk = v8_str(scope, "diting:pending_js_nav");
            let priv_k = v8::Private::for_api(scope, Some(pk));
            if from_loc
                && el.has_private(scope, priv_k) == Some(true)
                && el
                    .get_private(scope, priv_k)
                    .filter(|v| v.is_string())
                    .is_some_and(|v| v.to_rust_string_lossy(scope) == raw)
            {
                return;
            }
            let rv_s = v8_str(scope, &raw);
            let _ = el.set_private(scope, priv_k, rv_s.into());
            queue_js_nav(scope, global, &raw, TARGET_IFRAME, Some(el), Some(el));
            return;
        }
    }
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if let Some(res) = orig.call(scope, args.this().into(), &fwd) {
        rv.set(res);
    }
}

/// Wrapper around `globalThis.__recordFetchTiming` that forwards iframe/frame
/// response metadata (`Content-Security-Policy-Report-Only`, `Reporting-Endpoints`,
/// `Report-To`, HTTP status) to `op_csp_report_frame_ancestors` so both enforced
/// and report-only `frame-ancestors` violations deliver cookie-less reports.
unsafe extern "C" fn cb_record_timing_fa_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(orig) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };

    let init_s = if args.get(2).is_string() {
        args.get(2).to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    if (init_s == "iframe" || init_s == "frame") && args.get(3).is_object() {
        if let (Ok(parsed), Some(ops)) = (
            Local::<v8::Object>::try_from(args.get(3)),
            ops_obj(scope, global),
        ) {
            let status = get_prop(scope, parsed, "status")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(200);
            let url_s = get_prop(scope, parsed, "final_url")
                .filter(|v| v.is_string())
                .or_else(|| get_prop(scope, parsed, "url").filter(|v| v.is_string()))
                .or_else(|| args.get(1).is_string().then(|| args.get(1)))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let mut csp_ro = String::new();
            let mut rep_ep = String::new();
            let mut rep_to = String::new();
            if let Some(hdrs) = get_prop(scope, parsed, "headers")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(names) = hdrs.get_own_property_names(scope, Default::default()) {
                    for i in 0..names.length() {
                        let Some(k) = names.get_index(scope, i) else {
                            continue;
                        };
                        let ks = k.to_rust_string_lossy(scope).to_ascii_lowercase();
                        let val = hdrs
                            .get(scope, k)
                            .filter(|v| v.is_string())
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        if val.is_empty() {
                            continue;
                        }
                        match ks.as_str() {
                            "content-security-policy-report-only" => {
                                if !csp_ro.is_empty() {
                                    csp_ro.push_str(", ");
                                }
                                csp_ro.push_str(&val);
                            }
                            "reporting-endpoints" => rep_ep = val,
                            "report-to" => rep_to = val,
                            _ => {}
                        }
                    }
                }
            }
            if !url_s.is_empty() && (!csp_ro.is_empty() || !rep_ep.is_empty() || !rep_to.is_empty())
            {
                let page_origin = get_prop(scope, global, "location")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|l| get_prop(scope, l, "origin"))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_else(|| "null".to_string());
                let anc_json = format!(r#"["{}"]"#, page_origin.replace('"', ""));
                let uv = v8_str(scope, &url_s);
                let rv_ro = v8_str(scope, &csp_ro);
                let rv_ep = v8_str(scope, &rep_ep);
                let rv_to = v8_str(scope, &rep_to);
                let st_v = v8::Integer::new_from_unsigned(scope, status);
                let av = v8_str(scope, &anc_json);
                let _ = call_method(
                    scope,
                    ops,
                    "op_csp_report_frame_ancestors",
                    &[
                        uv.into(),
                        rv_ro.into(),
                        rv_ep.into(),
                        rv_to.into(),
                        st_v.into(),
                        av.into(),
                    ],
                );
            }
        }
    }

    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if let Some(res) = orig.call(scope, args.this().into(), &fwd) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_media_src_csp_microtask(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(el) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    if !is_connected(scope, el) {
        return;
    }
    let sk = v8_str(scope, "src");
    let raw = call_method(scope, el, "getAttribute", &[sk.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("javascript:") || low.starts_with("about:") {
        return;
    }
    let base_url = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "baseURI"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && s != "about:blank")
        .or_else(|| {
            get_prop(scope, global, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_default();
    let Ok(resolved_url) = url::Url::parse(trimmed).or_else(|_| {
        url::Url::parse(&base_url)
            .map_err(|_| url::ParseError::RelativeUrlWithoutBase)
            .and_then(|b| b.join(trimmed))
    }) else {
        return;
    };
    if matches!(resolved_url.scheme(), "javascript" | "about") {
        return;
    }
    let resolved = resolved_url.to_string();
    let prev = get_prop(scope, el, "_ditingMediaCspUrl")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope));
    if prev.as_deref() == Some(resolved.as_str()) {
        return;
    }
    let rv_s = v8_str(scope, &resolved);
    let tv = v8::Boolean::new(scope, true);
    set_prop(scope, el, "_ditingMediaCspUrl", rv_s.into());
    set_prop(scope, el, "_ditingRtBooted", tv.into());
    let tag = get_prop(scope, el, "tagName")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if tag.eq_ignore_ascii_case("SOURCE") {
        if let Some(parent) =
            get_prop(scope, el, "parentNode").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let ptag = get_prop(scope, parent, "tagName")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if ptag.eq_ignore_ascii_case("VIDEO") || ptag.eq_ignore_ascii_case("AUDIO") {
                let psk = v8_str(scope, "src");
                let psrc = call_method(scope, parent, "getAttribute", &[psk.into()])
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if psrc.trim().is_empty() {
                    set_prop(scope, parent, "_ditingRtBooted", tv.into());
                }
            }
        }
    }
    let allowed = super::csp_report_d2::check_element_csp(scope, global, "media", &resolved, "");
    if !allowed {
        if let Some(ev_ctor) =
            get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let err_s = v8_str(scope, "error");
            if let Some(ev) = ev_ctor.new_instance(scope, &[err_s.into()]) {
                let _ = call_method(scope, el, "dispatchEvent", &[ev.into()]);
            }
        }
    }
}

pub(crate) fn schedule_media_src_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    let el_l = Local::new(scope, el);
    if let Some(cb) = make_native_fn(scope, cb_media_src_csp_microtask, "", 0, Some(el_l.into())) {
        let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
    }
}

fn wrap_global_fn(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    prop: &str,
    cb: RawCb,
    len: i32,
    dont_enum: bool,
) {
    let Some(orig) = get_prop(scope, global, prop).filter(|v| v.is_function()) else {
        return;
    };
    let eff_len = Local::<v8::Object>::try_from(orig)
        .ok()
        .and_then(|o| get_prop(scope, o, "length"))
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(len);
    let slot = alloc_patch_slot(scope, global, orig);
    if let Some(wrapped) = make_native_fn(scope, cb, prop, eff_len, Some(slot)) {
        let k = v8_str(scope, prop);
        let attrs = if dont_enum {
            PropertyAttribute::DONT_ENUM
        } else {
            PropertyAttribute::NONE
        };
        let _ = global.define_own_property(scope, k.into(), wrapped.into(), attrs);
    }
}

pub(crate) fn install_js_nav(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    wrap_global_fn(
        scope,
        global,
        "__diting_locNav",
        cb_loc_nav_js_wrap,
        3,
        true,
    );
    wrap_global_fn(
        scope,
        global,
        "_postClickActivation",
        cb_click_js_wrap,
        1,
        true,
    );
    wrap_global_fn(scope, global, "open", cb_open_js_wrap, 0, false);
    wrap_global_fn(
        scope,
        global,
        "__diting_loadIframeSrc",
        cb_iframe_js_wrap,
        3,
        true,
    );
    wrap_global_fn(
        scope,
        global,
        "__recordFetchTiming",
        cb_record_timing_fa_wrap,
        5,
        true,
    );
}
