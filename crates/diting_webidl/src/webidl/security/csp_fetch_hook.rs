//! Runtime `_OPS.op_fetch_url` + `globalThis.fetch` security interceptor for:
//! - RFC 9530 `Unencoded-Digest` verification (including streaming `fetch()` & workers)
//! - WICG Signature-based SRI (`Accept-Signature`, `Signature`, `Signature-Input`, `ed25519-...`)
//! - W3C `Integrity-Policy` / `Integrity-Policy-Report-Only` enforcement & reporting
//! - CSP3 `'report-sha256'` / `'report-sha384'` / `'report-sha512'` (`csp-hash` reports)
//! - CSP3 Embedded Enforcement (`Sec-Required-CSP`, `Allow-CSP-From`, subsumption)
//! - Per-iframe response header capture (`CSP`, `Integrity-Policy`, `Reporting-Endpoints`)

#[path = "csp_fetch_hook_async.rs"]
mod fetch_async;

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, cb_noop, idx_fn, idx_map, idx_obj, priv_ensure_map, priv_get_fn,
    priv_set, promise_resolve, prop_arr, prop_bool, prop_fn, prop_obj, prop_str, prop_u32,
    set_prop_bool, set_prop_str, webidl_cb,
};
use std::collections::HashMap;

use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{
    RawCb, alloc_patch_slot, make_native_fn, read_patch_slot,
};
use crate::webidl::security::csp_report::{get_priv, set_priv};
use crate::webidl::worker::worker_core::call_method;
use v8::{Local, PropertyAttribute};

use fetch_async::{
    CTX_CREDS, CTX_ELEM_META, CTX_FLAGS, CTX_HDR_STR, CTX_IFRAME_HDRS, CTX_INTEGRITY, CTX_MODE,
    CTX_OPS, CTX_ORIG_FETCH, CTX_PAGE_ORIGIN, CTX_REQ_IFRAME_CSP, CTX_URL,
    FLAG_INTEGRITY_HAS_ED25519, FLAG_IS_SCRIPT_DEST, FLAG_SKIP_DOC_CSP, FLAG_VERIFY_MANUAL_CORS,
    IntegrityViol, blocked_resp_json, cb_drain_stream_step, cb_fetch_post_resp,
    cb_prefetch_blocked_or_err, cb_prefetch_fetch_then, decode_local_data_or_blob_json,
    emit_integrity_violation,
};
pub(super) use fetch_async::{
    cb_op_fetch_url_sync_wrap, cb_scan_prefetch_subtree, extract_raw_meta_csp,
};

const PRIV_OPS_FETCH_HOOKED: &str = "diting:ops_fetch_sec_hooked";

pub(super) const FETCH_HOOK_REFS: [RawCb; 9] = [
    cb_fetch_sec_wrap,
    cb_op_fetch_url_wrap,
    cb_fetch_post_resp,
    cb_drain_stream_step,
    cb_op_fetch_url_sync_wrap,
    cb_prefetch_blocked_or_err,
    cb_prefetch_fetch_then,
    cb_scan_prefetch_subtree,
    cb_eval_iframe_csp_action,
];

// ============================================================================
// Shared pure-Rust / V8 helpers (reused by `csp_iframe_d2`, `csp_dom_hook_d2`,
// and `csp_fetch_hook_async_d2`)
// ============================================================================

pub(super) fn mk_rt_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    data: Local<'s, v8::Value>,
    len: i32,
) -> Option<Local<'s, v8::Function>> {
    v8::Function::builder_raw(cb)
        .data(data)
        .length(len)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
}

pub(super) fn def_hidden_ro(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let k = v8_str(scope, name);
    let _ = obj.define_own_property(
        scope,
        k.into(),
        val,
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
}

pub(super) fn def_hidden_rw(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    if let Some(pk) = crate::webidl::core::v8_util::internal_priv_key(name) {
        crate::webidl::core::v8_util::priv_set(scope, obj, pk, val);
        return;
    }
    let k = v8_str(scope, name);
    let _ = obj.define_own_property(scope, k.into(), val, PropertyAttribute::DONT_ENUM);
}

pub(super) fn val_or_empty_str(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
) -> String {
    if !val.boolean_value(scope) {
        return String::new();
    }
    val.to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

pub(super) fn truthy_str(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
) -> String {
    get_prop(scope, obj, key)
        .map(|v| val_or_empty_str(scope, v))
        .unwrap_or_default()
}

pub(super) fn elem_attr_str(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    name: &str,
) -> String {
    let k = v8_str(scope, name);
    call_method(scope, el, "getAttribute", &[k.into()])
        .map(|v| val_or_empty_str(scope, v))
        .unwrap_or_default()
}

pub(super) fn elem_has_attr(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    name: &str,
) -> bool {
    let k = v8_str(scope, name);
    call_method(scope, el, "hasAttribute", &[k.into()]).is_some_and(|v| v.boolean_value(scope))
}

pub(super) fn elem_tag_lower(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> String {
    let ln = truthy_str(scope, el, "localName");
    if !ln.is_empty() {
        ln.to_ascii_lowercase()
    } else {
        truthy_str(scope, el, "tagName").to_ascii_lowercase()
    }
}

pub(super) fn nonce_of(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    let n = truthy_str(scope, el, "nonce");
    if !n.is_empty() {
        n
    } else {
        elem_attr_str(scope, el, "nonce")
    }
}

pub(super) fn qsa_objs<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    root: Local<'_, v8::Object>,
    sel: &str,
) -> Vec<Local<'s, v8::Object>> {
    let sv = v8_str(scope, sel);
    let Some(nl) = call_method(scope, root, "querySelectorAll", &[sv.into()]).and_then(as_obj)
    else {
        return Vec::new();
    };
    const MAX_QSA_NODES: u32 = 100_000;
    let len = prop_u32(scope, nl, "length")
        .unwrap_or(0)
        .min(MAX_QSA_NODES);
    let mut out = Vec::with_capacity((len as usize).min(1024));
    for i in 0..len {
        if scope.is_execution_terminating() {
            break;
        }
        if let Some(el) = nl.get_index(scope, i).and_then(as_obj) {
            out.push(el);
        }
    }
    out
}

pub(super) fn parse_json_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    raw: &str,
) -> Option<Local<'s, v8::Object>> {
    v8::tc_scope!(let tc, scope);
    let s = v8_str(tc, raw);
    let parsed = v8::json::parse(tc, s).and_then(as_obj);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        None
    } else {
        parsed
    }
}

pub(super) fn op_check_el(
    scope: &mut v8::PinScope<'_, '_>,
    ops: Local<'_, v8::Object>,
    kind: &str,
    url: &str,
    extra: &str,
) -> bool {
    let (kv, uv, ev) = (
        v8_str(scope, kind),
        v8_str(scope, url),
        v8_str(scope, extra),
    );
    call_method(
        scope,
        ops,
        "op_csp_check_element",
        &[kv.into(), uv.into(), ev.into()],
    )
    .is_some_and(|v| v.boolean_value(scope))
}

pub(super) fn call_policy_op_val<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ops: Local<'_, v8::Object>,
    arg0: Local<'_, v8::Value>,
    kind: &str,
) -> Option<Local<'s, v8::Value>> {
    let chk = prop_fn(scope, ops, "op_csp_check_policy")?;
    let (emp, kv) = (v8_str(scope, ""), v8_str(scope, kind));
    chk.call(
        scope,
        ops.into(),
        &[arg0, emp.into(), kv.into(), emp.into()],
    )
    .filter(|v| v.boolean_value(scope))
}

pub(super) fn call_policy_op(
    scope: &mut v8::PinScope<'_, '_>,
    ops: Local<'_, v8::Object>,
    arg0: Local<'_, v8::Value>,
    kind: &str,
) -> Option<String> {
    call_policy_op_val(scope, ops, arg0, kind)
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
}

pub(super) fn dispatch_simple_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    ev_type: &str,
) {
    v8::tc_scope!(let tc, scope);
    if let Some(ctor) = prop_fn(tc, global, "Event") {
        let ty = v8_str(tc, ev_type);
        if let Some(ev) = ctor.new_instance(tc, &[ty.into()]) {
            let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

pub(super) fn is_http_url(s: &str) -> bool {
    (s.len() >= 5 && s.as_bytes()[..5].eq_ignore_ascii_case(b"http:"))
        || (s.len() >= 6 && s.as_bytes()[..6].eq_ignore_ascii_case(b"https:"))
}

pub(super) fn resolve_url_str(raw: &str, base: &str) -> String {
    if !base.is_empty()
        && let Ok(u) = url::Url::parse(base).and_then(|b| b.join(raw))
    {
        return u.to_string();
    }
    url::Url::parse(raw)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| raw.to_string())
}

pub(super) fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let (hb, nb) = (haystack.as_bytes(), needle.as_bytes());
    nb.is_empty()
        || (hb.len() >= nb.len() && hb.windows(nb.len()).any(|w| w.eq_ignore_ascii_case(nb)))
}

pub(super) fn get_header_ci(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    hdrs: Local<'_, v8::Object>,
    name: &str,
) -> String {
    let Some(keys) = prop_obj(scope, global, "Object")
        .and_then(|oc| call_method(scope, oc, "keys", &[hdrs.into()]))
        .and_then(as_arr)
    else {
        return String::new();
    };
    for i in 0..keys.length() {
        if let Some(kv) = keys.get_index(scope, i)
            && kv.to_rust_string_lossy(scope).eq_ignore_ascii_case(name)
        {
            return hdrs
                .get(scope, kv)
                .map(|v| val_or_empty_str(scope, v))
                .unwrap_or_default();
        }
    }
    String::new()
}

fn is_rfc8941_tchar(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

/// Parse an RFC 8941 `Reporting-Endpoints` header into `(endpoint_name -> resolved_url)`.
/// Strips any leading `blob:` prefix from `base_url` before resolving relative URLs.
pub fn parse_reporting_endpoints(ep_hdr: &str, base_url: &str) -> HashMap<String, String> {
    let eff_base = if base_url
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"blob:"))
    {
        &base_url[5..]
    } else {
        base_url
    };
    let mut out = HashMap::new();
    let bytes = ep_hdr.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    while i < len {
        if !is_rfc8941_tchar(bytes[i]) {
            i += 1;
            continue;
        }
        let start = i;
        while i < len && is_rfc8941_tchar(bytes[i]) {
            i += 1;
        }
        let name = &ep_hdr[start..i];
        let mut j = i;
        while j < len && bytes[j].is_ascii_whitespace() {
            j += 1;
        }
        if j < len && bytes[j] == b'=' {
            j += 1;
            while j < len && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < len && bytes[j] == b'"' {
                j += 1;
                let vstart = j;
                while j < len && bytes[j] != b'"' {
                    j += 1;
                }
                if j < len && bytes[j] == b'"' {
                    let raw_u = &ep_hdr[vstart..j];
                    let resolved = url::Url::parse(raw_u)
                        .ok()
                        .or_else(|| {
                            url::Url::parse(eff_base)
                                .ok()
                                .and_then(|b| b.join(raw_u).ok())
                        })
                        .map(|u| u.to_string());
                    if let Some(u) = resolved {
                        out.insert(name.to_string(), u);
                    }
                    i = j + 1;
                }
            }
        }
    }
    out
}

pub(super) struct SimpleFetchReq<'a> {
    pub(super) url: &'a str,
    pub(super) method: &'a str,
    pub(super) hdrs: &'a str,
    pub(super) mode: &'a str,
}

pub(super) fn call_orig_fetch_simple<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    orig_op: Local<'_, v8::Function>,
    req: &SimpleFetchReq<'_>,
    body: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let orig = prop_obj(scope, global, "location")
        .map(|l| truthy_str(scope, l, "origin"))
        .unwrap_or_default();
    let (uv, mv, hv, ov, mdv, cv, rp) = (
        v8_str(scope, req.url),
        v8_str(scope, req.method),
        v8_str(scope, req.hdrs),
        v8_str(scope, &orig),
        v8_str(scope, req.mode),
        v8_str(scope, "same-origin"),
        v8_str(scope, "\0about:client"),
    );
    orig_op.call(
        scope,
        v8::undefined(scope).into(),
        &[
            uv.into(),
            mv.into(),
            hv.into(),
            body,
            ov.into(),
            mdv.into(),
            cv.into(),
            rp.into(),
        ],
    )
}

pub(super) fn post_json_report(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ep_url: &str,
    payload_val: Local<'_, v8::Value>,
) {
    if ep_url.is_empty() {
        return;
    }
    v8::tc_scope!(let tc, scope);
    if prop_fn(tc, global, "fetch").is_none() {
        return;
    }
    let Some(orig_op) = priv_get_fn(tc, global, b"diting#g:origOpFetch") else {
        return;
    };
    if let Some(body) = v8::json::stringify(tc, payload_val) {
        let req = SimpleFetchReq {
            url: ep_url,
            method: "POST",
            hdrs: r#"{"Content-Type":"application/reports+json"}"#,
            mode: "no-cors",
        };
        if let Some(p) =
            call_orig_fetch_simple(tc, global, orig_op, &req, body.into()).and_then(as_obj)
        {
            let undef: Local<v8::Value> = v8::undefined(tc).into();
            if let Some(noop) = mk_rt_fn(tc, cb_noop, undef, 0) {
                let _ = call_method(tc, p, "catch", &[noop.into()]);
            }
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

fn pop_map_queue<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    map: Local<'_, v8::Map>,
    key: &str,
) -> Option<Local<'s, v8::Value>> {
    let kv = v8_str(scope, key);
    let q = map.get(scope, kv.into()).and_then(as_arr)?;
    if q.length() == 0 {
        return None;
    }
    let item = call_method(scope, q.into(), "shift", &[])?;
    if q.length() == 0 {
        let _ = map.delete(scope, kv.into());
    }
    Some(item)
}

// ============================================================================
// Native `ops.op_fetch_url` security wrapper
// ============================================================================

// `hook_cfg`: [0] ops, [1] orig_fetch_raw, [2] pendingFetchInteg,
//             [3] pendingElemMeta, [4] iframeRespHeaders, [5] pendingIframeCsp
webidl_cb!(fn cb_op_fetch_url_wrap(scope, global, args, mut rv) {
    let Some(cfg) = as_arr(args.data()) else {
        return;
    };
    let (
        Some(ops),
        Some(orig_fetch),
        Some(pending_fetch_integ),
        Some(pending_elem_meta),
        Some(iframe_resp_headers),
        Some(pending_iframe_csp),
    ) = (
        idx_obj(scope, cfg, 0),
        idx_fn(scope, cfg, 1),
        idx_map(scope, cfg, 2),
        idx_map(scope, cfg, 3),
        idx_map(scope, cfg, 4),
        idx_map(scope, cfg, 5),
    )
    else {
        return;
    };

    let (url_arg, method_arg, hdr_arg, body_arg) =
        (args.get(0), args.get(1), args.get(2), args.get(3));
    let (origin_arg, mode_arg, creds_arg, ref_pack_arg) =
        (args.get(4), args.get(5), args.get(6), args.get(7));

    if method_arg.is_string() {
        let ms = method_arg.to_rust_string_lossy(scope);
        if ms == "__DITING_STREAM_READ"
            || ms == "__DITING_STREAM_ABORT"
            || ms == "__DITING_STREAM_WAIT_DONE"
        {
            rv_opt(&mut rv, orig_fetch.call(
                scope,
                ops.into(),
                &[url_arg, method_arg, hdr_arg, body_arg, origin_arg, mode_arg, creds_arg, ref_pack_arg],
            ));
            return;
        }
    }

    let url_str = val_or_empty_str(scope, url_arg);
    crate::webidl::perf::initiator_url::record_pending_initiator(scope, global, &url_str);
    let mode_str = val_or_empty_str(scope, mode_arg);
    let hdr_obj =
        crate::webidl::core::v8_util::as_obj_or_parse_json(scope, hdr_arg).unwrap_or_else(|| v8::Object::new(scope));
    let mut is_script_dest = truthy_str(scope, hdr_obj, "__diting_preload_dest") == "script";
    let mut elem_meta: Option<Local<v8::Object>> = None;
    let mut integrity = String::new();
    let mut req_iframe_csp: Option<Local<v8::Object>> = None;

    if mode_str == "navigate" {
        req_iframe_csp = pop_map_queue(scope, pending_iframe_csp, &url_str).and_then(as_obj);
        if let Some(ric) = req_iframe_csp {
            let req_csp = truthy_str(scope, ric, "requiredCsp");
            if !req_csp.is_empty() {
                set_prop_str(scope, hdr_obj, "Sec-Required-CSP", &req_csp);
            }
        }
    } else if let Some(fi) = pop_map_queue(scope, pending_fetch_integ, &url_str) {
        integrity = val_or_empty_str(scope, fi);
    } else if let Some(em) = pop_map_queue(scope, pending_elem_meta, &url_str).and_then(as_obj) {
        integrity = truthy_str(scope, em, "integrity");
        if truthy_str(scope, em, "dest") == "script" {
            is_script_dest = true;
        }
        elem_meta = Some(em);
    }

    let em_dest = elem_meta.map(|em| truthy_str(scope, em, "dest")).unwrap_or_default();
    let is_script_or_style = em_dest == "script" || em_dest == "style";

    // Per-iframe CSP enforcement for dynamically inserted `<script>` / `<link>` subresources.
    let em_prechecked = elem_meta.is_some_and(|em| prop_bool(scope, em, "prechecked"));
    if let Some(em) = elem_meta.filter(|_| is_script_or_style && !em_prechecked) {
        let (o_doc, o_win) = (prop_obj(scope, em, "ownerDoc"), prop_obj(scope, em, "ownerWin"));
        let o_doc_url = truthy_str(scope, em, "ownerDocUrl");
        let iframe_csp = o_doc
            .and_then(|d| prop_obj(scope, d, "__diting_iframeCsp"))
            .or_else(|| {
                if o_doc_url.is_empty() {
                    return None;
                }
                let k = v8_str(scope, &o_doc_url);
                iframe_resp_headers.get(scope, k.into()).and_then(as_obj)
            });
        if let Some(ic) = iframe_csp {
            let has_ic = !truthy_str(scope, ic, "csp").is_empty()
                || !truthy_str(scope, ic, "cspRo").is_empty()
                || prop_arr(scope, ic, "metaPolicies").is_some_and(|a| a.length() > 0)
                || prop_arr(scope, ic, "inheritedMetaPolicies").is_some_and(|a| a.length() > 0);
            if has_ic {
                set_prop(scope, em, "iframeCsp", ic.into());
                let raw_src = {
                    let r = truthy_str(scope, em, "rawSrc");
                    if !r.is_empty() { r } else { url_str.clone() }
                };
                let is_parser_ins = prop_obj(scope, em, "el")
                    .is_some_and(|el| prop_bool(scope, el, "_ditingParserInserted"));
                let kind_s = if em_dest == "script" {
                    if is_parser_ins {
                        "script"
                    } else {
                        "script-dynamic"
                    }
                } else {
                    "style"
                };
                let payload = v8::Object::new(scope);
                set_prop_str(scope, payload, "kind", kind_s);
                set_prop_str(scope, payload, "targetUrl", &url_str);
                set_prop_str(scope, payload, "rawSrc", &raw_src);
                let em_nonce = truthy_str(scope, em, "nonce");
                set_prop_str(scope, payload, "nonce", &em_nonce);
                set_prop_str(scope, payload, "integrity", &integrity);
                set_prop_bool(scope, payload, "isInline", false);
                let chk = eval_iframe_csp_action(
                    scope, global, ops, Some(ic), o_doc, payload.into(),
                );
                let null_v: Local<v8::Value> = v8::null(scope).into();
                let doc_v = o_doc.map(Into::into).unwrap_or(null_v);
                let win_v = o_win.map(Into::into).unwrap_or(null_v);
                let tgt_v = prop_obj(scope, em, "el").map(Into::into).unwrap_or(doc_v);
                super::iframe_csp::queue_iframe_spvs(scope, global, doc_v, win_v, tgt_v, chk.violations);
                if chk.blocked {
                    rv_opt(&mut rv, blocked_resp_json(scope, "Blocked by iframe CSP")
                        .and_then(|bj| promise_resolve(scope, global, bj)));
                    return;
                }
            }
        }
    }

    // W3C Integrity-Policy pre-fetch enforcement & reporting for <script> and <link rel="stylesheet">
    // (must run BEFORE `data:`/`blob:` local decode so Integrity-Policy cannot be bypassed via inline data/blob URLs).
    if let Some(em) = elem_meta.filter(|_| is_script_or_style && !em_prechecked) {
        let (mut ip_enf, mut ip_ro, mut ep_hdr) = (String::new(), String::new(), String::new());
        let o_doc_url = truthy_str(scope, em, "ownerDocUrl");
        let mut doc_url = if !o_doc_url.is_empty() {
            o_doc_url.clone()
        } else {
            prop_obj(scope, global, "location")
                .map(|l| truthy_str(scope, l, "href"))
                .unwrap_or_default()
        };
        let iframe_meta = prop_obj(scope, em, "ownerDoc")
            .and_then(|d| prop_obj(scope, d, "__diting_iframeCsp"))
            .or_else(|| {
                if o_doc_url.is_empty() {
                    return None;
                }
                let k = v8_str(scope, &o_doc_url);
                iframe_resp_headers.get(scope, k.into()).and_then(as_obj)
            });
        if let Some(im) = iframe_meta {
            ip_enf = truthy_str(scope, im, "ipEnf");
            ip_ro = truthy_str(scope, im, "ipRo");
            ep_hdr = truthy_str(scope, im, "ep");
            let im_du = truthy_str(scope, im, "docUrl");
            if !im_du.is_empty() {
                doc_url = im_du;
            }
        } else if let Some(ro_fn) = prop_fn(scope, ops, "op_csp_doc_report_only_check") {
            let (k, e) = (v8_str(scope, "__doc_integrity_policy__"), v8_str(scope, ""));
            if let Some(d) = ro_fn
                .call(scope, ops.into(), &[k.into(), e.into()])
                .and_then(as_obj)
            {
                ip_enf = truthy_str(scope, d, "enforce");
                ip_ro = truthy_str(scope, d, "reportOnly");
                ep_hdr = truthy_str(scope, d, "ep");
                let du = truthy_str(scope, d, "docUrl");
                if !du.is_empty() {
                    doc_url = du;
                }
            }
        }
        if !ip_enf.is_empty() || !ip_ro.is_empty() {
            let req = v8::Object::new(scope);
            set_prop_str(scope, req, "enforce", &ip_enf);
            set_prop_str(scope, req, "reportOnly", &ip_ro);
            set_prop_str(scope, req, "dest", &em_dest);
            set_prop_str(scope, req, "url", &url_str);
            let has_cors = prop_bool(scope, em, "hasCors");
            set_prop_bool(scope, req, "hasCors", has_cors);
            set_prop_str(scope, req, "integrity", &integrity);
            if let Some(res) =
                call_policy_op_val(scope, ops, req.into(), "__integrity_policy_check__")
                    .and_then(as_obj)
            {
                if prop_bool(scope, res, "enfViolated") {
                    let v = IntegrityViol {
                        doc_url: &doc_url,
                        blocked_url: &url_str,
                        dest: &em_dest,
                        report_only: false,
                        ep_hdr: &ep_hdr,
                    };
                    let eps = prop_arr(scope, res, "enfEndpoints");
                    emit_integrity_violation(scope, global, &v, eps);
                }
                if prop_bool(scope, res, "roViolated") {
                    let v = IntegrityViol {
                        doc_url: &doc_url,
                        blocked_url: &url_str,
                        dest: &em_dest,
                        report_only: true,
                        ep_hdr: &ep_hdr,
                    };
                    let eps = prop_arr(scope, res, "roEndpoints");
                    emit_integrity_violation(scope, global, &v, eps);
                }
                if prop_bool(scope, res, "blocked") {
                    rv_opt(&mut rv, blocked_resp_json(scope, "Blocked by Integrity-Policy")
                        .and_then(|bj| promise_resolve(scope, global, bj)));
                    return;
                }
            }
        }
    }

    // Decode local `data:` and `blob:` subresource URLs.
    if mode_str != "navigate" && (url_str.starts_with("data:") || url_str.starts_with("blob:"))
        && let Some(p) = decode_local_data_or_blob_json(scope, global, &url_str)
            .and_then(|j| promise_resolve(scope, global, j))
        {
            rv.set(p);
            return;
        }

    // Inject RFC 9421 Accept-Signature request header when integrity contains ed25519 keys.
    let mut wire_mode = mode_arg;
    let mut verify_manual_cors = false;
    let page_origin_str = {
        let o = val_or_empty_str(scope, origin_arg);
        if !o.is_empty() {
            o
        } else {
            prop_obj(scope, global, "location")
                .map(|l| truthy_str(scope, l, "origin"))
                .unwrap_or_default()
        }
    };
    let creds_str = {
        let c = val_or_empty_str(scope, creds_arg);
        if !c.is_empty() { c } else { "same-origin".to_string() }
    };
    let integrity_has_ed25519 = !integrity.is_empty() && contains_ascii_ci(&integrity, "ed25519-");
    if integrity_has_ed25519 {
        let iv = v8_str(scope, &integrity);
        if let Some(accept_sig) = call_policy_op(scope, ops, iv.into(), "__sri_accept_signature__") {
            let keys: Vec<String> = prop_obj(scope, global, "Object")
                .and_then(|oc| call_method(scope, oc, "keys", &[hdr_obj.into()]))
                .and_then(as_arr)
                .map(|ka| {
                    (0..ka.length())
                        .filter_map(|i| ka.get_index(scope, i))
                        .map(|v| v.to_rust_string_lossy(scope))
                        .collect()
                })
                .unwrap_or_default();
            if !keys.iter().any(|k| k.eq_ignore_ascii_case("accept-signature")) {
                set_prop_str(scope, hdr_obj, "Accept-Signature", &accept_sig);
                let user_keys_empty = !keys
                    .iter()
                    .any(|k| !k.starts_with("__diting_") && !k.eq_ignore_ascii_case("origin"));
                let base = prop_obj(scope, global, "location")
                    .map(|l| truthy_str(scope, l, "href"))
                    .unwrap_or_default();
                let target_origin = url::Url::parse(&resolve_url_str(&url_str, &base))
                    .ok()
                    .map(|u| u.origin().ascii_serialization())
                    .unwrap_or_default();
                let is_cross = !page_origin_str.is_empty()
                    && !target_origin.is_empty()
                    && target_origin != page_origin_str;
                let method_s = val_or_empty_str(scope, method_arg);
                let is_get = method_s.is_empty() || method_s.eq_ignore_ascii_case("GET");
                if is_cross && mode_str == "cors" && is_get && user_keys_empty {
                    if !page_origin_str.is_empty()
                        && !keys.iter().any(|k| k.eq_ignore_ascii_case("origin"))
                    {
                        set_prop_str(scope, hdr_obj, "Origin", &page_origin_str);
                    }
                    wire_mode = v8_str(scope, "no-cors").into();
                    verify_manual_cors = true;
                }
            }
        }
    }

    let skip_doc_csp = !get_header_ci(scope, global, hdr_obj, "__diting_skip_doc_csp").is_empty();
    let hdr_ct_s = get_header_ci(scope, global, hdr_obj, "content-type");
    let hdr_csp_k = get_header_ci(scope, global, hdr_obj, "__diting_csp_kind");
    let hdr_dest = get_header_ci(scope, global, hdr_obj, "sec-fetch-dest");
    let hdr_meta = format!("{hdr_ct_s}\0{hdr_csp_k}\0{hdr_dest}");
    let hdr_ct_v8 = v8_str(scope, &hdr_meta);
    let Some(p_val) = orig_fetch.call(
        scope,
        ops.into(),
        &[url_arg, method_arg, hdr_obj.into(), body_arg, origin_arg, wire_mode, creds_arg, ref_pack_arg],
    ) else {
        return;
    };
    let Some(p_obj) = as_obj(p_val).filter(|o| prop_fn(scope, *o, "then").is_some()) else {
        rv.set(p_val);
        return;
    };

    let flags = (if is_script_dest { FLAG_IS_SCRIPT_DEST } else { 0 })
        | (if verify_manual_cors { FLAG_VERIFY_MANUAL_CORS } else { 0 })
        | (if integrity_has_ed25519 { FLAG_INTEGRITY_HAS_ED25519 } else { 0 })
        | (if skip_doc_csp { FLAG_SKIP_DOC_CSP } else { 0 });
    let ctx = v8::Array::new(scope, 12);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let (uv, mv, iv, pov, cv) = (
        v8_str(scope, &url_str),
        v8_str(scope, &mode_str),
        v8_str(scope, &integrity),
        v8_str(scope, &page_origin_str),
        v8_str(scope, &creds_str),
    );
    ctx.set_index(scope, CTX_OPS, ops.into());
    ctx.set_index(scope, CTX_ORIG_FETCH, orig_fetch.into());
    ctx.set_index(scope, CTX_IFRAME_HDRS, iframe_resp_headers.into());
    ctx.set_index(scope, CTX_URL, uv.into());
    ctx.set_index(scope, CTX_MODE, mv.into());
    ctx.set_index(scope, CTX_HDR_STR, hdr_ct_v8.into());
    ctx.set_index(scope, CTX_INTEGRITY, iv.into());
    ctx.set_index(scope, CTX_PAGE_ORIGIN, pov.into());
    ctx.set_index(scope, CTX_CREDS, cv.into());
    ctx.set_index(scope, CTX_FLAGS, v8::Integer::new(scope, flags).into());
    ctx.set_index(scope, CTX_ELEM_META, elem_meta.map(Into::into).unwrap_or(null_v));
    ctx.set_index(scope, CTX_REQ_IFRAME_CSP, req_iframe_csp.map(Into::into).unwrap_or(null_v));

    if let Some(then_cb) = mk_rt_fn(scope, cb_fetch_post_resp, ctx.into(), 1)
        && let Some(chained) = call_method(scope, p_obj, "then", &[then_cb.into()]) {
            rv.set(chained);
            return;
        }
    rv.set(p_val);
});

pub(super) struct IframeCspActionRes<'s> {
    pub(super) blocked: bool,
    pub(super) tt_enforced: bool,
    pub(super) tt_report_only: bool,
    pub(super) violations: Local<'s, v8::Array>,
}

/// Check `script-src-attr` CSP (and `sandbox` lacking `allow-scripts`) for an
/// inline event handler (`on*`) on `target_el` inside `doc` (either an iframe
/// document or the top-level document). Returns `true` if allowed, `false` if blocked.
pub(crate) fn check_iframe_script_attr_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    target_el: Option<Local<'_, v8::Object>>,
    code: &str,
) -> bool {
    if let Some(fe) = prop_obj(scope, doc, "_iframeEl") {
        if crate::webidl::iframe::iframe_nav::is_sandboxed_no_scripts(scope, fe) {
            return false;
        }
        let win = prop_obj(scope, fe, "_iframeWin");
        let ic = prop_obj(scope, doc, "__diting_iframeCsp")
            .or_else(|| win.and_then(|w| prop_obj(scope, w, "__diting_iframeCsp")));
        if let Some(ic_obj) = ic {
            if let Some(ops) = crate::webidl::core::v8_util::ops_obj(scope, global) {
                let payload = v8::Object::new(scope);
                set_prop_str(scope, payload, "kind", "script-attr");
                set_prop_bool(scope, payload, "isInline", true);
                set_prop_str(scope, payload, "inlineCode", code);
                let (sf, ln, cn) =
                    crate::webidl::security::trusted_types::capture_js_callsite(scope);
                if !sf.is_empty() || ln > 0 {
                    set_prop_str(scope, payload, "sourceFile", &sf);
                    set_prop(
                        scope,
                        payload,
                        "lineNumber",
                        v8::Integer::new_from_unsigned(scope, ln).into(),
                    );
                    set_prop(
                        scope,
                        payload,
                        "columnNumber",
                        v8::Integer::new_from_unsigned(scope, cn).into(),
                    );
                }
                let chk = eval_iframe_csp_action(
                    scope,
                    global,
                    ops,
                    Some(ic_obj),
                    Some(doc),
                    payload.into(),
                );
                let nl: Local<v8::Value> = v8::null(scope).into();
                let win_v = win.map(Into::into).unwrap_or(nl);
                let tgt_v = target_el.map(Into::into).unwrap_or_else(|| doc.into());
                super::iframe_csp::queue_iframe_spvs(
                    scope,
                    global,
                    doc.into(),
                    win_v,
                    tgt_v,
                    chk.violations,
                );
                return !chk.blocked;
            }
            return true;
        }
        // Local `srcdoc` / `about:blank` iframe without its own `__diting_iframeCsp`
        // inherits the top-level document's CSP.
        let doc_url = truthy_str(scope, doc, "_url");
        if !crate::webidl::iframe::iframe_nav::url_inherits_parent_origin(&doc_url) {
            return true;
        }
    }
    if let Some(csp_fn) =
        crate::webidl::core::v8_util::priv_get_fn(scope, global, b"diting#g:checkElementCsp")
    {
        let kind_v = v8_str(scope, "script-attr");
        let emp_v = v8_str(scope, "");
        let code_v = v8_str(scope, code);
        if csp_fn
            .call(
                scope,
                global.into(),
                &[kind_v.into(), emp_v.into(), code_v.into()],
            )
            .is_some_and(|v| !v.boolean_value(scope))
        {
            return false;
        }
    }
    true
}

pub(super) fn eval_iframe_csp_action<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'_, v8::Object>,
    iframe_csp_opt: Option<Local<'_, v8::Object>>,
    doc_opt: Option<Local<'_, v8::Object>>,
    payload: Local<'_, v8::Value>,
) -> IframeCspActionRes<'s> {
    let empty_res = |s: &mut v8::PinScope<'s, '_>, blocked: bool| IframeCspActionRes {
        blocked,
        tt_enforced: false,
        tt_report_only: false,
        violations: v8::Array::new(s, 0),
    };
    let Some(ic) = iframe_csp_opt else {
        return empty_res(scope, false);
    };
    let (csp, csp_ro, meta_arr, inh_meta_arr) = (
        truthy_str(scope, ic, "csp"),
        truthy_str(scope, ic, "cspRo"),
        prop_arr(scope, ic, "metaPolicies"),
        prop_arr(scope, ic, "inheritedMetaPolicies"),
    );
    if csp.is_empty()
        && csp_ro.is_empty()
        && !meta_arr.is_some_and(|a| a.length() > 0)
        && !inh_meta_arr.is_some_and(|a| a.length() > 0)
    {
        return empty_res(scope, false);
    }
    let doc_url = [
        truthy_str(scope, ic, "docUrl"),
        doc_opt
            .map(|d| truthy_str(scope, d, "_url"))
            .unwrap_or_default(),
        doc_opt
            .map(|d| truthy_str(scope, d, "URL"))
            .unwrap_or_default(),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or_default();
    let own_doc_url = truthy_str(scope, ic, "ownDocUrl");

    let payload_obj = as_obj(payload);
    let kind_s = payload_obj
        .map(|po| truthy_str(scope, po, "kind"))
        .unwrap_or_default();
    let is_inline = payload_obj.is_some_and(|po| prop_bool(scope, po, "isInline"));
    if kind_s == "eval"
        && let Some(po) = payload_obj
    {
        let mp_vec = crate::webidl::security::csp_eval_hash::read_str_vec(scope, meta_arr);
        let imp_vec = crate::webidl::security::csp_eval_hash::read_str_vec(scope, inh_meta_arr);
        if let Some((blocked, violations)) =
            crate::webidl::security::csp_eval_hash::maybe_eval_iframe_eval_hashes(
                scope, ops, &csp, &csp_ro, &mp_vec, &imp_vec, &doc_url, po,
            )
        {
            return IframeCspActionRes {
                blocked,
                tt_enforced: false,
                tt_report_only: false,
                violations,
            };
        }
    }

    let mut rewritten_origs: Vec<(String, String)> = Vec::new();
    let strip_sdu = kind_s == "script" && !is_inline;
    let (eff_csp, eff_csp_ro, eff_meta_arr, eff_inh_meta_arr) = if strip_sdu {
        let (c1, _) =
            crate::webidl::security::csp_eval_hash::strip_strict_dynamic_url_from_policy_list(
                &csp,
                &mut rewritten_origs,
            );
        let (c2, _) =
            crate::webidl::security::csp_eval_hash::strip_strict_dynamic_url_from_policy_list(
                &csp_ro,
                &mut rewritten_origs,
            );
        let ma = crate::webidl::security::csp_eval_hash::strip_strict_dynamic_url_arr(
            scope,
            meta_arr,
            &mut rewritten_origs,
        );
        let ima = crate::webidl::security::csp_eval_hash::strip_strict_dynamic_url_arr(
            scope,
            inh_meta_arr,
            &mut rewritten_origs,
        );
        (c1, c2, ma, ima)
    } else {
        (csp, csp_ro, meta_arr, inh_meta_arr)
    };

    let req = v8::Object::new(scope);
    set_prop_str(scope, req, "csp", &eff_csp);
    set_prop_str(scope, req, "cspRo", &eff_csp_ro);
    let mp_val: Local<v8::Value> = eff_meta_arr
        .map(Into::into)
        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
    set_prop(scope, req, "metaPolicies", mp_val);
    if let Some(im) = eff_inh_meta_arr.filter(|a| a.length() > 0) {
        set_prop(scope, req, "inheritedMetaPolicies", im.into());
    }
    set_prop_str(scope, req, "docUrl", &doc_url);
    if !own_doc_url.is_empty() {
        set_prop_str(scope, req, "ownDocUrl", &own_doc_url);
    }
    if payload.is_object()
        && !payload.is_null()
        && let Some(oc) = prop_obj(scope, global, "Object")
    {
        let _ = call_method(scope, oc, "assign", &[req.into(), payload]);
    }
    let Some(raw_s) = v8::json::stringify(scope, req.into())
        .and_then(|j| call_policy_op(scope, ops, j.into(), "__csp_check_iframe__"))
    else {
        return empty_res(scope, false);
    };
    if raw_s == "1" {
        return empty_res(scope, true);
    }
    let Some(res) = parse_json_obj(scope, &raw_s) else {
        return empty_res(scope, false);
    };
    let violations = prop_arr(scope, res, "violations").unwrap_or_else(|| v8::Array::new(scope, 0));
    crate::webidl::security::csp_eval_hash::restore_stripped_original_policies(
        scope,
        violations,
        &rewritten_origs,
    );
    IframeCspActionRes {
        blocked: prop_bool(scope, res, "blocked"),
        tt_enforced: prop_bool(scope, res, "ttEnforced"),
        tt_report_only: prop_bool(scope, res, "ttReportOnly"),
        violations,
    }
}

webidl_cb!(pub(super) fn cb_eval_iframe_csp_action(scope, global, args, mut rv) -> Option<()> {
    let ops = as_obj(args.data())?;
    let res = eval_iframe_csp_action(
        scope, global, ops, as_obj(args.get(0)), as_obj(args.get(1)), args.get(4),
    );
    let obj = v8::Object::new(scope);
    set_prop_bool(scope, obj, "blocked", res.blocked);
    set_prop_bool(scope, obj, "ttEnforced", res.tt_enforced);
    set_prop_bool(scope, obj, "ttReportOnly", res.tt_report_only);
    set_prop(scope, obj, "violations", res.violations.into());
    rv.set(obj.into());
});

fn install_ops_fetch_hook<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'s, v8::Object>,
) {
    if prop_bool(scope, ops, "__ditingSecFetchHooked") {
        return;
    }
    let Some(orig_fetch_raw) = prop_fn(scope, ops, "op_fetch_url") else {
        return;
    };
    let tv = v8::Boolean::new(scope, true);
    def_hidden_ro(scope, ops, "__ditingSecFetchHooked", tv.into());
    let bound_orig = call_method(scope, orig_fetch_raw.into(), "bind", &[ops.into()])
        .and_then(as_fn)
        .unwrap_or(orig_fetch_raw);
    priv_set(scope, global, b"diting#g:origOpFetch", bound_orig.into());

    let pending_fetch_integ = priv_ensure_map(scope, global, b"diting#g:pendingFetchInteg");
    let pending_elem_meta = priv_ensure_map(scope, global, b"diting#g:pendingElemMeta");
    let iframe_resp_headers = priv_ensure_map(scope, global, b"diting#g:iframeRespHeaders");
    let pending_iframe_csp = priv_ensure_map(scope, global, b"diting#g:pendingIframeCsp");

    super::iframe_csp::install_iframe_csp_hooks(scope, global, ops, iframe_resp_headers);

    let cfg = v8::Array::new(scope, 6);
    cfg.set_index(scope, 0, ops.into());
    cfg.set_index(scope, 1, orig_fetch_raw.into());
    cfg.set_index(scope, 2, pending_fetch_integ.into());
    cfg.set_index(scope, 3, pending_elem_meta.into());
    cfg.set_index(scope, 4, iframe_resp_headers.into());
    cfg.set_index(scope, 5, pending_iframe_csp.into());
    if let Some(w) = make_native_fn(
        scope,
        cb_op_fetch_url_wrap,
        "op_fetch_url",
        8,
        Some(cfg.into()),
    ) {
        set_prop(scope, ops, "op_fetch_url", w.into());
    }
}

/// Lazily install the `_OPS.op_fetch_url` security interceptor once per isolate
/// (works in Window, DedicatedWorker, and SharedWorker isolates).
pub(crate) fn ensure_ops_fetch_hooked(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if get_priv(scope, global, PRIV_OPS_FETCH_HOOKED).is_some() {
        super::ensure_dcl_csp_sweep_hooked(scope, global);
        return;
    }
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return;
    };
    if !get_prop(scope, ops, "op_fetch_url").is_some_and(|v| v.is_function()) {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    set_priv(scope, global, PRIV_OPS_FETCH_HOOKED, tv.into());
    {
        v8::tc_scope!(let tc, scope);
        install_ops_fetch_hook(tc, global, ops);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    {
        v8::tc_scope!(let tc, scope);
        super::dom_hook::install_extra_csp_dom_hooks(tc, global, ops);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
}

fn push_map_queue(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    map_key: &[u8],
    key: &str,
    val: Local<'_, v8::Value>,
) {
    let map = priv_ensure_map(scope, global, map_key);
    if map.size() >= 256 {
        map.clear();
    }
    let kv = v8_str(scope, key);
    let arr = match map.get(scope, kv.into()).and_then(as_arr) {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            let _ = map.set(scope, kv.into(), a.into());
            a
        }
    };
    let len = arr.length();
    arr.set_index(scope, len, val);
}

fn resolve_elem_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    raw: &str,
) -> (String, String) {
    let owner_doc_url = prop_obj(scope, el, "ownerDocument")
        .and_then(|d| {
            get_prop(scope, d, "_url")
                .or_else(|| get_prop(scope, d, "URL"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .filter(|s| !s.is_empty() && s != "about:blank")
        .unwrap_or_else(|| {
            prop_obj(scope, global, "location")
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default()
        });
    let base_uri = prop_obj(scope, el, "ownerDocument")
        .and_then(|d| get_prop(scope, d, "baseURI"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && s != "about:blank")
        .unwrap_or_else(|| owner_doc_url.clone());
    (resolve_url_str(raw, &base_uri), owner_doc_url)
}

/// Record pending `<script>` / `<link rel="stylesheet">` integrity & metadata
/// right before DOM insertion triggers fetch (called from `cb_tt_head_insert_wrap`).
pub(crate) fn record_inserted_subresource_meta(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    node: Local<'_, v8::Value>,
) {
    let Some(el) = as_obj(node) else {
        return;
    };
    let tag = elem_tag_lower(scope, el);
    if tag == "iframe" {
        ensure_ops_fetch_hooked(scope, global);
        return;
    }
    let is_script = tag == "script";
    if !is_script && tag != "link" {
        return;
    }
    let (dest, raw_url) = if is_script {
        let raw = elem_attr_str(scope, el, "src");
        if raw.trim().is_empty() {
            return;
        }
        ("script", raw)
    } else {
        let rel = elem_attr_str(scope, el, "rel");
        if !rel
            .split_ascii_whitespace()
            .any(|t| t.eq_ignore_ascii_case("stylesheet"))
        {
            return;
        }
        let raw = elem_attr_str(scope, el, "href");
        if raw.trim().is_empty() {
            return;
        }
        ("style", raw)
    };
    ensure_ops_fetch_hooked(scope, global);
    let integrity = elem_attr_str(scope, el, "integrity");
    let nonce = prop_str(scope, el, "nonce")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| elem_attr_str(scope, el, "nonce"));
    let has_cors = elem_has_attr(scope, el, "crossorigin");
    let (resolved, owner_doc_url) = resolve_elem_url(scope, global, el, raw_url.trim());
    if is_script && let Some(ops) = prop_obj(scope, global, "_OPS") {
        let k = v8_str(scope, "__record_script_meta__");
        let payload = v8_str(
            scope,
            &format!("{resolved}\0{integrity}\0{}", raw_url.trim()),
        );
        let _ = call_method(
            scope,
            ops,
            "op_csp_doc_report_only_check",
            &[k.into(), payload.into()],
        );
    }
    let meta = v8::Object::new(scope);
    set_prop_str(scope, meta, "dest", dest);
    set_prop_str(scope, meta, "integrity", &integrity);
    set_prop_str(scope, meta, "nonce", &nonce);
    set_prop_str(scope, meta, "rawSrc", raw_url.trim());
    set_prop_bool(scope, meta, "hasCors", has_cors);
    set_prop_str(scope, meta, "ownerDocUrl", &owner_doc_url);
    set_prop(scope, meta, "el", el.into());
    if let Some(od) = prop_obj(scope, el, "ownerDocument") {
        set_prop(scope, meta, "ownerDoc", od.into());
        if let Some(ow) = get_prop(scope, od, "_win")
            .or_else(|| get_prop(scope, od, "defaultView"))
            .filter(|v| !v.is_null_or_undefined())
        {
            set_prop(scope, meta, "ownerWin", ow);
        }
    }
    push_map_queue(
        scope,
        global,
        b"diting#g:pendingElemMeta",
        &resolved,
        meta.into(),
    );
}

/// Record pre-checked iframe parser `<script src>` metadata so `cb_fetch_post_resp`
/// can enforce post-redirect CSP (`script:redirect`) and preserve `rawSrc` for
/// CSP3 `urlHash` violation reports.
// Passes V8 handles + raw script attributes directly from `csp_iframe` without extra wrapper allocation.
#[allow(clippy::too_many_arguments)]
pub(super) fn record_iframe_parser_script_meta(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    resolved: &str,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    iframe_csp: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    raw_src: &str,
    nonce: &str,
    integrity: &str,
) {
    if !is_http_url(resolved) {
        return;
    }
    ensure_ops_fetch_hooked(scope, global);
    let meta = v8::Object::new(scope);
    set_prop_str(scope, meta, "dest", "script");
    set_prop_bool(scope, meta, "prechecked", true);
    set_prop_str(scope, meta, "rawSrc", raw_src);
    set_prop_str(scope, meta, "nonce", nonce);
    set_prop_str(scope, meta, "integrity", integrity);
    set_prop(scope, meta, "el", el.into());
    set_prop(scope, meta, "ownerDoc", doc.into());
    set_prop(scope, meta, "ownerWin", win.into());
    set_prop(scope, meta, "iframeCsp", iframe_csp.into());
    push_map_queue(
        scope,
        global,
        b"diting#g:pendingElemMeta",
        resolved,
        meta.into(),
    );
}

/// Record pending top-document `<img>` metadata so `ops.op_fetch_url` can
/// enforce post-redirect `img-src` checks reporting the pre-redirect URL.
pub(crate) fn record_pending_img_meta(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    resolved_url: &str,
) {
    ensure_ops_fetch_hooked(scope, global);
    let meta = v8::Object::new(scope);
    set_prop_str(scope, meta, "dest", "img");
    set_prop(scope, meta, "el", el.into());
    push_map_queue(
        scope,
        global,
        b"diting#g:pendingElemMeta",
        resolved_url,
        meta.into(),
    );
}

/// Record pending `<iframe>` `csp` attribute metadata for Embedded Enforcement
/// (`Sec-Required-CSP` + `Allow-CSP-From` + subsumption check + nested cascade).
pub(crate) fn record_pending_iframe_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    raw_url: &str,
) {
    ensure_ops_fetch_hooked(scope, global);
    let child_attr = elem_attr_str(scope, el, "csp");
    let parent_req = prop_obj(scope, el, "ownerDocument")
        .and_then(|d| prop_obj(scope, d, "__diting_iframeCsp"))
        .and_then(|c| prop_str(scope, c, "requiredCsp"))
        .unwrap_or_default();
    let (resolved, owner_doc_url) = resolve_elem_url(scope, global, el, raw_url);
    let effective = if child_attr.is_empty() && parent_req.is_empty() {
        String::new()
    } else {
        prop_obj(scope, global, "_OPS")
            .and_then(|ops| {
                let pobj = v8::Object::new(scope);
                set_prop_str(scope, pobj, "parentReq", &parent_req);
                set_prop_str(scope, pobj, "childAttr", &child_attr);
                set_prop_str(scope, pobj, "targetUrl", &resolved);
                call_policy_op(scope, ops, pobj.into(), "__csp_validate_required__")
            })
            .unwrap_or_default()
    };
    let eff_v = v8_str(scope, &effective);
    def_hidden_rw(scope, el, "__diting_activeRequiredCsp", eff_v.into());
    let low = resolved.to_ascii_lowercase();
    if !(low.starts_with("http://") || low.starts_with("https://")) {
        return;
    }
    let embedder_origin = url::Url::parse(&owner_doc_url)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default();
    let rec = v8::Object::new(scope);
    set_prop_str(scope, rec, "requiredCsp", &effective);
    set_prop_str(scope, rec, "embedderOrigin", &embedder_origin);
    push_map_queue(
        scope,
        global,
        b"diting#g:pendingIframeCsp",
        &resolved,
        rec.into(),
    );
}

webidl_cb!(fn cb_fetch_sec_wrap(scope, global, args, mut rv) -> Option<()> {
    let orig_fetch = read_patch_slot(scope, args.data()).and_then(as_fn)?;
    ensure_ops_fetch_hooked(scope, global);

    // Extract optional `integrity` from `init` or `Request` input.
    if args.length() >= 1 {
        let (input, init) = (args.get(0), args.get(1));
        let integ_opt = as_obj(init)
            .and_then(|o| prop_str(scope, o, "integrity"))
            .or_else(|| as_obj(input).and_then(|o| prop_str(scope, o, "integrity")))
            .filter(|s| !s.trim().is_empty());
        if let Some(integ) = integ_opt {
            let raw_u = as_obj(input)
                .and_then(|o| prop_str(scope, o, "url"))
                .or_else(|| input.to_string(scope).map(|s| s.to_rust_string_lossy(scope)))
                .unwrap_or_default();
            let base = prop_obj(scope, global, "location")
                .and_then(|l| prop_str(scope, l, "href"))
                .unwrap_or_default();
            let resolved = resolve_url_str(&raw_u, &base);
            if resolved.starts_with("http://") || resolved.starts_with("https://") {
                let iv = v8_str(scope, &integ);
                push_map_queue(
                    scope,
                    global,
                    b"diting#g:pendingFetchInteg",
                    &resolved,
                    iv.into(),
                );
            }
        }
    }

    let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    rv_opt(&mut rv, orig_fetch.call(scope, args.this().into(), &fwd));
});

pub(super) fn install_fetch_sec_wrapper(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(orig) = get_prop(scope, global, "fetch").filter(|v| v.is_function()) else {
        return;
    };
    let slot = alloc_patch_slot(scope, global, orig);
    if let Some(w) = make_native_fn(scope, cb_fetch_sec_wrap, "fetch", 1, Some(slot)) {
        let k = v8_str(scope, "fetch");
        let _ = global.define_own_property(scope, k.into(), w.into(), PropertyAttribute::NONE);
    }
}
