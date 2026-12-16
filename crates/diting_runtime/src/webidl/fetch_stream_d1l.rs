//! Streaming `ReadableStream` body adapter for abortable live `fetch()` responses.

use super::blob_form_d1e::{call_method, get_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use v8::Local;

pub(super) fn verify_fetch_sri(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    payload: Local<'_, v8::Value>,
    is_b64: bool,
    integrity: &str,
) -> bool {
    if integrity.trim().is_empty() {
        return true;
    }
    get_prop(scope, global, "_OPS")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ops| {
            let bv = v8::Boolean::new(scope, is_b64);
            let iv = v8_str(scope, integrity);
            call_method(
                scope,
                ops,
                "op_sri_verify",
                &[payload, bv.into(), iv.into()],
            )
        })
        .is_none_or(|v| v.boolean_value(scope))
}

pub(super) fn make_streaming_fetch_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ops_arg: Option<Local<'_, v8::Value>>,
    stream_id: Local<'_, v8::Value>,
    signal: Option<Local<'_, v8::Value>>,
    rt_meta: Option<Local<'_, v8::Value>>,
) -> Local<'s, v8::Value> {
    let factory = match get_prop(scope, global, "__diting_mkFetchStreamBody")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        Some(f) => f,
        None => {
            let Some(fc) = get_prop(scope, global, "Function")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            else {
                return v8::null(scope).into();
            };
            let src = r#"
                const ops = opsArg || globalThis._OPS || (globalThis.Deno && globalThis.Deno.core && globalThis.Deno.core.ops);
                const sid = String(streamId);
                let ended = false;
                let rtRecorded = false;
                let totalBytes = 0;
                let ctrlRef = null;
                const recordRtOnce = () => {
                    if (rtRecorded || !rtMeta) return;
                    rtRecorded = true;
                    try {
                        const p = rtMeta.parsed;
                        if (p) {
                            p.decodedBodySize = totalBytes;
                            if (!p.encodedBodySize) p.encodedBodySize = totalBytes;
                        }
                        if (typeof globalThis.__recordFetchTiming === 'function') {
                            globalThis.__recordFetchTiming(rtMeta.t0, rtMeta.url, rtMeta.init, p);
                        }
                    } catch (_) {}
                };
                const abortReason = () => {
                    if (signal && signal.reason !== undefined) return signal.reason;
                    return new DOMException('The operation was aborted.', 'AbortError');
                };
                const fireAbortOp = () => {
                    if (ended) return;
                    ended = true;
                    recordRtOnce();
                    if (ops && typeof ops.op_fetch_url === 'function') {
                        try {
                            const p = ops.op_fetch_url(sid, '__DITING_STREAM_ABORT', '{}', '', '', '', '', '');
                            if (p && typeof p.catch === 'function') p.catch(() => {});
                        } catch (_) {}
                    }
                };
                const onAbort = () => {
                    const err = abortReason();
                    fireAbortOp();
                    if (ctrlRef) {
                        try { ctrlRef.error(err); } catch (_) {}
                    }
                };
                return new ReadableStream({
                    type: 'bytes',
                    start(ctrl) {
                        ctrlRef = ctrl;
                        if (signal && signal.aborted) {
                            onAbort();
                            return;
                        }
                        if (signal && typeof signal.addEventListener === 'function') {
                            signal.addEventListener('abort', onAbort, { once: true });
                        }
                    },
                    pull(ctrl) {
                        if (ended) return;
                        if (signal && signal.aborted) {
                            onAbort();
                            return;
                        }
                        if (!ops || typeof ops.op_fetch_url !== 'function') {
                            ended = true;
                            recordRtOnce();
                            ctrl.close();
                            return;
                        }
                        return ops.op_fetch_url(sid, '__DITING_STREAM_READ', '{}', '', '', '', '', '').then((raw) => {
                            if (ended) return;
                            const msg = JSON.parse(raw);
                            if (msg.aborted) {
                                onAbort();
                                return;
                            }
                            if (msg.error) {
                                ended = true;
                                if (signal && typeof signal.removeEventListener === 'function') {
                                    signal.removeEventListener('abort', onAbort);
                                }
                                recordRtOnce();
                                ctrl.error(new TypeError(msg.error));
                                return;
                            }
                            if (msg.bodyBase64) {
                                const chunk = globalThis._base64ToUint8Array(msg.bodyBase64);
                                totalBytes += chunk.byteLength;
                                ctrl.enqueue(chunk);
                            }
                            if (msg.done) {
                                ended = true;
                                if (signal && typeof signal.removeEventListener === 'function') {
                                    signal.removeEventListener('abort', onAbort);
                                }
                                recordRtOnce();
                                ctrl.close();
                                if (ctrl.byobRequest) {
                                    try { ctrl.byobRequest.respond(0); } catch (_) {}
                                }
                                return;
                            }
                        }, (e) => {
                            if (ended) return;
                            ended = true;
                            if (signal && typeof signal.removeEventListener === 'function') {
                                signal.removeEventListener('abort', onAbort);
                            }
                            recordRtOnce();
                            ctrl.error(e);
                        });
                    },
                    cancel() {
                        if (signal && typeof signal.removeEventListener === 'function') {
                            signal.removeEventListener('abort', onAbort);
                        }
                        fireAbortOp();
                    },
                }, { highWaterMark: 1 });
            "#;
            let params: [Local<v8::Value>; 5] = [
                v8_str(scope, "opsArg").into(),
                v8_str(scope, "streamId").into(),
                v8_str(scope, "signal").into(),
                v8_str(scope, "rtMeta").into(),
                v8_str(scope, src).into(),
            ];
            let Some(f) = crate::vm::with_internal_codegen_allowed(scope, |s| {
                fc.new_instance(s, &params)
                    .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())
            }) else {
                return v8::null(scope).into();
            };
            install_hidden_val(scope, global, "__diting_mkFetchStreamBody", f.into());
            f
        }
    };
    let ops_v = ops_arg.unwrap_or_else(|| v8::undefined(scope).into());
    let sig_v = signal.unwrap_or_else(|| v8::undefined(scope).into());
    let rt_v = rt_meta.unwrap_or_else(|| v8::undefined(scope).into());
    factory
        .call(scope, global.into(), &[ops_v, stream_id, sig_v, rt_v])
        .unwrap_or_else(|| v8::null(scope).into())
}

/// Validate `RequestInit.priority` enum and `GET`/`HEAD` body prohibition for `fetch()`.
/// Returns `Some(TypeError)` when invalid.
pub(super) fn validate_fetch_priority_and_body<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    init: Local<'_, v8::Object>,
    req_obj: Option<Local<'_, v8::Object>>,
    method: &str,
) -> Option<Local<'s, v8::Value>> {
    if method
        .as_bytes()
        .get(..9)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"__diting_"))
    {
        let m = v8_str(
            scope,
            &format!("Failed to execute 'fetch': '{method}' is not a valid HTTP method."),
        );
        return Some(v8::Exception::type_error(scope, m));
    }
    if let Some(pv) = get_prop(scope, init, "priority").filter(|v| !v.is_undefined()) {
        let ps = pv.to_rust_string_lossy(scope);
        if !matches!(ps.as_str(), "high" | "low" | "auto") {
            let m = v8_str(
                scope,
                &format!("Failed to execute 'fetch': Failed to read the 'priority' property from 'RequestInit': The provided value '{ps}' is not a valid enum value of type FetchPriority."),
            );
            return Some(v8::Exception::type_error(scope, m));
        }
    }
    if matches!(method, "GET" | "HEAD") {
        let has_init_body =
            get_prop(scope, init, "body").is_some_and(|v| !v.is_null_or_undefined());
        let has_req_body = !has_init_body
            && req_obj.is_some_and(|r| {
                get_prop(scope, r, "body").is_some_and(|v| !v.is_null_or_undefined())
            });
        if has_init_body || has_req_body {
            let m = v8_str(
                scope,
                "Failed to execute 'fetch': Request with GET/HEAD method cannot have body.",
            );
            return Some(v8::Exception::type_error(scope, m));
        }
    }
    None
}

/// Build a Fetch §5.5 validated `Request` from `(input, init)` before checking
/// `signal.aborted`, and copy internal `PRIV_FETCH_*` symbols onto a clean
/// metadata object so `fetch()` inherits `Request`'s URL/mode/method/header
/// guard validation without leaking unguarded `init.headers` or re-reading `init.body`.
pub(super) fn build_validated_fetch_req<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    input: Local<'s, v8::Value>,
    orig_init: Option<Local<'s, v8::Object>>,
) -> Result<(Local<'s, v8::Object>, Local<'s, v8::Object>), Local<'s, v8::Value>> {
    let Some(req_ctor) =
        get_prop(scope, global, "Request").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        let m = v8_str(scope, "Request constructor unavailable");
        return Err(v8::Exception::type_error(scope, m));
    };
    let validated = {
        v8::tc_scope!(let tc, scope);
        let res = match orig_init {
            Some(io) => req_ctor.new_instance(tc, &[input, io.into()]),
            None => req_ctor.new_instance(tc, &[input]),
        };
        if tc.has_caught() {
            let ex = tc.exception().unwrap_or_else(|| {
                let m = v8_str(tc, "Failed to construct 'Request'");
                v8::Exception::type_error(tc, m)
            });
            tc.reset();
            if let Ok(eo) = Local::<v8::Object>::try_from(ex) {
                if let Some(msg) = get_prop(tc, eo, "message")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(tc))
                {
                    if let Some(stripped) =
                        msg.strip_prefix("Failed to construct 'Request': Failed to parse URL")
                    {
                        let m = v8_str(tc, &format!("Failed to parse URL{stripped}"));
                        return Err(v8::Exception::type_error(tc, m));
                    }
                }
            }
            return Err(ex);
        }
        match res {
            Some(r) => r,
            None => {
                let m = v8_str(tc, "Failed to construct 'Request'");
                return Err(v8::Exception::type_error(tc, m));
            }
        }
    };
    let meta = v8::Object::new(scope);
    let has_explicit_signal = orig_init
        .and_then(|io| get_prop(scope, io, "signal"))
        .is_some_and(|v| !v.is_null_or_undefined())
        || get_prop(scope, global, "Request")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .is_some_and(|c| {
                c.is_function() && super::event_hooks_d1j::is_instance_of_ctor(scope, input, c)
            });
    if has_explicit_signal {
        super::v8_util::set_priv_bool(
            scope,
            meta,
            super::v8_util::PRIV_FETCH_EXPLICIT_SIGNAL,
            true,
        );
    }
    if let Some(io) = orig_init {
        if let Some(rs_ctor) = get_prop(scope, global, "ReadableStream")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|c| c.is_function())
        {
            if let Some(bv) = get_prop(scope, io, "body") {
                if super::event_hooks_d1j::is_instance_of_ctor(scope, bv, rs_ctor) {
                    super::v8_util::set_priv_bool(scope, meta, "diting:fetch_stream_upload", true);
                    super::v8_util::set_priv_val(scope, meta, "diting:fetch_upload_stream", bv);
                }
            }
        }
        for sym in [
            super::v8_util::PRIV_FETCH_SW_HOP,
            super::v8_util::PRIV_FETCH_RESOURCE_TYPE,
            super::v8_util::PRIV_FETCH_WORKER_WID,
            super::v8_util::PRIV_SW_REDIR_COUNT,
        ] {
            if let Some(v) = super::v8_util::get_priv_val(scope, io, sym) {
                super::v8_util::set_priv_val(scope, meta, sym, v);
            }
        }
        for sym in [
            super::v8_util::PRIV_FETCH_SKIP_DOC_CSP,
            super::v8_util::PRIV_FETCH_WORKER_OPAQUE,
            super::v8_util::PRIV_FETCH_FORCE_PREFLIGHT,
        ] {
            if super::v8_util::get_priv_bool(scope, io, sym) {
                super::v8_util::set_priv_bool(scope, meta, sym, true);
            }
        }
    }
    Ok((validated, meta))
}

pub(super) fn make_boundary(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> String {
    let rand_hex = get_prop(scope, global, "Math")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|m| call_method(scope, m, "random", &[]))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|n| {
            let r16 = v8::Integer::new(scope, 16);
            call_method(scope, n, "toString", &[r16.into()])
        })
        .map(|v| {
            let s = v.to_rust_string_lossy(scope);
            s.get(2..).unwrap_or(&s).to_string()
        })
        .unwrap_or_else(|| "a1b2c3".to_string());
    let now_hex = get_prop(scope, global, "Date")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| call_method(scope, d, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .map(|n| format!("{:x}", n as u64))
        .unwrap_or_else(|| "0".to_string());
    format!("----ditingFormBoundary{rand_hex}{now_hex}")
}

pub(super) fn fetch_input_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    input: Local<'_, v8::Value>,
) -> Option<String> {
    use super::event_hooks_d1j::is_instance_of_ctor;
    let mut url = if input.is_string() {
        input.to_rust_string_lossy(scope)
    } else {
        let is_req = get_prop(scope, global, "Request")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, input, c));
        if is_req {
            Local::<v8::Object>::try_from(input)
                .ok()
                .and_then(|o| get_prop(scope, o, "url"))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default()
        } else {
            let is_url = get_prop(scope, global, "URL")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, input, c));
            if is_url {
                Local::<v8::Object>::try_from(input)
                    .ok()
                    .and_then(|o| get_prop(scope, o, "href"))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            } else {
                input.to_string(scope)?.to_rust_string_lossy(scope)
            }
        }
    };
    let low = url.trim_start();
    let is_local_scheme = low
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:") || p.eq_ignore_ascii_case("blob:"));
    if !is_local_scheme {
        let inc = super::iframe_nav_d1n::active_incumbent_window(scope, global);
        let base_s = super::iframe_nav_d1n::window_base_url(scope, global, inc);
        v8::tc_scope!(let tc, scope);
        if let Some(uct) =
            get_prop(tc, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let uv = v8_str(tc, &url);
            let bv = v8_str(tc, &base_s);
            if let Some(u) = uct.new_instance(tc, &[uv.into(), bv.into()]) {
                if let Some(h) = get_prop(tc, u, "href") {
                    url = h.to_rust_string_lossy(tc);
                }
            }
        }
    }
    Some(url)
}

pub(super) fn has_header_ci(
    scope: &mut v8::PinScope<'_, '_>,
    hdr_obj: Local<'_, v8::Object>,
    want_lower: &str,
) -> bool {
    let Some(keys) = hdr_obj.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
    else {
        return false;
    };
    for i in 0..keys.length() {
        if let Some(k) = keys.get_index(scope, i) {
            if k.to_rust_string_lossy(scope)
                .eq_ignore_ascii_case(want_lower)
            {
                return true;
            }
        }
    }
    false
}
