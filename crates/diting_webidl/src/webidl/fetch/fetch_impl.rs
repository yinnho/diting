//! Native `globalThis.fetch` + `__ditingFetchShim` + `_initiatorHint`
//! (sync URL parse gate, AbortSignal pre-check & race, data:/blob: local task
//! hop, FormData/URLSearchParams/Blob/TypedArray body encoding, `#226`/`#240`
//! settlement chain over `op_fetch_url`).
//!
//! Replaces: `fetch.js`

use crate::webidl::core::v8_util::promise_reject as p_reject;
use crate::webidl::core::v8_util::{
    as_obj, idx_obj, priv_call, priv_get_f64, priv_set, prop_arr, prop_bool, prop_fn, prop_i32,
    prop_map, prop_obj, read_slot_arr, set_prop_i32, set_prop_str, webidl_cb,
};
use v8::{self, Local, ReturnValue};

use super::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use super::fetch_abort::{cb_fetch_promise_exec, cb_fetch_step};
use super::fetch_helpers::{encode_base64, read_bytes_from_val};
use super::fetch_stream::{fetch_input_url, has_header_ci, make_boundary};
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::dom::dom_wrap_sel::mk_fn;
use crate::webidl::dom::event_hooks::is_instance_of_ctor;
use crate::webidl::window::tail_dom_canvas::alloc_patch_slot;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_fetch_entry, cb_fetch_step, cb_fetch_promise_exec,
);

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
    read_slot_arr(scope, global, slot)
        .and_then(|a| a.get_index(scope, 0))
        .and_then(as_obj)
}

fn lookup_shared_worker_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    wid: &str,
) -> Option<String> {
    let map = prop_map(scope, global, "__sharedWorkerInstances")?;
    let arr = map.as_array(scope);
    let mut i = 1u32;
    while i < arr.length() {
        if let Some(inst) = idx_obj(scope, arr, i) {
            let matches_wid = get_prop(scope, inst, "wid")
                .filter(|v| v.is_string())
                .is_some_and(|v| v.to_rust_string_lossy(scope) == wid);
            if matches_wid {
                if let Some(url_s) = prop_obj(scope, inst, "shim")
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

pub(crate) fn realm_type_error<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    msg: &str,
) -> Local<'s, v8::Value> {
    if let Some(win) = win_opt.filter(|w| !w.strict_equals(global.into())) {
        let child_ctx =
            crate::webidl::iframe::iframe_context::existing_child_context_for_win(scope, win)
                .or_else(|| {
                    crate::webidl::iframe::iframe_context::ensure_child_context_for_win(
                        scope, global, win,
                    )
                });
        if let Some(ctx) = child_ctx {
            let err_g = {
                v8::scope!(let hs, scope);
                let cscope = &mut v8::ContextScope::new(hs, ctx);
                let m = v8_str(cscope, msg);
                let err = v8::Exception::type_error(cscope, m);
                v8::Global::new(cscope, err)
            };
            return Local::new(scope, &err_g);
        }
    }
    let m = v8_str(scope, msg);
    v8::Exception::type_error(scope, m)
}

fn p_reject_type_err<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    msg: &str,
) -> Option<Local<'s, v8::Value>> {
    let win_opt = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
        .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global));
    let err = realm_type_error(scope, global, win_opt, msg);
    p_reject(scope, global, err)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn continue_network_fetch<'s>(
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
    let is_req = prop_obj(scope, global, "Request")
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, input, c));
    let req_obj = if is_req { as_obj(input) } else { None };

    // Build hdrObj
    let hsrc = get_prop(scope, init, "headers")
        .filter(|v| !v.is_undefined())
        .or_else(|| req_obj.and_then(|r| get_prop(scope, r, "headers")));
    let hdr_obj = v8::Object::new(scope);
    if let Some(hs) = hsrc.filter(|v| !v.is_undefined()) {
        let hdrs_ctor = prop_fn(scope, global, "Headers");
        let is_hdrs = hdrs_ctor.is_some_and(|c| is_instance_of_ctor(scope, hs, c.into()));
        let norm_res = if is_hdrs {
            Ok(as_obj(hs))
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
                    if ks.len() >= 9 && ks.as_bytes()[..9].eq_ignore_ascii_case(b"__diting_") {
                        continue;
                    }
                    let kv = v8_str(scope, &ks);
                    let vv = v8_str(scope, &vs);
                    let _ = hdr_obj.set(scope, kv.into(), vv.into());
                }
            } else if let Some(it) = call_method(scope, nh, "entries", &[]).and_then(as_obj) {
                const MAX_FETCH_HEADERS: usize = 16_384;
                let mut hcount = 0usize;
                while let Some(step) = call_method(scope, it, "next", &[]).and_then(as_obj) {
                    if hcount >= MAX_FETCH_HEADERS
                        || ((hcount & 0x3ff) == 0 && scope.is_execution_terminating())
                    {
                        break;
                    }
                    hcount += 1;
                    if prop_bool(scope, step, "done") {
                        break;
                    }
                    if let Some(pair) = prop_arr(scope, step, "value") {
                        if let (Some(k), Some(v)) =
                            (pair.get_index(scope, 0), pair.get_index(scope, 1))
                        {
                            let ks = k.to_rust_string_lossy(scope);
                            if ks.len() >= 9
                                && ks.as_bytes()[..9].eq_ignore_ascii_case(b"__diting_")
                            {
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
        let is_fd = prop_obj(scope, global, "FormData")
            .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, bv, c));
        let is_usp = !is_fd
            && prop_obj(scope, global, "URLSearchParams")
                .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, bv, c));
        let is_blob = !is_fd
            && !is_usp
            && prop_obj(scope, global, "Blob")
                .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, bv, c));

        if is_fd {
            let base_boundary = make_boundary(scope, global);
            let (raw, boundary) =
                super::fetch_helpers::serialize_formdata_multipart(scope, bv, &base_boundary);
            body_byte_len = raw.len();
            body_str = encode_base64(&raw);
            body_is_b64 = true;
            if !has_header_ci(scope, hdr_obj, "content-type") {
                set_prop_str(
                    scope,
                    hdr_obj,
                    "content-type",
                    &format!("multipart/form-data; boundary={boundary}"),
                );
            }
        } else if is_usp {
            if let Some(uo) = as_obj(bv) {
                body_str = call_method(scope, uo, "toString", &[])
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                body_byte_len = body_str.len();
            }
            if !has_header_ci(scope, hdr_obj, "content-type") {
                set_prop_str(
                    scope,
                    hdr_obj,
                    "content-type",
                    "application/x-www-form-urlencoded;charset=UTF-8",
                );
            }
        } else if is_blob {
            if let Some(bo) = as_obj(bv) {
                if let Some(bt) = get_prop(scope, bo, "type")
                    .filter(|v| v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
                {
                    if !has_header_ci(scope, hdr_obj, "content-type") {
                        set_prop_str(scope, hdr_obj, "content-type", &bt);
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
                set_prop_str(scope, hdr_obj, "content-type", "text/plain;charset=UTF-8");
            }
        }
    }

    // Fetch §4.3 step 6: rolling 64 KiB in-flight keepalive body quota.
    let is_keepalive = prop_bool(scope, init, "keepalive")
        || req_obj
            .and_then(|r| get_prop(scope, r, "keepalive"))
            .is_some_and(|v| v.boolean_value(scope));
    let mut keepalive_charge: usize = 0;
    if is_keepalive {
        const KEEPALIVE_QUOTA_BYTES: usize = 65_536;
        let cur = priv_get_f64(scope, global, b"diting#g:keepaliveBytes")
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
        priv_set(scope, global, b"diting#g:keepaliveBytes", next_v.into());
        let has_explicit_sig = crate::webidl::core::v8_util::get_priv_bool(
            scope,
            init,
            crate::webidl::core::v8_util::PRIV_FETCH_EXPLICIT_SIGNAL,
        );
        if !has_explicit_sig {
            set_prop_str(scope, hdr_obj, "__diting_keepalive", "1");
        }
    }

    if body_is_b64 && !body_str.is_empty() {
        set_prop_str(scope, hdr_obj, "__diting_body_b64", "1");
    }
    if let Some(sh) = crate::webidl::core::v8_util::get_priv_val(
        scope,
        init,
        crate::webidl::core::v8_util::PRIV_FETCH_SW_HOP,
    )
    .filter(|v| v.is_string())
    {
        set_prop(scope, hdr_obj, "__diting_sw_hop", sh);
    }
    if let Some(rt) = crate::webidl::core::v8_util::get_priv_val(
        scope,
        init,
        crate::webidl::core::v8_util::PRIV_FETCH_RESOURCE_TYPE,
    )
    .filter(|v| v.is_string())
    {
        set_prop(scope, hdr_obj, "__diting_resource_type", rt);
    }
    if let Some(wid) = crate::webidl::core::v8_util::get_priv_val(
        scope,
        init,
        crate::webidl::core::v8_util::PRIV_FETCH_WORKER_WID,
    )
    .filter(|v| v.is_string())
    {
        set_prop(scope, hdr_obj, "__diting_worker_wid", wid);
    }
    if crate::webidl::core::v8_util::get_priv_bool(
        scope,
        init,
        crate::webidl::core::v8_util::PRIV_FETCH_WORKER_OPAQUE,
    ) {
        set_prop_str(scope, hdr_obj, "__diting_worker_origin", "null");
    }
    if crate::webidl::core::v8_util::get_priv_bool(
        scope,
        init,
        crate::webidl::core::v8_util::PRIV_FETCH_FORCE_PREFLIGHT,
    ) {
        set_prop_str(scope, hdr_obj, "__diting_force_preflight", "1");
    }
    if crate::webidl::core::v8_util::get_priv_bool(scope, init, "diting:fetch_stream_upload") {
        set_prop_str(scope, hdr_obj, "__diting_stream_upload", "1");
    }
    if let Some(xto) =
        crate::webidl::core::v8_util::get_priv_val(scope, init, "diting:fetch_xhr_timeout_ms")
            .filter(|v| v.is_string())
    {
        set_prop(scope, hdr_obj, "__diting_xhr_timeout_ms", xto);
    }
    if let Some(ba) =
        crate::webidl::core::v8_util::get_priv_val(scope, init, "diting:fetch_basic_auth")
            .filter(|v| v.is_string())
    {
        set_prop(scope, hdr_obj, "__diting_basic_auth", ba);
    }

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

    let inc_win = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
        .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global));
    let page_origin = crate::webidl::core::v8_util::get_priv_val(scope, init, "diting:sw_origin")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            crate::webidl::iframe::iframe_nav::window_origin(scope, global, inc_win, "")
        });
    if let Some(iw) = inc_win {
        let sc = crate::webidl::iframe::iframe_proxy::collect_ancestor_chain_urls(
            scope,
            global,
            None,
            Some(iw),
        );
        if !sc.is_empty() {
            set_prop_str(scope, hdr_obj, "__diting_site_chain", &sc);
        }
        if let Some(iu) = crate::webidl::iframe::iframe_proxy::iframe_window_site_url(scope, iw) {
            set_prop_str(scope, hdr_obj, "__diting_initiator_url", &iu);
        }
    }
    let inc_val: Local<v8::Value> = inc_win
        .map(Into::into)
        .unwrap_or_else(|| v8::undefined(scope).into());

    let seq = prop_i32(scope, global, "__fetchKeySeq").unwrap_or(0) + 1;
    set_prop_i32(scope, global, "__fetchKeySeq", seq);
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
        || crate::webidl::core::v8_util::get_priv_bool(
            scope,
            init,
            crate::webidl::core::v8_util::PRIV_FETCH_EXPLICIT_SIGNAL,
        );
    let stream_xhr =
        crate::webidl::core::v8_util::get_priv_bool(scope, init, "diting:fetch_stream_xhr");
    let st_flag = if stream_xhr
        && !is_keepalive
        && fetch_integrity.trim().is_empty()
        && fetch_redirect != "manual"
        && !method.eq_ignore_ascii_case("HEAD")
    {
        "stream_xhr"
    } else if explicit_sig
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
    let eff_fetch_ref = if fetch_ref == "about:client" {
        let sw_u = crate::webidl::core::v8_util::get_priv_val(
            scope,
            init,
            crate::webidl::core::v8_util::PRIV_FETCH_WORKER_WID,
        )
        .filter(|v| v.is_string())
        .and_then(|v| {
            let w = v.to_rust_string_lossy(scope);
            lookup_shared_worker_url(scope, global, &w)
        });
        sw_u.or_else(|| {
            inc_win.and_then(|iw| {
                get_prop(scope, iw, "_url")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
            })
        })
        .unwrap_or_else(|| fetch_ref.clone())
    } else {
        fetch_ref.clone()
    };
    let ref_pack = v8_str(
        scope,
        &format!(
            "{fetch_ref_pol}\0{eff_fetch_ref}\0{fk_s}\0{fetch_redirect}\0{st_flag}\0{fetch_cache}"
        ),
    );

    if crate::webidl::core::v8_util::get_priv_bool(
        scope,
        init,
        crate::webidl::core::v8_util::PRIV_FETCH_SKIP_DOC_CSP,
    ) {
        set_prop_str(scope, hdr_obj, "__diting_skip_doc_csp", "1");
    } else if !prop_bool(scope, init, "__diting_sw_only")
        && !has_header_ci(scope, hdr_obj, "__diting_csp_kind")
    {
        set_prop_str(scope, hdr_obj, "__diting_csp_kind", "connect");
    }

    let op_call = call_method(
        scope,
        ops,
        "op_fetch_url",
        &[
            uv.into(),
            mv.into(),
            hdr_obj.into(),
            bv.into(),
            ov.into(),
            modv.into(),
            crv.into(),
            ref_pack.into(),
        ],
    )
    .and_then(as_obj)?;

    let box_res = v8::Array::new(scope, 2);
    let pctor = prop_fn(scope, global, "Promise")?;
    let exec = mk_fn(scope, cb_fetch_promise_exec, "", 2, box_res.into());
    let outer = pctor.new_instance(scope, &[exec.into()])?;
    let res_outer = box_res.get_index(scope, 0)?;
    let rej_outer = box_res.get_index(scope, 1)?;

    if let Some(inflight) = prop_map(scope, global, "__inflightFetches") {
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
            .and_then(as_obj)
            .unwrap_or(outer)
    } else {
        outer
    };

    let init_url_v =
        crate::webidl::core::v8_util::get_priv_val(scope, init, "diting:fetch_initiator_url")
            .filter(|v| v.is_string())
            .unwrap_or_else(|| {
                let sw_u = crate::webidl::core::v8_util::get_priv_val(
                    scope,
                    init,
                    crate::webidl::core::v8_util::PRIV_FETCH_WORKER_WID,
                )
                .filter(|v| v.is_string())
                .and_then(|v| {
                    let w = v.to_rust_string_lossy(scope);
                    lookup_shared_worker_url(scope, global, &w)
                });
                let s = sw_u.unwrap_or_else(|| {
                    crate::webidl::perf::perf_rt::capture_initiator_url(scope, global)
                });
                v8_str(scope, &s).into()
            });
    let res_ctx = v8::Array::new(scope, 13);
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
    res_ctx.set_index(scope, 12, inc_val);
    let on_res = mk_fn(scope, cb_fetch_step, "", 1, res_ctx.into());

    let thr_ctx = v8::Array::new(scope, 7);
    let k5 = v8::Integer::new(scope, 5);
    thr_ctx.set_index(scope, 0, k5.into());
    thr_ctx.set_index(scope, 1, fk_v.into());
    thr_ctx.set_index(scope, 2, t0_v.into());
    thr_ctx.set_index(scope, 3, uv.into());
    thr_ctx.set_index(scope, 4, init_v.into());
    thr_ctx.set_index(scope, 5, init_url_v);
    thr_ctx.set_index(scope, 6, inc_val);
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
    let win_opt = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
        .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global));
    let err = realm_type_error(scope, global, win_opt, msg);
    if let Some(p) = p_reject(scope, global, err) {
        rv.set(p);
    }
}

webidl_cb!(fn cb_fetch_entry(scope, args, mut rv) -> Option<()> {
    if !crate::webidl::finalize::finalize_ladders::check_min_args_promise(
        scope,
        &mut rv,
        args.length(),
        1,
        "Window",
        "fetch",
    ) {
        return None;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let this_v = args.this();
    let this_ok = this_v.is_null_or_undefined()
        || this_v.strict_equals(global.into())
        || get_prop(scope, global, "window").is_some_and(|w| this_v.strict_equals(w))
        || crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global)
            .is_some_and(|iw| this_v.strict_equals(iw.into()))
        || crate::webidl::iframe::iframe_nav::frame_el_of_win(scope, this_v).is_some()
        || get_prop(scope, this_v, "_iframeEl").is_some_and(|v| !v.is_null_or_undefined())
        || get_prop(scope, this_v, "_url")
            .filter(|v| v.is_string())
            .is_some()
            && get_prop(scope, this_v, "document").is_some_and(|v| v.is_object());
    if !this_ok {
        reject_type_err(scope, global, &mut rv, "Illegal invocation");
        return None;
    }
    if args.length() < 1 {
        reject_type_err(
            scope,
            global,
            &mut rv,
            "Failed to execute 'fetch': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let input = args.get(0);
    if args.length() >= 2 && !args.get(1).is_null_or_undefined() && !args.get(1).is_object() {
        reject_type_err(
            scope,
            global,
            &mut rv,
            "Failed to execute 'fetch': parameter 2 ('init') is not an object.",
        );
        return None;
    }
    let orig_init = as_obj(args.get(1));
    let sw_init_url = orig_init
        .and_then(|io| {
            crate::webidl::core::v8_util::get_priv_val(scope, io, crate::webidl::core::v8_util::PRIV_FETCH_WORKER_WID)
        })
        .filter(|v| v.is_string())
        .and_then(|v| {
            let w = v.to_rust_string_lossy(scope);
            lookup_shared_worker_url(scope, global, &w)
        });
    let captured_init_url =
        sw_init_url.unwrap_or_else(|| crate::webidl::perf::perf_rt::capture_initiator_url(scope, global));
    let captured_init_url_v: Local<v8::Value> = v8_str(scope, &captured_init_url).into();
    let skip_sw_rt = orig_init
        .is_some_and(|io| crate::webidl::core::v8_util::get_priv_bool(scope, io, "diting:skip_rt"));
    let rt_init = if skip_sw_rt {
        "__skip__".to_string()
    } else {
        get_prop(scope, global, "_initiatorHint")
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "fetch".to_string())
    };
    let nv_hint = v8::null(scope);
    set_prop(scope, global, "_initiatorHint", nv_hint.into());

    let orig_is_req = prop_obj(scope, global, "Request")
        .is_some_and(|c| c.is_function() && is_instance_of_ctor(scope, input, c));
    let orig_has_body = orig_init
        .and_then(|o| get_prop(scope, o, "body"))
        .is_some_and(|v| !v.is_null_or_undefined());
    let (input, init, is_req, req_obj, needs_req_take) = if rt_init != "xmlhttprequest"
        && rt_init != "beacon"
    {
        match super::fetch_stream::build_validated_fetch_req(scope, global, input, orig_init) {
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
                return None;
            }
        }
    } else {
        let io = orig_init.unwrap_or_else(|| v8::Object::new(scope));
        let ro = if orig_is_req { as_obj(input) } else { None };
        (input, io, orig_is_req, ro, orig_is_req && !orig_has_body)
    };
    crate::webidl::core::v8_util::set_priv_val(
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
            return None;
        }
        _ => {
            reject_type_err(scope, global, &mut rv, "Failed to parse URL");
            return None;
        }
    };
    {
        let valid = {
            v8::tc_scope!(let tc, scope);
            let uv = v8_str(tc, &url);
            prop_fn(tc, global, "URL")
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
            return None;
        }
    }

    // AbortSignal pre-check (runs after Request validation per Fetch §5.5)
    let signal = get_prop(scope, init, "signal")
        .filter(|v| !v.is_undefined())
        .or_else(|| req_obj.and_then(|r| get_prop(scope, r, "signal")));
    if let Some(so) = signal.and_then(as_obj) {
        if prop_bool(scope, so, "aborted") {
            let reason =
                get_prop(scope, so, "reason").unwrap_or_else(|| v8::undefined(scope).into());
            // Fetch §5.5: synchronously cancel any ReadableStream request body with `reason`
            // before returning the already-rejected Promise.
            let up_stream = crate::webidl::core::v8_util::get_priv_val(
                scope,
                init,
                "diting:fetch_upload_stream",
            )
            .and_then(as_obj)
            .or_else(|| {
                req_obj
                    .and_then(|r| prop_obj(scope, r, "body"))
                    .filter(|b| prop_fn(scope, *b, "cancel").is_some())
            });
            if let Some(stream) = up_stream {
                v8::tc_scope!(let tc, scope);
                if let Some(cp) = call_method(tc, stream, "cancel", &[reason]).and_then(as_obj) {
                    if let Some(noop) = v8::Function::builder(
                        |_: &mut v8::PinScope<'_, '_>,
                         _: v8::FunctionCallbackArguments<'_>,
                         _: v8::ReturnValue<'_>| {},
                    )
                    .build(tc)
                    {
                        let _ = call_method(tc, cp, "catch", &[noop.into()]);
                    }
                }
                if tc.has_caught() {
                    tc.reset();
                }
            }
            if let Some(p) = p_reject(scope, global, reason) {
                rv.set(p);
            }
            return None;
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
        super::fetch_stream::validate_fetch_priority_and_body(scope, init, req_obj, &method)
    {
        if let Some(p) = p_reject(scope, global, err) {
            rv.set(p);
        }
        return None;
    }

    let rt_t0 = prop_obj(scope, global, "performance")
        .and_then(|p| call_method(scope, p, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);

    // CSP3 `connect-src` enforcement for `fetch()` and async `XMLHttpRequest`
    // (worker-originated requests enforce the worker's own response CSP instead,
    // and internal SW-only subresource probes carry their own element CSP).
    let skip_doc_csp = crate::webidl::core::v8_util::get_priv_bool(
        scope,
        init,
        crate::webidl::core::v8_util::PRIV_FETCH_SKIP_DOC_CSP,
    ) || prop_bool(scope, init, "__diting_sw_only");
    if !skip_doc_csp {
        if let Some(ops) = fetch_ops(scope, global, slot) {
            crate::webidl::worker::worker_csp::report_doc_csp_report_only(scope, global, ops, "connect", &url);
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
            crate::webidl::security::csp_report::flush_csp_violations(scope, global);
            if csp_denied {
                reject_type_err(
                    scope,
                    global,
                    &mut rv,
                    "Failed to fetch: Refused to connect because it violates Content Security Policy",
                );
                return None;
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
        let pctor = prop_fn(scope, global, "Promise")?;
        let exec = mk_fn(scope, cb_fetch_promise_exec, "", 2, box_res.into());
        let p = pctor.new_instance(scope, &[exec.into()])?;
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
        return None;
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
            return None;
        }
        let snapped_blob = req_obj
            .and_then(|r| get_prop(scope, r, "_blobSnap"))
            .filter(|v| v.is_object());
        let (caller_origin, caller_part) =
            crate::webidl::worker::worker_core::context_partition_key(scope, global);
        let self_href = crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global)
            .and_then(|w| prop_obj(scope, w, "location"))
            .or_else(|| prop_obj(scope, global, "location"))
            .and_then(|l| crate::webidl::core::v8_util::prop_str(scope, l, "href"))
            .unwrap_or_default();
        let is_self_blob_fetch = {
            let u_base = url.split('#').next().unwrap_or(&url);
            let s_base = self_href.split('#').next().unwrap_or(&self_href);
            !s_base.is_empty() && u_base == s_base
        };
        let blob_entry = crate::worker_bridge::blob_registry_get_for_context(
            scope,
            &url,
            &caller_origin,
            &caller_part,
        )
        .or_else(|| {
            is_self_blob_fetch
                .then(|| crate::worker_bridge::blob_registry_get_any_partition(scope, &url))
                .flatten()
        });
        let blob = if let Some(sb) = snapped_blob {
            sb
        } else if let Some(entry) = blob_entry {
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
            set_prop_str(scope, b_obj, "type", &entry.mime);
            b_obj.into()
        } else if !crate::worker_bridge::has_realm_bridge(scope) {
            prop_obj(scope, global, "__blobObjs")
                .and_then(|m| get_prop(scope, m, &url))
                .unwrap_or_else(|| v8::undefined(scope).into())
        } else {
            v8::undefined(scope).into()
        };
        let box_res = v8::Array::new(scope, 2);
        let pctor = prop_fn(scope, global, "Promise")?;
        let exec = mk_fn(scope, cb_fetch_promise_exec, "", 2, box_res.into());
        let p = pctor.new_instance(scope, &[exec.into()])?;
        let task_ctx = v8::Array::new(scope, 11);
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
        if let Some(cw) = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
            .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global))
        {
            task_ctx.set_index(scope, 10, cw.into());
        }
        let task_fn = mk_fn(scope, cb_fetch_step, "", 0, task_ctx.into());
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(
            scope,
            global,
            "_scheduleAfter",
            &[z.into(), z.into(), task_fn.into()],
        );
        rv.set(p.into());
        return None;
    }

    if let Some(sw_p) = crate::webidl::worker::service_worker_fetch::try_dispatch_sw_fetch(
        scope, global, input, init, is_req, &url, &method, signal, rt_t0, &rt_init,
    ) {
        rv.set(sw_p);
        return None;
    }

    // Drain validated Request body asynchronously when body was supplied
    if needs_req_take {
        // If this is a ReadableStream upload with an AbortSignal, cancel the
        // stream immediately if the signal aborts while draining.
        if let (Some(sig_obj), Some(up_stream)) = (
            signal.and_then(as_obj),
            crate::webidl::core::v8_util::get_priv_val(scope, init, "diting:fetch_upload_stream")
                .and_then(as_obj),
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
        if let Some(take_p) =
            priv_call(scope, global, b"diting#g:reqTake", &[input])
        {
            let take_raced = if let Some(sig) = signal.filter(|v| v.boolean_value(scope)) {
                call_global(scope, global, "_raceAbortSignal", &[sig, take_p]).unwrap_or(take_p)
            } else {
                take_p
            };
            if let Some(pctor) = prop_obj(scope, global, "Promise") {
                if let Some(pr) =
                    call_method(scope, pctor, "resolve", &[take_raced]).and_then(as_obj)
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
                        return None;
                    }
                }
            }
        }
    }

    if let Some(p) = continue_network_fetch(
        scope, global, slot, input, init, &url, &method, signal, rt_t0, &rt_init, None,
    ) {
        if let Some(inc) = crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global) {
            if let Some(po) = as_obj(p) {
                priv_set(scope, po, b"diting#promiseRealmWin", inc.into());
            }
        }
        rv.set(p);
    }
});

pub fn install_fetch(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let state = v8::Array::new(scope, 1);
    if let Some(ops) = get_prop(scope, global, "_OPS") {
        state.set_index(scope, 0, ops);
    }
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    let f = mk_fn(scope, cb_fetch_entry, "fetch", 1, slot_v);
    let _ = call_global(scope, global, "_markNative", &[f.into()]);
    set_prop(scope, global, "fetch", f.into());
    install_hidden_val(scope, global, "__ditingFetchShim", f.into());
    let nv = v8::null(scope);
    install_hidden_val(scope, global, "_initiatorHint", nv.into());
}
