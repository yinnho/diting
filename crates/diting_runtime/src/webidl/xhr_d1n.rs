//! Phase D1n-3a: Native `XMLHttpRequestEventTarget`, `XMLHttpRequest`, and
//! `__ditingSignerGateHold` (`xhr.js`).
//!
//! All internal XHR fields (`method`, `url`, `async`, `headers`, `responseHeaders`,
//! `timeoutTimer`, `timedOut`, `aborted`, `overrideMime`) live in a WeakMap slot so
//! instances expose zero internal own keys, while public lifted attributes ride
//! `__diting_liftSlot(this)` and prototype accessors.

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, new_weak_map, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::value_families::{build_sub_iface, seal_iface};
use super::xhr_gate_d1n::{
    apply_local_xhr, attach_xhr_worker_opts, cb_signer_gate_hold, cb_xhr_local_apply,
    clone_headers_with_ct, dispatch_xhr_upload_events, has_xs_header, prepare_xhr_upload_body,
    send_sync_xhr, signer_gate_hold, xhr_set_with_credentials,
};
use super::xhr_resp_d1n::{
    cb_xhr_body_then, cb_xhr_hdr_foreach, cb_xhr_resp_catch, cb_xhr_resp_then,
    cb_xhr_timeout_timer, schedule_xhr_timeout_timer,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

const XHR_CONSTS: [(&str, i32); 5] = [
    ("UNSENT", 0),
    ("OPENED", 1),
    ("HEADERS_RECEIVED", 2),
    ("LOADING", 3),
    ("DONE", 4),
];

pub(crate) fn xhr_external_refs() -> Vec<RawCb> {
    vec![
        cb_xhret_ctor,
        cb_xhr_ctor,
        cb_xhr_method,
        cb_xhr_timeout_timer,
        cb_xhr_resp_then,
        cb_xhr_body_then,
        cb_xhr_resp_catch,
        cb_xhr_hdr_foreach,
        cb_xhr_event_handler,
    ]
}

fn xhr_upload_brand_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting:xhr_upload_brand");
    v8::Private::for_api(scope, Some(k))
}

unsafe extern "C" fn cb_xhr_event_handler(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(wm_slot) = cfg.get_index(scope, 0) else {
        return;
    };
    let Some(wm) = read_wm(scope, global, wm_slot) else {
        return;
    };
    let prop_name = cfg
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let is_setter = cfg
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    let xhr_only = cfg
        .get_index(scope, 3)
        .is_some_and(|v| v.boolean_value(scope));
    let this = args.this();
    let is_xhr = xhr_bag(scope, wm, this).is_some();
    let is_valid = if xhr_only {
        is_xhr
    } else {
        let up_key = xhr_upload_brand_key(scope);
        is_xhr || this.get_private(scope, up_key).is_some_and(|v| v.is_true())
    };
    if !is_valid {
        super::convert::throw_type_error(scope, "Illegal invocation");
        return;
    }
    let pk_s = v8_str(scope, &format!("diting:xhr_evh_{prop_name}"));
    let pk = v8::Private::for_api(scope, Some(pk_s));
    if is_setter {
        let v = args.get(0);
        let stored: Local<v8::Value> = if v.is_function() {
            v
        } else {
            v8::null(scope).into()
        };
        let _ = this.set_private(scope, pk, stored);
    } else {
        let val = this
            .get_private(scope, pk)
            .filter(|v| v.is_function())
            .unwrap_or_else(|| v8::null(scope).into());
        rv.set(val);
    }
}

pub(super) fn read_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    slot_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let v = read_patch_slot(scope, slot_val)?;
    Local::<v8::Object>::try_from(v).ok()
}

fn read_op_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    data: Local<'_, v8::Value>,
) -> Option<(Local<'s, v8::Object>, i32)> {
    let pair = read_patch_slot(scope, data).and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let wm_slot = pair.get_index(scope, 0)?;
    let op = pair.get_index(scope, 1)?.int32_value(scope)?;
    let wm = read_wm(scope, global, wm_slot)?;
    Some((wm, op))
}

use super::v8_util::mk_op;

pub(super) use super::v8_util::lift_slot;

pub(super) fn xhr_bag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wm: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    wm_get(scope, wm, xhr.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn throw_dom_exception(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    msg: &str,
    name: &str,
) {
    if let Some(ctor) = get_prop(scope, global, "DOMException")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let mv = v8_str(scope, msg);
        let nv = v8_str(scope, name);
        if let Some(err) = ctor.new_instance(scope, &[mv.into(), nv.into()]) {
            scope.throw_exception(err.into());
            return;
        }
    }
    let s = v8_str(scope, msg);
    let e = v8::Exception::error(scope, s);
    scope.throw_exception(e);
}

pub(super) use super::v8_util::date_now;

pub(super) fn perf_now(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    get_prop(scope, global, "performance")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| call_method(scope, p, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

pub(super) fn fire_xhr_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    ev_type: &str,
) {
    let ctor_name = if ev_type == "readystatechange" {
        "Event"
    } else {
        "ProgressEvent"
    };
    if let Some(ctor) =
        get_prop(scope, global, ctor_name).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let tv = v8_str(scope, ev_type);
        if let Some(ev) = ctor.new_instance(scope, &[tv.into()]) {
            let _ = call_method(scope, xhr, "dispatchEvent", &[ev.into()]);
        }
    }
}

pub(super) fn fire_xhr_progress_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    ev_type: &str,
    loaded: f64,
    total: f64,
    length_computable: bool,
) {
    if let Some(ctor) = get_prop(scope, global, "ProgressEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let tv = v8_str(scope, ev_type);
        let init = v8::Object::new(scope);
        let lv = v8::Number::new(scope, loaded);
        let totv = v8::Number::new(scope, total);
        let lcv = v8::Boolean::new(scope, length_computable);
        set_prop(scope, init, "loaded", lv.into());
        set_prop(scope, init, "total", totv.into());
        set_prop(scope, init, "lengthComputable", lcv.into());
        if let Some(ev) = ctor.new_instance(scope, &[tv.into(), init.into()]) {
            let _ = call_method(scope, xhr, "dispatchEvent", &[ev.into()]);
        }
    }
}

pub(super) fn set_ready_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    xhr: Local<'_, v8::Object>,
    state: i32,
) {
    if let Some(xs) = lift_slot(scope, global, xhr) {
        let sv = v8::Integer::new(scope, state);
        set_prop(scope, xs, "readyState", sv.into());
    }
    fire_xhr_event(scope, global, xhr, "readystatechange");
}

pub(super) fn clear_timeout_timer(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    bag: Local<'_, v8::Object>,
) {
    if let Some(tid) = get_prop(scope, bag, "timeoutTimer").filter(|v| v.boolean_value(scope)) {
        let _ = call_global(scope, global, "clearTimeout", &[tid]);
        let null_v: Local<v8::Value> = v8::null(scope).into();
        set_prop(scope, bag, "timeoutTimer", null_v);
    }
}

pub(super) fn header_ci(
    scope: &mut v8::PinScope<'_, '_>,
    hdrs: Local<'_, v8::Object>,
    want_lower: &str,
) -> Option<String> {
    let keys = hdrs.get_own_property_names(scope, Default::default())?;
    for i in 0..keys.length() {
        let Some(k) = keys.get_index(scope, i) else {
            continue;
        };
        let ks = k.to_rust_string_lossy(scope);
        if ks.to_ascii_lowercase() == want_lower {
            if let Some(v) = hdrs.get(scope, k) {
                if !v.is_null_or_undefined() {
                    return Some(v.to_rust_string_lossy(scope));
                }
            }
        }
    }
    None
}

pub(super) use super::xhr_helpers_d1n::xhr_query_in_doc_charset;

unsafe extern "C" fn cb_xhret_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    super::convert::throw_type_error(scope, "Illegal constructor");
}

unsafe extern "C" fn cb_xhr_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        super::convert::throw_type_error(
            scope,
            "Failed to construct 'XMLHttpRequest': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(wm) = read_wm(scope, global, args.data()) else {
        return;
    };
    let this = args.this();
    let Some(xs) = lift_slot(scope, global, this) else {
        return;
    };
    let z = v8::Integer::new(scope, 0);
    let emp = v8_str(scope, "");
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let f = v8::Boolean::new(scope, false);
    let t = v8::Boolean::new(scope, true);

    set_prop(scope, xs, "readyState", z.into());
    set_prop(scope, xs, "status", z.into());
    set_prop(scope, xs, "statusText", emp.into());
    set_prop(scope, xs, "responseText", emp.into());
    set_prop(scope, xs, "responseXML", null_v);
    set_prop(scope, xs, "responseURL", emp.into());
    set_prop(scope, xs, "response", emp.into());

    set_prop(scope, xs, "responseType", emp.into());
    set_prop(scope, xs, "timeout", z.into());
    set_prop(scope, xs, "withCredentials", f.into());

    if let (Some(u_proto), Some(oc)) = (
        get_prop(scope, global, "XMLHttpRequestUpload")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype")),
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) {
        if let Some(u) = call_method(scope, oc, "create", &[u_proto]) {
            if let Ok(uo) = Local::<v8::Object>::try_from(u) {
                let up_key = xhr_upload_brand_key(scope);
                let _ = uo.set_private(scope, up_key, t.into());
            }
            set_prop(scope, xs, "upload", u);
        }
    }

    let bag = v8::Object::new(scope);
    let gm = v8_str(scope, "GET");
    set_prop(scope, bag, "method", gm.into());
    set_prop(scope, bag, "url", emp.into());
    set_prop(scope, bag, "async", t.into());
    let h1 = v8::Object::new(scope);
    let h2 = v8::Object::new(scope);
    set_prop(scope, bag, "headers", h1.into());
    set_prop(scope, bag, "responseHeaders", h2.into());
    set_prop(scope, bag, "timeoutTimer", null_v);
    set_prop(scope, bag, "timedOut", f.into());
    set_prop(scope, bag, "aborted", f.into());
    set_prop(scope, bag, "seq", z.into());
    let inc_v: Local<v8::Value> = super::iframe_nav_d1n::active_incumbent_window(scope, global)
        .map(Into::into)
        .unwrap_or(null_v);
    set_prop(scope, bag, "incumbentWin", inc_v);
    wm_set(scope, wm, this.into(), bag.into());
}

unsafe extern "C" fn cb_xhr_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some((wm, op)) = read_op_wm(scope, global, args.data()) else {
        return;
    };
    let arity_spec = match op {
        0 => Some(("open", 2)),
        1 => Some(("setRequestHeader", 2)),
        2 => Some(("getResponseHeader", 1)),
        4 => Some(("overrideMimeType", 1)),
        _ => None,
    };
    if let Some((mth, min_args)) = arity_spec {
        if !super::finalize_ladders::check_min_args(
            scope,
            args.length(),
            min_args,
            "XMLHttpRequest",
            mth,
        ) {
            return;
        }
    }
    let this = args.this();
    let Some(bag) = xhr_bag(scope, wm, this) else {
        super::convert::throw_type_error(scope, "Illegal invocation");
        return;
    };
    match op {
        0 => {
            // open(method, url, async_)
            super::xhr_helpers_d1n::xhr_open_impl(scope, global, this, bag, &args);
        }
        1 => {
            // setRequestHeader(name, value)
            super::xhr_helpers_d1n::xhr_set_request_header_impl(scope, global, this, bag, &args);
        }
        2 => {
            // getResponseHeader(name)
            if args.length() < 1 {
                super::convert::throw_type_error(
                    scope,
                    "Failed to execute 'getResponseHeader' on 'XMLHttpRequest': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Some(name_s) = args.get(0).to_string(scope) else {
                return;
            };
            let want = name_s.to_rust_string_lossy(scope).to_ascii_lowercase();
            if let Some(rh) = get_prop(scope, bag, "responseHeaders")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(val) = header_ci(scope, rh, &want) {
                    rv.set(v8_str(scope, &val).into());
                    return;
                }
            }
            rv.set(v8::null(scope).into());
        }
        3 => {
            // getAllResponseHeaders()
            let out = super::xhr_gate_d1n::format_all_response_headers(scope, bag);
            rv.set(v8_str(scope, &out).into());
        }
        4 => {
            // overrideMimeType(mime)
            let rs = get_prop(scope, this, "readyState")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if rs == 3 || rs == 4 {
                throw_dom_exception(
                    scope,
                    global,
                    "Failed to execute 'overrideMimeType' on 'XMLHttpRequest': MimeType cannot be overridden when the state is LOADING or DONE.",
                    "InvalidStateError",
                );
                return;
            }
            if args.length() < 1 {
                super::convert::throw_type_error(
                    scope,
                    "Failed to execute 'overrideMimeType' on 'XMLHttpRequest': 1 argument required, but only 0 present.",
                );
                return;
            }
            if let Some(ms) = args.get(0).to_string(scope) {
                let raw = ms.to_rust_string_lossy(scope);
                let (eff_mime, eff_cs) = super::xhr_helpers_d1n::xhr_parse_override_mime(&raw);
                let mv = v8_str(scope, &eff_mime);
                let csv = v8_str(scope, &eff_cs);
                set_prop(scope, bag, "overrideMime", mv.into());
                set_prop(scope, bag, "overrideCharset", csv.into());
            }
        }
        5 => {
            // send(body)
            let rs = get_prop(scope, this, "readyState")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let sent = get_prop(scope, bag, "sent").is_some_and(|v| v.boolean_value(scope));
            if rs != 1 || sent {
                throw_dom_exception(
                    scope,
                    global,
                    "Failed to execute 'send' on 'XMLHttpRequest': The object's state must be OPENED.",
                    "InvalidStateError",
                );
                return;
            }
            if get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope)) {
                return;
            }
            let raw_body = args.get(0);
            // WebIDL argument conversion runs BEFORE GET/HEAD body ignoring and before setting sent flag.
            if !super::xhr_helpers_d1n::xhr_validate_send_body(scope, global, raw_body) {
                return;
            }
            let t_sent = v8::Boolean::new(scope, true);
            set_prop(scope, bag, "sent", t_sent.into());
            let iurl = super::perf_rt_d2::capture_initiator_url(scope, global);
            let iurl_v = v8_str(scope, &iurl);
            set_prop(scope, bag, "_initiatorUrl", iurl_v.into());
            let Some(xs) = lift_slot(scope, global, this) else {
                return;
            };
            let Some(url_v) = get_prop(scope, bag, "url").filter(|v| v.is_string()) else {
                throw_dom_exception(
                    scope,
                    global,
                    "Failed to execute 'send' on 'XMLHttpRequest': The object may not be sent yet.",
                    "InvalidStateError",
                );
                return;
            };
            let bag_inc = get_prop(scope, bag, "incumbentWin")
                .filter(|v| v.is_object() && !v.is_null())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .or_else(|| super::iframe_nav_d1n::active_incumbent_window(scope, global));
            let raw_url_s = url_v.to_rust_string_lossy(scope);
            let mut url = if get_prop(scope, bag, "rawUrl")
                .filter(|v| v.is_string())
                .is_some_and(|v| v.to_rust_string_lossy(scope) == raw_url_s)
            {
                get_prop(scope, bag, "resolvedUrl")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .filter(|s| !s.is_empty())
                    .unwrap_or(raw_url_s)
            } else {
                raw_url_s
            };
            if !url.starts_with("data:") && !url.starts_with("blob:") {
                let base_s = super::iframe_nav_d1n::window_base_url(scope, global, bag_inc);
                v8::tc_scope!(let tc, scope);
                if let Some(uc) = get_prop(tc, global, "URL")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let uv = v8_str(tc, &url);
                    let bv = v8_str(tc, &base_s);
                    if let Some(u) = uc.new_instance(tc, &[uv.into(), bv.into()]) {
                        if let Some(href) = get_prop(tc, u, "href") {
                            url = href.to_rust_string_lossy(tc);
                        }
                    }
                }
            }

            let method_cur = get_prop(scope, bag, "method")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "GET".to_string());
            let body: Local<v8::Value> = if method_cur.eq_ignore_ascii_case("GET")
                || method_cur.eq_ignore_ascii_case("HEAD")
            {
                v8::undefined(scope).into()
            } else {
                raw_body
            };
            let rtype_s = get_prop(scope, xs, "responseType")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let empty_resp = super::xhr_helpers_d1n::xhr_empty_response_for_type(scope, &rtype_s);
            set_prop(scope, xs, "response", empty_resp);
            let is_async = get_prop(scope, bag, "async").is_some_and(|v| v.boolean_value(scope));
            // CSP3 `connect-src` gate for local `data:`/`blob:` and synchronous XHR
            // (worker XHRs enforce the worker's own response CSP instead).
            let is_worker_xhr_csp =
                super::v8_util::get_priv_bool(scope, this, super::v8_util::PRIV_XHR_IS_WORKER);
            let ops_opt =
                get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let csp_blocked = !is_worker_xhr_csp
                && ops_opt
                    .and_then(|ops| {
                        let kv = v8_str(scope, "connect");
                        let uv = v8_str(scope, &url);
                        let ev = v8_str(scope, "");
                        call_method(
                            scope,
                            ops,
                            "op_csp_allows_url",
                            &[kv.into(), uv.into(), ev.into()],
                        )
                    })
                    .is_some_and(|v| !v.boolean_value(scope));
            if let Some(flush_fn) = get_prop(scope, global, "__diting_flushCspViolations")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = flush_fn.call(scope, global.into(), &[]);
            }
            if !is_worker_xhr_csp
                && (!is_async
                    || url.starts_with("data:")
                    || url.starts_with("blob:")
                    || csp_blocked)
            {
                if let Some(ops) = ops_opt {
                    super::worker_csp_d1m::report_doc_csp_report_only(
                        scope, global, ops, "connect", &url,
                    );
                }
            }
            let cur_seq = get_prop(scope, bag, "seq")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let seq_v = v8::Integer::new(scope, cur_seq);
            if csp_blocked {
                if is_async {
                    fire_xhr_event(scope, global, this, "loadstart");
                    let ccfg = v8::Array::new(scope, 3);
                    ccfg.set_index(scope, 0, this.into());
                    ccfg.set_index(scope, 1, bag.into());
                    ccfg.set_index(scope, 2, seq_v.into());
                    if let Some(on_catch) =
                        make_native_fn(scope, cb_xhr_resp_catch, "", 0, Some(ccfg.into()))
                    {
                        let z = v8::Integer::new(scope, 0);
                        let _ =
                            call_global(scope, global, "setTimeout", &[on_catch.into(), z.into()]);
                    }
                } else {
                    let z = v8::Integer::new(scope, 0);
                    set_prop(scope, xs, "status", z.into());
                    set_ready_state(scope, global, this, 4);
                    fire_xhr_event(scope, global, this, "error");
                    fire_xhr_event(scope, global, this, "loadend");
                    throw_dom_exception(
                        scope,
                        global,
                        "Failed to execute 'send' on 'XMLHttpRequest': Refused to connect because it violates Content Security Policy.",
                        "NetworkError",
                    );
                }
                return;
            }
            if url.starts_with("data:") || url.starts_with("blob:") {
                let rt_t0 = perf_now(scope, global);
                if is_async {
                    fire_xhr_event(scope, global, this, "loadstart");
                    if get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope))
                        || get_prop(scope, bag, "seq").and_then(|v| v.int32_value(scope))
                            != Some(cur_seq)
                    {
                        return;
                    }
                    let cfg = v8::Array::new(scope, 5);
                    cfg.set_index(scope, 0, this.into());
                    cfg.set_index(scope, 1, bag.into());
                    let uv = v8_str(scope, &url);
                    cfg.set_index(scope, 2, uv.into());
                    let t0v = v8::Number::new(scope, rt_t0);
                    cfg.set_index(scope, 3, t0v.into());
                    cfg.set_index(scope, 4, seq_v.into());
                    if let Some(cb) =
                        make_native_fn(scope, cb_xhr_local_apply, "", 0, Some(cfg.into()))
                    {
                        let z = v8::Integer::new(scope, 0);
                        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
                    }
                } else {
                    apply_local_xhr(scope, global, this, bag, &url, rt_t0);
                }
                return;
            }

            if !is_async {
                send_sync_xhr(scope, global, this, bag, xs, &url, body);
                return;
            }

            let (eff_body, default_ct, upload_total, is_utf8_body) =
                prepare_xhr_upload_body(scope, global, body);
            let upload_has_listeners =
                super::xhr_helpers_d1n::xhr_upload_has_listeners(scope, global, this);
            let upload_active = upload_total.is_some() && upload_has_listeners;
            let ua_v = v8::Boolean::new(scope, upload_active);
            set_prop(scope, bag, "uploadActive", ua_v.into());
            if let Some(total) = upload_total {
                let tv = v8::Number::new(scope, total as f64);
                set_prop(scope, bag, "uploadTotal", tv.into());
            }
            fire_xhr_event(scope, global, this, "loadstart");
            if get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope))
                || get_prop(scope, bag, "seq").and_then(|v| v.int32_value(scope)) != Some(cur_seq)
            {
                return;
            }
            if upload_active {
                if let Some(total) = upload_total {
                    if !dispatch_xhr_upload_events(scope, global, this, bag, total)
                        || get_prop(scope, bag, "seq").and_then(|v| v.int32_value(scope))
                            != Some(cur_seq)
                    {
                        return;
                    }
                }
            }

            let timeout = get_prop(scope, this, "timeout")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let send_t0 = perf_now(scope, global);
            let t0_v = v8::Number::new(scope, send_t0);
            set_prop(scope, bag, "sendStartMs", t0_v.into());
            super::xhr_helpers_d1n::xhr_register_stop_hook(scope, global, this, bag);
            if timeout > 0.0 {
                schedule_xhr_timeout_timer(scope, global, this, bag, cur_seq, timeout);
            }

            let hint = v8_str(scope, "xmlhttprequest");
            set_prop(scope, global, "_initiatorHint", hint.into());
            let uv = v8_str(scope, &url);
            let sg = get_prop(scope, global, "__ditingSignerGate")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let mut gated = false;
            if let Some(sg_obj) = sg {
                if let Some(re) = get_prop(scope, sg_obj, "re")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    gated = {
                        v8::tc_scope!(let tc, scope);
                        call_method(tc, re, "test", &[uv.into()])
                            .map(|v| v.boolean_value(tc))
                            .unwrap_or(false)
                    };
                    if !gated {
                        if let Some(hdrs) = get_prop(scope, bag, "headers")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            if has_xs_header(scope, hdrs) {
                                let prev = get_prop(scope, sg_obj, "signed")
                                    .and_then(|v| v.number_value(scope))
                                    .unwrap_or(0.0);
                                let nv = v8::Number::new(scope, prev + 1.0);
                                set_prop(scope, sg_obj, "signed", nv.into());
                            }
                        }
                    }
                }
            }

            let delegated = if gated {
                sg.and_then(|sg_obj| {
                    signer_gate_hold(scope, global, wm, this, uv.into(), body, sg_obj)
                })
            } else {
                let opts = v8::Object::new(scope);
                if let Some(m) = get_prop(scope, bag, "method") {
                    set_prop(scope, opts, "method", m);
                }
                if let Some(h) = get_prop(scope, bag, "headers")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let hdrs_for_fetch =
                        clone_headers_with_ct(scope, h, default_ct.as_deref(), is_utf8_body);
                    set_prop(scope, opts, "headers", hdrs_for_fetch.into());
                }
                set_prop(scope, opts, "body", eff_body);
                let cors = v8_str(scope, "cors");
                set_prop(scope, opts, "mode", cors.into());
                let creds = if get_prop(scope, this, "withCredentials")
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    "include"
                } else {
                    "same-origin"
                };
                let cv = v8_str(scope, creds);
                set_prop(scope, opts, "credentials", cv.into());
                attach_xhr_worker_opts(scope, global, this, bag, opts);
                if upload_active {
                    super::v8_util::set_priv_bool(
                        scope,
                        opts,
                        super::v8_util::PRIV_FETCH_FORCE_PREFLIGHT,
                        true,
                    );
                }
                let saved_inc = bag_inc.map(|inc| {
                    super::iframe_nav_d1n::swap_incumbent_window(scope, global, inc.into())
                });
                let res = call_global(
                    scope,
                    global,
                    "__ditingFetchShim",
                    &[uv.into(), opts.into()],
                );
                if let Some(s) = saved_inc {
                    super::iframe_nav_d1n::restore_incumbent_window(scope, global, s);
                }
                res
            };
            let null_v: Local<v8::Value> = v8::null(scope).into();
            set_prop(scope, global, "_initiatorHint", null_v);

            if let Some(del_obj) = delegated.and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
                let rcfg = v8::Array::new(scope, 4);
                rcfg.set_index(scope, 0, this.into());
                rcfg.set_index(scope, 1, bag.into());
                rcfg.set_index(scope, 2, uv.into());
                rcfg.set_index(scope, 3, seq_v.into());
                let ccfg = v8::Array::new(scope, 3);
                ccfg.set_index(scope, 0, this.into());
                ccfg.set_index(scope, 1, bag.into());
                ccfg.set_index(scope, 2, seq_v.into());
                if let (Some(on_then), Some(on_catch)) = (
                    make_native_fn(scope, cb_xhr_resp_then, "", 1, Some(rcfg.into())),
                    make_native_fn(scope, cb_xhr_resp_catch, "", 1, Some(ccfg.into())),
                ) {
                    if let Some(p2) = call_method(scope, del_obj, "then", &[on_then.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let _ = call_method(scope, p2, "catch", &[on_catch.into()]);
                    }
                }
            }
        }
        6 => {
            // abort()
            clear_timeout_timer(scope, global, bag);
            super::xhr_helpers_d1n::xhr_abort_impl(scope, global, this, bag);
        }
        7 => {
            // get _url
            if let Some(u) = get_prop(scope, bag, "url") {
                rv.set(u);
            }
        }
        8 => {
            // set _url
            set_prop(scope, bag, "url", args.get(0));
        }
        9 => {
            // get responseType
            let v = lift_slot(scope, global, this)
                .and_then(|xs| get_prop(scope, xs, "responseType"))
                .filter(|v| v.is_string())
                .unwrap_or_else(|| v8_str(scope, "").into());
            rv.set(v);
        }
        10 => {
            // set responseType (WebIDL enum validation ignores unknown values before state checks)
            let Some(val_s) = args.get(0).to_string(scope) else {
                return;
            };
            let val = val_s.to_rust_string_lossy(scope);
            if !matches!(
                val.as_str(),
                "" | "arraybuffer" | "blob" | "document" | "json" | "text"
            ) {
                return;
            }
            let rs = get_prop(scope, this, "readyState")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if rs >= 3 {
                throw_dom_exception(
                    scope,
                    global,
                    "Failed to set the 'responseType' property on 'XMLHttpRequest': The object's state must not be LOADING or DONE.",
                    "InvalidStateError",
                );
                return;
            }
            let is_async = get_prop(scope, bag, "async").is_some_and(|v| v.boolean_value(scope));
            let is_worker_xhr =
                super::v8_util::get_priv_bool(scope, this, super::v8_util::PRIV_XHR_IS_WORKER);
            if !is_async
                && !is_worker_xhr
                && get_prop(scope, global, "document").is_some_and(|v| !v.is_null_or_undefined())
            {
                throw_dom_exception(
                    scope,
                    global,
                    "Failed to set the 'responseType' property on 'XMLHttpRequest': The response type cannot be changed for synchronous requests made from a document.",
                    "InvalidAccessError",
                );
                return;
            }
            if let Some(xs) = lift_slot(scope, global, this) {
                let sv = v8_str(scope, &val);
                set_prop(scope, xs, "responseType", sv.into());
                let empty_v = super::xhr_helpers_d1n::xhr_empty_response_for_type(scope, &val);
                set_prop(scope, xs, "response", empty_v);
            }
        }
        11 => {
            // get timeout
            let v = lift_slot(scope, global, this)
                .and_then(|xs| get_prop(scope, xs, "timeout"))
                .filter(|v| v.is_number())
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            rv.set(v);
        }
        12 => {
            // set timeout
            let is_async = get_prop(scope, bag, "async").is_some_and(|v| v.boolean_value(scope));
            let is_worker_xhr =
                super::v8_util::get_priv_bool(scope, this, super::v8_util::PRIV_XHR_IS_WORKER);
            if !is_async
                && !is_worker_xhr
                && get_prop(scope, global, "document").is_some_and(|v| !v.is_null_or_undefined())
            {
                throw_dom_exception(
                    scope,
                    global,
                    "Failed to set the 'timeout' property on 'XMLHttpRequest': Timeouts cannot be set for synchronous requests made from a document.",
                    "InvalidAccessError",
                );
                return;
            }
            let n = args.get(0).uint32_value(scope).unwrap_or(0);
            if let Some(xs) = lift_slot(scope, global, this) {
                let nv = v8::Integer::new_from_unsigned(scope, n);
                set_prop(scope, xs, "timeout", nv.into());
            }
            let sent = get_prop(scope, bag, "sent").is_some_and(|v| v.boolean_value(scope));
            let aborted = get_prop(scope, bag, "aborted").is_some_and(|v| v.boolean_value(scope));
            let rs = get_prop(scope, this, "readyState")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if sent && !aborted && is_async && rs < 4 {
                clear_timeout_timer(scope, global, bag);
                if n > 0 {
                    let start_ms = get_prop(scope, bag, "sendStartMs")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or_else(|| perf_now(scope, global));
                    let elapsed = (perf_now(scope, global) - start_ms).max(0.0);
                    let rem = (f64::from(n) - elapsed).max(0.0);
                    let cur_seq = get_prop(scope, bag, "seq")
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(0);
                    schedule_xhr_timeout_timer(scope, global, this, bag, cur_seq, rem);
                }
            }
        }
        13 => {
            // get withCredentials
            let v = lift_slot(scope, global, this)
                .and_then(|xs| get_prop(scope, xs, "withCredentials"))
                .is_some_and(|v| v.boolean_value(scope));
            rv.set(v8::Boolean::new(scope, v).into());
        }
        14 => {
            // set withCredentials
            xhr_set_with_credentials(scope, global, this, bag, args.get(0));
        }
        15 => {
            // get responseText
            let Some(xs) = lift_slot(scope, global, this) else {
                return;
            };
            let rtype = get_prop(scope, xs, "responseType")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !rtype.is_empty() && rtype != "text" {
                throw_dom_exception(
                    scope,
                    global,
                    "Failed to read the 'responseText' property from 'XMLHttpRequest': The value is only accessible if the object's 'responseType' is '' or 'text'.",
                    "InvalidStateError",
                );
                return;
            }
            let v = get_prop(scope, xs, "responseText").unwrap_or_else(|| v8_str(scope, "").into());
            rv.set(v);
        }
        16 => {
            // get responseXML
            let Some(xs) = lift_slot(scope, global, this) else {
                return;
            };
            let rtype = get_prop(scope, xs, "responseType")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !rtype.is_empty() && rtype != "document" {
                throw_dom_exception(
                    scope,
                    global,
                    "Failed to read the 'responseXML' property from 'XMLHttpRequest': The value is only accessible if the object's 'responseType' is '' or 'document'.",
                    "InvalidStateError",
                );
                return;
            }
            let v = get_prop(scope, xs, "responseXML").unwrap_or_else(|| v8::null(scope).into());
            rv.set(v);
        }
        17..=22 => {
            // Brand-checked read-only getters for lifted XHR attributes.
            let prop = match op {
                17 => "readyState",
                18 => "status",
                19 => "statusText",
                20 => "responseURL",
                21 => "response",
                _ => "upload",
            };
            if let Some(xs) = lift_slot(scope, global, this) {
                if let Some(v) = get_prop(scope, xs, prop) {
                    rv.set(v);
                }
            }
        }
        _ => {}
    }
}

pub fn install_xhr(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(wm) = new_weak_map(scope, global) else {
        return;
    };
    let slot = alloc_patch_slot(scope, global, wm.into());

    if let Some(f) = make_native_fn(
        scope,
        cb_signer_gate_hold,
        "__ditingSignerGateHold",
        4,
        Some(slot),
    ) {
        let k = v8_str(scope, "__ditingSignerGateHold");
        let _ = global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
    }

    let def_ev_handler = |sc: &mut v8::PinScope<'_, '_>,
                          proto_obj: Local<'_, v8::Object>,
                          name: &str,
                          xhr_only: bool| {
        let gcfg = v8::Array::new(sc, 4);
        let scfg = v8::Array::new(sc, 4);
        let nv = v8_str(sc, name);
        let fv = v8::Boolean::new(sc, false);
        let tv = v8::Boolean::new(sc, true);
        let xov = v8::Boolean::new(sc, xhr_only);
        gcfg.set_index(sc, 0, slot);
        gcfg.set_index(sc, 1, nv.into());
        gcfg.set_index(sc, 2, fv.into());
        gcfg.set_index(sc, 3, xov.into());
        scfg.set_index(sc, 0, slot);
        scfg.set_index(sc, 1, nv.into());
        scfg.set_index(sc, 2, tv.into());
        scfg.set_index(sc, 3, xov.into());
        let gsl = alloc_patch_slot(sc, global, gcfg.into());
        let ssl = alloc_patch_slot(sc, global, scfg.into());
        if let (Some(gf), Some(sf), Some(oc)) = (
            make_native_fn(
                sc,
                cb_xhr_event_handler,
                &format!("get {name}"),
                0,
                Some(gsl),
            ),
            make_native_fn(
                sc,
                cb_xhr_event_handler,
                &format!("set {name}"),
                1,
                Some(ssl),
            ),
            get_prop(sc, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) {
            let desc = v8::Object::new(sc);
            set_prop(sc, desc, "get", gf.into());
            set_prop(sc, desc, "set", sf.into());
            set_prop(sc, desc, "enumerable", tv.into());
            set_prop(sc, desc, "configurable", tv.into());
            let _ = call_method(
                sc,
                oc,
                "defineProperty",
                &[proto_obj.into(), nv.into(), desc.into()],
            );
        }
    };

    // XMLHttpRequestEventTarget extends EventTarget
    if let Some((et_ctor, et_proto)) = build_sub_iface(
        scope,
        global,
        "XMLHttpRequestEventTarget",
        0,
        "EventTarget",
        cb_xhret_ctor,
        None,
    ) {
        seal_iface(scope, et_ctor, et_proto);
        let _ = call_global(scope, global, "_markNative", &[et_ctor.into()]);
        for name in [
            "onloadstart",
            "onprogress",
            "onabort",
            "onerror",
            "onload",
            "ontimeout",
            "onloadend",
        ] {
            def_ev_handler(scope, et_proto, name, false);
        }
    }

    // XMLHttpRequest extends XMLHttpRequestEventTarget
    if let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "XMLHttpRequest",
        0,
        "XMLHttpRequestEventTarget",
        cb_xhr_ctor,
        Some(slot),
    ) {
        for (name, val) in XHR_CONSTS {
            let k = v8_str(scope, name);
            let v = v8::Integer::new(scope, val);
            let _ = ctor.define_own_property(scope, k.into(), v.into(), PropertyAttribute::NONE);
            let _ =
                proto.define_own_property(scope, k.into(), v.into(), PropertyAttribute::READ_ONLY);
        }
        for (name, len, op, mark) in [
            ("open", 2, 0, true),
            ("setRequestHeader", 2, 1, true),
            ("getResponseHeader", 1, 2, true),
            ("getAllResponseHeaders", 0, 3, true),
            ("overrideMimeType", 1, 4, false),
            ("send", 0, 5, true),
            ("abort", 0, 6, true),
        ] {
            let os = mk_op(scope, global, slot, op);
            if let Some(f) = make_native_fn(scope, cb_xhr_method, name, len, Some(os)) {
                let k = v8_str(scope, name);
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
                if mark {
                    let _ = call_global(scope, global, "_markNative", &[f.into()]);
                }
                if matches!(op, 0 | 1 | 2 | 4) {
                    super::finalize_ladders::mark_self_arity(
                        scope,
                        f,
                        "XMLHttpRequest",
                        name,
                        len as u8,
                        false,
                    );
                }
            }
        }
        for (prop_name, g_op, s_op, enumerable) in [
            ("_url", 7, 8, false),
            ("responseType", 9, 10, true),
            ("timeout", 11, 12, true),
            ("withCredentials", 13, 14, true),
        ] {
            let ug = mk_op(scope, global, slot, g_op);
            let us = mk_op(scope, global, slot, s_op);
            let gn = format!("get {prop_name}");
            let sn = format!("set {prop_name}");
            if let (Some(gf), Some(sf)) = (
                make_native_fn(scope, cb_xhr_method, &gn, 0, Some(ug)),
                make_native_fn(scope, cb_xhr_method, &sn, 1, Some(us)),
            ) {
                if let Some(oc) = get_prop(scope, global, "Object")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let desc = v8::Object::new(scope);
                    let ev = v8::Boolean::new(scope, enumerable);
                    let t = v8::Boolean::new(scope, true);
                    set_prop(scope, desc, "get", gf.into());
                    set_prop(scope, desc, "set", sf.into());
                    set_prop(scope, desc, "enumerable", ev.into());
                    set_prop(scope, desc, "configurable", t.into());
                    let uk = v8_str(scope, prop_name);
                    let _ = call_method(
                        scope,
                        oc,
                        "defineProperty",
                        &[proto.into(), uk.into(), desc.into()],
                    );
                }
            }
        }
        for (prop_name, g_op) in [
            ("responseText", 15),
            ("responseXML", 16),
            ("readyState", 17),
            ("status", 18),
            ("statusText", 19),
            ("responseURL", 20),
            ("response", 21),
            ("upload", 22),
        ] {
            let ug = mk_op(scope, global, slot, g_op);
            let gn = format!("get {prop_name}");
            if let (Some(gf), Some(oc)) = (
                make_native_fn(scope, cb_xhr_method, &gn, 0, Some(ug)),
                get_prop(scope, global, "Object")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) {
                let desc = v8::Object::new(scope);
                let t = v8::Boolean::new(scope, true);
                set_prop(scope, desc, "get", gf.into());
                set_prop(scope, desc, "enumerable", t.into());
                set_prop(scope, desc, "configurable", t.into());
                let uk = v8_str(scope, prop_name);
                let _ = call_method(
                    scope,
                    oc,
                    "defineProperty",
                    &[proto.into(), uk.into(), desc.into()],
                );
            }
        }
        seal_iface(scope, ctor, proto);
        def_ev_handler(scope, proto, "onreadystatechange", true);
        let _ = call_global(scope, global, "_markNative", &[ctor.into()]);
    }
    super::xhr_resp_d1n::patch_xhr_and_formdata_idl(scope, global);
}
