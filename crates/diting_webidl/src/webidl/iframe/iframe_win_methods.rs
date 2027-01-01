//! `_IframeWindow` prototype method dispatcher split out of [`super::iframe_win`].

use super::iframe_proxy::is_iframe_win_live;
use super::iframe_win::{cb_post_msg_microtask, dispatch_win_unload_events, wrap_iframe_timer_cb};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_obj, prop_bool, prop_fn, prop_obj, set_prop_bool, tc_reset_safe, webidl_cb,
};
use crate::webidl::core::value_families::call_method;
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use v8::{Local, PropertyAttribute};

// _IframeWindow prototype methods:
// 0: postMessage, 1: setTimeout, 2: clearTimeout, 3: setInterval, 4: clearInterval,
// 5: requestAnimationFrame, 6: getComputedStyle, 7: matchMedia, 8: getSelection,
// 9: fetch, 10: close, 11: focus/blur, 12/13: scrollTo/scrollBy, 14/15: resizeTo/resizeBy,
// 17: open
webidl_cb!(pub(super) fn cb_iframe_win_method(scope, global, args, mut rv) {
    let raw_this = args.this();
    let this = if raw_this.strict_equals(global.into()) {
        super::iframe_nav::active_incumbent_window(scope, global).unwrap_or(raw_this)
    } else {
        super::iframe_context::unwrap_iframe_win(scope, raw_this)
    };
    let op = args.data().int32_value(scope).unwrap_or(-1);

    match op {
        0 => {
            // postMessage(data, targetOriginOrOptions, transfer)
            let rethrow_realm_exc = |scope: &mut v8::PinScope<'_, '_>, err: Local<v8::Value>| {
                if let Some(eo) = as_obj(err) {
                    let is_dom_ex = prop_obj(scope, global, "DOMException")
                        .is_some_and(|c| err.instance_of(scope, c).unwrap_or(false));
                    if is_dom_ex
                        && let Some(child_ctor) = prop_fn(scope, this, "DOMException") {
                            let msg = get_prop(scope, eo, "message")
                                .unwrap_or_else(|| v8_str(scope, "").into());
                            let nm = get_prop(scope, eo, "name")
                                .unwrap_or_else(|| v8_str(scope, "Error").into());
                            if let Some(wrapped) = child_ctor.new_instance(scope, &[msg, nm]) {
                                scope.throw_exception(wrapped.into());
                                return;
                            }
                        }
                }
                scope.throw_exception(err);
            };
            let data = args.get(0);
            let opt_or_origin = args.get(1);
            let Some(t_str) = super::iframe_nav::parse_target_origin_arg(scope, opt_or_origin)
            else {
                return;
            };
            let transfer_arg = if args.length() >= 3 && !args.get(2).is_undefined() {
                args.get(2)
            } else if opt_or_origin.is_object() && !opt_or_origin.is_null() {
                match as_obj(opt_or_origin).and_then(|o| get_prop(scope, o, "transfer")) {
                    Some(v) => v,
                    None => return,
                }
            } else {
                v8::undefined(scope).into()
            };
            if !transfer_arg.is_undefined() {
                let iter_sym = v8::Symbol::get_iterator(scope);
                let is_iterable = as_obj(transfer_arg)
                    .and_then(|o| o.get(scope, iter_sym.into()))
                    .is_some_and(|m| m.is_function());
                if !is_iterable {
                    crate::webidl::core::convert::throw_type_error(
                        scope,
                        "Failed to execute 'postMessage' on 'Window': The provided value cannot be converted to a sequence.",
                    );
                    return;
                }
            }
            let req_origin_opt = if t_str != "*" && t_str != "/" {
                match url::Url::parse(&t_str) {
                    Ok(u) => Some(u.origin().ascii_serialization()),
                    Err(_) => {
                        let msg = format!(
                            "Failed to execute 'postMessage' on 'DOMWindow': Invalid target origin '{t_str}' in a call to 'postMessage'."
                        );
                        let exc = crate::webidl::core::convert::new_dom_exception(
                            scope,
                            &msg,
                            "SyntaxError",
                        );
                        rethrow_realm_exc(scope, exc);
                        return;
                    }
                }
            } else {
                None
            };
            let (clone_res, clone_err) = {
                v8::tc_scope!(let tc, scope);
                let tx_opt = (!transfer_arg.is_undefined()).then_some(transfer_arg);
                let out = crate::worker_wire::clone_in_realm_with_options(
                    tc,
                    global,
                    data,
                    tx_opt,
                    true,
                    Some(this),
                );
                if tc.has_caught() {
                    if tc.has_terminated() || tc.is_execution_terminating() {
                        (None, None)
                    } else {
                        let caught = tc.exception();
                        tc.reset();
                        (None, caught)
                    }
                } else {
                    (out, None)
                }
            };
            if let Some(ex) = clone_err {
                rethrow_realm_exc(scope, ex);
                return;
            }
            let Some((cloned_data, ports_arr, has_wasm)) = clone_res else {
                return;
            };
            if !is_iframe_win_live(scope, this) {
                return;
            }
            let sender_win = super::iframe_nav::active_incumbent_window(scope, global);
            let sender_origin =
                super::iframe_nav::window_origin(scope, global, sender_win, "null");
            let target_origin = super::iframe_nav::window_origin(scope, global, Some(this), "");
            if t_str != "*" {
                if t_str == "/" {
                    if target_origin.is_empty()
                        || target_origin == "null"
                        || sender_origin == "null"
                        || target_origin != sender_origin
                    {
                        return;
                    }
                } else if let Some(req_origin) = req_origin_opt
                    && (req_origin.is_empty()
                        || req_origin == "null"
                        || target_origin == "null"
                        || req_origin != target_origin)
                    {
                        return;
                    }
            }
            let wasm_blocked = has_wasm
                && !crate::webidl::security::csp_report::check_iframe_wasm_eval_csp(
                    scope, global, this,
                );
            if let Some(me_ctor) = prop_fn(scope, global, "MessageEvent") {
                let init = v8::Object::new(scope);
                let os = v8_str(scope, &sender_origin);
                let src_proxy = super::iframe_nav::window_proxy_for_receiver(
                    scope,
                    global,
                    sender_win,
                    Some(this),
                );
                let ev_type = if wasm_blocked {
                    let nl = v8::null(scope);
                    set_prop(scope, init, "data", nl.into());
                    "messageerror"
                } else {
                    if cloned_data.is_undefined() {
                        set_prop_bool(scope, init, "__rawUndefinedData", true);
                    }
                    set_prop(scope, init, "data", cloned_data);
                    "message"
                };
                set_prop(scope, init, "origin", os.into());
                set_prop(scope, init, "source", src_proxy);
                set_prop(scope, init, "ports", ports_arr.into());
                let mt = v8_str(scope, ev_type);
                if let Some(ev) = me_ctor.new_instance(scope, &[mt.into(), init.into()]) {
                    if let Some(st) = crate::native::event::state_of(scope, ev) {
                        let tv = v8::Boolean::new(scope, true);
                        st.set_index(scope, crate::native::event::S_TRUSTED, tv.into());
                    }
                    let task_cfg = v8::Array::new(scope, 3);
                    let z = v8::Integer::new(scope, 0);
                    task_cfg.set_index(scope, 0, z.into());
                    task_cfg.set_index(scope, 1, this.into());
                    task_cfg.set_index(scope, 2, ev.into());
                    if let Some(cb) =
                        make_native_fn(scope, cb_post_msg_microtask, "", 0, Some(task_cfg.into()))
                    {
                        if get_prop(scope, global, "_runAsMacrotask")
                            .is_some_and(|v| v.is_function())
                        {
                            let _ = call_global(scope, global, "_runAsMacrotask", &[cb.into()]);
                        } else if let Some(res_p) = v8::PromiseResolver::new(scope) {
                            let p = res_p.get_promise(scope);
                            let u = v8::undefined(scope);
                            let _ = res_p.resolve(scope, u.into());
                            let _ = p.then(scope, cb);
                        }
                    }
                }
            }
        }
        1 | 3 => {
            let is_iv = op == 3;
            let fn_name = if is_iv { "setInterval" } else { "setTimeout" };
            let target_win = super::iframe_context::unwrap_iframe_win(scope, this);
            if target_win.strict_equals(global.into())
                || super::iframe_nav::frame_el_of_win(scope, target_win).is_none()
            {
                let argc = args.length().max(0) as usize;
                let mut fargs = Vec::with_capacity(argc);
                for i in 0..argc {
                    fargs.push(args.get(i as i32));
                }
                rv_opt(&mut rv, call_global(scope, global, fn_name, &fargs));
                return;
            }
            let raw_cb = args.get(0);
            if let Some(cb_fn) = crate::webidl::core::v8_util::as_fn(raw_cb) {
                if !crate::webidl::finalize::finalize_ladders::check_min_args(
                    scope,
                    args.length(),
                    1,
                    "Window",
                    fn_name,
                ) {
                    return;
                }
                let delay = if args.get(1).is_undefined() {
                    0.0
                } else if let Some(d) = args.get(1).int32_value(scope) {
                    if d > 0 { f64::from(d) } else { 0.0 }
                } else {
                    return;
                };
                let init_url_v: Local<v8::Value> =
                    crate::webidl::perf::initiator_url::capture_task_schedule_initiator_url_v8(
                        scope, global,
                    )
                    .unwrap_or_else(|| v8::undefined(scope).into());
                let extra_cnt = (args.length() - 2).max(0) as usize;
                let id_opt = if extra_cnt <= 8 {
                    let undef: Local<v8::Value> = v8::undefined(scope).into();
                    let mut stack = [undef; 8];
                    for (i, slot) in stack.iter_mut().take(extra_cnt).enumerate() {
                        *slot = args.get((i + 2) as i32);
                    }
                    crate::webidl::perf::timer_belt::schedule_iframe_fn_timer_direct(
                        scope,
                        global,
                        cb_fn,
                        delay,
                        is_iv,
                        &stack[..extra_cnt],
                        init_url_v,
                        Some(target_win),
                    )
                } else {
                    let mut extras = Vec::with_capacity(extra_cnt);
                    for i in 0..extra_cnt {
                        extras.push(args.get((i + 2) as i32));
                    }
                    crate::webidl::perf::timer_belt::schedule_iframe_fn_timer_direct(
                        scope,
                        global,
                        cb_fn,
                        delay,
                        is_iv,
                        &extras,
                        init_url_v,
                        Some(target_win),
                    )
                };
                if let Some(id_v) = id_opt {
                    rv.set(id_v.into());
                }
                return;
            }
            let sink_name = if is_iv {
                "Window setInterval"
            } else {
                "Window setTimeout"
            };
            let checked_cb = match crate::webidl::security::csp_report::check_iframe_timer_csp(
                scope, global, target_win, raw_cb, sink_name,
            ) {
                Some(v) => v,
                None => {
                    rv.set_int32(0);
                    return;
                }
            };
            let Some(wrapped) = wrap_iframe_timer_cb(scope, target_win, checked_cb, true) else {
                return;
            };
            let argc = args.length().max(1) as usize;
            let mut fargs = Vec::with_capacity(argc.max(2));
            fargs.push(wrapped);
            if argc >= 2 {
                for i in 1..argc {
                    fargs.push(args.get(i as i32));
                }
            } else {
                fargs.push(args.get(1));
            }
            rv_opt(&mut rv, call_global(scope, global, fn_name, &fargs));
        }
        2 | 4 => {
            if let Some(id_i32) = args.get(0).int32_value(scope)
                && id_i32 > 0
            {
                crate::webidl::perf::timer_belt::clear_timer_by_id(scope, global, id_i32);
            }
        }
        5 => {
            let Some(wrapped) = wrap_iframe_timer_cb(scope, this, args.get(0), false) else {
                return;
            };
            rv_opt(
                &mut rv,
                call_global(scope, global, "requestAnimationFrame", &[wrapped]),
            );
        }
        6 => {
            if let Some(gcs) = prop_fn(scope, global, "getComputedStyle") {
                let recv = args.this();
                let res = if args.length() >= 2 {
                    gcs.call(scope, recv.into(), &[args.get(0), args.get(1)])
                } else {
                    gcs.call(scope, recv.into(), &[args.get(0)])
                };
                rv_opt(&mut rv, res);
            }
        }
        7 => {
            rv_opt(
                &mut rv,
                super::iframe_registry::iframe_match_media(scope, global, this, args.get(0)),
            );
        }
        8 => {
            if let Some(doc) = get_prop(scope, this, "document") {
                rv_opt(&mut rv, call_global(scope, global, "_selectionFor", &[doc]));
            }
        }
        9 => {
            let saved = super::iframe_nav::swap_incumbent_window(scope, global, this.into());
            let r = call_global(scope, global, "fetch", &[args.get(0), args.get(1)]);
            super::iframe_nav::restore_incumbent_window(scope, global, saved);
            rv_opt(&mut rv, r);
        }
        10 => {
            if !prop_bool(scope, this, "closed") {
                dispatch_win_unload_events(scope, global, this);
            }
            if let Some(doc) = prop_obj(scope, this, "document")
                .or_else(|| {
                    super::iframe_nav::frame_el_of_win(scope, this)
                        .and_then(|fe| prop_obj(scope, fe, "_iframeDoc"))
                })
            {
                crate::webidl::dom::webmcp_api::on_iframe_doc_unload(scope, global, doc, true);
                super::iframe_proto::cleanup_unloaded_iframe_doc(scope, doc);
            }
            set_prop_bool(scope, this, "closed", true);
            if let Some(cdp_h) = super::iframe_nav::frame_el_of_win(scope, this)
                .and_then(|fe| prop_obj(scope, fe, "_cdpPopupHandle"))
                .filter(|h| !prop_bool(scope, *h, "closed"))
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, cdp_h, "close", &[]);
                tc_reset_safe!(tc);
            }
            crate::webidl::fetch::xhr_helpers::terminate_window_xhrs(scope, global, this);
            crate::webidl::perf::dom_ua::revoke_blobs_for_window(scope, global, this);
            crate::webidl::perf::navigator_subs::release_locks_for_window(scope, global, this);
            crate::webidl::streams::websocket::close_iframe_owned_websockets(scope, this);
            super::iframe_context::dispose_for_win_safe(scope, this);
        }
        11 => {}
        12 | 13 => {
            crate::webidl::window::window_console_scroll::do_window_scroll_on(
                scope,
                global,
                this,
                args.get(0),
                args.get(1),
                op == 13,
            );
        }
        14 | 15 => {
            // resizeTo(w, h) / resizeBy(dw, dh): clamp popup window dimensions to >= 1px
            let is_by = op == 15;
            let raw_w = args.get(0).number_value(scope).unwrap_or(0.0);
            let raw_h = args.get(1).number_value(scope).unwrap_or(0.0);
            if raw_w.is_finite() && raw_h.is_finite() {
                let is_popup = super::iframe_nav::frame_el_of_win(scope, this)
                    .and_then(|fe| get_prop(scope, fe, "_isAuxPopup"))
                    .is_some_and(|v| v.boolean_value(scope));
                if is_popup {
                    let cur_w = get_prop(scope, this, "outerWidth")
                        .and_then(|v| v.number_value(scope))
                        .filter(|v| v.is_finite() && *v > 0.0)
                        .unwrap_or(600.0);
                    let cur_h = get_prop(scope, this, "outerHeight")
                        .and_then(|v| v.number_value(scope))
                        .filter(|v| v.is_finite() && *v > 0.0)
                        .unwrap_or(450.0);
                    let nw = (if is_by { cur_w + raw_w } else { raw_w }).max(1.0);
                    let nh = (if is_by { cur_h + raw_h } else { raw_h }).max(1.0);
                    let wv = v8::Number::new(scope, nw);
                    let hv = v8::Number::new(scope, nh);
                    for (k, val) in [
                        ("outerWidth", wv),
                        ("innerWidth", wv),
                        ("outerHeight", hv),
                        ("innerHeight", hv),
                    ] {
                        let ks = v8_str(scope, k);
                        let _ = this.define_own_property(
                            scope,
                            ks.into(),
                            val.into(),
                            PropertyAttribute::NONE,
                        );
                    }
                }
            }
        }
        16 => {}
        17 => {
            // iframe.contentWindow.open(url, target, features)
            let raw_url = if args.length() >= 1 && !args.get(0).is_undefined() {
                args.get(0)
                    .to_string(scope)
                    .map(|s| s.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let target = if args.length() >= 2 && !args.get(1).is_undefined() {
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
            let base_url = super::iframe_nav::window_base_url(scope, global, Some(this));
            let trimmed = raw_url.trim();
            let low = trimmed.to_ascii_lowercase();
            let is_js = crate::webidl::perf::js_nav::is_js_url(trimmed);
            let is_local = trimmed.is_empty()
                || low == "about:blank"
                || low.starts_with("blob:")
                || low.starts_with("data:");
            let resolved = if trimmed.is_empty() || is_js || is_local {
                trimmed.to_string()
            } else {
                url::Url::parse(&base_url)
                    .ok()
                    .and_then(|b| b.join(trimmed).ok())
                    .or_else(|| url::Url::parse(trimmed).ok())
                    .map(|u| u.to_string())
                    .unwrap_or_else(|| trimmed.to_string())
            };
            if target == "_self" && is_js
                && let Some(self_fe) = super::iframe_nav::frame_el_of_win(scope, this) {
                    let saved = super::iframe_nav::swap_incumbent_window(scope, global, this.into());
                    crate::webidl::perf::js_nav::schedule_js_url_nav_iframe(
                        scope, global, self_fe, trimmed,
                    );
                    super::iframe_nav::restore_incumbent_window(scope, global, saved);
                    rv.set(this.into());
                    return;
                }
            if !target.is_empty()
                && !matches!(target.as_str(), "_blank" | "_self" | "_parent" | "_top")
                && let Some(doc) = prop_obj(scope, global, "document") {
                    let sel = v8_str(scope, "iframe,frame");
                    if let Some(list) =
                        call_method(scope, doc, "querySelectorAll", &[sel.into()]).and_then(as_obj)
                    {
                        let len = get_prop(scope, list, "length")
                            .and_then(|v| v.uint32_value(scope))
                            .unwrap_or(0);
                        let nk = v8_str(scope, "name");
                        for i in 0..len {
                            let Some(fe) = list.get_index(scope, i).and_then(as_obj) else {
                                continue;
                            };
                            let fnm = call_method(scope, fe, "getAttribute", &[nk.into()])
                                .filter(|v| v.is_string())
                                .map(|v| v.to_rust_string_lossy(scope))
                                .unwrap_or_default();
                            if fnm == target {
                                if is_js {
                                    let saved = super::iframe_nav::swap_incumbent_window(
                                        scope,
                                        global,
                                        this.into(),
                                    );
                                    crate::webidl::perf::js_nav::schedule_js_url_nav_iframe(
                                        scope, global, fe, trimmed,
                                    );
                                    super::iframe_nav::restore_incumbent_window(
                                        scope, global, saved,
                                    );
                                } else if !trimmed.is_empty() {
                                    crate::webidl::html::htmlelem_core::def_own_hidden(
                                        scope,
                                        fe,
                                        "_ditingNavInitiatorWin",
                                        this.into(),
                                    );
                                    crate::webidl::html::htmlelem_iframe::load_iframe_src_impl(
                                        scope, global, fe, &resolved, true,
                                    );
                                }
                                let face = super::iframe_proxy::frame_window_face_for(
                                    scope, global, fe,
                                )
                                .unwrap_or_else(|| v8::null(scope).into());
                                rv.set(face);
                                return;
                            }
                        }
                    }
                }
            if is_local
                && let Some(res) = crate::webidl::perf::perf_popup::open_local_iframe_popup(
                    scope, global, this, trimmed, &target, &features, &base_url,
                ) {
                    rv.set(res);
                    return;
                }
            let uv = v8_str(scope, &resolved);
            let tv = v8_str(scope, &target);
            let fv = args.get(2);
            let saved = super::iframe_nav::swap_incumbent_window(scope, global, this.into());
            let r = call_global(scope, global, "open", &[uv.into(), tv.into(), fv]);
            super::iframe_nav::restore_incumbent_window(scope, global, saved);
            rv_opt(&mut rv, r);
        }
        _ => {}
    }
});
