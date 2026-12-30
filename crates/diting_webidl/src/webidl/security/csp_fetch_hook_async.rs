//! Post-response async Promise handlers, local `data:`/`blob:` decoding, and
//! `Integrity-Policy` reporting for `csp_fetch_hook_d2.rs`:
//! - Local `data:` / `blob:` subresource decoding
//! - W3C `Integrity-Policy` violation reporting
//! - Post-redirect CSP checks across every hop in `parsed.redirect_chain`
//! - Manual CORS verification for `Accept-Signature` simple cross-origin GETs
//! - Navigate response header capture & Embedded Enforcement subsumption
//! - Native recursive `.then(...)` stream draining for streaming `fetch()` SRI checks
//! - RFC 9530 `Unencoded-Digest` / WICG `Signature-Input` / `ed25519` SRI verification
//! - Unknown-algorithm opaque script fallback & CSP3 `report-sha*` `csp-hash` reporting.

use crate::webidl::core::b64::{decode_forgiving, decode_lossy, encode_std};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_bool, idx_fn, idx_i32, idx_map, idx_obj, idx_str_lossy,
    priv_call, priv_get_fn, promise_resolve, prop_arr, prop_bool, prop_f64, prop_fn, prop_i32,
    prop_obj, set_prop_bool, set_prop_f64, set_prop_i32, set_prop_str, webidl_cb,
};
use crate::webidl::fetch::blob_form::{blob_bytes_copy, call_global, get_prop, set_prop, v8_str};
use crate::webidl::security::csp_report::{get_priv, set_priv};
use crate::webidl::worker::worker_core::call_method;
use v8::Local;

use super::{
    SimpleFetchReq, call_orig_fetch_simple, call_policy_op, dispatch_simple_event, elem_attr_str,
    elem_has_attr, elem_tag_lower, get_header_ci, is_http_url, mk_rt_fn, op_check_el,
    parse_reporting_endpoints, post_json_report, resolve_url_str, truthy_str, val_or_empty_str,
};

const PRIV_BLOCKED_FRAME_SEQ: &str = "diting:blocked_frame_seq";

pub(super) const FLAG_IS_SCRIPT_DEST: i32 = 1;
pub(super) const FLAG_VERIFY_MANUAL_CORS: i32 = 2;
pub(super) const FLAG_INTEGRITY_HAS_ED25519: i32 = 4;
pub(super) const FLAG_SKIP_DOC_CSP: i32 = 8;

// Layout of `ctx` passed to `cb_fetch_post_resp`:
// [0] ops, [1] orig_fetch_raw, [2] iframe_resp_headers, [3] url_str,
// [4] mode_str, [5] hdr_str, [6] integrity, [7] page_origin_str,
// [8] creds_str, [9] flags, [10] elem_meta (or null), [11] req_iframe_csp (or null)
pub(super) const CTX_OPS: u32 = 0;
pub(super) const CTX_ORIG_FETCH: u32 = 1;
pub(super) const CTX_IFRAME_HDRS: u32 = 2;
pub(super) const CTX_URL: u32 = 3;
pub(super) const CTX_MODE: u32 = 4;
pub(super) const CTX_HDR_STR: u32 = 5;
pub(super) const CTX_INTEGRITY: u32 = 6;
pub(super) const CTX_PAGE_ORIGIN: u32 = 7;
pub(super) const CTX_CREDS: u32 = 8;
pub(super) const CTX_FLAGS: u32 = 9;
pub(super) const CTX_ELEM_META: u32 = 10;
pub(super) const CTX_REQ_IFRAME_CSP: u32 = 11;

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn decode_uri_component(s: &str) -> Option<String> {
    if !s.contains('%') {
        return Some(s.to_string());
    }
    let bytes = s.as_bytes();
    let len = bytes.len();
    let mut out = Vec::with_capacity(len);
    let mut pct = Vec::new();
    let mut i = 0usize;
    while i < len {
        if bytes[i] == b'%' {
            pct.clear();
            while i < len && bytes[i] == b'%' {
                if i + 2 >= len {
                    return None;
                }
                pct.push((hex_val(bytes[i + 1])? << 4) | hex_val(bytes[i + 2])?);
                i += 3;
            }
            std::str::from_utf8(&pct).ok()?;
            out.extend_from_slice(&pct);
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn build_local_resp_json<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    url_str: &str,
    mime: &str,
    body: &str,
    body_b64: &str,
) -> Option<Local<'s, v8::Value>> {
    let obj = v8::Object::new(scope);
    let hdrs = v8::Object::new(scope);
    set_prop_str(scope, hdrs, "content-type", mime);
    set_prop_i32(scope, obj, "status", 200);
    set_prop_str(scope, obj, "url", url_str);
    set_prop_str(scope, obj, "final_url", url_str);
    set_prop(scope, obj, "headers", hdrs.into());
    set_prop_str(scope, obj, "body", body);
    set_prop_str(scope, obj, "bodyBase64", body_b64);
    Some(obj.into())
}

pub(super) fn decode_local_data_or_blob_json<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    url_str: &str,
) -> Option<Local<'s, v8::Value>> {
    if let Some(rest) = url_str.strip_prefix("data:") {
        let comma = rest.find(',')?;
        let (meta, data_part) = (&rest[..comma], &rest[comma + 1..]);
        let is_b64 =
            meta.len() >= 7 && meta.as_bytes()[meta.len() - 7..].eq_ignore_ascii_case(b";base64");
        let mime_raw = if is_b64 {
            &meta[..meta.len() - 7]
        } else {
            meta
        }
        .trim();
        let mime = if mime_raw.is_empty() {
            "text/plain;charset=US-ASCII"
        } else {
            mime_raw
        };
        if is_b64 {
            let clean: String = data_part.chars().filter(|c| !c.is_whitespace()).collect();
            let bytes = decode_forgiving(clean.as_bytes())?;
            let text = String::from_utf8_lossy(&bytes);
            return build_local_resp_json(scope, url_str, mime, &text, &clean);
        }
        let text = decode_uri_component(data_part)?;
        return build_local_resp_json(scope, url_str, mime, &text, &encode_std(text.as_bytes()));
    }
    if url_str.starts_with("blob:") || url_str.starts_with("filesystem:") {
        let blob =
            prop_obj(scope, global, "__blobObjs").and_then(|s| prop_obj(scope, s, url_str))?;
        let bytes = blob_bytes_copy(scope, blob);
        if bytes.is_empty()
            && !get_prop(scope, blob, "_bytes").is_some_and(|v| v.boolean_value(scope))
        {
            return None;
        }
        let text = String::from_utf8_lossy(&bytes);
        let mime_raw = truthy_str(scope, blob, "type");
        let mime = if mime_raw.is_empty() {
            "application/octet-stream"
        } else {
            &mime_raw
        };
        return build_local_resp_json(scope, url_str, mime, &text, &encode_std(&bytes));
    }
    None
}

pub(super) struct IntegrityViol<'a> {
    pub(super) doc_url: &'a str,
    pub(super) blocked_url: &'a str,
    pub(super) dest: &'a str,
    pub(super) report_only: bool,
    pub(super) ep_hdr: &'a str,
}

pub(super) fn emit_integrity_violation(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    v: &IntegrityViol<'_>,
    endpoints: Option<Local<'_, v8::Array>>,
) {
    if priv_get_fn(scope, global, b"diting#g:pushIntegrityReport").is_some() {
        let (dv, bv, dsv) = (
            v8_str(scope, v.doc_url),
            v8_str(scope, v.blocked_url),
            v8_str(scope, v.dest),
        );
        let rov = v8::Boolean::new(scope, v.report_only);
        let _ = priv_call(
            scope,
            global,
            b"diting#g:pushIntegrityReport",
            &[dv.into(), bv.into(), dsv.into(), rov.into()],
        );
    }
    let Some(eps) = endpoints.filter(|a| a.length() > 0 && !v.ep_hdr.is_empty()) else {
        return;
    };
    let ep_map = parse_reporting_endpoints(v.ep_hdr, v.doc_url);
    let ua = prop_obj(scope, global, "navigator")
        .map(|n| truthy_str(scope, n, "userAgent"))
        .unwrap_or_default();
    for i in 0..eps.length() {
        let Some(name) = eps
            .get_index(scope, i)
            .filter(|val| val.boolean_value(scope))
            .and_then(|val| val.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
        else {
            continue;
        };
        let Some(ep_url) = ep_map.get(&name) else {
            continue;
        };
        let body = v8::Object::new(scope);
        set_prop_str(scope, body, "documentURL", v.doc_url);
        set_prop_str(scope, body, "blockedURL", v.blocked_url);
        set_prop_str(scope, body, "destination", v.dest);
        set_prop_bool(scope, body, "reportOnly", v.report_only);
        let entry = v8::Object::new(scope);
        set_prop_i32(scope, entry, "age", 0);
        set_prop_str(scope, entry, "type", "integrity-violation");
        set_prop_str(scope, entry, "url", v.doc_url);
        set_prop_str(scope, entry, "user_agent", &ua);
        set_prop(scope, entry, "body", body.into());
        let arr = v8::Array::new(scope, 1);
        arr.set_index(scope, 0, entry.into());
        post_json_report(scope, global, ep_url, arr.into());
    }
}

fn next_blocked_frame_seq(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> i32 {
    let next = get_priv(scope, global, PRIV_BLOCKED_FRAME_SEQ)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        .saturating_add(1);
    let nv = v8::Integer::new(scope, next);
    set_priv(scope, global, PRIV_BLOCKED_FRAME_SEQ, nv.into());
    next
}

pub(super) fn blocked_resp_json<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    error_msg: &str,
) -> Option<Local<'s, v8::Value>> {
    let obj = v8::Object::new(scope);
    set_prop_bool(scope, obj, "blocked", true);
    set_prop_i32(scope, obj, "status", 499);
    set_prop_str(scope, obj, "error", error_msg);
    Some(obj.into())
}

fn blocked_frame_json<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let blk_url = format!(
        "https://csp-blocked-{}.invalid/",
        next_blocked_frame_seq(scope, global)
    );
    let obj = v8::Object::new(scope);
    let hdrs = v8::Object::new(scope);
    set_prop_str(scope, hdrs, "content-type", "text/html");
    set_prop_i32(scope, obj, "status", 200);
    set_prop_str(scope, obj, "url", &blk_url);
    set_prop_str(scope, obj, "final_url", &blk_url);
    set_prop(scope, obj, "headers", hdrs.into());
    set_prop_str(scope, obj, "body", "");
    Some(obj.into())
}

fn is_opaque_response(
    scope: &mut v8::PinScope<'_, '_>,
    parsed: Local<'_, v8::Object>,
    mode_str: &str,
    elem_meta: Option<Local<'_, v8::Object>>,
) -> bool {
    prop_bool(scope, parsed, "isOpaqueNoCors")
        || (prop_bool(scope, parsed, "corsTainted")
            && (mode_str == "no-cors"
                || elem_meta.is_some_and(|em| !prop_bool(scope, em, "hasCors"))))
}

struct PostRespFlags {
    modified: bool,
    doc_has_report_hash: bool,
    resp_has_digest_or_sig: bool,
}

fn finish_post_response<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    parsed: Local<'s, v8::Object>,
    raw: Local<'s, v8::Value>,
    pf: PostRespFlags,
) -> Local<'s, v8::Value> {
    let PostRespFlags {
        mut modified,
        doc_has_report_hash,
        resp_has_digest_or_sig,
    } = pf;
    let Some(ops) = idx_obj(scope, ctx, CTX_OPS) else {
        return raw;
    };
    let url_str = idx_str_lossy(scope, ctx, CTX_URL).unwrap_or_default();
    let mode_str = idx_str_lossy(scope, ctx, CTX_MODE).unwrap_or_default();
    let integrity = idx_str_lossy(scope, ctx, CTX_INTEGRITY).unwrap_or_default();
    let flags = idx_i32(scope, ctx, CTX_FLAGS).unwrap_or(0);
    let is_script_dest = (flags & FLAG_IS_SCRIPT_DEST) != 0;
    let integrity_has_ed25519 = (flags & FLAG_INTEGRITY_HAS_ED25519) != 0;
    let elem_meta = idx_obj(scope, ctx, CTX_ELEM_META);

    let status = get_prop(scope, parsed, "status")
        .filter(|v| v.is_number())
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let hdrs = prop_obj(scope, parsed, "headers").unwrap_or_else(|| v8::Object::new(scope));
    let fin_url = [
        truthy_str(scope, parsed, "final_url"),
        truthy_str(scope, parsed, "url"),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or_else(|| url_str.clone());

    if resp_has_digest_or_sig || integrity_has_ed25519 {
        let is_opaque = is_opaque_response(scope, parsed, &mode_str, elem_meta);
        let need_body = !get_header_ci(scope, global, hdrs, "unencoded-digest").is_empty();
        let req = v8::Object::new(scope);
        set_prop(scope, req, "headers", hdrs.into());
        let req_b64 = if need_body {
            truthy_str(scope, parsed, "bodyBase64")
        } else {
            String::new()
        };
        let req_body = if need_body {
            truthy_str(scope, parsed, "body")
        } else {
            String::new()
        };
        set_prop_str(scope, req, "bodyBase64", &req_b64);
        set_prop_str(scope, req, "body", &req_body);
        set_prop(scope, req, "status", v8::Number::new(scope, status).into());
        set_prop_str(scope, req, "url", &fin_url);
        set_prop_str(scope, req, "integrity", &integrity);
        set_prop_bool(scope, req, "isCorsOrSameOrigin", !is_opaque);
        if let Some(sri_err) = call_policy_op(scope, ops, req.into(), "__sri_check_response__")
            && let Some(bj) = blocked_resp_json(scope, &sri_err)
        {
            return bj;
        }
    }

    // Dynamic <script> with unknown-algorithm-only integrity on no-cors cross-origin:
    // per W3C SRI §3.5, unknown algorithms do not fail opaque responses.
    if is_script_dest
        && !integrity.is_empty()
        && prop_bool(scope, parsed, "corsTainted")
        && elem_meta.is_some_and(|em| !prop_bool(scope, em, "hasCors"))
        && prop_fn(scope, ops, "op_csp_check_policy").is_some()
    {
        let iv = v8_str(scope, &integrity);
        if call_policy_op(scope, ops, iv.into(), "__sri_has_valid_metadata__").is_none() {
            set_prop_bool(scope, parsed, "corsTainted", false);
            modified = true;
        }
    }

    // CSP3 `'report-sha256'` / `'report-sha384'` / `'report-sha512'` (`csp-hash` reports)
    if is_script_dest
        && doc_has_report_hash
        && (200.0..=299.0).contains(&status)
        && let Some(ro_fn) = prop_fn(scope, ops, "op_csp_doc_report_only_check")
    {
        let is_opaque = is_opaque_response(scope, parsed, &mode_str, elem_meta);
        let mut sri_passes = true;
        let trim_integ = integrity.trim();
        if !trim_integ.is_empty() {
            let iv = v8_str(scope, trim_integ);
            if is_opaque
                && call_policy_op(scope, ops, iv.into(), "__sri_has_valid_metadata__").is_some()
            {
                sri_passes = false;
            } else if let Some(ver_fn) = prop_fn(scope, ops, "op_sri_verify") {
                let b64_s = truthy_str(scope, parsed, "bodyBase64");
                let is_b64 = !b64_s.is_empty();
                let payload = if is_b64 {
                    b64_s
                } else {
                    truthy_str(scope, parsed, "body")
                };
                let pv = v8_str(scope, &payload);
                let bv = v8::Boolean::new(scope, is_b64);
                if !ver_fn
                    .call(scope, ops.into(), &[pv.into(), bv.into(), iv.into()])
                    .is_some_and(|v| v.boolean_value(scope))
                {
                    sri_passes = false;
                }
            }
        }
        if sri_passes {
            let req = v8::Object::new(scope);
            set_prop_str(scope, req, "url", &fin_url);
            let b64_v = truthy_str(scope, parsed, "bodyBase64");
            let body_v = truthy_str(scope, parsed, "body");
            set_prop_str(scope, req, "bodyBase64", &b64_v);
            set_prop_str(scope, req, "body", &body_v);
            set_prop_bool(scope, req, "isOpaque", is_opaque);
            let k = v8_str(scope, "__doc_report_hash__");
            if let Some(posts) = ro_fn
                .call(scope, ops.into(), &[k.into(), req.into()])
                .and_then(as_arr)
            {
                v8::tc_scope!(let tc, scope);
                let ua = prop_obj(tc, global, "navigator")
                    .map(|n| truthy_str(tc, n, "userAgent"))
                    .unwrap_or_default();
                for i in 0..posts.length() {
                    let Some(item) = idx_obj(tc, posts, i) else {
                        continue;
                    };
                    let ep = truthy_str(tc, item, "endpoint");
                    let du = truthy_str(tc, item, "docUrl");
                    let body = v8::Object::new(tc);
                    set_prop_str(tc, body, "documentURL", &du);
                    let sub_u = truthy_str(tc, item, "subresourceUrl");
                    let hash_s = truthy_str(tc, item, "hash");
                    set_prop_str(tc, body, "subresourceURL", &sub_u);
                    set_prop_str(tc, body, "hash", &hash_s);
                    set_prop_str(tc, body, "type", "subresource");
                    set_prop_str(tc, body, "destination", "script");
                    let entry = v8::Object::new(tc);
                    set_prop_i32(tc, entry, "age", 0);
                    set_prop_str(tc, entry, "type", "csp-hash");
                    set_prop_str(tc, entry, "url", &du);
                    set_prop_str(tc, entry, "user_agent", &ua);
                    set_prop(tc, entry, "body", body.into());
                    let arr = v8::Array::new(tc, 1);
                    arr.set_index(tc, 0, entry.into());
                    post_json_report(tc, global, &ep, arr.into());
                }
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
        }
    }

    if raw.is_object() {
        parsed.into()
    } else if modified {
        v8::json::stringify(scope, parsed.into())
            .map(Into::into)
            .unwrap_or(raw)
    } else {
        raw
    }
}

fn schedule_stream_read<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'s, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    let (ops, orig_fetch, sid) = (
        idx_obj(scope, state, 0)?,
        idx_fn(scope, state, 1)?,
        state.get_index(scope, 2)?,
    );
    let (m, h, e) = (
        v8_str(scope, "__DITING_STREAM_READ"),
        v8_str(scope, "{}"),
        v8_str(scope, ""),
    );
    let res = orig_fetch.call(
        scope,
        ops.into(),
        &[
            sid,
            m.into(),
            h.into(),
            e.into(),
            e.into(),
            e.into(),
            e.into(),
            e.into(),
        ],
    )?;
    let p = promise_resolve(scope, global, res).and_then(as_obj)?;
    let step_cb = mk_rt_fn(scope, cb_drain_stream_step, state.into(), 1)?;
    call_method(scope, p, "then", &[step_cb.into()])
}

// `state`: [0] ops, [1] orig_fetch_raw, [2] sid_str, [3] chunks_arr,
//          [4] parsed, [5] ctx, [6] raw, [7] doc_has_report_hash, [8] resp_has_digest_or_sig
webidl_cb!(pub(super) fn cb_drain_stream_step(scope, global, args, mut rv) -> Option<()> {
    let state = as_arr(args.data())?;
    let (Some(chunks), Some(parsed), Some(ctx)) =
        (idx_arr(scope, state, 3), idx_obj(scope, state, 4), idx_arr(scope, state, 5))
    else {
        return None;
    };
    let raw = state.get_index(scope, 6).unwrap_or_else(|| v8::undefined(scope).into());
    let (doc_has_report_hash, resp_has_digest_or_sig) =
        (idx_bool(scope, state, 7), idx_bool(scope, state, 8));

    let mut done = true;
    let chunk_raw = args.get(0);
    if let Some(msg) = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, chunk_raw)
        && !prop_bool(scope, msg, "error") && !prop_bool(scope, msg, "aborted") {
            if let Some(u8v) = get_prop(scope, msg, "chunk").filter(|v| v.is_uint8_array()) {
                let len = chunks.length();
                chunks.set_index(scope, len, u8v);
            } else if let Some(b64_v) =
                get_prop(scope, msg, "bodyBase64").filter(|v| v.boolean_value(scope))
            {
                let len = chunks.length();
                chunks.set_index(scope, len, b64_v);
            }
            if !prop_bool(scope, msg, "done") {
                done = false;
            }
        }

    if !done
        && let Some(next_p) = schedule_stream_read(scope, global, state) {
            rv.set(next_p);
            return None;
        }

    let mut full: Vec<u8> = Vec::new();
    for i in 0..chunks.length() {
        if let Some(cv) = chunks.get_index(scope, i) {
            if let Ok(u8a) = Local::<v8::Uint8Array>::try_from(cv) {
                let n = u8a.byte_length();
                let start = full.len();
                full.resize(start + n, 0);
                let copied = u8a.copy_contents(&mut full[start..]);
                full.truncate(start + copied);
            } else if cv.is_string() {
                let cs = cv.to_rust_string_lossy(scope);
                let decoded = decode_forgiving(cs.as_bytes()).unwrap_or_else(|| decode_lossy(&cs));
                full.extend_from_slice(&decoded);
            }
        }
    }
    set_prop_str(scope, parsed, "bodyBase64", &encode_std(&full));
    set_prop_str(scope, parsed, "body", &String::from_utf8_lossy(&full));
    let sid_k = v8_str(scope, "streamId");
    let _ = parsed.delete(scope, sid_k.into());
    rv.set(finish_post_response(
        scope,
        global,
        ctx,
        parsed,
        raw,
        PostRespFlags { modified: true, doc_has_report_hash, resp_has_digest_or_sig },
    ));
});

webidl_cb!(pub(super) fn cb_fetch_post_resp(scope, global, args, mut rv) {
    let raw = args.get(0);
    let Some(parsed) = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, raw) else {
        rv.set(raw);
        return;
    };
    let Some(ctx) = as_arr(args.data()) else {
        rv.set(raw);
        return;
    };
    let (Some(ops), Some(orig_fetch), Some(iframe_resp_headers)) = (
        idx_obj(scope, ctx, CTX_OPS),
        idx_fn(scope, ctx, CTX_ORIG_FETCH),
        idx_map(scope, ctx, CTX_IFRAME_HDRS),
    ) else {
        rv.set(raw);
        return;
    };

    let url_str = idx_str_lossy(scope, ctx, CTX_URL).unwrap_or_default();
    let mode_str = idx_str_lossy(scope, ctx, CTX_MODE).unwrap_or_default();
    let hdr_str = idx_str_lossy(scope, ctx, CTX_HDR_STR).unwrap_or_default();
    let integrity = idx_str_lossy(scope, ctx, CTX_INTEGRITY).unwrap_or_default();
    let page_origin_str = idx_str_lossy(scope, ctx, CTX_PAGE_ORIGIN).unwrap_or_default();
    let creds_str = idx_str_lossy(scope, ctx, CTX_CREDS).unwrap_or_default();
    let flags = idx_i32(scope, ctx, CTX_FLAGS).unwrap_or(0);
    let is_script_dest = (flags & FLAG_IS_SCRIPT_DEST) != 0;
    let verify_manual_cors = (flags & FLAG_VERIFY_MANUAL_CORS) != 0;
    let integrity_has_ed25519 = (flags & FLAG_INTEGRITY_HAS_ED25519) != 0;
    let skip_doc_csp = (flags & FLAG_SKIP_DOC_CSP) != 0;
    let elem_meta = idx_obj(scope, ctx, CTX_ELEM_META);
    let req_iframe_csp = idx_obj(scope, ctx, CTX_REQ_IFRAME_CSP);

    let has_digest_or_sig = prop_obj(scope, parsed, "headers").is_some_and(|h| {
        !get_header_ci(scope, global, h, "unencoded-digest").is_empty()
            || !get_header_ci(scope, global, h, "signature-input").is_empty()
    });
    let has_redirect = prop_bool(scope, parsed, "redirected");

    let mut sec_flags = 0i32;
    if let Some(ro_fn) = prop_fn(scope, ops, "op_csp_doc_report_only_check") {
        let (k, e) = (v8_str(scope, "__doc_sec_flags__"), v8_str(scope, ""));
        if let Some(f_raw) = ro_fn
            .call(scope, ops.into(), &[k.into(), e.into()])
            .filter(|v| v.boolean_value(scope))
        {
            sec_flags = f_raw.int32_value(scope).unwrap_or(0);
        }
    } else if prop_fn(scope, ops, "op_csp_get_serialized")
        .and_then(|f| f.call(scope, ops.into(), &[]))
        .is_some_and(|v| v.boolean_value(scope))
    {
        sec_flags = 3;
    }
    let doc_has_csp = (sec_flags & 1) != 0;
    let doc_has_report_hash = (sec_flags & 2) != 0;
    let script_needs_opaque_sri = is_script_dest
        && !integrity.is_empty()
        && elem_meta.is_some_and(|em| !prop_bool(scope, em, "hasCors"));
    let has_iframe_csp =
        elem_meta.is_some_and(|em| prop_obj(scope, em, "iframeCsp").is_some());
    let is_csp_blocked = prop_bool(scope, parsed, "blocked")
        && truthy_str(scope, parsed, "error").contains("Content-Security-Policy");
    let needs_inspect = verify_manual_cors
        || mode_str == "navigate"
        || integrity_has_ed25519
        || script_needs_opaque_sri
        || (is_script_dest && doc_has_report_hash)
        || has_digest_or_sig
        || (has_redirect && has_iframe_csp)
        || ((has_redirect || is_csp_blocked) && doc_has_csp);
    if !needs_inspect {
        rv.set(raw);
        return;
    }

    if is_csp_blocked {
        crate::webidl::security::csp_report::flush_csp_violations(scope, global);
        if mode_str == "navigate" {
            rv_opt(&mut rv, blocked_frame_json(scope, global));
        } else {
            rv.set(raw);
        }
        return;
    }

    // Post-redirect CSP checks run BEFORE CORS blocking (Fetch / CSP3 §4.2).
    let fin_redir_url = [truthy_str(scope, parsed, "final_url"), truthy_str(scope, parsed, "url")]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    let mut hdr_parts = hdr_str.split('\0');
    let hdr_ct = hdr_parts.next().unwrap_or("");
    let hdr_csp_kind = hdr_parts.next().unwrap_or("");
    let hdr_dest = hdr_parts.next().unwrap_or("");
    let is_window_realm =
        get_prop(scope, global, "document").is_some_and(|v| v.is_object() && !v.is_null());
    if is_window_realm
        && !skip_doc_csp
        && prop_bool(scope, parsed, "redirected")
        && doc_has_csp
        && !hdr_ct.contains("application/csp-report")
        && !hdr_ct.contains("application/reports+json")
        && prop_fn(scope, ops, "op_csp_check_element").is_some()
    {
        let mut hops: Vec<String> = Vec::new();
        if let Some(chain) = prop_arr(scope, parsed, "redirect_chain") {
            for idx in 0..chain.length() {
                if let Some(u) = chain
                    .get_index(scope, idx)
                    .filter(|v| v.boolean_value(scope))
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    && !(idx == 0 && u == url_str) {
                        hops.push(u);
                    }
            }
        }
        if !fin_redir_url.is_empty()
            && fin_redir_url != url_str
            && !hops.iter().any(|h| h == &fin_redir_url)
        {
            hops.push(fin_redir_url.clone());
        }
        let em_dest = elem_meta.map(|em| truthy_str(scope, em, "dest")).unwrap_or_default();
        let redir_kind = if hdr_csp_kind == "form-action" {
            "form-action:redirect"
        } else if hdr_csp_kind == "object" {
            "object:redirect"
        } else if hdr_csp_kind == "media"
            || hdr_dest.eq_ignore_ascii_case("video")
            || hdr_dest.eq_ignore_ascii_case("audio")
        {
            "media:redirect"
        } else if hdr_csp_kind == "img" || hdr_dest.eq_ignore_ascii_case("image") || em_dest == "img" {
            "img:redirect"
        } else if mode_str == "navigate" {
            "frame:redirect"
        } else if em_dest == "style" || hdr_csp_kind == "style" {
            "style:redirect"
        } else if em_dest == "script" || is_script_dest || hdr_csp_kind == "script" {
            "script:redirect"
        } else {
            "connect:redirect"
        };
        if !hops.is_empty() {
            let extra_s = format!("__orig_url__{url_str}");
            let ok_redir = hops
                .iter()
                .filter(|h| !h.is_empty())
                .all(|hop| op_check_el(scope, ops, redir_kind, hop, &extra_s));
            if let Some(fl) = crate::webidl::core::v8_util::priv_get_fn(scope, global, b"diting#g:flushCspViolations") {
                let _ = fl.call(scope, global.into(), &[]);
            }
            if !ok_redir {
                let out = if mode_str == "navigate" {
                    blocked_frame_json(scope, global)
                } else {
                    blocked_resp_json(scope, "Blocked redirected fetch by Content-Security-Policy")
                };
                rv_opt(&mut rv, out);
                return;
            }
        }
    }

    // Per-iframe post-redirect CSP enforcement for `<script>` / `<link>` fetches
    // (preserves `rawSrc` so violation reports include the pre-redirect `urlHash`).
    if has_redirect
        && has_iframe_csp
        && let Some(em) = elem_meta
        && let Some(ic) = prop_obj(scope, em, "iframeCsp")
    {
        let mut hops: Vec<String> = Vec::new();
        if let Some(chain) = prop_arr(scope, parsed, "redirect_chain") {
            for idx in 0..chain.length() {
                if let Some(u) = chain
                    .get_index(scope, idx)
                    .filter(|v| v.boolean_value(scope))
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    && !(idx == 0 && u == url_str)
                {
                    hops.push(u);
                }
            }
        }
        if !fin_redir_url.is_empty()
            && fin_redir_url != url_str
            && !hops.iter().any(|h| h == &fin_redir_url)
        {
            hops.push(fin_redir_url.clone());
        }
        if !hops.is_empty() {
            let em_dest = truthy_str(scope, em, "dest");
            let redir_kind = if em_dest == "style" {
                "style:redirect"
            } else {
                "script:redirect"
            };
            let raw_src = {
                let r = truthy_str(scope, em, "rawSrc");
                if !r.is_empty() { r } else { url_str.clone() }
            };
            let em_nonce = truthy_str(scope, em, "nonce");
            let o_doc = prop_obj(scope, em, "ownerDoc");
            let o_win = prop_obj(scope, em, "ownerWin");
            let null_v: Local<v8::Value> = v8::null(scope).into();
            let doc_v = o_doc.map(Into::into).unwrap_or(null_v);
            let win_v = o_win.map(Into::into).unwrap_or(null_v);
            let tgt_v = prop_obj(scope, em, "el").map(Into::into).unwrap_or(doc_v);
            for hop in hops.iter().filter(|h| !h.is_empty()) {
                let payload = v8::Object::new(scope);
                set_prop_str(scope, payload, "kind", redir_kind);
                set_prop_str(scope, payload, "targetUrl", hop);
                set_prop_str(scope, payload, "rawSrc", &raw_src);
                set_prop_str(scope, payload, "nonce", &em_nonce);
                set_prop_str(scope, payload, "integrity", &integrity);
                set_prop_bool(scope, payload, "isInline", false);
                let chk = super::eval_iframe_csp_action(
                    scope,
                    global,
                    ops,
                    Some(ic),
                    o_doc,
                    payload.into(),
                );
                super::super::iframe_csp::queue_iframe_spvs(
                    scope,
                    global,
                    doc_v,
                    win_v,
                    tgt_v,
                    chk.violations,
                );
                if chk.blocked {
                    rv_opt(
                        &mut rv,
                        blocked_resp_json(
                            scope,
                            "Blocked redirected fetch by iframe Content-Security-Policy",
                        ),
                    );
                    return;
                }
            }
        }
    }

    if prop_bool(scope, parsed, "blocked") || prop_bool(scope, parsed, "corsBlocked") {
        rv.set(raw);
        return;
    }
    let mut modified = false;

    if verify_manual_cors {
        let chdrs = prop_obj(scope, parsed, "headers").unwrap_or_else(|| v8::Object::new(scope));
        let acao = get_header_ci(scope, global, chdrs, "access-control-allow-origin")
            .trim()
            .to_string();
        let acac = get_header_ci(scope, global, chdrs, "access-control-allow-credentials")
            .trim()
            .to_string();
        let cors_ok = if creds_str == "include" {
            acao == page_origin_str && acac == "true"
        } else {
            acao == "*" || (!page_origin_str.is_empty() && acao == page_origin_str)
        };
        if !cors_ok {
            rv_opt(&mut rv, blocked_resp_json(scope, "CORS check failed for Accept-Signature request"));
            return;
        }
        set_prop_bool(scope, parsed, "isOpaqueNoCors", false);
        set_prop_bool(scope, parsed, "corsTainted", false);
        modified = true;
    }

    if mode_str == "navigate" {
        let hdrs = prop_obj(scope, parsed, "headers").unwrap_or_else(|| v8::Object::new(scope));
        let fin_url = if !fin_redir_url.is_empty() { fin_redir_url } else { url_str.clone() };
        let csp_val = get_header_ci(scope, global, hdrs, "content-security-policy");
        let allow_csp_from = get_header_ci(scope, global, hdrs, "allow-csp-from");
        let raw_metas = if crate::webidl::core::v8_util::priv_get_bool(
            scope,
            global,
            b"diting#g:cspMetaHookInstalled",
        ) {
            get_prop(scope, parsed, "body")
                .filter(|v| v.is_string())
                .map(|v| extract_raw_meta_csp(&v.to_rust_string_lossy(scope)))
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let meta_arr = v8::Array::new(scope, raw_metas.len() as i32);
        for (idx, mp) in raw_metas.iter().enumerate() {
            let sv = v8_str(scope, mp);
            meta_arr.set_index(scope, idx as u32, sv.into());
        }
        let rec = v8::Object::new(scope);
        set_prop_str(scope, rec, "docUrl", &fin_url);
        set_prop_str(scope, rec, "csp", &csp_val);
        set_prop_str(scope, rec, "rawRespCsp", &csp_val);
        for (prop, hdr) in [
            ("cspRo", "content-security-policy-report-only"),
            ("ep", "reporting-endpoints"),
            ("rt", "report-to"),
            ("ipEnf", "integrity-policy"),
            ("ipRo", "integrity-policy-report-only"),
        ] {
            let hv = get_header_ci(scope, global, hdrs, hdr);
            set_prop_str(scope, rec, prop, &hv);
        }
        set_prop_str(scope, rec, "allowCspFrom", &allow_csp_from);
        set_prop(scope, rec, "rawMetaPolicies", meta_arr.into());
        let nav_ct = get_header_ci(scope, global, hdrs, "content-type");
        let nav_ct_ess = nav_ct
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        if (nav_ct_ess == "application/xml"
            || nav_ct_ess == "text/xml"
            || nav_ct_ess.ends_with("+xml"))
            && let Some(body_s) = get_prop(scope, parsed, "body")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    get_prop(scope, parsed, "bodyBase64")
                        .filter(|v| v.is_string())
                        .map(|v| {
                            let b64 = v.to_rust_string_lossy(scope);
                            let bytes =
                                crate::webidl::fetch::fetch_helpers::decode_base64_clean(&b64);
                            String::from_utf8_lossy(&bytes).into_owned()
                        })
                })
        {
            let xslt_hrefs =
                crate::webidl::window::tail_xslt_pseudo::extract_xml_xslt_hrefs(&body_s);
            if !xslt_hrefs.is_empty() {
                let xa = v8::Array::new(scope, xslt_hrefs.len() as i32);
                for (xi, href) in xslt_hrefs.iter().enumerate() {
                    let sv = v8_str(scope, href);
                    xa.set_index(scope, xi as u32, sv.into());
                }
                set_prop(scope, rec, "xmlXsltHrefs", xa.into());
            }
        }

        if iframe_resp_headers.size() >= 256 {
            iframe_resp_headers.clear();
        }
        let fk = v8_str(scope, &fin_url);
        let _ = iframe_resp_headers.set(scope, fk.into(), rec.into());
        if url_str != fin_url {
            let uk = v8_str(scope, &url_str);
            let _ = iframe_resp_headers.set(scope, uk.into(), rec.into());
        }

        if let Some(ric) = req_iframe_csp {
            let req_csp = truthy_str(scope, ric, "requiredCsp");
            if !req_csp.is_empty() {
                let pobj = v8::Object::new(scope);
                set_prop_str(scope, pobj, "requiredCsp", &req_csp);
                set_prop_str(scope, pobj, "returnedCsp", &csp_val);
                set_prop_str(scope, pobj, "allowCspFrom", &allow_csp_from);
                let eo = truthy_str(scope, ric, "embedderOrigin");
                set_prop_str(scope, pobj, "embedderOrigin", &eo);
                set_prop_str(scope, pobj, "targetUrl", &fin_url);
                if let Some(pj) = v8::json::stringify(scope, pobj.into()) {
                    if let Some(sub_ok) = call_policy_op(scope, ops, pj.into(), "__csp_embedded_check__") {
                        if sub_ok == "BLOCK" {
                            rv_opt(&mut rv, blocked_frame_json(scope, global));
                            return;
                        }
                        set_prop_str(scope, rec, "requiredCsp", &req_csp);
                        if sub_ok == "ENFORCE_REQUIRED" {
                            let merged = if csp_val.is_empty() {
                                req_csp
                            } else {
                                format!("{csp_val}, {req_csp}")
                            };
                            set_prop_str(scope, rec, "csp", &merged);
                        }
                    } else if prop_fn(scope, ops, "op_csp_check_policy").is_some() {
                        set_prop_str(scope, rec, "requiredCsp", &req_csp);
                    }
                }
            }
        }
        if modified
            && let Some(out) = v8::json::stringify(scope, parsed.into()) {
                rv.set(out.into());
                return;
            }
        rv.set(raw);
        return;
    }

    let hdrs = prop_obj(scope, parsed, "headers").unwrap_or_else(|| v8::Object::new(scope));
    let resp_has_digest_or_sig =
        !get_header_ci(scope, global, hdrs, "unencoded-digest").is_empty()
            || !get_header_ci(scope, global, hdrs, "signature-input").is_empty();

    if (resp_has_digest_or_sig || integrity_has_ed25519)
        && get_prop(scope, parsed, "streamId").is_some_and(|v| v.is_number())
    {
        let sid_s = prop_f64(scope, parsed, "streamId")
            .map(|n| (n as i64).to_string())
            .unwrap_or_default();
        let state = v8::Array::new(scope, 9);
        let chunks = v8::Array::new(scope, 0);
        let sid_v = v8_str(scope, &sid_s);
        let drh = v8::Boolean::new(scope, doc_has_report_hash);
        let rds = v8::Boolean::new(scope, resp_has_digest_or_sig);
        state.set_index(scope, 0, ops.into());
        state.set_index(scope, 1, orig_fetch.into());
        state.set_index(scope, 2, sid_v.into());
        state.set_index(scope, 3, chunks.into());
        state.set_index(scope, 4, parsed.into());
        state.set_index(scope, 5, ctx.into());
        state.set_index(scope, 6, raw);
        state.set_index(scope, 7, drh.into());
        state.set_index(scope, 8, rds.into());
        if let Some(p) = schedule_stream_read(scope, global, state) {
            rv.set(p);
            return;
        }
    }

    rv.set(finish_post_response(
        scope,
        global,
        ctx,
        parsed,
        raw,
        PostRespFlags { modified, doc_has_report_hash, resp_has_digest_or_sig },
    ));
});

// ============================================================================
// Pure-Rust raw-HTML `<meta http-equiv="Content-Security-Policy">` parser
// ============================================================================

fn decode_html_attr_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&'
            && let Some(rel) = bytes[i + 1..].iter().position(|&b| b == b';')
        {
            let body = &s[i + 1..i + 1 + rel];
            let decoded =
                if let Some(h) = body.strip_prefix("#x").or_else(|| body.strip_prefix("#X")) {
                    (!h.is_empty() && h.bytes().all(|b| b.is_ascii_hexdigit()))
                        .then(|| u32::from_str_radix(h, 16).ok().and_then(char::from_u32))
                        .flatten()
                } else if let Some(d) = body.strip_prefix('#') {
                    (!d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()))
                        .then(|| d.parse::<u32>().ok().and_then(char::from_u32))
                        .flatten()
                } else if body.eq_ignore_ascii_case("apos") {
                    Some('\'')
                } else if body.eq_ignore_ascii_case("quot") {
                    Some('"')
                } else if body.eq_ignore_ascii_case("lt") {
                    Some('<')
                } else if body.eq_ignore_ascii_case("gt") {
                    Some('>')
                } else if body.eq_ignore_ascii_case("amp") {
                    Some('&')
                } else {
                    None
                };
            if let Some(ch) = decoded {
                out.push(ch);
                i += rel + 2;
                continue;
            }
        }
        let Some(ch) = s[i..].chars().next() else {
            break;
        };
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn find_meta_attr_value<'a>(attrs: &'a str, target_name: &str) -> Option<&'a str> {
    let (bytes, nlen) = (attrs.as_bytes(), target_name.len());
    let len = bytes.len();
    let mut i = 0usize;
    while i + nlen <= len {
        let prev_word = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if !prev_word && bytes[i..i + nlen].eq_ignore_ascii_case(target_name.as_bytes()) {
            let mut j = i + nlen;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < len && bytes[j] == b'=' {
                j += 1;
                while j < len && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j >= len {
                    return None;
                }
                if bytes[j] == b'"' || bytes[j] == b'\'' {
                    let q = bytes[j];
                    let start = j + 1;
                    let rel = bytes[start..].iter().position(|&b| b == q)?;
                    return Some(&attrs[start..start + rel]);
                }
                let start = j;
                while j < len
                    && !bytes[j].is_ascii_whitespace()
                    && !matches!(bytes[j], b'"' | b'\'' | b'=' | b'<' | b'>' | b'`')
                {
                    j += 1;
                }
                if j > start {
                    return Some(&attrs[start..j]);
                }
            }
        }
        i += 1;
    }
    None
}

/// Zero-allocation SIMD/SWAR scan from `start` for `<` followed by `m`/`M`
/// (potential `<meta`) or `!` (potential `<!--` comment).
#[inline]
fn find_lt_meta_or_bang(bytes: &[u8], start: usize) -> usize {
    let len = bytes.len();
    let mut i = start;
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::{
            vandq_u8, vceqq_u8, vdupq_n_u8, vextq_u8, vget_lane_u64, vld1q_u8, vmaxvq_u8, vorrq_u8,
            vreinterpret_u64_u8, vreinterpretq_u16_u8, vshrn_n_u16,
        };
        // SAFETY: NEON is mandatory on aarch64; bounds checked before every load.
        unsafe {
            let (v_lt, v_case, v_m, v_bang) = (
                vdupq_n_u8(b'<'),
                vdupq_n_u8(0x20),
                vdupq_n_u8(b'm'),
                vdupq_n_u8(b'!'),
            );
            let match16 = |c: std::arch::aarch64::uint8x16_t, n: std::arch::aarch64::uint8x16_t| {
                vandq_u8(
                    vceqq_u8(c, v_lt),
                    vorrq_u8(vceqq_u8(vorrq_u8(n, v_case), v_m), vceqq_u8(n, v_bang)),
                )
            };
            let ptr = bytes.as_ptr();
            while i + 65 <= len {
                let (c0, c1, c2, c3, c4) = (
                    vld1q_u8(ptr.add(i)),
                    vld1q_u8(ptr.add(i + 16)),
                    vld1q_u8(ptr.add(i + 32)),
                    vld1q_u8(ptr.add(i + 48)),
                    vld1q_u8(ptr.add(i + 49)),
                );
                let h0 = match16(c0, vextq_u8::<1>(c0, c1));
                let h1 = match16(c1, vextq_u8::<1>(c1, c2));
                let h2 = match16(c2, vextq_u8::<1>(c2, c3));
                let h3 = match16(c3, c4);
                if vmaxvq_u8(vorrq_u8(vorrq_u8(h0, h1), vorrq_u8(h2, h3))) != 0 {
                    for (off, h) in [(0usize, h0), (16, h1), (32, h2), (48, h3)] {
                        let m = vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(
                            vreinterpretq_u16_u8(h),
                        )));
                        if m != 0 {
                            return i + off + (m.trailing_zeros() >> 2) as usize;
                        }
                    }
                }
                i += 64;
            }
            while i + 17 <= len {
                let h = match16(vld1q_u8(ptr.add(i)), vld1q_u8(ptr.add(i + 1)));
                let m = vget_lane_u64::<0>(vreinterpret_u64_u8(vshrn_n_u16::<4>(
                    vreinterpretq_u16_u8(h),
                )));
                if m != 0 {
                    return i + (m.trailing_zeros() >> 2) as usize;
                }
                i += 16;
            }
        }
    }
    while i + 1 < len {
        let Some(rel) = bytes[i..len - 1].iter().position(|&b| b == b'<') else {
            return len;
        };
        let idx = i + rel;
        let b1 = bytes[idx + 1];
        if (b1 | 0x20) == b'm' || b1 == b'!' {
            return idx;
        }
        i = idx + 1;
    }
    len
}

pub(in super::super) fn extract_raw_meta_csp(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = html.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i + 5 <= len {
        i = find_lt_meta_or_bang(bytes, i);
        if i + 4 > len {
            break;
        }
        if bytes[i + 1] == b'!' {
            if bytes[i + 2] == b'-' && bytes[i + 3] == b'-' {
                i = match html[i + 4..].find("-->") {
                    Some(rel_end) => i + 4 + rel_end + 3,
                    None => i + 4,
                };
            } else {
                i += 2;
            }
            continue;
        }
        if i + 5 <= len
            && bytes[i + 1..i + 5].eq_ignore_ascii_case(b"meta")
            && (i + 5 == len || !(bytes[i + 5].is_ascii_alphanumeric() || bytes[i + 5] == b'_'))
        {
            let attr_start = i + 5;
            let Some(rel_gt) = bytes[attr_start..].iter().position(|&b| b == b'>') else {
                break;
            };
            let mut attr_end = attr_start + rel_gt;
            if attr_end > attr_start && bytes[attr_end - 1] == b'/' {
                attr_end -= 1;
            }
            let attrs = &html[attr_start..attr_end];
            if let Some(raw_he) = find_meta_attr_value(attrs, "http-equiv")
                && if !raw_he.contains('&') {
                    raw_he
                        .trim()
                        .eq_ignore_ascii_case("content-security-policy")
                } else {
                    decode_html_attr_entities(raw_he)
                        .trim()
                        .eq_ignore_ascii_case("content-security-policy")
                }
                && let Some(raw_c) = find_meta_attr_value(attrs, "content")
            {
                let decoded = decode_html_attr_entities(raw_c);
                let t = decoded.trim();
                if !t.is_empty() {
                    out.push(t.to_string());
                }
            }
            i = attr_start + rel_gt + 1;
            continue;
        }
        i += 2;
    }
    out
}

// ============================================================================
// Sync XHR post-redirect `connect-src` enforcement & `<link rel="prefetch">`
// ============================================================================

fn has_doc_csp_local(scope: &mut v8::PinScope<'_, '_>, ops: Local<'_, v8::Object>) -> bool {
    prop_fn(scope, ops, "op_csp_get_serialized")
        .and_then(|f| f.call(scope, ops.into(), &[]))
        .is_some_and(|v| v.boolean_value(scope))
}

webidl_cb!(pub(in super::super) fn cb_op_fetch_url_sync_wrap(scope, global, args, mut rv) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let (Some(ops), Some(orig_sync)) = (idx_obj(scope, cfg, 0), idx_fn(scope, cfg, 1)) else {
        return None;
    };
    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    let raw_val = orig_sync.call(scope, ops.into(), &fwd)?;
    if let Some(parsed) = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, raw_val)
        && prop_bool(scope, parsed, "redirected") && has_doc_csp_local(scope, ops) {
            let url_str = val_or_empty_str(scope, args.get(0));
            let fin = [
                truthy_str(scope, parsed, "final_url"),
                truthy_str(scope, parsed, "url"),
            ]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_default();
            if !fin.is_empty() && fin != url_str {
                let mut blocked_obj: Option<Local<v8::Value>> = None;
                v8::tc_scope!(let tc, scope);
                let ok = op_check_el(
                    tc,
                    ops,
                    "connect:redirect",
                    &fin,
                    &format!("__orig_url__{url_str}"),
                );
                if let Some(fl) = crate::webidl::core::v8_util::priv_get_fn(tc, global, b"diting#g:flushCspViolations") {
                    let _ = fl.call(tc, global.into(), &[]);
                }
                if !ok {
                    let bobj = v8::Object::new(tc);
                    set_prop_bool(tc, bobj, "blocked", true);
                    set_prop_i32(tc, bobj, "status", 0);
                    set_prop_str(tc, bobj, "error", "Blocked by CSP redirect");
                    blocked_obj = Some(bobj.into());
                }
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
                if let Some(bo) = blocked_obj {
                    rv.set(bo);
                    return None;
                }
            }
        }
    rv.set(raw_val);
});

fn record_prefetch_timing(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    t0: f64,
    abs_url: Local<'_, v8::Value>,
    resp_val: Local<'_, v8::Value>,
    req_start: f64,
) {
    v8::tc_scope!(let tc, scope);
    if let Some(rec_fn) = prop_fn(tc, global, "__recordFetchTiming") {
        let extra = v8::Object::new(tc);
        set_prop_f64(tc, extra, "requestStart", req_start);
        let t0_v = v8::Number::new(tc, t0).into();
        let link_v = v8_str(tc, "link").into();
        let _ = rec_fn.call(
            tc,
            global.into(),
            &[t0_v, abs_url, link_v, resp_val, extra.into()],
        );
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

webidl_cb!(pub(super) fn cb_prefetch_blocked_or_err(scope, global, args) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let el = idx_obj(scope, cfg, 0)?;
    let t0 = cfg.get_index(scope, 1).and_then(|v| v.number_value(scope)).unwrap_or(1.0);
    let abs_url = cfg.get_index(scope, 2).unwrap_or_else(|| v8_str(scope, "").into());
    let null_v: Local<v8::Value> = v8::null(scope).into();
    record_prefetch_timing(scope, global, t0, abs_url, null_v, 0.0);
    dispatch_simple_event(scope, global, el, "error");
});

webidl_cb!(pub(super) fn cb_prefetch_fetch_then(scope, global, args) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let el = idx_obj(scope, cfg, 0)?;
    let t0 = cfg.get_index(scope, 1).and_then(|v| v.number_value(scope)).unwrap_or(1.0);
    let abs_url = cfg.get_index(scope, 2).unwrap_or_else(|| v8_str(scope, "").into());
    let parsed_opt = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0));
    let ok_obj = parsed_opt.filter(|&p| {
        !prop_bool(scope, p, "blocked")
            && !prop_bool(scope, p, "corsBlocked")
            && prop_f64(scope, p, "status").is_some_and(|st| (200.0..400.0).contains(&st))
    });
    let ok = ok_obj.is_some();
    let resp_arg: Local<v8::Value> = ok_obj.map(Into::into).unwrap_or_else(|| v8::null(scope).into());
    record_prefetch_timing(scope, global, t0, abs_url, resp_arg, if ok { t0 } else { 0.0 });
    dispatch_simple_event(scope, global, el, if ok { "load" } else { "error" });
});

fn handle_prefetch_link_el(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    let foreign = get_prop(scope, el, "ownerDocument")
        .filter(|v| v.boolean_value(scope))
        .is_some_and(|od| {
            !prop_obj(scope, global, "document").is_some_and(|d| od.strict_equals(d.into()))
        });
    if prop_bool(scope, el, "_ditingPrefetchHandled")
        || foreign
        || elem_tag_lower(scope, el) != "link"
    {
        return;
    }
    if !elem_attr_str(scope, el, "rel")
        .split_whitespace()
        .any(|t| t.eq_ignore_ascii_case("prefetch"))
    {
        return;
    }
    let href_raw = elem_attr_str(scope, el, "href");
    let href = href_raw.trim();
    if href.is_empty() {
        return;
    }
    set_prop_bool(scope, el, "_ditingPrefetchHandled", true);
    let base = prop_obj(scope, global, "document")
        .map(|d| truthy_str(scope, d, "baseURI"))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            prop_obj(scope, global, "location")
                .map(|l| truthy_str(scope, l, "href"))
                .unwrap_or_default()
        });
    let abs_url = resolve_url_str(href, &base);
    if !is_http_url(&abs_url) {
        return;
    }
    let t0 = prop_obj(scope, global, "performance")
        .and_then(|p| call_method(scope, p, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(1.0)
        .max(1.0);
    let allowed = if has_doc_csp_local(scope, ops)
        && prop_fn(scope, ops, "op_csp_check_element").is_some()
    {
        v8::tc_scope!(let tc, scope);
        let r = op_check_el(tc, ops, "prefetch", &abs_url, "");
        if let Some(fl) =
            crate::webidl::core::v8_util::priv_get_fn(tc, global, b"diting#g:flushCspViolations")
        {
            let _ = fl.call(tc, global.into(), &[el.into()]);
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
            true
        } else {
            r
        }
    } else {
        true
    };
    let abs_v8 = v8_str(scope, &abs_url);
    let cfg = v8::Array::new(scope, 3);
    cfg.set_index(scope, 0, el.into());
    cfg.set_index(scope, 1, v8::Number::new(scope, t0).into());
    cfg.set_index(scope, 2, abs_v8.into());
    if !allowed {
        if let Some(cb) = mk_rt_fn(scope, cb_prefetch_blocked_or_err, cfg.into(), 0) {
            let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
        }
        return;
    }
    let Some(orig_op) = priv_get_fn(scope, global, b"diting#g:origOpFetch").or_else(|| {
        let f = prop_fn(scope, ops, "op_fetch_url")?;
        call_method(scope, f.into(), "bind", &[ops.into()]).and_then(as_fn)
    }) else {
        return;
    };
    let mode_s = if elem_has_attr(scope, el, "crossorigin") {
        "cors"
    } else {
        "no-cors"
    };
    let emp = v8_str(scope, "");
    let req = SimpleFetchReq {
        url: &abs_url,
        method: "GET",
        hdrs: "{}",
        mode: mode_s,
    };
    let Some(p) = call_orig_fetch_simple(scope, global, orig_op, &req, emp.into())
        .and_then(|r| promise_resolve(scope, global, r))
        .and_then(as_obj)
    else {
        return;
    };
    if let (Some(then_cb), Some(catch_cb)) = (
        mk_rt_fn(scope, cb_prefetch_fetch_then, cfg.into(), 1),
        mk_rt_fn(scope, cb_prefetch_blocked_or_err, cfg.into(), 1),
    ) && let Some(p2) = call_method(scope, p, "then", &[then_cb.into()]).and_then(as_obj)
    {
        let _ = call_method(scope, p2, "catch", &[catch_cb.into()]);
    }
}

fn is_link_tag(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let ln = truthy_str(scope, el, "localName");
    let tag = if !ln.is_empty() {
        ln
    } else {
        truthy_str(scope, el, "tagName")
    };
    tag == "link" || tag == "LINK"
}

webidl_cb!(pub(in super::super) fn cb_scan_prefetch_subtree(scope, global, args) -> Option<()> {
    let (Some(ops), Some(node)) = (as_obj(args.data()), as_obj(args.get(0))) else {
        return None;
    };
    let nt = prop_i32(scope, node, "nodeType").unwrap_or(0);
    if nt != 1 && nt != 11 {
        return None;
    }
    if nt == 1 && is_link_tag(scope, node) {
        handle_prefetch_link_el(scope, global, ops, node);
    }
    let ch = prop_obj(scope, node, "firstElementChild")?;
    let mut stack = vec![ch];
    while let Some(el) = stack.pop() {
        if is_link_tag(scope, el) {
            handle_prefetch_link_el(scope, global, ops, el);
        }
        if let Some(sib) = prop_obj(scope, el, "nextElementSibling") {
            stack.push(sib);
        }
        if let Some(fc) = prop_obj(scope, el, "firstElementChild") {
            stack.push(fc);
        }
    }
});

#[cfg(test)]
mod tests {
    use super::extract_raw_meta_csp;

    #[test]
    fn csp_meta_extract_raw_fast_skip_and_edge_cases() {
        assert!(extract_raw_meta_csp("").is_empty());
        assert!(extract_raw_meta_csp("<!DOCTYPE html><div>hello world</div>").is_empty());
        assert!(
            extract_raw_meta_csp(
                r#"<!DOCTYPE html><html><head><meta charset="utf-8"><meta http-equiv="X-UA-Compatible" content="IE=edge"></head><body><main><mark>hi</mark></main></body></html>"#
            )
            .is_empty()
        );
        assert_eq!(
            extract_raw_meta_csp(
                r#"<html><head><meta http-equiv="Content-Security-Policy" content="default-src 'self'"></head></html>"#
            ),
            vec!["default-src 'self'"]
        );
        assert_eq!(
            extract_raw_meta_csp(
                r#"<META HTTP-EQUIV='&#x43;ontent-Security-Policy' CONTENT="script-src &#39;self&#39; &amp; &quot;x&quot;"/>"#
            ),
            vec![r#"script-src 'self' & "x""#]
        );
        // Commented-out `<meta>` is ignored; subsequent live `<meta>` is extracted.
        assert_eq!(
            extract_raw_meta_csp(
                r#"<!-- <meta http-equiv="Content-Security-Policy" content="default-src 'none'"> --><meta http-equiv="Content-Security-Policy" content="img-src *">"#
            ),
            vec!["img-src *"]
        );
        // Unclosed comment preserves trailing scan parity with legacy behavior.
        assert_eq!(
            extract_raw_meta_csp(
                r#"<!-- unclosed <meta http-equiv="Content-Security-Policy" content="style-src 'self'">"#
            ),
            vec!["style-src 'self'"]
        );
        // Non-meta tag starting with `meta` (`<metadata>`) is ignored.
        assert!(
            extract_raw_meta_csp(
                r#"<metadata http-equiv="Content-Security-Policy" content="default-src 'none'">"#
            )
            .is_empty()
        );
        // Exercise 64-byte NEON loop, 16-byte loop, and scalar tail across all alignments.
        for pad in 0..72 {
            let mut doc = "a".repeat(pad);
            doc.push_str(r#"<main></main><!----><meta http-equiv="Content-Security-Policy" content="default-src 'none'">"#);
            doc.push_str(&"b".repeat(72 - pad));
            assert_eq!(
                extract_raw_meta_csp(&doc),
                vec!["default-src 'none'"],
                "alignment pad={pad}"
            );
        }
    }
}
