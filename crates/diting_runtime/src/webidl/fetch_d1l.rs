//! Phase D1l: Native `globalThis.fetch` + `__ditingFetchShim` + `_initiatorHint`
//! (sync URL parse gate, AbortSignal pre-check & race, data:/blob: local task
//! hop, FormData/URLSearchParams/Blob/TypedArray body encoding, `#226`/`#240`
//! settlement chain over `op_fetch_url`).
//!
//! Replaces: `fetch.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::mk_fn;
use super::event_hooks_d1j::is_instance_of_ctor;
use super::fetch_abort_d1l::{cb_fetch_promise_exec, cb_fetch_step};
use super::fetch_helpers_d1j::{encode_base64, read_bytes_from_val};
use super::fetch_stream_d1l::{fetch_input_url, has_header_ci, make_boundary};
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

fn lookup_shared_worker_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    wid: &str,
) -> Option<String> {
    let map = get_prop(scope, global, "__sharedWorkerInstances")
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())?;
    let arr = map.as_array(scope);
    let mut i = 1u32;
    while i < arr.length() {
        if let Some(inst) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let matches_wid = get_prop(scope, inst, "wid")
                .filter(|v| v.is_string())
                .is_some_and(|v| v.to_rust_string_lossy(scope) == wid);
            if matches_wid {
                if let Some(url_s) = get_prop(scope, inst, "shim")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|sh| get_prop(scope, sh, "_url"))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .filter(|s| !s.is_empty())
                {
                    return Some(url_s);
                }
            }
        }
        i += 2;
    }
    None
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

fn p_reject_type_err<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    msg: &str,
) -> Option<Local<'s, v8::Value>> {
    let m = v8_str(scope, msg);
    let err = v8::Exception::type_error(scope, m);
    p_reject(scope, global, err)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn continue_network_fetch<'s>(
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
            if let Some(wire_pairs) = super::headers_api::headers_wire_entries(scope, global, nh) {
                for (ks, vs) in wire_pairs {
                    if ks.len() >= 9 && ks[..9].eq_ignore_ascii_case("__diting_") {
                        continue;
                    }
                    let kv = v8_str(scope, &ks);
                    let vv = v8_str(scope, &vs);
                    let _ = hdr_obj.set(scope, kv.into(), vv.into());
                }
            } else if let Some(it) = call_method(scope, nh, "entries", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                const MAX_FETCH_HEADERS: usize = 16_384;
                let mut hcount = 0usize;
                while let Some(step) = call_method(scope, it, "next", &[])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if hcount >= MAX_FETCH_HEADERS
                        || ((hcount & 0x3ff) == 0 && scope.is_execution_terminating())
                    {
                        break;
                    }
                    hcount += 1;
                    if get_prop(scope, step, "done").is_some_and(|v| v.boolean_value(scope)) {
                        break;
                    }
                    if let Some(pair) = get_prop(scope, step, "value")
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        if let (Some(k), Some(v)) =
                            (pair.get_index(scope, 0), pair.get_index(scope, 1))
                        {
                            let ks = k.to_rust_string_lossy(scope);
                            if ks.len() >= 9 && ks[..9].eq_ignore_ascii_case("__diting_") {
                                continue;
                            }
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
    let mut body_byte_len: usize = 0;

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
            let (raw, boundary) =
                super::fetch_helpers_d1j::serialize_formdata_multipart(scope, bv, &base_boundary);
            body_byte_len = raw.len();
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
                body_byte_len = body_str.len();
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
                    body_byte_len = bb.len();
                    body_str = encode_base64(&bb);
                }
            }
            body_is_b64 = true;
        } else if bv.is_array_buffer() || bv.is_array_buffer_view() {
            let bytes = read_bytes_from_val(scope, bv);
            body_byte_len = bytes.len();
            body_str = encode_base64(&bytes);
            body_is_b64 = true;
        } else {
            body_str = bv.to_rust_string_lossy(scope);
            body_byte_len = body_str.len();
            if !has_header_ci(scope, hdr_obj, "content-type") {
                let ct = v8_str(scope, "text/plain;charset=UTF-8");
                set_prop(scope, hdr_obj, "content-type", ct.into());
            }
        }
    }

    // Fetch §4.3 step 6: rolling 64 KiB in-flight keepalive body quota.
    let is_keepalive = get_prop(scope, init, "keepalive").is_some_and(|v| v.boolean_value(scope))
        || req_obj
            .and_then(|r| get_prop(scope, r, "keepalive"))
            .is_some_and(|v| v.boolean_value(scope));
    let mut keepalive_charge: usize = 0;
    if is_keepalive {
        const KEEPALIVE_QUOTA_BYTES: usize = 65_536;
        let cur = get_prop(scope, global, "__diting_keepaliveBytes")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0)
            .max(0.0) as usize;
        if cur.saturating_add(body_byte_len) > KEEPALIVE_QUOTA_BYTES {
            return p_reject_type_err(
                scope,
                global,
                "Failed to fetch: Keepalive request body exceeds 64 KiB quota.",
            );
        }
        keepalive_charge = body_byte_len;
        let next_v = v8::Number::new(scope, (cur + keepalive_charge) as f64);
        install_hidden_val(scope, global, "__diting_keepaliveBytes", next_v.into());
        set_prop(scope, global, "__diting_keepaliveBytes", next_v.into());
    }

    if body_is_b64 && !body_str.is_empty() {
        let one = v8_str(scope, "1");
        set_prop(scope, hdr_obj, "__diting_body_b64", one.into());
    }
    if let Some(sh) = super::v8_util::get_priv_val(scope, init, super::v8_util::PRIV_FETCH_SW_HOP)
        .filter(|v| v.is_string())
    {
        set_prop(scope, hdr_obj, "__diting_sw_hop", sh);
    }
    if let Some(rt) =
        super::v8_util::get_priv_val(scope, init, super::v8_util::PRIV_FETCH_RESOURCE_TYPE)
            .filter(|v| v.is_string())
    {
        set_prop(scope, hdr_obj, "__diting_resource_type", rt);
    }
    if let Some(wid) =
        super::v8_util::get_priv_val(scope, init, super::v8_util::PRIV_FETCH_WORKER_WID)
            .filter(|v| v.is_string())
    {
        set_prop(scope, hdr_obj, "__diting_worker_wid", wid);
    }
    if super::v8_util::get_priv_bool(scope, init, super::v8_util::PRIV_FETCH_WORKER_OPAQUE) {
        let null_s = v8_str(scope, "null");
        set_prop(scope, hdr_obj, "__diting_worker_origin", null_s.into());
    }
    if super::v8_util::get_priv_bool(scope, init, super::v8_util::PRIV_FETCH_FORCE_PREFLIGHT) {
        let one = v8_str(scope, "1");
        set_prop(scope, hdr_obj, "__diting_force_preflight", one.into());
    }
    if super::v8_util::get_priv_bool(scope, init, "diting:fetch_stream_upload") {
        let one = v8_str(scope, "1");
        set_prop(scope, hdr_obj, "__diting_stream_upload", one.into());
    }
    let hdrs_json =
        v8::json::stringify(scope, hdr_obj.into()).unwrap_or_else(|| v8_str(scope, "{}"));

    let init_mode_opt = get_prop(scope, init, "mode")
        .filter(|v| !v.is_undefined())
        .map(|v| v.to_rust_string_lossy(scope));
    if init_mode_opt.as_deref() == Some("navigate") {
        return p_reject_type_err(
            scope,
            global,
            "Failed to execute 'fetch': Cannot construct a Request with a RequestInit whose mode member is set as 'navigate'.",
        );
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
        return p_reject_type_err(
            scope,
            global,
            &format!("Failed to execute 'fetch': '{fetch_mode}' is not a valid RequestMode value"),
        );
    }
    if fetch_mode == "no-cors" && !matches!(method, "GET" | "HEAD" | "POST") {
        return p_reject_type_err(
            scope,
            global,
            &format!("Failed to execute 'fetch': '{method}' is unsupported in no-cors mode."),
        );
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
        return p_reject_type_err(
            scope,
            global,
            &format!(
                "Failed to execute 'fetch': '{fetch_redirect}' is not a valid RequestRedirect value"
            ),
        );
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
        return p_reject_type_err(
            scope,
            global,
            &format!(
                "Failed to execute 'fetch': '{fetch_creds}' is not a valid RequestCredentials value"
            ),
        );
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
        return p_reject_type_err(
            scope,
            global,
            &format!(
                "Failed to execute 'fetch': '{fetch_ref_pol}' is not a valid ReferrerPolicy value"
            ),
        );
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

    let fetch_cache = get_prop(scope, init, "cache")
        .filter(|v| !v.is_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .or_else(|| {
            req_obj
                .and_then(|r| get_prop(scope, r, "cache"))
                .filter(|v| !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_else(|| "default".to_string());
    if !matches!(
        fetch_cache.as_str(),
        "default" | "no-store" | "reload" | "no-cache" | "force-cache" | "only-if-cached"
    ) {
        return p_reject_type_err(
            scope,
            global,
            &format!(
                "Failed to execute 'fetch': '{fetch_cache}' is not a valid RequestCache value"
            ),
        );
    }
    if fetch_cache == "only-if-cached" && fetch_mode != "same-origin" {
        return p_reject_type_err(
            scope,
            global,
            "Failed to execute 'fetch': 'only-if-cached' can be set only with 'same-origin' mode",
        );
    }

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
    let explicit_sig = rt_init == "xmlhttprequest"
        || super::v8_util::get_priv_bool(scope, init, super::v8_util::PRIV_FETCH_EXPLICIT_SIGNAL);
    let st_flag = if explicit_sig
        && signal.is_some()
        && fetch_integrity.trim().is_empty()
        && fetch_redirect != "manual"
    {
        "stream_sig"
    } else if !is_keepalive
        && rt_init != "xmlhttprequest"
        && rt_init != "beacon"
        && fetch_integrity.trim().is_empty()
        && fetch_redirect != "manual"
        && !method.eq_ignore_ascii_case("HEAD")
    {
        "stream"
    } else {
        ""
    };
    let ref_pack = v8_str(
        scope,
        &format!(
            "{fetch_ref_pol}\0{fetch_ref}\0{fk_s}\0{fetch_redirect}\0{st_flag}\0{fetch_cache}"
        ),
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

    let ka_v: Local<v8::Value> = v8::Number::new(scope, keepalive_charge as f64).into();
    let ok_ctx = v8::Array::new(scope, 5);
    let k2 = v8::Integer::new(scope, 2);
    ok_ctx.set_index(scope, 0, k2.into());
    ok_ctx.set_index(scope, 1, fk_v.into());
    ok_ctx.set_index(scope, 2, res_outer);
    ok_ctx.set_index(scope, 3, inc_val);
    ok_ctx.set_index(scope, 4, ka_v);
    let op_ok = mk_fn(scope, cb_fetch_step, "", 1, ok_ctx.into());

    let er_ctx = v8::Array::new(scope, 5);
    let k3 = v8::Integer::new(scope, 3);
    er_ctx.set_index(scope, 0, k3.into());
    er_ctx.set_index(scope, 1, fk_v.into());
    er_ctx.set_index(scope, 2, rej_outer);
    er_ctx.set_index(scope, 3, inc_val);
    er_ctx.set_index(scope, 4, ka_v);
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

    let init_url_v = super::v8_util::get_priv_val(scope, init, "diting:fetch_initiator_url")
        .filter(|v| v.is_string())
        .unwrap_or_else(|| {
            let sw_u =
                super::v8_util::get_priv_val(scope, init, super::v8_util::PRIV_FETCH_WORKER_WID)
                    .filter(|v| v.is_string())
                    .and_then(|v| {
                        let w = v.to_rust_string_lossy(scope);
                        lookup_shared_worker_url(scope, global, &w)
                    });
            let s = sw_u.unwrap_or_else(|| super::perf_rt_d2::capture_initiator_url(scope, global));
            v8_str(scope, &s).into()
        });
    let res_ctx = v8::Array::new(scope, 12);
    let k4 = v8::Integer::new(scope, 4);
    let t0_v = v8::Number::new(scope, rt_t0);
    let init_v = v8_str(scope, rt_init);
    let integ_v = v8_str(scope, &fetch_integrity);
    let is_head_v = v8::Boolean::new(scope, method.eq_ignore_ascii_case("HEAD"));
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
    res_ctx.set_index(scope, 10, is_head_v.into());
    res_ctx.set_index(scope, 11, init_url_v);
    let on_res = mk_fn(scope, cb_fetch_step, "", 1, res_ctx.into());

    let thr_ctx = v8::Array::new(scope, 6);
    let k5 = v8::Integer::new(scope, 5);
    thr_ctx.set_index(scope, 0, k5.into());
    thr_ctx.set_index(scope, 1, fk_v.into());
    thr_ctx.set_index(scope, 2, t0_v.into());
    thr_ctx.set_index(scope, 3, uv.into());
    thr_ctx.set_index(scope, 4, init_v.into());
    thr_ctx.set_index(scope, 5, init_url_v);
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

fn reject_type_err(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rv: &mut ReturnValue<'_, v8::Value>,
    msg: &str,
) {
    let m = v8_str(scope, msg);
    let err = v8::Exception::type_error(scope, m);
    if let Some(p) = p_reject(scope, global, err) {
        rv.set(p);
    }
}

unsafe extern "C" fn cb_fetch_entry(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args_promise(
        scope,
        &mut rv,
        args.length(),
        1,
        "Window",
        "fetch",
    ) {
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let this_v = args.this();
    let this_ok = this_v.is_null_or_undefined()
        || this_v.strict_equals(global.into())
        || get_prop(scope, global, "window").is_some_and(|w| this_v.strict_equals(w))
        || super::iframe_nav_d1n::active_incumbent_window(scope, global)
            .is_some_and(|iw| this_v.strict_equals(iw.into()))
        || get_prop(scope, this_v, "_frameEl").is_some_and(|v| !v.is_null_or_undefined())
        || get_prop(scope, this_v, "_iframeEl").is_some_and(|v| !v.is_null_or_undefined())
        || get_prop(scope, this_v, "_url")
            .filter(|v| v.is_string())
            .is_some()
            && get_prop(scope, this_v, "document").is_some_and(|v| v.is_object());
    if !this_ok {
        reject_type_err(scope, global, &mut rv, "Illegal invocation");
        return;
    }
    if args.length() < 1 {
        reject_type_err(
            scope,
            global,
            &mut rv,
            "Failed to execute 'fetch': 1 argument required, but only 0 present.",
        );
        return;
    }
    let input = args.get(0);
    if args.length() >= 2 && !args.get(1).is_null_or_undefined() && !args.get(1).is_object() {
        reject_type_err(
            scope,
            global,
            &mut rv,
            "Failed to execute 'fetch': parameter 2 ('init') is not an object.",
        );
        return;
    }
    let orig_init = Local::<v8::Object>::try_from(args.get(1)).ok();
    let sw_init_url = orig_init
        .and_then(|io| {
            super::v8_util::get_priv_val(scope, io, super::v8_util::PRIV_FETCH_WORKER_WID)
        })
        .filter(|v| v.is_string())
        .and_then(|v| {
            let w = v.to_rust_string_lossy(scope);
            lookup_shared_worker_url(scope, global, &w)
        });
    let captured_init_url =
        sw_init_url.unwrap_or_else(|| super::perf_rt_d2::capture_initiator_url(scope, global));
    let captured_init_url_v: Local<v8::Value> = v8_str(scope, &captured_init_url).into();
    let rt_init = get_prop(scope, global, "_initiatorHint")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "fetch".to_string());
    let nv_hint = v8::null(scope);
    set_prop(scope, global, "_initiatorHint", nv_hint.into());

    let orig_is_req = get_prop(scope, global, "Request")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, input, c));
    let orig_has_body = orig_init
        .and_then(|o| get_prop(scope, o, "body"))
        .is_some_and(|v| !v.is_null_or_undefined());
    let (input, init, is_req, req_obj, needs_req_take) = if rt_init != "xmlhttprequest"
        && rt_init != "beacon"
    {
        match super::fetch_stream_d1l::build_validated_fetch_req(scope, global, input, orig_init) {
            Ok((vreq, meta)) => (
                vreq.into(),
                meta,
                true,
                Some(vreq),
                orig_is_req || orig_has_body,
            ),
            Err(ex) => {
                if let Some(p) = p_reject(scope, global, ex) {
                    rv.set(p);
                }
                return;
            }
        }
    } else {
        let io = orig_init.unwrap_or_else(|| v8::Object::new(scope));
        let ro = if orig_is_req {
            Local::<v8::Object>::try_from(input).ok()
        } else {
            None
        };
        (input, io, orig_is_req, ro, orig_is_req && !orig_has_body)
    };
    super::v8_util::set_priv_val(
        scope,
        init,
        "diting:fetch_initiator_url",
        captured_init_url_v,
    );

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
            reject_type_err(scope, global, &mut rv, "Failed to parse URL");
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
            reject_type_err(
                scope,
                global,
                &mut rv,
                &format!("Failed to parse URL from {url}"),
            );
            return;
        }
    }

    // AbortSignal pre-check (runs after Request validation per Fetch §5.5)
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

    // CSP3 `connect-src` enforcement for `fetch()` and async `XMLHttpRequest`
    // (worker-originated requests enforce the worker's own response CSP instead).
    let skip_doc_csp =
        super::v8_util::get_priv_bool(scope, init, super::v8_util::PRIV_FETCH_SKIP_DOC_CSP);
    if !skip_doc_csp {
        if let Some(ops) = fetch_ops(scope, global, slot) {
            super::worker_csp_d1m::report_doc_csp_report_only(scope, global, ops, "connect", &url);
            let kind_v = v8_str(scope, "connect");
            let url_v = v8_str(scope, &url);
            let emp_v = v8_str(scope, "");
            let csp_denied = call_method(
                scope,
                ops,
                "op_csp_allows_url",
                &[kind_v.into(), url_v.into(), emp_v.into()],
            )
            .is_some_and(|v| !v.boolean_value(scope));
            if let Some(flush) = get_prop(scope, global, "__diting_flushCspViolations")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = flush.call(scope, global.into(), &[]);
            }
            if csp_denied {
                reject_type_err(
                    scope,
                    global,
                    &mut rv,
                    "Failed to fetch: Refused to connect because it violates Content Security Policy",
                );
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

    // Local data: URL (Fetch §4.2: all methods allowed; HEAD returns null body)
    if url
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
    {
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
        let task_ctx = v8::Array::new(scope, 10);
        let k0 = v8::Integer::new(scope, 0);
        let uv = v8_str(scope, &url);
        let t0v = v8::Number::new(scope, rt_t0);
        let iv = v8_str(scope, &rt_init);
        let int_v = v8_str(scope, &entry_integrity);
        let is_head_v = v8::Boolean::new(scope, method == "HEAD");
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
        task_ctx.set_index(scope, 7, is_head_v.into());
        if let Some(sig_v) = signal {
            task_ctx.set_index(scope, 8, sig_v);
        }
        task_ctx.set_index(scope, 9, captured_init_url_v);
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

    // Local blob: URL (shared cross-Isolate registry + local __blobObjs fallback)
    if url
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("blob:"))
    {
        if method != "GET" {
            reject_type_err(
                scope,
                global,
                &mut rv,
                "Fetching blob: URLs with a method other than GET is unsupported",
            );
            return;
        }
        let snapped_blob = req_obj
            .and_then(|r| get_prop(scope, r, "_blobSnap"))
            .filter(|v| v.is_object());
        let (caller_origin, caller_part) = super::worker_d1m::context_partition_key(scope, global);
        let blob = if let Some(sb) = snapped_blob {
            sb
        } else if let Some(entry) = crate::worker_bridge::blob_registry_get_for_context(
            scope,
            &url,
            &caller_origin,
            &caller_part,
        ) {
            let b_obj = v8::Object::new(scope);
            let ab = v8::ArrayBuffer::new(scope, entry.bytes.len());
            if !entry.bytes.is_empty() {
                let store = ab.get_backing_store();
                for (i, &b) in entry.bytes.iter().enumerate() {
                    store[i].set(b);
                }
            }
            if let Some(u8a) = v8::Uint8Array::new(scope, ab, 0, entry.bytes.len()) {
                set_prop(scope, b_obj, "_bytes", u8a.into());
            }
            let mv = v8_str(scope, &entry.mime);
            set_prop(scope, b_obj, "type", mv.into());
            b_obj.into()
        } else if !crate::worker_bridge::has_realm_bridge(scope) {
            get_prop(scope, global, "__blobObjs")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|m| get_prop(scope, m, &url))
                .unwrap_or_else(|| v8::undefined(scope).into())
        } else {
            v8::undefined(scope).into()
        };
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
        let task_ctx = v8::Array::new(scope, 10);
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
        if let Some(sig_v) = signal {
            task_ctx.set_index(scope, 8, sig_v);
        }
        task_ctx.set_index(scope, 9, captured_init_url_v);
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

    // Drain validated Request body asynchronously when body was supplied
    if needs_req_take {
        // If this is a ReadableStream upload with an AbortSignal, cancel the
        // stream immediately if the signal aborts while draining.
        if let (Some(sig_obj), Some(up_stream)) = (
            signal.and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            super::v8_util::get_priv_val(scope, init, "diting:fetch_upload_stream")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) {
            let c_ab = v8::Array::new(scope, 3);
            c_ab.set_index(scope, 0, v8::Integer::new(scope, 8).into());
            c_ab.set_index(scope, 1, up_stream.into());
            c_ab.set_index(scope, 2, sig_obj.into());
            let on_ab = mk_fn(scope, cb_fetch_step, "", 0, c_ab.into());
            let ev_k = v8_str(scope, "abort");
            let opts = v8::Object::new(scope);
            let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
            set_prop(scope, opts, "once", tv);
            let _ = call_method(
                scope,
                sig_obj,
                "addEventListener",
                &[ev_k.into(), on_ab.into(), opts.into()],
            );
        }
        if let Some(take_p) = call_global(scope, global, "__diting_reqTake", &[input]) {
            let take_raced = if let Some(sig) = signal.filter(|v| v.boolean_value(scope)) {
                call_global(scope, global, "_raceAbortSignal", &[sig, take_p]).unwrap_or(take_p)
            } else {
                take_p
            };
            if let Some(pctor) = get_prop(scope, global, "Promise")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(pr) = call_method(scope, pctor, "resolve", &[take_raced])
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

    let f = mk_fn(scope, cb_fetch_entry, "fetch", 1, slot_v);
    let _ = call_global(scope, global, "_markNative", &[f.into()]);
    set_prop(scope, global, "fetch", f.into());
    super::finalize_ladders::mark_self_arity(scope, f, "Window", "fetch", 1, true);
    install_hidden_val(scope, global, "__ditingFetchShim", f.into());
    let nv = v8::null(scope);
    install_hidden_val(scope, global, "_initiatorHint", nv.into());
}
