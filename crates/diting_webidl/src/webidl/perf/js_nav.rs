//! Unified `javascript:` URL navigation (`<a/area href>`, `window.location`,
//! `location.{href,assign,replace}`, `window.open`, and `iframe.src`) with
//! W3C Trusted Types Pre-Navigation Check, CSP3 `'unsafe-hashes'` /
//! `script-src-elem` `"navigation"` inline enforcement, disconnect-abort
//! semantics, string-result document replacement, `frame-ancestors` report-only
//! delivery hook, and deferred media `src` CSP checks.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_i32, idx_obj, idx_str_lossy, idx_u32, priv_get_fn, priv_set,
    prop_bool, prop_fn, prop_obj, prop_str, prop_u32, webidl_cb,
};
use v8::{Local, PropertyAttribute};

use crate::webidl::dom::domcore_node::ops_obj;
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{
    alloc_patch_slot, make_native_fn, read_patch_slot, RawCb,
};
use crate::webidl::security::csp_report::{
    check_element_csp_target, flush_csp_violations_with_target,
};
use crate::webidl::security::trusted_types::{
    capture_js_callsite_raw, decode_js_url_body, eval_iframe_csp_action,
    invoke_default_policy_on_factory, invoke_default_policy_raw, queue_iframe_csp_violations,
    record_tt_violation_with_callsite, tt_sink_flags, EvalDefaultPolicyResult,
};
use crate::webidl::worker::worker_core::call_method;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_js_nav_microtask, cb_loc_nav_js_wrap, cb_click_js_wrap, cb_open_js_wrap,
    cb_iframe_js_wrap, cb_record_timing_fa_wrap, cb_media_src_csp_microtask,
    cb_anchor_ping_settled, cb_fire_anchor_ping_js,
);

pub(crate) const TARGET_SELF: i32 = 0;
pub(crate) const TARGET_BLANK_NOOPENER: i32 = 1;
pub(crate) const TARGET_BLANK_OPENER: i32 = 2;
pub(crate) const TARGET_IFRAME: i32 = 3;

pub(crate) fn is_js_url(raw: &str) -> bool {
    let trimmed = raw.trim_start_matches(|c: char| c <= '\u{0020}');
    let mut prefix = [0u8; 11];
    let mut len = 0usize;
    for b in trimmed.bytes() {
        if matches!(b, b'\t' | b'\n' | b'\r') {
            continue;
        }
        prefix[len] = b;
        len += 1;
        if len == 11 {
            break;
        }
    }
    len == 11 && prefix.eq_ignore_ascii_case(b"javascript:")
}

fn is_connected(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    if prop_bool(scope, el, "_isAuxPopup") {
        return !prop_obj(scope, el, "_cdpPopupHandle")
            .is_some_and(|h| prop_bool(scope, h, "closed"));
    }
    prop_bool(scope, el, "isConnected")
        || crate::webidl::html::htmlelem_form_iframe::in_iframe_doc(scope, el)
}

pub(crate) fn queue_js_nav(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw_url: &str,
    target_kind: i32,
    target_obj: Option<Local<'_, v8::Object>>,
    connected_el: Option<Local<'_, v8::Object>>,
) {
    let (file, line, col) = capture_js_callsite_raw(scope);
    let inc_win: Local<v8::Value> =
        crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global)
            .filter(|w| !w.strict_equals(global.into()))
            .map(Into::into)
            .unwrap_or_else(|| v8::null(scope).into());
    let nav_seq = if target_kind == TARGET_IFRAME {
        target_obj
            .map(|el| crate::webidl::html::html_form_submit::next_planned_nav_seq(scope, el))
            .unwrap_or(0)
    } else {
        0
    };
    let payload = v8::Array::new(scope, 9);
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
    let nsv = v8::Integer::new_from_unsigned(scope, nav_seq);
    payload.set_index(scope, 0, tk.into());
    payload.set_index(scope, 1, rv.into());
    payload.set_index(scope, 2, to);
    payload.set_index(scope, 3, ce);
    payload.set_index(scope, 4, fv.into());
    payload.set_index(scope, 5, lv.into());
    payload.set_index(scope, 6, cv.into());
    payload.set_index(scope, 7, inc_win);
    payload.set_index(scope, 8, nsv.into());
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

pub(crate) fn schedule_js_url_nav_iframe(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    raw_url: &str,
) {
    queue_js_nav(scope, global, raw_url, TARGET_IFRAME, Some(el), Some(el));
}

fn stamp_inherited_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target_obj: Local<'_, v8::Object>,
) {
    if let Some(ser) = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_csp_get_serialized", &[]))
        .and_then(as_obj)
        .and_then(|obj| get_prop(scope, obj, "csp"))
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
    let nav_seq_before =
        crate::webidl::core::v8_util::priv_get_i32(scope, global, b"diting#g:nav_seq").unwrap_or(0);
    let str_res = {
        v8::tc_scope!(let tc, scope);
        let src_s = v8_str(tc, code);
        let compiled = v8::Script::compile(tc, src_s, None);
        let res = compiled.and_then(|sc| sc.run(tc));
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
            None
        } else {
            res.filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(tc))
        }
    };
    let nav_seq_after =
        crate::webidl::core::v8_util::priv_get_i32(scope, global, b"diting#g:nav_seq").unwrap_or(0);
    if nav_seq_after != nav_seq_before {
        return;
    }
    if let Some(html) = str_res {
        if let Some(doc) = prop_obj(scope, global, "document") {
            crate::webidl::dom::webmcp_api::on_iframe_doc_replaced(scope, global, doc);
            crate::webidl::security::trusted_types::with_skip_attr_tt_check(|| {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, doc, "open", &[]);
                let hv = v8_str(tc, &html);
                let _ = call_method(tc, doc, "write", &[hv.into()]);
                let _ = call_method(tc, doc, "close", &[]);
                crate::webidl::core::v8_util::tc_reset_safe!(tc);
            });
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
    let pctx = crate::webidl::core::v8_util::new_bare_child_context(scope, main_ctx);
    let pctx_g = v8::Global::new(scope, pctx);
    let global_g = v8::Global::new(scope, global);
    let console_g = get_prop(scope, global, "console").map(|v| v8::Global::new(scope, v));
    let csp_ser = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_csp_get_serialized", &[]))
        .and_then(as_obj);
    let csp_str = csp_ser
        .and_then(|obj| get_prop(scope, obj, "csp"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let csp_ro_str = csp_ser
        .and_then(|obj| get_prop(scope, obj, "cspRo"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let rep_ep = csp_ser
        .and_then(|obj| get_prop(scope, obj, "ep"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let rep_to = csp_ser
        .and_then(|obj| get_prop(scope, obj, "rt"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let inherited_csp_g = (!csp_str.is_empty())
        .then(|| v8_str(scope, &csp_str))
        .map(|v| v8::Global::new(scope, Local::<v8::Value>::from(v)));
    let creator_href = prop_obj(scope, global, "location")
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "about:blank".to_string());
    if !csp_str.is_empty() || !csp_ro_str.is_empty() {
        // Attach the creator's CSP & Trusted Types codegen gate via the
        // non-scriptable `diting#swCspMeta` Private slot on the popup global
        // BEFORE executing `javascript:` code so nested `eval`/`Function`/Wasm
        // inside `window.open("javascript:...", "_blank")` cannot bypass CSP/TT.
        let pg_outer = pctx.global(scope);
        crate::webidl::worker::worker_csp_hooks::install_inherited_popup_csp_meta(
            scope,
            global,
            pg_outer,
            &csp_str,
            &csp_ro_str,
            &rep_ep,
            &rep_to,
            &creator_href,
        );
    }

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
    crate::webidl::core::v8_util::tc_reset_safe!(tc);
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
    let is_aux = prop_bool(scope, iframe_el, "_isAuxPopup");
    if !is_aux && !is_connected(scope, iframe_el) {
        return;
    }
    let cwin = prop_obj(scope, iframe_el, "_iframeWin")
        .or_else(|| prop_obj(scope, iframe_el, "contentWindow"));
    let cdoc = prop_obj(scope, iframe_el, "_iframeDoc")
        .or_else(|| prop_obj(scope, iframe_el, "contentDocument"));
    // Preserve the target document's own Policy Container when already set
    // (HTML §7.4.2 / CSP3: evaluating a `javascript:` URL keeps the target's
    // own CSP across string-result document replacement). Only seed inherited
    // CSP if the target has none yet.
    let existing_csp = cdoc
        .and_then(|d| prop_obj(scope, d, "__diting_iframeCsp"))
        .or_else(|| cwin.and_then(|w| prop_obj(scope, w, "__diting_iframeCsp")));
    if existing_csp.is_none() {
        if let Some(d) = cdoc {
            stamp_inherited_csp(scope, global, d);
        }
        if let Some(cw) = cwin {
            stamp_inherited_csp(scope, global, cw);
        }
        crate::webidl::security::csp_report::init_iframe_csp_for_el(scope, global, iframe_el);
    }
    let preserved_csp = prop_obj(scope, iframe_el, "_iframeDoc")
        .and_then(|d| prop_obj(scope, d, "__diting_iframeCsp"))
        .or(existing_csp);
    let str_res = if let Some(cw) = cwin {
        v8::tc_scope!(let tc, scope);
        let res = crate::webidl::iframe::iframe_proxy::exec_script_in_iframe_window(
            tc, global, cw, code, None,
        );
        if tc.has_caught() {
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
            None
        } else {
            res.filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(tc))
        }
    } else {
        None
    };
    if let Some(html) = str_res {
        if let Some(d) = prop_obj(scope, iframe_el, "_iframeDoc")
            .or_else(|| prop_obj(scope, iframe_el, "contentDocument"))
        {
            crate::webidl::dom::webmcp_api::on_iframe_doc_replaced(scope, global, d);
            if preserved_csp.is_none() {
                stamp_inherited_csp(scope, global, d);
            }
            v8::tc_scope!(let tc, scope);
            crate::webidl::security::trusted_types::with_skip_attr_tt_check(|| {
                let _ = call_method(tc, d, "open", &[]);
                if let Some(pc) = preserved_csp {
                    set_prop(tc, d, "__diting_iframeCsp", pc.into());
                    if let Some(cw) = cwin {
                        set_prop(tc, cw, "__diting_iframeCsp", pc.into());
                    }
                }
                let hv = v8_str(tc, &html);
                let _ = call_method(tc, d, "write", &[hv.into()]);
                let _ = call_method(tc, d, "close", &[]);
            });
            crate::webidl::core::v8_util::tc_reset_safe!(tc);
            if let Some(pc) = preserved_csp {
                set_prop(tc, d, "__diting_iframeCsp", pc.into());
            } else {
                stamp_inherited_csp(tc, global, d);
            }
        }
    }
    if let Some(cw) = cwin {
        if let Some(pc) = preserved_csp {
            set_prop(scope, cw, "__diting_iframeCsp", pc.into());
        } else {
            stamp_inherited_csp(scope, global, cw);
        }
    }
    if !is_aux && is_connected(scope, iframe_el) {
        if let Some(ev_ctor) = prop_fn(scope, global, "Event") {
            let lv = v8_str(scope, "load");
            if let Some(ev) = ev_ctor.new_instance(scope, &[lv.into()]) {
                let _ = call_method(scope, iframe_el, "dispatchEvent", &[ev.into()]);
            }
        }
    }
}

webidl_cb!(fn cb_js_nav_microtask(scope, global, args) -> Option<()> {
    let payload = as_arr(args.data())?;
    let target_kind = idx_i32(scope, payload, 0).unwrap_or(TARGET_SELF);
    let raw_url = idx_str_lossy(scope, payload, 1).unwrap_or_default();
    let target_obj = idx_obj(scope, payload, 2);
    let connected_el = idx_obj(scope, payload, 3);
    let file = idx_str_lossy(scope, payload, 4).unwrap_or_default();
    let line = idx_u32(scope, payload, 5).unwrap_or(0);
    let col = idx_u32(scope, payload, 6).unwrap_or(0);
    let inc_win = idx_obj(scope, payload, 7);
    let expected_nav_seq = idx_u32(scope, payload, 8).unwrap_or(0);

    if target_kind == TARGET_IFRAME {
        if let Some(el) = target_obj {
            let pk = v8_str(scope, "diting:pending_js_nav");
            let priv_k = v8::Private::for_api(scope, Some(pk));
            let _ = el.delete_private(scope, priv_k);
            let cur_seq = crate::webidl::core::v8_util::prop_u32(
                scope,
                el,
                "__diting_planned_nav_seq",
            )
            .unwrap_or(0);
            if cur_seq != expected_nav_seq {
                return None;
            }
        }
    }
    if let Some(el) = connected_el {
        if !is_connected(scope, el) {
            return None;
        }
    }
    let trimmed = raw_url.trim_start_matches(|c: char| c <= '\u{0020}');
    let body = decode_js_url_body(trimmed)?;

    let inc_iframe_csp = inc_win.and_then(|w| {
        prop_obj(scope, w, "__diting_iframeCsp").map(|csp| {
            let doc = prop_obj(scope, w, "document").unwrap_or(w);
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
                let win_tt = prop_obj(tc, inc_w, "trustedTypes");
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
                    return None;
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
                            return None;
                        }
                    } else {
                        final_body = new_body;
                    }
                }
                EvalDefaultPolicyResult::Threw | EvalDefaultPolicyResult::Rejected => {
                    record_iframe_tt(scope);
                    if tt_enforced {
                        return None;
                    }
                }
            }
        }
        if let Some(el) = connected_el {
            if !is_connected(scope, el) {
                return None;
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
            if prop_bool(scope, nav_res, "blocked") {
                return None;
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
                    return None;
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
                            return None;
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
                        return None;
                    }
                }
            }
        }

        if let Some(el) = connected_el {
            if !is_connected(scope, el) {
                return None;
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
            return None;
        }
    }

    // 2b. Target browsing context's own CSP `"navigation"` check when the
    // initiator differs from the target (e.g., parent navigating child iframe
    // or opened popup to a `javascript:` URL).
    if target_kind == TARGET_IFRAME {
        if let Some(el) = target_obj {
            let tgt_doc = prop_obj(scope, el, "_iframeDoc");
            let tgt_win = prop_obj(scope, el, "_iframeWin");
            let same_as_initiator = inc_win
                .zip(tgt_win)
                .is_some_and(|(iw, tw)| iw.strict_equals(tw.into()));
            if !same_as_initiator {
                if let Some(tgt_csp) = tgt_doc
                    .and_then(|d| prop_obj(scope, d, "__diting_iframeCsp"))
                    .or_else(|| tgt_win.and_then(|w| prop_obj(scope, w, "__diting_iframeCsp")))
                {
                    let doc_obj = tgt_doc.or(tgt_win).unwrap_or(el);
                    let win_obj = tgt_win.unwrap_or(doc_obj);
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
                    if let Some(nav_res) = eval_iframe_csp_action(
                        scope, global, tgt_csp, doc_obj, win_obj, doc_obj, nav_opts,
                    ) {
                        queue_iframe_csp_violations(
                            scope, global, doc_obj, win_obj, doc_obj, nav_res,
                        );
                        if prop_bool(scope, nav_res, "blocked") {
                            return None;
                        }
                    }
                }
            }
        }
    }

    // 3. Evaluate decoded script body in target browsing context.
    match target_kind {
        TARGET_BLANK_OPENER => {
            if let Some(aux_el) = target_obj {
                eval_in_iframe(scope, global, aux_el, &final_body);
            } else {
                eval_in_blank_popup(scope, global, &final_body, true);
            }
        }
        TARGET_BLANK_NOOPENER => eval_in_blank_popup(scope, global, &final_body, false),
        TARGET_IFRAME => {
            if let Some(iframe_el) = target_obj {
                eval_in_iframe(scope, global, iframe_el, &final_body);
            }
        }
        _ => eval_in_current_window(scope, global, &final_body),
    }
});

webidl_cb!(fn cb_loc_nav_js_wrap(scope, global, args, mut rv) -> Option<()> {
    let orig = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    if let Some(s) = args.get(0).to_string(scope) {
        let raw = s.to_rust_string_lossy(scope);
        if is_js_url(&raw) {
            let this_obj = args.this();
            if let Some(el) = prop_obj(scope, this_obj, "_iframeEl") {
                queue_js_nav(scope, global, &raw, TARGET_IFRAME, Some(el), Some(el));
            } else {
                queue_js_nav(scope, global, &raw, TARGET_SELF, None, None);
            }
            return None;
        }
    }
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    rv_opt(&mut rv, orig.call(scope, args.this().into(), &fwd));
});

fn find_anchor_ancestor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    start: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let mut cur = Some(start);
    for _ in 0..64 {
        let el = cur?;
        let tag = prop_str(scope, el, "tagName").unwrap_or_default();
        if tag.eq_ignore_ascii_case("A") || tag.eq_ignore_ascii_case("AREA") {
            let hk = v8_str(scope, "href");
            if call_method(scope, el, "hasAttribute", &[hk.into()])
                .is_some_and(|v| v.boolean_value(scope))
            {
                return Some(el);
            }
        }
        cur = prop_obj(scope, el, "parentNode");
    }
    None
}

fn resolve_named_iframe<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let doc = prop_obj(scope, global, "document")?;
    let sel = v8_str(scope, "iframe[name],frame[name]");
    let list = call_method(scope, doc, "querySelectorAll", &[sel.into()]).and_then(as_obj)?;
    let len = prop_u32(scope, list, "length").unwrap_or(0);
    let nk = v8_str(scope, "name");
    for i in 0..len {
        let Some(f) = idx_obj(scope, list, i) else {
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
    if let Some(np_map) =
        crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:namedPopups")
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let nk = v8_str(scope, name);
        if let Some(np) = np_map.get(scope, nk.into()).and_then(as_obj) {
            if !prop_bool(scope, np, "closed") {
                if let Some(aux) = prop_obj(scope, np, "_ditingAuxEl") {
                    return Some(aux);
                }
                if let Some(aux) =
                    crate::webidl::iframe::iframe_proxy::unwrap_window_proxy_el(scope, global, np)
                {
                    return Some(aux);
                }
            }
        }
    }
    None
}

webidl_cb!(fn cb_click_js_wrap(scope, global, args, mut rv) -> Option<()> {
    let orig = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    if let Some(target_el) = as_obj(args.get(0)) {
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
                    if prop_str(scope, global, "name").as_deref() == Some(tgt_trim) {
                        (TARGET_SELF, None)
                    } else if let Some(f) = resolve_named_iframe(scope, global, tgt_trim) {
                        (TARGET_IFRAME, Some(f))
                    } else {
                        (TARGET_BLANK_OPENER, None)
                    }
                } else {
                    (TARGET_SELF, None)
                };
                queue_js_nav(scope, global, &href, tkind, tobj, Some(anchor));
                return None;
            }
            fire_anchor_ping(scope, global, anchor);
        }
    }
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    rv_opt(&mut rv, orig.call(scope, args.this().into(), &fwd));
});

// ctx = [0: t0, 1: abs_url, 2: anchor]
webidl_cb!(fn cb_anchor_ping_settled(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let t0 = ctx
        .get_index(scope, 0)
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let abs = idx_str_lossy(scope, ctx, 1).unwrap_or_default();
    let anchor = idx_obj(scope, ctx, 2);
    let parsed_opt = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0));
    let opts = v8::Object::new(scope);
    if let Some(el) = anchor {
        let (tp, po, ph) = crate::webidl::perf::perf_rt::owner_rt_context(scope, global, el);
        crate::webidl::perf::perf_rt::apply_owner_rt_opts(scope, opts, tp, &po, &ph);
    }
    let uv = v8_str(scope, &abs);
    let iv = v8_str(scope, "ping");
    let pv: Local<v8::Value> = parsed_opt
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    v8::tc_scope!(let tc, scope);
    let _ = call_global(
        tc,
        global,
        "__recordFetchTiming",
        &[t0, uv.into(), iv.into(), pv, opts.into()],
    );
    if tc.has_caught() {
        tc.reset();
    }
});

/// HTML §4.6.4 hyperlink auditing (`<a ping="...">` / `<area ping="...">`):
/// sends `POST` `Content-Type: text/ping` (`PING`) and records `initiatorType: "ping"`.
fn fire_anchor_ping(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    anchor: Local<'_, v8::Object>,
) {
    let pk = v8_str(scope, "ping");
    let raw_ping = call_method(scope, anchor, "getAttribute", &[pk.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if raw_ping.trim().is_empty() {
        return;
    }
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let (owner_perf, page_origin, page_href) =
        crate::webidl::perf::perf_rt::owner_rt_context(scope, global, anchor);
    let base_href = get_prop(scope, anchor, "baseURI")
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| s.contains("://"))
        .unwrap_or_else(|| page_href.clone());
    let Ok(base_url) = url::Url::parse(&base_href) else {
        return;
    };
    let hk = v8_str(scope, "href");
    let raw_href = call_method(scope, anchor, "getAttribute", &[hk.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let ping_to = base_url
        .join(raw_href.trim())
        .map(|u| u.to_string())
        .unwrap_or(raw_href);
    let rk = v8_str(scope, "rel");
    let has_noreferrer = call_method(scope, anchor, "getAttribute", &[rk.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .is_some_and(|r| {
            r.split_ascii_whitespace()
                .any(|t| t.eq_ignore_ascii_case("noreferrer"))
        });
    let t0 = owner_perf
        .or_else(|| prop_obj(scope, global, "performance"))
        .and_then(|p| call_method(scope, p, "now", &[]))
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    for tok in raw_ping.split_ascii_whitespace().take(16) {
        let Ok(target) = base_url.join(tok) else {
            continue;
        };
        if !matches!(target.scheme(), "http" | "https") {
            continue;
        }
        let same_orig =
            !page_origin.is_empty() && target.origin().ascii_serialization() == page_origin;
        let hdrs_o = v8::Object::new(scope);
        crate::webidl::core::v8_util::set_prop_str(scope, hdrs_o, "Content-Type", "text/ping");
        crate::webidl::core::v8_util::set_prop_str(scope, hdrs_o, "Ping-To", &ping_to);
        let downgrade = base_url.scheme() == "https" && target.scheme() == "http";
        if !has_noreferrer && !downgrade && same_orig && !page_href.is_empty() {
            crate::webidl::core::v8_util::set_prop_str(scope, hdrs_o, "Ping-From", &page_href);
        }
        let hdr_v =
            v8::json::stringify(scope, hdrs_o.into()).unwrap_or_else(|| v8_str(scope, "{}"));
        let abs_s = target.to_string();
        let abs_v = v8_str(scope, &abs_s);
        let post_v = v8_str(scope, "POST");
        let body_v = v8_str(scope, "PING");
        let po_v = v8_str(scope, &page_origin);
        let mode_v = v8_str(scope, "no-cors");
        let cred_v = v8_str(scope, if same_orig { "same-origin" } else { "omit" });
        let ref_v = v8_str(
            scope,
            if has_noreferrer {
                "\0no-referrer"
            } else {
                "\0about:client"
            },
        );
        v8::tc_scope!(let tc, scope);
        if let Some(prom) = call_method(
            tc,
            ops,
            "op_fetch_url",
            &[
                abs_v.into(),
                post_v.into(),
                hdr_v.into(),
                body_v.into(),
                po_v.into(),
                mode_v.into(),
                cred_v.into(),
                ref_v.into(),
            ],
        )
        .and_then(as_obj)
        {
            let ctx = v8::Array::new(tc, 3);
            ctx.set_index(tc, 0, t0);
            ctx.set_index(tc, 1, abs_v.into());
            ctx.set_index(tc, 2, anchor.into());
            if let Some(cb) = make_native_fn(tc, cb_anchor_ping_settled, "", 1, Some(ctx.into())) {
                let _ = call_method(tc, prom, "then", &[cb.into(), cb.into()]);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
}

webidl_cb!(fn cb_fire_anchor_ping_js(scope, global, args) -> Option<()> {
    let el = as_obj(args.get(0))?;
    fire_anchor_ping(scope, global, el);
});

webidl_cb!(fn cb_open_js_wrap(scope, global, args, mut rv) -> Option<()> {
    let orig = read_patch_slot(scope, args.data()).and_then(as_fn)?;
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
                    if prop_str(scope, global, "name").as_deref() == Some(ttrim) {
                        (TARGET_SELF, None)
                    } else if let Some(f) = resolve_named_iframe(scope, global, ttrim) {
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
                let (eff_tobj, aux_ret) = if tkind == TARGET_BLANK_OPENER && tobj.is_none() {
                    let pname = if ttrim.eq_ignore_ascii_case("_blank") {
                        ""
                    } else {
                        ttrim
                    };
                    if let Some((aux_el, aux_proxy)) = super::perf_popup::create_aux_popup_window(
                        scope, global, pname, true, None, None, None,
                    ) {
                        (Some(aux_el), Some(aux_proxy))
                    } else {
                        (None, None)
                    }
                } else {
                    (tobj, None)
                };
                queue_js_nav(scope, global, &raw, tkind, eff_tobj, None);
                if tkind == TARGET_SELF {
                    rv.set(global.into());
                } else if let Some(proxy) = aux_ret {
                    rv.set(proxy.into());
                } else {
                    rv.set_null();
                }
                return None;
            }
        }
    }
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    rv_opt(&mut rv, orig.call(scope, args.this().into(), &fwd));
});

webidl_cb!(fn cb_iframe_js_wrap(scope, global, args, mut rv) -> Option<()> {
    let orig = read_patch_slot(scope, args.data()).and_then(as_fn)?;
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
                return None;
            }
            let rv_s = v8_str(scope, &raw);
            let _ = el.set_private(scope, priv_k, rv_s.into());
            queue_js_nav(scope, global, &raw, TARGET_IFRAME, Some(el), Some(el));
            return None;
        }
    }
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    rv_opt(&mut rv, orig.call(scope, args.this().into(), &fwd));
});

webidl_cb!(
    /// Wrapper around `globalThis.__recordFetchTiming` that forwards iframe/frame
    /// response metadata (`Content-Security-Policy-Report-Only`, `Reporting-Endpoints`,
    /// `Report-To`, HTTP status) to `op_csp_report_frame_ancestors` so both enforced
    /// and report-only `frame-ancestors` violations deliver cookie-less reports.
    fn cb_record_timing_fa_wrap(scope, global, args, mut rv) {
        let Some(orig) = read_patch_slot(scope, args.data()).and_then(as_fn) else {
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
                let status = prop_u32(scope, parsed, "status").unwrap_or(200);
                let url_s = get_prop(scope, parsed, "final_url")
                    .filter(|v| v.is_string())
                    .or_else(|| get_prop(scope, parsed, "url").filter(|v| v.is_string()))
                    .or_else(|| args.get(1).is_string().then(|| args.get(1)))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let mut csp_ro = String::new();
                let mut rep_ep = String::new();
                let mut rep_to = String::new();
                if let Some(hdrs) = prop_obj(scope, parsed, "headers") {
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
                    let page_origin = prop_obj(scope, global, "location")
                        .and_then(|l| get_prop(scope, l, "origin"))
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_else(|| "null".to_string());
                    let anc_arr = v8::Array::new(scope, 1);
                    let po_v = v8_str(scope, &page_origin);
                    anc_arr.set_index(scope, 0, po_v.into());
                    let uv = v8_str(scope, &url_s);
                    let rv_ro = v8_str(scope, &csp_ro);
                    let rv_ep = v8_str(scope, &rep_ep);
                    let rv_to = v8_str(scope, &rep_to);
                    let st_v = v8::Integer::new_from_unsigned(scope, status);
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
                            anc_arr.into(),
                        ],
                    );
                }
            }
        }

        let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
        rv_opt(&mut rv, orig.call(scope, args.this().into(), &fwd));
    }
);

webidl_cb!(fn cb_media_src_csp_microtask(scope, global, args) -> Option<()> {
    let el = as_obj(args.data())?;
    if !is_connected(scope, el) {
        return None;
    }
    let sk = v8_str(scope, "src");
    let raw = call_method(scope, el, "getAttribute", &[sk.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("javascript:") || low.starts_with("about:") {
        return None;
    }
    let base_url = prop_obj(scope, global, "document")
        .and_then(|d| get_prop(scope, d, "baseURI"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && s != "about:blank")
        .or_else(|| {
            prop_obj(scope, global, "location")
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
        return None;
    };
    if matches!(resolved_url.scheme(), "javascript" | "about") {
        return None;
    }
    let resolved = resolved_url.to_string();
    let prev = prop_str(scope, el, "_ditingMediaCspUrl");
    if prev.as_deref() == Some(resolved.as_str()) {
        return None;
    }
    let rv_s = v8_str(scope, &resolved);
    let tv = v8::Boolean::new(scope, true);
    set_prop(scope, el, "_ditingMediaCspUrl", rv_s.into());
    set_prop(scope, el, "_ditingRtBooted", tv.into());
    let tag = prop_str(scope, el, "tagName").unwrap_or_default();
    if tag.eq_ignore_ascii_case("SOURCE") {
        if let Some(parent) = prop_obj(scope, el, "parentNode") {
            let ptag = prop_str(scope, parent, "tagName").unwrap_or_default();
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
    let allowed = crate::webidl::security::csp_report::check_element_csp(scope, global, "media", &resolved, "");
    if !allowed {
        if let Some(ev_ctor) = prop_fn(scope, global, "Event") {
            let err_s = v8_str(scope, "error");
            if let Some(ev) = ev_ctor.new_instance(scope, &[err_s.into()]) {
                let _ = call_method(scope, el, "dispatchEvent", &[ev.into()]);
            }
        }
    }
});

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
    let eff_len = as_obj(orig)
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
    if let Some(orig) = priv_get_fn(scope, global, b"diting#g:locNav") {
        let eff_len = get_prop(scope, orig.into(), "length")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(3);
        let slot = alloc_patch_slot(scope, global, orig.into());
        if let Some(wrapped) =
            make_native_fn(scope, cb_loc_nav_js_wrap, "locNav", eff_len, Some(slot))
        {
            priv_set(scope, global, b"diting#g:locNav", wrapped.into());
        }
    }
    wrap_global_fn(
        scope,
        global,
        "_postClickActivation",
        cb_click_js_wrap,
        1,
        true,
    );
    wrap_global_fn(scope, global, "open", cb_open_js_wrap, 0, false);
    if let Some(orig) = priv_get_fn(scope, global, b"diting#g:loadIframeSrc") {
        let eff_len = get_prop(scope, orig.into(), "length")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(3);
        let slot = alloc_patch_slot(scope, global, orig.into());
        if let Some(wrapped) = make_native_fn(
            scope,
            cb_iframe_js_wrap,
            "_loadIframeSrc",
            eff_len,
            Some(slot),
        ) {
            priv_set(scope, global, b"diting#g:loadIframeSrc", wrapped.into());
        }
    }
    wrap_global_fn(
        scope,
        global,
        "__recordFetchTiming",
        cb_record_timing_fa_wrap,
        5,
        true,
    );
    if let Some(f) = make_native_fn(scope, cb_fire_anchor_ping_js, "__ditingFirePing", 1, None) {
        let k = v8_str(scope, "__ditingFirePing");
        let _ = global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
    }
}
