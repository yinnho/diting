//! Phase D1l: Native `globalThis.fetch` + `__ditingFetchShim` + `_initiatorHint`
//! (sync URL parse gate, AbortSignal pre-check & race, data:/blob: local task
//! hop, FormData/URLSearchParams/Blob/TypedArray body encoding, `#226`/`#240`
//! settlement chain over `op_fetch_url`).
//!
//! Replaces: `fetch.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::mk_fn;
use super::event_hooks_d1j::is_instance_of_ctor;
use super::fetch_helpers_d1j::{
    encode_base64, escape_multipart_name, filter_fetch_response_headers,
    normalize_multipart_newlines, read_bytes_from_val, serialize_multipart_parts, MultipartPart,
    MultipartPartVal,
};
use super::fetch_stream_d1l::{make_boundary, make_streaming_fetch_body, verify_fetch_sri};
use super::finalize_window::RawCb;
use super::tail_dom_canvas::{alloc_patch_slot, read_patch_slot};

pub(crate) fn fetch_d1l_external_refs() -> [RawCb; 3] {
    [cb_fetch_entry, cb_fetch_step, cb_fetch_promise_exec]
}

const STANDARD_METHODS: &[&str] = &[
    "CONNECT", "DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT", "TRACE",
];

const REFERRER_POLICIES: &[&str] = &[
    "",
    "no-referrer",
    "no-referrer-when-downgrade",
    "same-origin",
    "origin",
    "strict-origin",
    "origin-when-cross-origin",
    "strict-origin-when-cross-origin",
    "unsafe-url",
];

// Shared state slot layout (Array len 1):
// 0: _OPS Object (Deno.core.ops captured at install time)

fn fetch_ops<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Object>> {
    read_patch_slot(scope, global, slot)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|a| a.get_index(scope, 0))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn p_reject<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    err: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let pctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, pctor, "reject", &[err])
}

fn fetch_input_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    input: Local<'_, v8::Value>,
) -> Option<String> {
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

fn has_header_ci(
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

#[allow(clippy::too_many_arguments)]
fn continue_network_fetch<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    input: Local<'s, v8::Value>,
    init: Local<'s, v8::Object>,
    url: &str,
    method: &str,
    signal: Option<Local<'s, v8::Value>>,
    rt_t0: f64,
    rt_init: &str,
    body_override: Option<Local<'s, v8::Value>>,
) -> Option<Local<'s, v8::Value>> {
    let is_req = get_prop(scope, global, "Request")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, input, c));
    let req_obj = if is_req {
        Local::<v8::Object>::try_from(input).ok()
    } else {
        None
    };

    // Build hdrObj
    let hsrc = get_prop(scope, init, "headers")
        .filter(|v| !v.is_undefined())
        .or_else(|| req_obj.and_then(|r| get_prop(scope, r, "headers")));
    let hdr_obj = v8::Object::new(scope);
    if let Some(hs) = hsrc.filter(|v| !v.is_undefined()) {
        let hdrs_ctor = get_prop(scope, global, "Headers")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok());
        let is_hdrs = hdrs_ctor.is_some_and(|c| is_instance_of_ctor(scope, hs, c.into()));
        let norm_res = if is_hdrs {
            Ok(Local::<v8::Object>::try_from(hs).ok())
        } else {
            v8::tc_scope!(let tc, scope);
            let inst = hdrs_ctor.and_then(|c| c.new_instance(tc, &[hs]));
            if tc.has_caught() {
                let ex = tc.exception();
                tc.reset();
                Err(ex)
            } else {
                Ok(inst)
            }
        };
        let norm_hdrs = match norm_res {
            Ok(nh) => nh,
            Err(Some(ex)) => return p_reject(scope, global, ex),
            Err(None) => None,
        };
        if let Some(nh) = norm_hdrs {
            if let Some(it) = call_method(scope, nh, "entries", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                while let Some(step) = call_method(scope, it, "next", &[])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if get_prop(scope, step, "done").is_some_and(|v| v.boolean_value(scope)) {
                        break;
                    }
                    if let Some(pair) = get_prop(scope, step, "value")
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        if let (Some(k), Some(v)) =
                            (pair.get_index(scope, 0), pair.get_index(scope, 1))
                        {
                            let _ = hdr_obj.set(scope, k, v);
                        }
                    }
                }
            }
        }
    }

    let raw_body = body_override
        .or_else(|| get_prop(scope, init, "body"))
        .filter(|v| !v.is_null_or_undefined());
    let mut body_str = String::new();
    let mut body_is_b64 = false;

    if let Some(bv) = raw_body {
        let is_fd = get_prop(scope, global, "FormData")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, bv, c));
        let is_usp = !is_fd
            && get_prop(scope, global, "URLSearchParams")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, bv, c));
        let is_blob = !is_fd
            && !is_usp
            && get_prop(scope, global, "Blob")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, bv, c));

        if is_fd {
            let base_boundary = make_boundary(scope, global);
            let mut parts: Vec<MultipartPart> = Vec::new();
            if let Ok(fd_obj) = Local::<v8::Object>::try_from(bv) {
                if let Some(it) = call_method(scope, fd_obj, "entries", &[])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    while let Some(step) = call_method(scope, it, "next", &[])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if get_prop(scope, step, "done").is_some_and(|v| v.boolean_value(scope)) {
                            break;
                        }
                        let Some(pair) = get_prop(scope, step, "value")
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        else {
                            continue;
                        };
                        let raw_k = pair
                            .get_index(scope, 0)
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        let norm_k = normalize_multipart_newlines(&raw_k);
                        let escaped_name = escape_multipart_name(norm_k.as_bytes());
                        let v = pair
                            .get_index(scope, 1)
                            .unwrap_or_else(|| v8::undefined(scope).into());
                        let blob_bytes = Local::<v8::Object>::try_from(v)
                            .ok()
                            .and_then(|o| get_prop(scope, o, "_bytes"))
                            .filter(|b| b.is_uint8_array())
                            .map(|b| read_bytes_from_val(scope, b));
                        if let Some(bb) = blob_bytes {
                            let vo = Local::<v8::Object>::try_from(v).unwrap();
                            // Per HTML multipart serialization (and moli-multipart),
                            // filenames are percent-escaped (%0A/%0D/%22) without
                            // normalizing bare \n or \r to \r\n first.
                            let fname = get_prop(scope, vo, "name")
                                .filter(|x| !x.is_null_or_undefined())
                                .map(|x| x.to_rust_string_lossy(scope))
                                .unwrap_or_else(|| "blob".to_string());
                            let escaped_filename = escape_multipart_name(fname.as_bytes());
                            let ftype = get_prop(scope, vo, "type")
                                .filter(|x| x.boolean_value(scope))
                                .map(|x| x.to_rust_string_lossy(scope))
                                .filter(|s| !s.is_empty())
                                .unwrap_or_else(|| "application/octet-stream".to_string());
                            parts.push(MultipartPart {
                                escaped_name,
                                value: MultipartPartVal::Blob {
                                    escaped_filename,
                                    content_type: ftype,
                                    bytes: bb,
                                },
                            });
                        } else {
                            let vs = v.to_rust_string_lossy(scope);
                            let norm_v = normalize_multipart_newlines(&vs);
                            parts.push(MultipartPart {
                                escaped_name,
                                value: MultipartPartVal::Text(norm_v.into_bytes()),
                            });
                        }
                    }
                }
            }
            let (raw, boundary) = serialize_multipart_parts(&parts, &base_boundary);
            body_str = encode_base64(&raw);
            body_is_b64 = true;
            if !has_header_ci(scope, hdr_obj, "content-type") {
                let ct = v8_str(scope, &format!("multipart/form-data; boundary={boundary}"));
                set_prop(scope, hdr_obj, "content-type", ct.into());
            }
        } else if is_usp {
            if let Ok(uo) = Local::<v8::Object>::try_from(bv) {
                body_str = call_method(scope, uo, "toString", &[])
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
            }
            if !has_header_ci(scope, hdr_obj, "content-type") {
                let ct = v8_str(scope, "application/x-www-form-urlencoded;charset=UTF-8");
                set_prop(scope, hdr_obj, "content-type", ct.into());
            }
        } else if is_blob {
            if let Ok(bo) = Local::<v8::Object>::try_from(bv) {
                if let Some(bt) = get_prop(scope, bo, "type")
                    .filter(|v| v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
                {
                    if !has_header_ci(scope, hdr_obj, "content-type") {
                        let btv = v8_str(scope, &bt);
                        set_prop(scope, hdr_obj, "content-type", btv.into());
                    }
                }
                if let Some(bb) =
                    get_prop(scope, bo, "_bytes").map(|v| read_bytes_from_val(scope, v))
                {
                    body_str = encode_base64(&bb);
                }
            }
            body_is_b64 = true;
        } else if bv.is_array_buffer() || bv.is_array_buffer_view() {
            let bytes = read_bytes_from_val(scope, bv);
            body_str = encode_base64(&bytes);
            body_is_b64 = true;
        } else {
            body_str = bv.to_rust_string_lossy(scope);
            if !has_header_ci(scope, hdr_obj, "content-type") {
                let ct = v8_str(scope, "text/plain;charset=UTF-8");
                set_prop(scope, hdr_obj, "content-type", ct.into());
            }
        }
    }

    if body_is_b64 && !body_str.is_empty() {
        let one = v8_str(scope, "1");
        set_prop(scope, hdr_obj, "__diting_body_b64", one.into());
    }
    if let Some(sh) = get_prop(scope, init, "__diting_sw_hop").filter(|v| v.is_string()) {
        set_prop(scope, hdr_obj, "__diting_sw_hop", sh);
    }
    let hdrs_json =
        v8::json::stringify(scope, hdr_obj.into()).unwrap_or_else(|| v8_str(scope, "{}"));

    let init_mode_opt = get_prop(scope, init, "mode")
        .filter(|v| !v.is_undefined())
        .map(|v| v.to_rust_string_lossy(scope));
    if init_mode_opt.as_deref() == Some("navigate") {
        let m = v8_str(
            scope,
            "Failed to execute 'fetch': Cannot construct a Request with a RequestInit whose mode member is set as 'navigate'.",
        );
        let err = v8::Exception::type_error(scope, m);
        return p_reject(scope, global, err);
    }
    let fetch_mode = init_mode_opt
        .or_else(|| {
            req_obj
                .and_then(|r| get_prop(scope, r, "mode"))
                .filter(|v| !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_else(|| "cors".to_string());
    if !matches!(
        fetch_mode.as_str(),
        "same-origin" | "no-cors" | "cors" | "navigate"
    ) {
        let m = v8_str(
            scope,
            &format!("Failed to execute 'fetch': '{fetch_mode}' is not a valid RequestMode value"),
        );
        let err = v8::Exception::type_error(scope, m);
        return p_reject(scope, global, err);
    }
    if fetch_mode == "no-cors" && !matches!(method, "GET" | "HEAD" | "POST") {
        let m = v8_str(
            scope,
            &format!("Failed to execute 'fetch': '{method}' is unsupported in no-cors mode."),
        );
        let err = v8::Exception::type_error(scope, m);
        return p_reject(scope, global, err);
    }

    let fetch_redirect = get_prop(scope, init, "redirect")
        .filter(|v| !v.is_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .or_else(|| {
            req_obj
                .and_then(|r| get_prop(scope, r, "redirect"))
                .filter(|v| !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_else(|| "follow".to_string());
    if !matches!(fetch_redirect.as_str(), "follow" | "error" | "manual") {
        let m = v8_str(
            scope,
            &format!(
                "Failed to execute 'fetch': '{fetch_redirect}' is not a valid RequestRedirect value"
            ),
        );
        let err = v8::Exception::type_error(scope, m);
        return p_reject(scope, global, err);
    }

    let fetch_creds = get_prop(scope, init, "credentials")
        .filter(|v| !v.is_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .or_else(|| {
            req_obj
                .and_then(|r| get_prop(scope, r, "credentials"))
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_else(|| "same-origin".to_string());
    if !matches!(fetch_creds.as_str(), "omit" | "same-origin" | "include") {
        let m = v8_str(
            scope,
            &format!(
                "Failed to execute 'fetch': '{fetch_creds}' is not a valid RequestCredentials value"
            ),
        );
        let err = v8::Exception::type_error(scope, m);
        return p_reject(scope, global, err);
    }

    let fetch_ref_pol = get_prop(scope, init, "referrerPolicy")
        .filter(|v| !v.is_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .or_else(|| {
            req_obj
                .and_then(|r| get_prop(scope, r, "referrerPolicy"))
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_default();
    if !REFERRER_POLICIES.contains(&fetch_ref_pol.as_str()) {
        let m = v8_str(
            scope,
            &format!(
                "Failed to execute 'fetch': '{fetch_ref_pol}' is not a valid ReferrerPolicy value"
            ),
        );
        let err = v8::Exception::type_error(scope, m);
        return p_reject(scope, global, err);
    }

    let fetch_ref = get_prop(scope, init, "referrer")
        .filter(|v| !v.is_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .or_else(|| {
            req_obj
                .and_then(|r| get_prop(scope, r, "referrer"))
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_else(|| "about:client".to_string());

    let fetch_integrity = get_prop(scope, init, "integrity")
        .filter(|v| !v.is_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .or_else(|| {
            req_obj
                .and_then(|r| get_prop(scope, r, "integrity"))
                .filter(|v| !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_default();

    let inc_win = super::iframe_nav_d1n::active_incumbent_window(scope, global);
    let page_origin = super::iframe_nav_d1n::window_origin(scope, global, inc_win, "");
    let inc_val: Local<v8::Value> = inc_win
        .map(Into::into)
        .unwrap_or_else(|| v8::undefined(scope).into());

    let seq = get_prop(scope, global, "__fetchKeySeq")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        + 1;
    let sv = v8::Integer::new(scope, seq);
    set_prop(scope, global, "__fetchKeySeq", sv.into());
    let fk_s = format!("fk{seq}");
    let fk_v = v8_str(scope, &fk_s);

    let ops = fetch_ops(scope, global, slot)?;
    let uv = v8_str(scope, url);
    let mv = v8_str(scope, method);
    let bv = v8_str(scope, &body_str);
    let ov = v8_str(scope, &page_origin);
    let modv = v8_str(scope, &fetch_mode);
    let crv = v8_str(scope, &fetch_creds);
    let st_flag = if signal.is_some() && fetch_integrity.trim().is_empty() {
        "\0stream"
    } else {
        ""
    };
    let ref_pack = v8_str(
        scope,
        &format!("{fetch_ref_pol}\0{fetch_ref}\0{fk_s}\0{fetch_redirect}{st_flag}"),
    );

    let op_call = call_method(
        scope,
        ops,
        "op_fetch_url",
        &[
            uv.into(),
            mv.into(),
            hdrs_json.into(),
            bv.into(),
            ov.into(),
            modv.into(),
            crv.into(),
            ref_pack.into(),
        ],
    )
    .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;

    let box_res = v8::Array::new(scope, 2);
    let pctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let exec = mk_fn(scope, cb_fetch_promise_exec, "", 2, box_res.into());
    let outer = pctor.new_instance(scope, &[exec.into()])?;
    let res_outer = box_res.get_index(scope, 0)?;
    let rej_outer = box_res.get_index(scope, 1)?;

    if let Some(inflight) = get_prop(scope, global, "__inflightFetches")
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let entry = v8::Object::new(scope);
        set_prop(scope, entry, "resolveOuter", res_outer);
        set_prop(scope, entry, "rejectOuter", rej_outer);
        let _ = inflight.set(scope, fk_v.into(), entry.into());
    }
    let st_armed = v8_str(scope, "armed");
    let _ = call_global(
        scope,
        global,
        "_fetchStage",
        &[st_armed.into(), fk_v.into()],
    );
    let _ = call_global(scope, global, "__armFetchProbeHeartbeat", &[]);

    let ok_ctx = v8::Array::new(scope, 4);
    let k2 = v8::Integer::new(scope, 2);
    ok_ctx.set_index(scope, 0, k2.into());
    ok_ctx.set_index(scope, 1, fk_v.into());
    ok_ctx.set_index(scope, 2, res_outer);
    ok_ctx.set_index(scope, 3, inc_val);
    let op_ok = mk_fn(scope, cb_fetch_step, "", 1, ok_ctx.into());

    let er_ctx = v8::Array::new(scope, 4);
    let k3 = v8::Integer::new(scope, 3);
    er_ctx.set_index(scope, 0, k3.into());
    er_ctx.set_index(scope, 1, fk_v.into());
    er_ctx.set_index(scope, 2, rej_outer);
    er_ctx.set_index(scope, 3, inc_val);
    let op_er = mk_fn(scope, cb_fetch_step, "", 1, er_ctx.into());
    if let (Ok(pr), Ok(f1), Ok(f2)) = (
        Local::<v8::Promise>::try_from(Local::<v8::Value>::from(op_call)),
        Local::<v8::Function>::try_from(Local::<v8::Value>::from(op_ok)),
        Local::<v8::Function>::try_from(Local::<v8::Value>::from(op_er)),
    ) {
        let _ = pr.then2(scope, f1, f2);
    } else {
        let _ = call_method(scope, op_call, "then", &[op_ok.into(), op_er.into()]);
    }

    let raced: Local<v8::Object> = if let Some(sig) = signal.filter(|v| v.boolean_value(scope)) {
        call_global(scope, global, "_raceAbortSignal", &[sig, outer.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap_or(outer)
    } else {
        outer
    };

    let res_ctx = v8::Array::new(scope, 10);
    let k4 = v8::Integer::new(scope, 4);
    let t0_v = v8::Number::new(scope, rt_t0);
    let init_v = v8_str(scope, rt_init);
    let integ_v = v8_str(scope, &fetch_integrity);
    res_ctx.set_index(scope, 0, k4.into());
    res_ctx.set_index(scope, 1, fk_v.into());
    res_ctx.set_index(scope, 2, t0_v.into());
    res_ctx.set_index(scope, 3, uv.into());
    res_ctx.set_index(scope, 4, init_v.into());
    res_ctx.set_index(scope, 5, modv.into());
    res_ctx.set_index(scope, 6, crv.into());
    res_ctx.set_index(scope, 7, integ_v.into());
    if let Some(sig) = signal.filter(|v| v.boolean_value(scope)) {
        res_ctx.set_index(scope, 8, sig);
    }
    res_ctx.set_index(scope, 9, ops.into());
    let on_res = mk_fn(scope, cb_fetch_step, "", 1, res_ctx.into());

    let thr_ctx = v8::Array::new(scope, 5);
    let k5 = v8::Integer::new(scope, 5);
    thr_ctx.set_index(scope, 0, k5.into());
    thr_ctx.set_index(scope, 1, fk_v.into());
    thr_ctx.set_index(scope, 2, t0_v.into());
    thr_ctx.set_index(scope, 3, uv.into());
    thr_ctx.set_index(scope, 4, init_v.into());
    let on_thr = mk_fn(scope, cb_fetch_step, "", 1, thr_ctx.into());

    if let (Ok(pr), Ok(f1), Ok(f2)) = (
        Local::<v8::Promise>::try_from(Local::<v8::Value>::from(raced)),
        Local::<v8::Function>::try_from(Local::<v8::Value>::from(on_res)),
        Local::<v8::Function>::try_from(Local::<v8::Value>::from(on_thr)),
    ) {
        pr.then2(scope, f1, f2).map(Into::into)
    } else {
        call_method(scope, raced, "then", &[on_res.into(), on_thr.into()])
    }
}

unsafe extern "C" fn cb_fetch_promise_exec(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(b) = Local::<v8::Array>::try_from(args.data()) {
        b.set_index(scope, 0, args.get(0));
        b.set_index(scope, 1, args.get(1));
    }
}

unsafe extern "C" fn cb_fetch_step(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let kind = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    match kind {
        // 0: local data: URL scheduled task
        0 => {
            // [0: 0, 1: url, 2: t0, 3: rtInit, 4: res, 5: rej]
            let (Some(uv), Some(t0), Some(init_v), Some(res_f), Some(rej_f)) = (
                ctx.get_index(scope, 1),
                ctx.get_index(scope, 2),
                ctx.get_index(scope, 3),
                ctx.get_index(scope, 4)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                ctx.get_index(scope, 5)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) else {
                return;
            };
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let parsed = {
                v8::tc_scope!(let tc, scope);
                let r = call_global(tc, global, "_dataUrlBytes", &[uv]);
                if tc.has_caught() {
                    let ex = tc.exception();
                    tc.reset();
                    Err(ex)
                } else {
                    Ok(r)
                }
            };
            let r_obj = match parsed {
                Ok(Some(v)) if v.is_object() => Local::<v8::Object>::try_from(v).unwrap(),
                Err(ex) => {
                    let nv: Local<v8::Value> = v8::null(scope).into();
                    let _ =
                        call_global(scope, global, "__recordFetchTiming", &[t0, uv, init_v, nv]);
                    let e = ex.unwrap_or(undef);
                    let _ = rej_f.call(scope, undef, &[e]);
                    return;
                }
                _ => return,
            };
            let bytes = get_prop(scope, r_obj, "bytes").unwrap_or(undef);
            let integ = ctx
                .get_index(scope, 6)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !integ.trim().is_empty() {
                let raw_vec = read_bytes_from_val(scope, bytes);
                let b64 = v8_str(scope, &encode_base64(&raw_vec));
                if !verify_fetch_sri(scope, global, b64.into(), true, &integ) {
                    let nv: Local<v8::Value> = v8::null(scope).into();
                    let _ =
                        call_global(scope, global, "__recordFetchTiming", &[t0, uv, init_v, nv]);
                    let msg = v8_str(scope, "Failed to fetch: Subresource Integrity check failed");
                    let err = v8::Exception::type_error(scope, msg);
                    let _ = rej_f.call(scope, undef, &[err]);
                    return;
                }
            }
            let mime = get_prop(scope, r_obj, "mime").unwrap_or_else(|| v8_str(scope, "").into());
            let blen = Local::<v8::Object>::try_from(bytes)
                .ok()
                .and_then(|b| get_prop(scope, b, "length"))
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            let st_o = v8::Object::new(scope);
            let s200 = v8::Integer::new(scope, 200);
            set_prop(scope, st_o, "status", s200.into());
            let sz_o = v8::Object::new(scope);
            let z = v8::Integer::new(scope, 0);
            set_prop(scope, sz_o, "encodedBodySize", blen);
            set_prop(scope, sz_o, "decodedBodySize", blen);
            set_prop(scope, sz_o, "transferSize", z.into());
            let _ = call_global(
                scope,
                global,
                "__recordFetchTiming",
                &[t0, uv, init_v, st_o.into(), sz_o.into()],
            );
            let opts = v8::Object::new(scope);
            let hdrs = v8::Object::new(scope);
            set_prop(scope, hdrs, "content-type", mime);
            let ok_s = v8_str(scope, "OK");
            let basic = v8_str(scope, "basic");
            let fl = v8::Boolean::new(scope, false);
            set_prop(scope, opts, "status", s200.into());
            set_prop(scope, opts, "statusText", ok_s.into());
            set_prop(scope, opts, "headers", hdrs.into());
            set_prop(scope, opts, "type", basic.into());
            set_prop(scope, opts, "url", uv);
            set_prop(scope, opts, "redirected", fl.into());
            if let Some(resp) =
                call_global(scope, global, "__diting_mkResponse", &[bytes, opts.into()])
            {
                let _ = res_f.call(scope, undef, &[resp]);
            }
        }
        // 1: local blob: URL scheduled task
        1 => {
            // [0: 1, 1: url, 2: t0, 3: rtInit, 4: blob, 5: res, 6: rej]
            let (Some(uv), Some(t0), Some(init_v), Some(res_f), Some(rej_f)) = (
                ctx.get_index(scope, 1),
                ctx.get_index(scope, 2),
                ctx.get_index(scope, 3),
                ctx.get_index(scope, 5)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                ctx.get_index(scope, 6)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) else {
                return;
            };
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let blob = ctx
                .get_index(scope, 4)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let raw_b = blob
                .and_then(|b| get_prop(scope, b, "_bytes"))
                .filter(|v| v.is_uint8_array());
            let (Some(blob), Some(raw_b)) = (blob, raw_b) else {
                if let Some(ops) = get_prop(scope, global, "_OPS")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let gm = v8_str(scope, "GET");
                    let rs = v8_str(scope, "net::ERR_FILE_NOT_FOUND");
                    let _ = call_method(
                        scope,
                        ops,
                        "op_fetch_record_failure",
                        &[uv, gm.into(), rs.into()],
                    );
                }
                let nv: Local<v8::Value> = v8::null(scope).into();
                let _ = call_global(scope, global, "__recordFetchTiming", &[t0, uv, init_v, nv]);
                let msg = v8_str(scope, "Failed to fetch");
                let err = v8::Exception::type_error(scope, msg);
                let _ = rej_f.call(scope, undef, &[err]);
                return;
            };
            let copied = get_prop(scope, global, "Uint8Array")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|c| c.new_instance(scope, &[raw_b]))
                .map(Into::into)
                .unwrap_or(raw_b);
            let integ = ctx
                .get_index(scope, 7)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !integ.trim().is_empty() {
                let raw_vec = read_bytes_from_val(scope, copied);
                let b64 = v8_str(scope, &encode_base64(&raw_vec));
                if !verify_fetch_sri(scope, global, b64.into(), true, &integ) {
                    let nv: Local<v8::Value> = v8::null(scope).into();
                    let _ =
                        call_global(scope, global, "__recordFetchTiming", &[t0, uv, init_v, nv]);
                    let msg = v8_str(scope, "Failed to fetch: Subresource Integrity check failed");
                    let err = v8::Exception::type_error(scope, msg);
                    let _ = rej_f.call(scope, undef, &[err]);
                    return;
                }
            }
            let blen = Local::<v8::Object>::try_from(copied)
                .ok()
                .and_then(|b| get_prop(scope, b, "length"))
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            let st_o = v8::Object::new(scope);
            let s200 = v8::Integer::new(scope, 200);
            set_prop(scope, st_o, "status", s200.into());
            let sz_o = v8::Object::new(scope);
            let z = v8::Integer::new(scope, 0);
            set_prop(scope, sz_o, "encodedBodySize", blen);
            set_prop(scope, sz_o, "decodedBodySize", blen);
            set_prop(scope, sz_o, "transferSize", z.into());
            let _ = call_global(
                scope,
                global,
                "__recordFetchTiming",
                &[t0, uv, init_v, st_o.into(), sz_o.into()],
            );
            let hdrs = v8::Object::new(scope);
            if let Some(bt) = get_prop(scope, blob, "type").filter(|v| v.boolean_value(scope)) {
                set_prop(scope, hdrs, "content-type", bt);
            }
            let opts = v8::Object::new(scope);
            let ok_s = v8_str(scope, "OK");
            let basic = v8_str(scope, "basic");
            let fl = v8::Boolean::new(scope, false);
            set_prop(scope, opts, "status", s200.into());
            set_prop(scope, opts, "statusText", ok_s.into());
            set_prop(scope, opts, "headers", hdrs.into());
            set_prop(scope, opts, "type", basic.into());
            set_prop(scope, opts, "url", uv);
            set_prop(scope, opts, "redirected", fl.into());
            if let Some(resp) =
                call_global(scope, global, "__diting_mkResponse", &[copied, opts.into()])
            {
                let _ = res_f.call(scope, undef, &[resp]);
            }
        }
        // 2: opCall resolved(raw), 3: opCall rejected(e)
        2 | 3 => {
            if let (Some(fk), Some(cb)) = (
                ctx.get_index(scope, 1),
                ctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                let st = v8_str(scope, if kind == 2 { "opok" } else { "operr" });
                let _ = call_global(scope, global, "_fetchStage", &[st.into(), fk]);
                if let Some(m) = get_prop(scope, global, "__inflightFetches")
                    .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                {
                    let _ = m.delete(scope, fk);
                }
                let val = if kind == 2 {
                    args.get(0)
                } else {
                    let msg = v8_str(scope, "Failed to fetch");
                    v8::Exception::type_error(scope, msg)
                };
                let inc = ctx.get_index(scope, 3);
                settle_fetch_outer(scope, global, cb, val, inc);
            }
        }
        // 4: outer resolved(raw) -> build Response
        4 => {
            // [0: 4, 1: fk, 2: t0, 3: url, 4: rtInit, 5: fetchMode, 6: fetchCreds]
            let (Some(fk), Some(t0), Some(uv), Some(init_v), Some(mod_v)) = (
                ctx.get_index(scope, 1),
                ctx.get_index(scope, 2),
                ctx.get_index(scope, 3),
                ctx.get_index(scope, 4),
                ctx.get_index(scope, 5),
            ) else {
                return;
            };
            let creds_include = ctx
                .get_index(scope, 6)
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "include");
            let sr = v8_str(scope, "resume");
            let _ = call_global(scope, global, "_fetchStage", &[sr.into(), fk]);
            let Some(raw_s) = args.get(0).to_string(scope) else {
                return;
            };
            let Some(parsed) =
                v8::json::parse(scope, raw_s).and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let _ = call_global(
                scope,
                global,
                "__recordFetchTiming",
                &[t0, uv, init_v, parsed.into()],
            );
            if get_prop(scope, parsed, "blocked").is_some_and(|v| v.boolean_value(scope))
                || get_prop(scope, parsed, "corsBlocked").is_some_and(|v| v.boolean_value(scope))
            {
                throw_type_error(scope, "Failed to fetch");
                return;
            }
            let raw_status = get_prop(scope, parsed, "status")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let fmode = mod_v.to_rust_string_lossy(scope);
            let explicit_type = get_prop(scope, parsed, "responseType")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let cors_tainted =
                get_prop(scope, parsed, "corsTainted").is_some_and(|v| v.boolean_value(scope));
            let resp_type = if explicit_type == "opaqueredirect" {
                "opaqueredirect"
            } else if (cors_tainted && fmode == "no-cors") || raw_status == 0 {
                "opaque"
            } else if cors_tainted && fmode == "cors" {
                "cors"
            } else {
                "basic"
            };
            let is_null_filtered = matches!(resp_type, "opaque" | "opaqueredirect");
            let integ = ctx
                .get_index(scope, 7)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !integ.trim().is_empty() {
                if is_null_filtered {
                    throw_type_error(scope, "Failed to fetch: Subresource Integrity check failed");
                    return;
                }
                let (payload_v, is_b64) = if let Some(b64) =
                    get_prop(scope, parsed, "bodyBase64").filter(|v| v.is_string())
                {
                    (b64, true)
                } else {
                    (
                        get_prop(scope, parsed, "body").unwrap_or_else(|| v8_str(scope, "").into()),
                        false,
                    )
                };
                if !verify_fetch_sri(scope, global, payload_v, is_b64, &integ) {
                    throw_type_error(scope, "Failed to fetch: Subresource Integrity check failed");
                    return;
                }
            }
            let status = if is_null_filtered { 0 } else { raw_status };
            let resp_body = if matches!(status, 101 | 204 | 205 | 304) || is_null_filtered {
                v8::null(scope).into()
            } else if let Some(sid) = get_prop(scope, parsed, "streamId").filter(|v| v.is_number())
            {
                let sig = ctx.get_index(scope, 8);
                let ops_v = ctx.get_index(scope, 9);
                make_streaming_fetch_body(scope, global, ops_v, sid, sig)
            } else if let Some(b64) =
                get_prop(scope, parsed, "bodyBase64").filter(|v| v.boolean_value(scope))
            {
                call_global(scope, global, "_base64ToUint8Array", &[b64])
                    .unwrap_or_else(|| v8_str(scope, "").into())
            } else {
                get_prop(scope, parsed, "body")
                    .filter(|v| v.boolean_value(scope))
                    .unwrap_or_else(|| v8_str(scope, "").into())
            };
            let sresp = v8_str(scope, "resp");
            let _ = call_global(scope, global, "_fetchStage", &[sresp.into(), fk]);

            let opts = v8::Object::new(scope);
            let st_v: Local<v8::Value> = v8::Integer::new(scope, status).into();
            let empty_s = v8_str(scope, "");
            let hdrs: Local<v8::Value> = if is_null_filtered {
                v8::Object::new(scope).into()
            } else {
                let raw_hdrs = get_prop(scope, parsed, "headers")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .unwrap_or_else(|| v8::Object::new(scope));
                filter_fetch_response_headers(scope, raw_hdrs, resp_type == "cors", creds_include)
                    .into()
            };
            let rtv = v8_str(scope, resp_type);
            let (final_url, raw_url_opt): (Local<v8::Value>, Option<String>) =
                if resp_type == "opaque" {
                    (empty_s.into(), None)
                } else {
                    let raw_u = if resp_type == "opaqueredirect" {
                        get_prop(scope, parsed, "url")
                            .filter(|v| v.boolean_value(scope))
                            .unwrap_or(uv)
                            .to_rust_string_lossy(scope)
                    } else {
                        get_prop(scope, parsed, "final_url")
                            .filter(|v| v.boolean_value(scope))
                            .or_else(|| {
                                get_prop(scope, parsed, "url").filter(|v| v.boolean_value(scope))
                            })
                            .unwrap_or(uv)
                            .to_rust_string_lossy(scope)
                    };
                    let no_frag = raw_u.split('#').next().unwrap_or(&raw_u);
                    (v8_str(scope, no_frag).into(), Some(raw_u))
                };
            let is_redir = !is_null_filtered
                && get_prop(scope, parsed, "redirected").is_some_and(|v| v.boolean_value(scope));
            let redir = v8::Boolean::new(scope, is_redir);
            let status_text_v = super::fetch_helpers_d1j::resolve_fetch_status_text(
                scope,
                parsed,
                is_null_filtered,
                status,
            );
            set_prop(scope, opts, "status", st_v);
            set_prop(scope, opts, "statusText", status_text_v);
            set_prop(scope, opts, "headers", hdrs);
            set_prop(scope, opts, "type", rtv.into());
            set_prop(scope, opts, "url", final_url);
            set_prop(scope, opts, "redirected", redir.into());
            if let Some(resp) = call_global(
                scope,
                global,
                "__diting_mkResponse",
                &[resp_body, opts.into()],
            ) {
                if let (Some(raw_u), Ok(ro)) = (raw_url_opt, Local::<v8::Object>::try_from(resp)) {
                    let ruv = v8_str(scope, &raw_u);
                    install_hidden_val(scope, ro, "__diting_raw_url", ruv.into());
                }
                rv.set(resp);
            }
        }
        // 5: outer rejected(e) -> log & rethrow
        5 => {
            if let (Some(fk), Some(t0), Some(uv), Some(init_v)) = (
                ctx.get_index(scope, 1),
                ctx.get_index(scope, 2),
                ctx.get_index(scope, 3),
                ctx.get_index(scope, 4),
            ) {
                let sf = v8_str(scope, "fthrow");
                let _ = call_global(scope, global, "_fetchStage", &[sf.into(), fk]);
                let nv: Local<v8::Value> = v8::null(scope).into();
                let _ = call_global(scope, global, "__recordFetchTiming", &[t0, uv, init_v, nv]);
            }
            scope.throw_exception(args.get(0));
        }
        // 6: __diting_reqTake(input) resolved(takenBody) -> continue_network_fetch
        6 => {
            // [0: 6, 1: slot, 2: input, 3: init, 4: url, 5: method, 6: signal, 7: t0, 8: rtInit]
            let slot = ctx
                .get_index(scope, 1)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            let (Some(input), Some(init), Some(uv), Some(mv), Some(rt_init_v)) = (
                ctx.get_index(scope, 2),
                ctx.get_index(scope, 3)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 4),
                ctx.get_index(scope, 5),
                ctx.get_index(scope, 8),
            ) else {
                return;
            };
            let url = uv.to_rust_string_lossy(scope);
            let method = mv.to_rust_string_lossy(scope);
            let signal = ctx.get_index(scope, 6).filter(|v| !v.is_undefined());
            let rt_t0 = ctx
                .get_index(scope, 7)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let rt_init = rt_init_v.to_rust_string_lossy(scope);
            let tb = args.get(0);
            let body_ovr = if tb.is_null() { None } else { Some(tb) };
            if let Some(p) = continue_network_fetch(
                scope, global, slot, input, init, &url, &method, signal, rt_t0, &rt_init, body_ovr,
            ) {
                rv.set(p);
            }
        }
        // 7: deferred fetch settlement queued behind pending macrotasks (HTML §8.1.7.3)
        7 => {
            if let (Some(cb), Some(val)) = (
                ctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                ctx.get_index(scope, 2),
            ) {
                let inc = ctx.get_index(scope, 3);
                call_with_incumbent(scope, global, cb, val, inc);
            }
        }
        _ => {}
    }
}

fn call_with_incumbent(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
    val: Local<'_, v8::Value>,
    inc: Option<Local<'_, v8::Value>>,
) {
    let saved = inc
        .filter(|v| v.is_object() && !v.is_null())
        .map(|v| super::iframe_nav_d1n::swap_incumbent_window(scope, global, v));
    let _ = cb.call(scope, v8::undefined(scope).into(), &[val]);
    if let Some(s) = saved {
        super::iframe_nav_d1n::restore_incumbent_window(scope, global, s);
    }
}

fn settle_fetch_outer(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
    val: Local<'_, v8::Value>,
    inc: Option<Local<'_, v8::Value>>,
) {
    // HTML §8.1.7.3 / Fetch §4.5: queue fetch settlement behind pending macrotasks.
    if super::timer_wheel_d1n::mt_queue_pending(scope, global)
        && get_prop(scope, global, "_runAsMacrotask").is_some_and(|v| v.is_function())
    {
        let d_ctx = v8::Array::new(scope, 4);
        d_ctx.set_index(scope, 0, v8::Integer::new(scope, 7).into());
        d_ctx.set_index(scope, 1, cb.into());
        d_ctx.set_index(scope, 2, val);
        if let Some(inc_v) = inc {
            d_ctx.set_index(scope, 3, inc_v);
        }
        let task = mk_fn(scope, cb_fetch_step, "", 0, d_ctx.into());
        let _ = call_global(scope, global, "_runAsMacrotask", &[task.into()]);
        return;
    }
    call_with_incumbent(scope, global, cb, val, inc);
}

unsafe extern "C" fn cb_fetch_entry(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if args.length() < 1 {
        let m = v8_str(
            scope,
            "Failed to execute 'fetch': 1 argument required, but only 0 present.",
        );
        let err = v8::Exception::type_error(scope, m);
        if let Some(p) = p_reject(scope, global, err) {
            rv.set(p);
        }
        return;
    }
    let input = args.get(0);
    if args.length() >= 2 && !args.get(1).is_null_or_undefined() && !args.get(1).is_object() {
        let m = v8_str(
            scope,
            "Failed to execute 'fetch': parameter 2 ('init') is not an object.",
        );
        let err = v8::Exception::type_error(scope, m);
        if let Some(p) = p_reject(scope, global, err) {
            rv.set(p);
        }
        return;
    }
    let init =
        Local::<v8::Object>::try_from(args.get(1)).unwrap_or_else(|_| v8::Object::new(scope));

    // URL resolution & validation gate — rejects returned Promise per Fetch §5.5
    let url_res = {
        v8::tc_scope!(let tc, scope);
        let u = fetch_input_url(tc, global, input);
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            Err(ex)
        } else {
            Ok(u)
        }
    };
    let url = match url_res {
        Ok(Some(u)) => u,
        Err(Some(ex)) => {
            if let Some(p) = p_reject(scope, global, ex) {
                rv.set(p);
            }
            return;
        }
        _ => {
            let m = v8_str(scope, "Failed to parse URL");
            let err = v8::Exception::type_error(scope, m);
            if let Some(p) = p_reject(scope, global, err) {
                rv.set(p);
            }
            return;
        }
    };
    {
        let valid = {
            v8::tc_scope!(let tc, scope);
            let uv = v8_str(tc, &url);
            get_prop(tc, global, "URL")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|u| u.new_instance(tc, &[uv.into()]))
                .is_some()
                && !tc.has_caught()
        };
        if !valid {
            let m = v8_str(scope, &format!("Failed to parse URL from {url}"));
            let err = v8::Exception::type_error(scope, m);
            if let Some(p) = p_reject(scope, global, err) {
                rv.set(p);
            }
            return;
        }
    }

    let is_req = get_prop(scope, global, "Request")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, input, c));
    let req_obj = if is_req {
        Local::<v8::Object>::try_from(input).ok()
    } else {
        None
    };

    // AbortSignal pre-check
    let signal = get_prop(scope, init, "signal")
        .filter(|v| !v.is_undefined())
        .or_else(|| req_obj.and_then(|r| get_prop(scope, r, "signal")));
    if let Some(so) = signal.and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
        if get_prop(scope, so, "aborted").is_some_and(|v| v.boolean_value(scope)) {
            let reason =
                get_prop(scope, so, "reason").unwrap_or_else(|| v8::undefined(scope).into());
            if let Some(p) = p_reject(scope, global, reason) {
                rv.set(p);
            }
            return;
        }
    }

    let raw_method = get_prop(scope, init, "method")
        .filter(|v| v.boolean_value(scope))
        .or_else(|| {
            req_obj
                .and_then(|r| get_prop(scope, r, "method"))
                .filter(|v| v.boolean_value(scope))
        })
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "GET".to_string());
    let up = raw_method.to_ascii_uppercase();
    let method = if STANDARD_METHODS.contains(&up.as_str()) {
        up
    } else {
        raw_method
    };
    if let Some(err) =
        super::fetch_stream_d1l::validate_fetch_priority_and_body(scope, init, req_obj, &method)
    {
        if let Some(p) = p_reject(scope, global, err) {
            rv.set(p);
        }
        return;
    }

    let rt_t0 = get_prop(scope, global, "performance")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| call_method(scope, p, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let rt_init = get_prop(scope, global, "_initiatorHint")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "fetch".to_string());
    let nv = v8::null(scope);
    set_prop(scope, global, "_initiatorHint", nv.into());

    // CSP3 `connect-src` enforcement for `fetch()` and async `XMLHttpRequest`
    // (worker-originated requests enforce the worker's own response CSP instead).
    let skip_doc_csp = get_prop(scope, init, "__diting_skip_doc_csp")
        .is_some_and(|v| v.boolean_value(scope));
    if !skip_doc_csp {
        if let Some(ops) = fetch_ops(scope, global, slot) {
            let kind_v = v8_str(scope, "connect");
            let url_v = v8_str(scope, &url);
            let emp_v = v8_str(scope, "");
            if call_method(
                scope,
                ops,
                "op_csp_allows_url",
                &[kind_v.into(), url_v.into(), emp_v.into()],
            )
            .is_some_and(|v| !v.boolean_value(scope))
            {
                let m = v8_str(
                    scope,
                    "Failed to fetch: Refused to connect because it violates Content Security Policy",
                );
                let err = v8::Exception::type_error(scope, m);
                if let Some(p) = p_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            }
        }
    }

    let entry_integrity = get_prop(scope, init, "integrity")
        .filter(|v| !v.is_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .or_else(|| {
            req_obj
                .and_then(|r| get_prop(scope, r, "integrity"))
                .filter(|v| !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_default();

    // Local data: URL
    if url
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
    {
        if method != "GET" {
            let m = v8_str(
                scope,
                "Fetching data: URLs with a method other than GET is unsupported",
            );
            let err = v8::Exception::type_error(scope, m);
            if let Some(p) = p_reject(scope, global, err) {
                rv.set(p);
            }
            return;
        }
        let box_res = v8::Array::new(scope, 2);
        let Some(pctor) = get_prop(scope, global, "Promise")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            return;
        };
        let exec = mk_fn(scope, cb_fetch_promise_exec, "", 2, box_res.into());
        let Some(p) = pctor.new_instance(scope, &[exec.into()]) else {
            return;
        };
        let task_ctx = v8::Array::new(scope, 7);
        let k0 = v8::Integer::new(scope, 0);
        let uv = v8_str(scope, &url);
        let t0v = v8::Number::new(scope, rt_t0);
        let iv = v8_str(scope, &rt_init);
        let int_v = v8_str(scope, &entry_integrity);
        task_ctx.set_index(scope, 0, k0.into());
        task_ctx.set_index(scope, 1, uv.into());
        task_ctx.set_index(scope, 2, t0v.into());
        task_ctx.set_index(scope, 3, iv.into());
        if let Some(r) = box_res.get_index(scope, 0) {
            task_ctx.set_index(scope, 4, r);
        }
        if let Some(j) = box_res.get_index(scope, 1) {
            task_ctx.set_index(scope, 5, j);
        }
        task_ctx.set_index(scope, 6, int_v.into());
        let task_fn = mk_fn(scope, cb_fetch_step, "", 0, task_ctx.into());
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(
            scope,
            global,
            "_scheduleAfter",
            &[z.into(), z.into(), task_fn.into()],
        );
        rv.set(p.into());
        return;
    }

    // Local blob: URL
    if url
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("blob:"))
    {
        let blob = get_prop(scope, global, "__blobObjs")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|m| get_prop(scope, m, &url))
            .unwrap_or_else(|| v8::undefined(scope).into());
        let box_res = v8::Array::new(scope, 2);
        let Some(pctor) = get_prop(scope, global, "Promise")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            return;
        };
        let exec = mk_fn(scope, cb_fetch_promise_exec, "", 2, box_res.into());
        let Some(p) = pctor.new_instance(scope, &[exec.into()]) else {
            return;
        };
        let task_ctx = v8::Array::new(scope, 8);
        let k1 = v8::Integer::new(scope, 1);
        let uv = v8_str(scope, &url);
        let t0v = v8::Number::new(scope, rt_t0);
        let iv = v8_str(scope, &rt_init);
        let int_v = v8_str(scope, &entry_integrity);
        task_ctx.set_index(scope, 0, k1.into());
        task_ctx.set_index(scope, 1, uv.into());
        task_ctx.set_index(scope, 2, t0v.into());
        task_ctx.set_index(scope, 3, iv.into());
        task_ctx.set_index(scope, 4, blob);
        if let Some(r) = box_res.get_index(scope, 0) {
            task_ctx.set_index(scope, 5, r);
        }
        if let Some(j) = box_res.get_index(scope, 1) {
            task_ctx.set_index(scope, 6, j);
        }
        task_ctx.set_index(scope, 7, int_v.into());
        let task_fn = mk_fn(scope, cb_fetch_step, "", 0, task_ctx.into());
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(
            scope,
            global,
            "_scheduleAfter",
            &[z.into(), z.into(), task_fn.into()],
        );
        rv.set(p.into());
        return;
    }

    if let Some(sw_p) = super::service_worker_fetch_d2::try_dispatch_sw_fetch(
        scope, global, input, init, is_req, &url, &method, signal, rt_t0, &rt_init,
    ) {
        rv.set(sw_p);
        return;
    }

    // Inherit Request body asynchronously when init.body == null
    if is_req && get_prop(scope, init, "body").is_none_or(|v| v.is_null_or_undefined()) {
        if let Some(take_p) = call_global(scope, global, "__diting_reqTake", &[input]) {
            if let Some(pctor) = get_prop(scope, global, "Promise")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(pr) = call_method(scope, pctor, "resolve", &[take_p])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let c = v8::Array::new(scope, 9);
                    let k6 = v8::Integer::new(scope, 6);
                    let sv = v8::Integer::new(scope, slot);
                    let uv = v8_str(scope, &url);
                    let mv = v8_str(scope, &method);
                    let sig_v = signal.unwrap_or_else(|| v8::undefined(scope).into());
                    let t0v = v8::Number::new(scope, rt_t0);
                    let iv = v8_str(scope, &rt_init);
                    c.set_index(scope, 0, k6.into());
                    c.set_index(scope, 1, sv.into());
                    c.set_index(scope, 2, input);
                    c.set_index(scope, 3, init.into());
                    c.set_index(scope, 4, uv.into());
                    c.set_index(scope, 5, mv.into());
                    c.set_index(scope, 6, sig_v);
                    c.set_index(scope, 7, t0v.into());
                    c.set_index(scope, 8, iv.into());
                    let cont = mk_fn(scope, cb_fetch_step, "", 1, c.into());
                    if let Some(p) = call_method(scope, pr, "then", &[cont.into()]) {
                        rv.set(p);
                        return;
                    }
                }
            }
        }
    }

    if let Some(p) = continue_network_fetch(
        scope, global, slot, input, init, &url, &method, signal, rt_t0, &rt_init, None,
    ) {
        rv.set(p);
    }
}

pub fn install_fetch(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let state = v8::Array::new(scope, 1);
    if let Some(ops) = get_prop(scope, global, "Deno")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "core"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "ops"))
    {
        state.set_index(scope, 0, ops);
    }
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    let f = mk_fn(scope, cb_fetch_entry, "fetch", 2, slot_v);
    let _ = call_global(scope, global, "_markNative", &[f.into()]);
    set_prop(scope, global, "fetch", f.into());
    install_hidden_val(scope, global, "__ditingFetchShim", f.into());
    let nv = v8::null(scope);
    install_hidden_val(scope, global, "_initiatorHint", nv.into());
}
