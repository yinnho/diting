//! Native V8 callbacks for Worker & SharedWorker CSP checks and
//! `fetch` / `importScripts` / `Worker` / `setTimeout` / `setInterval`
//! security wrappers (replaces the two `new Function` JS blobs in `worker_csp_d1m.rs`).

use super::worker_core::call_method;
use super::worker_csp::{
    emit_violations, resolve_url_against, str_prop_nonempty, str_prop_or_empty, CTX_ET, CTX_OWNER,
    CTX_SURF,
};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_fn, idx_obj, idx_str_lossy, priv_ensure_map, priv_get_fn, priv_get_map,
    priv_set, prop_bool, prop_fn, prop_obj, prop_str, webidl_cb,
};
use crate::webidl::dom::dom_wrap_sel::{def_acc_data, mk_ctor, mk_fn};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use v8::Local;

fn get_doc_uri(scope: &mut v8::PinScope<'_, '_>, ctx: Local<'_, v8::Array>) -> String {
    if let Some(href) = idx_obj(scope, ctx, CTX_SURF)
        .and_then(|s| prop_obj(scope, s, "location"))
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
    {
        return href;
    }
    idx_obj(scope, ctx, CTX_OWNER)
        .and_then(|o| get_prop(scope, o, "_url"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn owner_csp_pair(scope: &mut v8::PinScope<'_, '_>, ctx: Local<'_, v8::Array>) -> (String, String) {
    let Some(owner) = idx_obj(scope, ctx, CTX_OWNER) else {
        return (String::new(), String::new());
    };
    (
        str_prop_or_empty(scope, owner, "_respCsp"),
        str_prop_or_empty(scope, owner, "_respCspReportOnly"),
    )
}

struct PolicyCheck<'a> {
    policy: &'a str,
    base_arg: &'a str,
    kind: &'a str,
    target_arg: &'a str,
    disposition: &'a str,
    doc_uri: &'a str,
    fallback_blocked_uri: &'a str,
}

fn check_policy_and_emit(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    ops: Local<'_, v8::Object>,
    req: &PolicyCheck<'_>,
) -> bool {
    let pv = v8_str(scope, req.policy);
    let bv = v8_str(scope, req.base_arg);
    let kv = v8_str(scope, req.kind);
    let tv = v8_str(scope, req.target_arg);
    if let Some(list) = call_method(
        scope,
        ops,
        "op_csp_check_policy",
        &[pv.into(), bv.into(), kv.into(), tv.into()],
    )
    .and_then(as_arr)
    {
        if list.length() > 0 {
            emit_violations(
                scope,
                global,
                ctx,
                list,
                req.disposition,
                req.doc_uri,
                req.fallback_blocked_uri,
            );
            return true;
        }
    }
    false
}

fn resolve_host_global_and_ops<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
) -> Option<(Option<Local<'s, v8::Object>>, Local<'s, v8::Object>)> {
    if let Some(ops) = prop_obj(scope, global, "_OPS") {
        return Some((None, ops));
    }
    let host = idx_obj(scope, ctx, CTX_ET)?;
    let ops = prop_obj(scope, host, "_OPS")?;
    Some((Some(host), ops))
}

fn check_worker_csp_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    kind: &str,
    target_url: &str,
    reported_blocked_uri: Option<&str>,
) -> bool {
    let Some((host_override, ops)) = resolve_host_global_and_ops(scope, global, ctx) else {
        return true;
    };
    let global = host_override.unwrap_or(global);
    if prop_fn(scope, ops, "op_csp_check_policy").is_none() {
        return true;
    }
    let (csp, csp_ro) = owner_csp_pair(scope, ctx);
    if csp.is_empty() && csp_ro.is_empty() {
        return true;
    }
    let doc_uri = get_doc_uri(scope, ctx);
    let reported_nonempty = reported_blocked_uri.filter(|s| !s.is_empty());
    let mut blocked_uri = reported_nonempty.unwrap_or(target_url).to_string();
    if reported_nonempty.is_none() && (kind == "connect" || kind == "connect:redirect") {
        if blocked_uri
            .as_bytes()
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"wss://"))
        {
            blocked_uri = format!("https://{}", &blocked_uri[6..]);
        } else if blocked_uri
            .as_bytes()
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"ws://"))
        {
            blocked_uri = format!("http://{}", &blocked_uri[5..]);
        }
    }
    let mut blocked = false;
    if !csp.is_empty()
        && check_policy_and_emit(
            scope,
            global,
            ctx,
            ops,
            &PolicyCheck {
                policy: &csp,
                base_arg: &doc_uri,
                kind,
                target_arg: target_url,
                disposition: "enforce",
                doc_uri: &doc_uri,
                fallback_blocked_uri: &blocked_uri,
            },
        )
    {
        blocked = true;
    }
    if !csp_ro.is_empty() {
        let _ = check_policy_and_emit(
            scope,
            global,
            ctx,
            ops,
            &PolicyCheck {
                policy: &csp_ro,
                base_arg: &doc_uri,
                kind,
                target_arg: target_url,
                disposition: "report",
                doc_uri: &doc_uri,
                fallback_blocked_uri: &blocked_uri,
            },
        );
    }
    !blocked
}

webidl_cb!(fn cb_check_worker_csp(scope, global, args, mut rv) {
    let Some(ctx) = as_arr(args.data()) else {
        rv.set_bool(true);
        return;
    };
    let kind = args.get(0).to_rust_string_lossy(scope);
    let target_url = if args.length() > 1 && !args.get(1).is_null_or_undefined() {
        args.get(1).to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let reported = if args.length() > 2 && args.get(2).boolean_value(scope) {
        Some(args.get(2).to_rust_string_lossy(scope))
    } else {
        None
    };
    let ok = check_worker_csp_impl(scope, global, ctx, &kind, &target_url, reported.as_deref());
    rv.set_bool(ok);
});

fn eval_flags_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
) -> i32 {
    let Some((_, ops)) = resolve_host_global_and_ops(scope, global, ctx) else {
        return 0;
    };
    if prop_fn(scope, ops, "op_csp_check_policy").is_none() {
        return 0;
    }
    let (csp, csp_ro) = owner_csp_pair(scope, ctx);
    let empty_v = v8_str(scope, "");
    let kind_v = v8_str(scope, "__policy_flags__");
    let mut flags = 0i32;
    if !csp.is_empty() {
        let cv = v8_str(scope, &csp);
        let f = call_method(
            scope,
            ops,
            "op_csp_check_policy",
            &[cv.into(), empty_v.into(), kind_v.into(), empty_v.into()],
        )
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
        if (f & 1) != 0 {
            flags |= 1;
        }
        if (f & 2) != 0 {
            flags |= 2;
        }
    }
    if !csp_ro.is_empty() {
        let cv = v8_str(scope, &csp_ro);
        let f = call_method(
            scope,
            ops,
            "op_csp_check_policy",
            &[cv.into(), empty_v.into(), kind_v.into(), empty_v.into()],
        )
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
        if (f & 1) != 0 {
            flags |= 1;
        }
        if (f & 2) != 0 {
            flags |= 4;
        }
    }
    flags
}

struct SpecialCheck<'a> {
    kind: &'a str,
    payload: &'a str,
    fallback_blocked: &'a str,
    src_file: &'a str,
    line: u32,
    col: u32,
}

fn run_special_check_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    req: &SpecialCheck<'_>,
) -> bool {
    let Some((host_override, ops)) = resolve_host_global_and_ops(scope, global, ctx) else {
        return true;
    };
    let global = host_override.unwrap_or(global);
    if prop_fn(scope, ops, "op_csp_check_policy").is_none() {
        return true;
    }
    let (csp, csp_ro) = owner_csp_pair(scope, ctx);
    if csp.is_empty() && csp_ro.is_empty() {
        return true;
    }
    let doc_uri = get_doc_uri(scope, ctx);
    let framed = if !req.src_file.is_empty() {
        format!("\0{}\0{}\0{}\0{doc_uri}", req.src_file, req.line, req.col)
    } else {
        doc_uri.clone()
    };
    let mut blocked = false;
    if !csp.is_empty()
        && check_policy_and_emit(
            scope,
            global,
            ctx,
            ops,
            &PolicyCheck {
                policy: &csp,
                base_arg: &framed,
                kind: req.kind,
                target_arg: req.payload,
                disposition: "enforce",
                doc_uri: &doc_uri,
                fallback_blocked_uri: req.fallback_blocked,
            },
        )
    {
        blocked = true;
    }
    if !csp_ro.is_empty() {
        let _ = check_policy_and_emit(
            scope,
            global,
            ctx,
            ops,
            &PolicyCheck {
                policy: &csp_ro,
                base_arg: &framed,
                kind: req.kind,
                target_arg: req.payload,
                disposition: "report",
                doc_uri: &doc_uri,
                fallback_blocked_uri: req.fallback_blocked,
            },
        );
    }
    !blocked
}

webidl_cb!(fn cb_sw_eval_flags(scope, global, args, mut rv) {
    let f = as_arr(args.data())
        .map(|ctx| eval_flags_impl(scope, global, ctx))
        .unwrap_or(0);
    rv.set_int32(f);
});

webidl_cb!(fn cb_sw_check_eval(scope, global, args, mut rv) {
    let Some(ctx) = as_arr(args.data()) else {
        rv.set_bool(true);
        return;
    };
    let is_wasm = args.get(0).boolean_value(scope);
    let is_trusted = args.get(1).boolean_value(scope);
    let sample = if args.get(2).boolean_value(scope) {
        args.get(2).to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let src_file = if args.get(3).is_string() {
        args.get(3).to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let line = args.get(4).uint32_value(scope).unwrap_or(0);
    let col = args.get(5).uint32_value(scope).unwrap_or(0);
    let (kind, payload, fb) = if is_wasm {
        ("__check_wasm__", sample, "wasm-eval")
    } else {
        let p = format!("{}\0{sample}", if is_trusted { "1" } else { "0" });
        ("__check_eval__", p, "eval")
    };
    let ok = run_special_check_impl(
        scope,
        global,
        ctx,
        &SpecialCheck {
            kind,
            payload: &payload,
            fallback_blocked: fb,
            src_file: &src_file,
            line,
            col,
        },
    );
    rv.set_bool(ok);
});

webidl_cb!(fn cb_sw_check_tt_sink(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let sink = args.get(0).to_rust_string_lossy(scope);
    let sample = if args.get(1).boolean_value(scope) {
        args.get(1).to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let src_file = if args.get(2).is_string() {
        args.get(2).to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let line = args.get(3).uint32_value(scope).unwrap_or(0);
    let col = args.get(4).uint32_value(scope).unwrap_or(0);
    let payload = format!("{sink}\0{sample}");
    let _ = run_special_check_impl(
        scope,
        global,
        ctx,
        &SpecialCheck {
            kind: "__check_tt_sink__",
            payload: &payload,
            fallback_blocked: "trusted-types-sink",
            src_file: &src_file,
            line,
            col,
        },
    );
});

webidl_cb!(fn cb_sw_check_policy_create(scope, global, args, mut rv) {
    let Some(ctx) = as_arr(args.data()) else {
        rv.set_bool(true);
        return;
    };
    let name = args.get(0).to_rust_string_lossy(scope);
    let is_dup = args.get(1).boolean_value(scope);
    let src_file = if args.get(2).is_string() {
        args.get(2).to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let line = args.get(3).uint32_value(scope).unwrap_or(0);
    let col = args.get(4).uint32_value(scope).unwrap_or(0);
    let payload = format!("{}\0{name}", if is_dup { "1" } else { "0" });
    let ok = run_special_check_impl(
        scope,
        global,
        ctx,
        &SpecialCheck {
            kind: "__check_tt_policy__",
            payload: &payload,
            fallback_blocked: "trusted-types-policy",
            src_file: &src_file,
            line,
            col,
        },
    );
    rv.set_bool(ok);
});

fn is_doc_loaded_script(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    u: &str,
) -> bool {
    v8::tc_scope!(let tc, scope);
    let res = prop_obj(tc, global, "document")
        .and_then(|d| prop_obj(tc, d, "scripts"))
        .is_some_and(|sc| {
            let len = get_prop(tc, sc, "length")
                .and_then(|v| v.uint32_value(tc))
                .unwrap_or(0);
            for i in 0..len {
                if let Some(el) = sc.get_index(tc, i).and_then(as_obj) {
                    if str_prop_nonempty(tc, el, "src").as_deref() == Some(u) {
                        return true;
                    }
                }
            }
            false
        });
    if tc.has_caught() {
        tc.reset();
        return false;
    }
    res
}

fn register_sw_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sw_meta: Local<'_, v8::Object>,
    u: &str,
) {
    if u.is_empty() || is_doc_loaded_script(scope, global, u) {
        return;
    }
    let map = priv_ensure_map(scope, global, b"diting#g:swMetaByUrl");
    let uv = v8_str(scope, u);
    let _ = map.set(scope, uv.into(), sw_meta.into());
}

fn sw_tt_compliant(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    expected_kind: u8,
    val: Local<'_, v8::Value>,
    sink_name: &str,
) -> Option<(String, bool)> {
    let tt = idx_obj(scope, ctx, CTX_SURF).and_then(|s| prop_obj(scope, s, "trustedTypes"));
    let is_match = tt.is_some_and(|tto| {
        let method = if expected_kind == 1 {
            "isScript"
        } else {
            "isScriptURL"
        };
        prop_fn(scope, tto, method).is_some_and(|f| {
            f.call(scope, tto.into(), &[val])
                .is_some_and(|v| v.boolean_value(scope))
        })
    });
    let s = val.to_string(scope)?.to_rust_string_lossy(scope);
    if is_match {
        return Some((s, true));
    }
    let flags = eval_flags_impl(scope, global, ctx);
    let enforced = (flags & 2) != 0;
    let ro = (flags & 4) != 0;
    if !enforced && !ro {
        return Some((s, false));
    }
    let (slot_name, type_name) = if expected_kind == 1 {
        ("script", "TrustedScript")
    } else {
        ("url", "TrustedScriptURL")
    };
    if let Some(def_pol) = tt.and_then(|tto| prop_obj(scope, tto, "defaultPolicy")) {
        let sym_k = v8_str(scope, "diting.tt.policy");
        let policy_sym = v8::Symbol::for_key(scope, sym_k);
        if let Some(rec) = def_pol.get(scope, policy_sym.into()).and_then(as_obj) {
            if let Some(cb) = prop_fn(scope, rec, slot_name) {
                let sv = v8_str(scope, &s);
                let tv = v8_str(scope, type_name);
                let snv = v8_str(scope, sink_name);
                let out = cb.call(scope, rec.into(), &[sv.into(), tv.into(), snv.into()])?;
                if !out.is_null_or_undefined() {
                    let out_s = out.to_string(scope)?.to_rust_string_lossy(scope);
                    return Some((out_s, enforced));
                }
            }
        }
    }
    let (src_file, line, col) = crate::webidl::security::trusted_types::capture_js_callsite(scope);
    let payload = format!("{sink_name}\0{s}");
    let _ = run_special_check_impl(
        scope,
        global,
        ctx,
        &SpecialCheck {
            kind: "__check_tt_sink__",
            payload: &payload,
            fallback_blocked: "trusted-types-sink",
            src_file: &src_file,
            line,
            col,
        },
    );
    if enforced {
        crate::webidl::core::convert::throw_type_error_in_caller_realm(
            scope,
            &format!("This document requires '{type_name}' assignment."),
        );
        return None;
    }
    Some((s, false))
}

fn invoke_fetch_csp_check(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx_opt: Option<Local<'_, v8::Array>>,
    resp_url: &str,
    req_url: &str,
) -> bool {
    if let Some(ctx) = ctx_opt {
        check_worker_csp_impl(
            scope,
            global,
            ctx,
            "connect:redirect",
            resp_url,
            Some(req_url),
        )
    } else if let Some(chk) = priv_get_fn(scope, global, b"diting#g:checkWorkerCsp") {
        let kv = v8_str(scope, "connect:redirect");
        let ruv = v8_str(scope, resp_url);
        let qv = v8_str(scope, req_url);
        chk.call(scope, global.into(), &[kv.into(), ruv.into(), qv.into()])
            .is_none_or(|v| v.boolean_value(scope))
    } else {
        true
    }
}

webidl_cb!(fn cb_fetch_redirect_ok(scope, global, args, mut rv) {
    let resp = args.get(0);
    if let Some(meta) = as_arr(args.data()) {
        let req_url = idx_str_lossy(scope, meta, 1).unwrap_or_default();
        if !req_url.is_empty() {
            if let Some(ro) = as_obj(resp) {
                if prop_bool(scope, ro, "redirected") {
                    if let Some(resp_url) = str_prop_nonempty(scope, ro, "url") {
                        if resp_url != req_url {
                            let ctx_opt = meta.get_index(scope, 0).and_then(as_arr);
                            if !invoke_fetch_csp_check(scope, global, ctx_opt, &resp_url, &req_url)
                            {
                                let m = v8_str(
                                    scope,
                                    "Failed to fetch: Refused to connect because it violates Content Security Policy.",
                                );
                                let te = v8::Exception::type_error(scope, m);
                                scope.throw_exception(te);
                                return;
                            }
                        }
                    }
                }
            }
        }
    }
    rv.set(resp);
});

webidl_cb!(fn cb_fetch_probe_ok(scope, global, args) -> Option<()> {
    let pack = as_arr(args.data())?;
    let ctx_opt = pack.get_index(scope, 0).and_then(as_arr);
    let req_url = idx_str_lossy(scope, pack, 1).unwrap_or_default();
    let orig_err = pack
        .get_index(scope, 2)
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(info) = as_obj(args.get(0)) {
        if let Some(url) = str_prop_nonempty(scope, info, "url") {
            if url != req_url {
                let _ = invoke_fetch_csp_check(scope, global, ctx_opt, &url, &req_url);
            }
        }
    }
    scope.throw_exception(orig_err);
});

webidl_cb!(fn cb_rethrow_saved_err(scope, args) {
    let err = args.data();
    scope.throw_exception(err);
});

webidl_cb!(fn cb_fetch_redirect_err(scope, global, args, mut rv) {
    let err = args.get(0);
    if let Some(meta) = as_arr(args.data()) {
        let ctx_opt = meta.get_index(scope, 0).and_then(as_arr);
        let req_url = idx_str_lossy(scope, meta, 1).unwrap_or_default();
        let req_origin = idx_str_lossy(scope, meta, 2).unwrap_or_default();
        let worker_origin = idx_str_lossy(scope, meta, 3).unwrap_or_default();
        let has_csp = if let Some(ctx) = ctx_opt {
            let (c, ro) = owner_csp_pair(scope, ctx);
            !c.is_empty() || !ro.is_empty()
        } else {
            !str_prop_or_empty(scope, global, "_respCsp").is_empty()
                || !str_prop_or_empty(scope, global, "_respCspReportOnly").is_empty()
        };
        if has_csp && !req_url.is_empty() && !worker_origin.is_empty() && req_origin == worker_origin
        {
            if let Some(ops) = prop_obj(scope, global, "_OPS") {
                if let Some(op_fn) = prop_fn(scope, ops, "op_csp_fetch_url") {
                    let uv = v8_str(scope, &req_url);
                    let empty = v8_str(scope, "");
                    let cred = v8_str(scope, "same-origin");
                    let hdr = v8::Object::new(scope);
                    let worig = v8_str(scope, &worker_origin);
                    let ref_v = v8_str(scope, "\0about:client");
                    if let Some(res) = op_fn.call(
                        scope,
                        ops.into(),
                        &[
                            uv.into(),
                            empty.into(),
                            cred.into(),
                            hdr.into(),
                            worig.into(),
                            ref_v.into(),
                        ],
                    ) {
                        if let Some(prom_ctor) = prop_obj(scope, global, "Promise") {
                            if let Some(p_obj) =
                                call_method(scope, prom_ctor, "resolve", &[res]).and_then(as_obj)
                            {
                                let pack = v8::Array::new(scope, 3);
                                let c0 = meta
                                    .get_index(scope, 0)
                                    .unwrap_or_else(|| v8::null(scope).into());
                                let _ = pack.set_index(scope, 0, c0);
                                let _ = pack.set_index(scope, 1, uv.into());
                                let _ = pack.set_index(scope, 2, err);
                                let on_ok = mk_fn(scope, cb_fetch_probe_ok, "", 1, pack.into());
                                let on_fail = mk_fn(scope, cb_rethrow_saved_err, "", 0, err);
                                if let Some(chained) = call_method(
                                    scope,
                                    p_obj,
                                    "then",
                                    &[on_ok.into(), on_fail.into()],
                                ) {
                                    rv.set(chained);
                                    return;
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    scope.throw_exception(err);
});

fn parse_fetch_urls(
    scope: &mut v8::PinScope<'_, '_>,
    input: Local<'_, v8::Value>,
    base_url: &str,
) -> (String, String, String) {
    let worker_origin = url::Url::parse(base_url)
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default();
    let raw = if let Some(io) = as_obj(input) {
        let uk = v8_str(scope, "url");
        if io.has(scope, uk.into()).unwrap_or(false) {
            get_prop(scope, io, "url")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default()
        } else {
            input.to_rust_string_lossy(scope)
        }
    } else {
        input.to_rust_string_lossy(scope)
    };
    let parsed = url::Url::parse(base_url)
        .ok()
        .and_then(|b| b.join(&raw).ok())
        .or_else(|| url::Url::parse(&raw).ok());
    let (req_url, req_origin) = match parsed {
        Some(u) => {
            let orig = u.origin().ascii_serialization();
            (String::from(u), orig)
        }
        None => (String::new(), String::new()),
    };
    (req_url, req_origin, worker_origin)
}

fn attach_fetch_csp_chain<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    prom: Local<'s, v8::Value>,
    ctx_val: Local<'_, v8::Value>,
    req_url: &str,
    req_origin: &str,
    worker_origin: &str,
) -> Local<'s, v8::Value> {
    let Some(po) = as_obj(prom) else {
        return prom;
    };
    let meta = v8::Array::new(scope, 4);
    let _ = meta.set_index(scope, 0, ctx_val);
    let u1 = v8_str(scope, req_url);
    let u2 = v8_str(scope, req_origin);
    let u3 = v8_str(scope, worker_origin);
    let _ = meta.set_index(scope, 1, u1.into());
    let _ = meta.set_index(scope, 2, u2.into());
    let _ = meta.set_index(scope, 3, u3.into());
    let on_ok = mk_fn(scope, cb_fetch_redirect_ok, "", 1, meta.into());
    let on_err = mk_fn(scope, cb_fetch_redirect_err, "", 1, meta.into());
    call_method(scope, po, "then", &[on_ok.into(), on_err.into()]).unwrap_or(prom)
}

webidl_cb!(fn cb_sw_fetch(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let ctx = pack.get_index(scope, 0).and_then(as_arr)?;
    let orig_fetch = idx_fn(scope, pack, 1)?;
    let doc_u = {
        let d = get_doc_uri(scope, ctx);
        if !d.is_empty() {
            d
        } else {
            prop_obj(scope, global, "location")
                .and_then(|l| prop_str(scope, l, "href"))
                .unwrap_or_default()
        }
    };
    let (req_url, req_origin, worker_origin) = parse_fetch_urls(scope, args.get(0), &doc_u);
    let mut fwd = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        fwd.push(args.get(i));
    }
    let prom = orig_fetch.call(scope, args.this().into(), &fwd)?;
    let chained = attach_fetch_csp_chain(
        scope,
        prom,
        ctx.into(),
        &req_url,
        &req_origin,
        &worker_origin,
    );
    rv.set(chained);
});

webidl_cb!(fn cb_sw_import_scripts(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let ctx = pack.get_index(scope, 0).and_then(as_arr)?;
    let orig_imp = idx_fn(scope, pack, 1)?;
    let sw_meta = idx_obj(scope, pack, 2)?;
    let base = {
        let d = get_doc_uri(scope, ctx);
        if !d.is_empty() {
            d
        } else {
            prop_obj(scope, global, "location")
                .and_then(|l| prop_str(scope, l, "href"))
                .unwrap_or_default()
        }
    };
    let argc = args.length();
    let mut compliant_vals: Vec<Local<v8::Value>> = Vec::with_capacity(argc as usize);
    let mut resolved_urls: Vec<String> = Vec::with_capacity(argc as usize);
    for i in 0..argc {
        let (s, _) = sw_tt_compliant(
            scope,
            global,
            ctx,
            2,
            args.get(i),
            "WorkerGlobalScope importScripts",
        )?;
        let resolved = resolve_url_against(&s, &base).unwrap_or_else(|| s.clone());
        compliant_vals.push(v8_str(scope, &s).into());
        resolved_urls.push(resolved);
    }
    for resolved in &resolved_urls {
        if !check_worker_csp_impl(scope, global, ctx, "script-elem", resolved, None) {
            let msg = format!(
                "Failed to execute 'importScripts' on 'WorkerGlobalScope': Refused to load the script '{resolved}' because it violates Content Security Policy."
            );
            crate::webidl::core::convert::throw_dom_exception(scope, &msg, "NetworkError");
            return None;
        }
        register_sw_url(scope, global, sw_meta, resolved);
    }
    rv_opt(&mut rv, orig_imp.call(scope, args.this().into(), &compliant_vals));
});

webidl_cb!(fn cb_sw_worker_ctor(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let ctx = pack.get_index(scope, 0).and_then(as_arr)?;
    let orig_worker = idx_fn(scope, pack, 1)?;
    if args.length() < 1 {
        let m = v8_str(
            scope,
            "Failed to construct 'Worker': 1 argument required, but only 0 present.",
        );
        let te = v8::Exception::type_error(scope, m);
        scope.throw_exception(te);
        return None;
    }
    let (s, _) = sw_tt_compliant(scope, global, ctx, 2, args.get(0), "Worker constructor")?;
    let base = {
        let d = get_doc_uri(scope, ctx);
        if !d.is_empty() {
            d
        } else {
            prop_obj(scope, global, "location")
                .and_then(|l| prop_str(scope, l, "href"))
                .unwrap_or_default()
        }
    };
    let resolved = resolve_url_against(&s, &base).unwrap_or_else(|| s.clone());
    if !check_worker_csp_impl(scope, global, ctx, "worker", &resolved, None) {
        let msg = format!(
            "Failed to construct 'Worker': Refused to load worker script '{resolved}' because it violates Content Security Policy."
        );
        crate::webidl::core::convert::throw_dom_exception(scope, &msg, "SecurityError");
        return None;
    }
    let sv: Local<v8::Value> = v8_str(scope, &s).into();
    let fwd: Vec<Local<v8::Value>> = if args.length() > 1 {
        vec![sv, args.get(1)]
    } else {
        vec![sv]
    };
    if let Some(obj) = crate::webidl::security::trusted_types::with_skip_attr_tt_check(|| {
        orig_worker.new_instance(scope, &fwd)
    }) {
        rv.set(obj.into());
    }
});

webidl_cb!(fn cb_sw_swc_register(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let ctx = pack.get_index(scope, 0).and_then(as_arr)?;
    let orig_reg = idx_fn(scope, pack, 1)?;
    let mut fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
    if args.length() >= 1 {
        let tt_res: Result<Option<String>, Local<v8::Value>> = {
            v8::tc_scope!(let tc, scope);
            let out = sw_tt_compliant(
                tc,
                global,
                ctx,
                2,
                args.get(0),
                "ServiceWorkerContainer register",
            );
            if tc.has_caught() {
                let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                tc.reset();
                Err(ex)
            } else {
                Ok(out.map(|(s, _)| s))
            }
        };
        let url_str = match tt_res {
            Err(ex) => {
                rv_opt(
                    &mut rv,
                    crate::webidl::core::v8_util::promise_reject(scope, global, ex),
                );
                return None;
            }
            Ok(Some(s)) => s,
            Ok(None) => return None,
        };
        let base = {
            let d = get_doc_uri(scope, ctx);
            if !d.is_empty() {
                d
            } else {
                prop_obj(scope, global, "location")
                    .and_then(|l| prop_str(scope, l, "href"))
                    .unwrap_or_default()
            }
        };
        let resolved = resolve_url_against(&url_str, &base).unwrap_or_else(|| url_str.clone());
        if !check_worker_csp_impl(scope, global, ctx, "worker", &resolved, None) {
            let exc = crate::webidl::perf::navigator_subs::new_dom_exception(
                scope,
                global,
                &format!(
                    "Failed to register a ServiceWorker: Refused to load the script '{resolved}' because it violates Content Security Policy."
                ),
                Some("SecurityError"),
            );
            rv_opt(
                &mut rv,
                crate::webidl::core::v8_util::promise_reject(scope, global, exc),
            );
            return None;
        }
        fwd[0] = v8_str(scope, &url_str).into();
    }
    rv_opt(&mut rv, orig_reg.call(scope, args.this().into(), &fwd));
});

webidl_cb!(fn cb_sw_timer_wrapped(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let ctx = pack.get_index(scope, 0).and_then(as_arr)?;
    let raw_fn = idx_fn(scope, pack, 1)?;
    let timer_prop = idx_str_lossy(scope, pack, 2).unwrap_or_default();
    let sink_name = idx_str_lossy(scope, pack, 3).unwrap_or_default();
    if args.length() < 1 {
        let m = v8_str(
            scope,
            &format!(
                "Failed to execute '{timer_prop}' on 'WorkerGlobalScope': 1 argument required, but only 0 present."
            ),
        );
        let te = v8::Exception::type_error(scope, m);
        scope.throw_exception(te);
        return None;
    }
    let mut fwd = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        fwd.push(args.get(i));
    }
    if fwd[0].is_function() {
        rv_opt(&mut rv, raw_fn.call(scope, args.this().into(), &fwd));
        return None;
    }
    let (s, trusted) = sw_tt_compliant(scope, global, ctx, 1, fwd[0], &sink_name)?;
    let (file, line, col) = crate::webidl::security::trusted_types::capture_js_callsite(scope);
    let payload = format!("{}\0{s}", if trusted { "1" } else { "0" });
    if !run_special_check_impl(
        scope,
        global,
        ctx,
        &SpecialCheck {
            kind: "__check_eval__",
            payload: &payload,
            fallback_blocked: "eval",
            src_file: &file,
            line,
            col,
        },
    ) {
        rv.set_int32(0);
        return None;
    }
    fwd[0] = v8_str(scope, &s).into();
    rv_opt(&mut rv, raw_fn.call(scope, args.this().into(), &fwd));
});

webidl_cb!(fn cb_sw_timer_get(scope, args, mut rv) {
    if let Some(st) = as_arr(args.data()) {
        rv_opt(&mut rv, st.get_index(scope, 1));
    }
});

webidl_cb!(fn cb_sw_timer_set(scope, args) -> Option<()> {
    let st = as_arr(args.data())?;
    let raw_v = args.get(0);
    if !raw_v.is_function() {
        let _ = st.set_index(scope, 1, raw_v);
        return None;
    }
    let ctx_v = st.get_index(scope, 0)?;
    let prop_v = st
        .get_index(scope, 2)
        .unwrap_or_else(|| v8_str(scope, "setTimeout").into());
    let sink_v = st
        .get_index(scope, 3)
        .unwrap_or_else(|| v8_str(scope, "WorkerGlobalScope setTimeout").into());
    let prop_name = prop_v.to_rust_string_lossy(scope);
    let pack = v8::Array::new(scope, 4);
    let _ = pack.set_index(scope, 0, ctx_v);
    let _ = pack.set_index(scope, 1, raw_v);
    let _ = pack.set_index(scope, 2, prop_v);
    let _ = pack.set_index(scope, 3, sink_v);
    let wrapped = mk_fn(scope, cb_sw_timer_wrapped, &prop_name, 2, pack.into());
    let _ = st.set_index(scope, 1, wrapped.into());
});

pub(crate) fn install_worker_csp_checker_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    surf: Local<'_, v8::Object>,
    owner: Local<'_, v8::Object>,
    et_opt: Option<Local<'_, v8::Object>>,
) {
    let ctx = v8::Array::new(scope, 3);
    let et_v: Local<v8::Value> = et_opt
        .map(Local::<v8::Value>::from)
        .unwrap_or_else(|| v8::null(scope).into());
    let _ = ctx.set_index(scope, CTX_SURF, surf.into());
    let _ = ctx.set_index(scope, CTX_OWNER, owner.into());
    let _ = ctx.set_index(scope, CTX_ET, et_v);

    let checker = mk_fn(scope, cb_check_worker_csp, "checkWorkerCsp", 3, ctx.into());
    if let Some(et) = et_opt {
        // Store worker CSP/TT metadata in a non-scriptable `v8::Array` attached
        // solely via `v8::Private` slots (`diting#swCspMeta`) and the private
        // `diting#g:swMetaByUrl` Map — never as a public property on `self` or
        // `trustedTypes` — so page or worker scripts cannot forge or tamper with
        // CSP/Trusted Types gates.
        // Slot layout: [0]=owner, [1]=et, [2]=surf, [3]=evalFlags,
        //              [4]=checkEval, [5]=checkTtSink, [6]=checkPolicyCreate.
        let sw_meta = v8::Array::new(scope, 7);
        let ef = mk_fn(scope, cb_sw_eval_flags, "evalFlags", 0, ctx.into());
        let ce = mk_fn(scope, cb_sw_check_eval, "checkEval", 6, ctx.into());
        let ct = mk_fn(scope, cb_sw_check_tt_sink, "checkTtSink", 5, ctx.into());
        let cp = mk_fn(
            scope,
            cb_sw_check_policy_create,
            "checkPolicyCreate",
            5,
            ctx.into(),
        );
        let _ = sw_meta.set_index(scope, 0, owner.into());
        let _ = sw_meta.set_index(scope, 1, et.into());
        let _ = sw_meta.set_index(scope, 2, surf.into());
        let _ = sw_meta.set_index(scope, 3, ef.into());
        let _ = sw_meta.set_index(scope, 4, ce.into());
        let _ = sw_meta.set_index(scope, 5, ct.into());
        let _ = sw_meta.set_index(scope, 6, cp.into());

        crate::webidl::core::v8_util::priv_set(scope, surf, b"diting#swCspMeta", sw_meta.into());
        if let Some(tt) = prop_obj(scope, surf, "trustedTypes") {
            crate::webidl::core::v8_util::priv_set(scope, tt, b"diting#swCspMeta", sw_meta.into());
        }
        let doc_u = get_doc_uri(scope, ctx);
        register_sw_url(scope, global, sw_meta.into(), &doc_u);

        if let Some(orig_fetch) = prop_fn(scope, surf, "fetch") {
            let pack = v8::Array::new(scope, 2);
            let _ = pack.set_index(scope, 0, ctx.into());
            let _ = pack.set_index(scope, 1, orig_fetch.into());
            let wrapped = mk_fn(scope, cb_sw_fetch, "fetch", 2, pack.into());
            set_prop(scope, surf, "fetch", wrapped.into());
        }
        if let Some(orig_imp) = prop_fn(scope, surf, "importScripts") {
            let pack = v8::Array::new(scope, 3);
            let _ = pack.set_index(scope, 0, ctx.into());
            let _ = pack.set_index(scope, 1, orig_imp.into());
            let _ = pack.set_index(scope, 2, sw_meta.into());
            let wrapped = mk_fn(scope, cb_sw_import_scripts, "importScripts", 0, pack.into());
            set_prop(scope, surf, "importScripts", wrapped.into());
        }
        if let Some(orig_worker) = prop_fn(scope, surf, "Worker") {
            let pack = v8::Array::new(scope, 2);
            let _ = pack.set_index(scope, 0, ctx.into());
            let _ = pack.set_index(scope, 1, orig_worker.into());
            let wrapped = mk_ctor(scope, cb_sw_worker_ctor, "Worker", 2, pack.into());
            if let Some(orig_proto) = get_prop(scope, orig_worker.into(), "prototype") {
                set_prop(scope, wrapped.into(), "prototype", orig_proto);
            }
            set_prop(scope, surf, "Worker", wrapped.into());
        }
        if let Some(swc) =
            prop_obj(scope, surf, "navigator").and_then(|n| prop_obj(scope, n, "serviceWorker"))
        {
            if let Some(orig_reg) = prop_fn(scope, swc, "register") {
                let pack = v8::Array::new(scope, 2);
                let _ = pack.set_index(scope, 0, ctx.into());
                let _ = pack.set_index(scope, 1, orig_reg.into());
                let wrapped = mk_fn(scope, cb_sw_swc_register, "register", 1, pack.into());
                set_prop(scope, swc, "register", wrapped.into());
            }
        }
        for (timer_prop, sink_name) in [
            ("setTimeout", "WorkerGlobalScope setTimeout"),
            ("setInterval", "WorkerGlobalScope setInterval"),
        ] {
            let st = v8::Array::new(scope, 4);
            let null_v: Local<v8::Value> = v8::null(scope).into();
            let pv = v8_str(scope, timer_prop);
            let sv = v8_str(scope, sink_name);
            let _ = st.set_index(scope, 0, ctx.into());
            let _ = st.set_index(scope, 1, null_v);
            let _ = st.set_index(scope, 2, pv.into());
            let _ = st.set_index(scope, 3, sv.into());
            def_acc_data(
                scope,
                surf,
                timer_prop,
                cb_sw_timer_get,
                Some(cb_sw_timer_set),
                Some(st.into()),
            );
        }
    }

    priv_set(scope, surf, b"diting#g:checkWorkerCsp", checker.into());
    priv_set(scope, owner, b"diting#g:checkWorkerCsp", checker.into());
}

webidl_cb!(fn cb_dw_timer_guard(scope, global, args, mut rv) -> Option<()> {
    let pack = as_arr(args.data())?;
    let orig_fn = idx_fn(scope, pack, 0)?;
    let name = idx_str_lossy(scope, pack, 1).unwrap_or_default();
    if args.length() < 1 {
        let m = v8_str(
            scope,
            &format!(
                "Failed to execute '{name}' on 'WorkerGlobalScope': 1 argument required, but only 0 present."
            ),
        );
        let te = v8::Exception::type_error(scope, m);
        scope.throw_exception(te);
        return None;
    }
    let mut fwd = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        fwd.push(args.get(i));
    }
    rv_opt(&mut rv, orig_fn.call(scope, global.into(), &fwd));
});

webidl_cb!(fn cb_dw_fetch(scope, global, args, mut rv) -> Option<()> {
    let this_v: Local<v8::Value> = args.this().into();
    if !this_v.is_null_or_undefined() && !this_v.strict_equals(global.into()) {
        let m = v8_str(scope, "Illegal invocation");
        let te = v8::Exception::type_error(scope, m);
        if let Some(p) = v8::PromiseResolver::new(scope) {
            let _ = p.reject(scope, te);
            rv.set(p.get_promise(scope).into());
        }
        return None;
    }
    let pack = as_arr(args.data())?;
    let orig_fetch = idx_fn(scope, pack, 0)?;
    let has_worker_csp = pack
        .get_index(scope, 1)
        .is_some_and(|v| v.boolean_value(scope));
    let loc_href = prop_obj(scope, global, "location")
        .and_then(|l| prop_str(scope, l, "href"))
        .unwrap_or_default();
    let input = args.get(0);
    let init = args.get(1);
    let (req_url, req_origin, worker_origin) = parse_fetch_urls(scope, input, &loc_href);
    let integ = as_obj(init)
        .and_then(|o| str_prop_nonempty(scope, o, "integrity"))
        .or_else(|| as_obj(input).and_then(|o| str_prop_nonempty(scope, o, "integrity")))
        .unwrap_or_default();
    if !integ.is_empty()
        && !req_url.is_empty()
        && (req_url
            .as_bytes()
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"http:"))
            || req_url
                .as_bytes()
                .get(..6)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"https:")))
    {
        if let Some(map) = priv_get_map(scope, global, b"diting#g:pendingFetchInteg")
        {
            let uk = v8_str(scope, &req_url);
            let q = map
                .get(scope, uk.into())
                .and_then(as_arr)
                .unwrap_or_else(|| v8::Array::new(scope, 0));
            let next_i = q.length();
            let iv = v8_str(scope, &integ);
            let _ = q.set_index(scope, next_i, iv.into());
            let _ = map.set(scope, uk.into(), q.into());
        }
    }
    let mut fwd = Vec::with_capacity(args.length() as usize);
    for i in 0..args.length() {
        fwd.push(args.get(i));
    }
    let prom = orig_fetch.call(scope, args.this().into(), &fwd)?;
    let already_rejected = Local::<v8::Promise>::try_from(prom)
        .is_ok_and(|p| p.state() == v8::PromiseState::Rejected);
    if !has_worker_csp || already_rejected {
        rv.set(prom);
        return None;
    }
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let chained = attach_fetch_csp_chain(scope, prom, null_v, &req_url, &req_origin, &worker_origin);
    rv.set(chained);
});

/// Attach an internal `diting#swCspMeta` slot on an ephemeral blank popup
/// global (`window.open("javascript:...", "_blank")`) so `eval`, `Function`,
/// and WebAssembly inherit the creator's CSP and Trusted Types policies
/// without polluting the parent's `swMetaByUrl` table.
#[allow(clippy::too_many_arguments)] // mirrors the 5 creator CSP/reporting header fields + scope/global/target
pub(crate) fn install_inherited_popup_csp_meta(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target_global: Local<'_, v8::Object>,
    csp: &str,
    csp_ro: &str,
    reporting_endpoints: &str,
    report_to: &str,
    doc_uri: &str,
) {
    let owner = v8::Object::new(scope);
    let set_s = |s: &mut v8::PinScope<'_, '_>, k: &str, v: &str| {
        if !v.is_empty() {
            let vv = v8_str(s, v);
            set_prop(s, owner, k, vv.into());
        }
    };
    set_s(scope, "_respCsp", csp);
    set_s(scope, "_respCspReportOnly", csp_ro);
    set_s(scope, "_respReportingEndpoints", reporting_endpoints);
    set_s(scope, "_respReportTo", report_to);
    set_s(scope, "_url", doc_uri);

    let ctx = v8::Array::new(scope, 3);
    let _ = ctx.set_index(scope, CTX_SURF, target_global.into());
    let _ = ctx.set_index(scope, CTX_OWNER, owner.into());
    let _ = ctx.set_index(scope, CTX_ET, global.into());

    let sw_meta = v8::Array::new(scope, 7);
    let ef = mk_fn(scope, cb_sw_eval_flags, "evalFlags", 0, ctx.into());
    let ce = mk_fn(scope, cb_sw_check_eval, "checkEval", 6, ctx.into());
    let ct = mk_fn(scope, cb_sw_check_tt_sink, "checkTtSink", 5, ctx.into());
    let cp = mk_fn(
        scope,
        cb_sw_check_policy_create,
        "checkPolicyCreate",
        5,
        ctx.into(),
    );
    let _ = sw_meta.set_index(scope, 0, owner.into());
    let _ = sw_meta.set_index(scope, 1, global.into());
    let _ = sw_meta.set_index(scope, 2, target_global.into());
    let _ = sw_meta.set_index(scope, 3, ef.into());
    let _ = sw_meta.set_index(scope, 4, ce.into());
    let _ = sw_meta.set_index(scope, 5, ct.into());
    let _ = sw_meta.set_index(scope, 6, cp.into());

    crate::webidl::core::v8_util::priv_set(
        scope,
        target_global,
        b"diting#swCspMeta",
        sw_meta.into(),
    );
}

pub(crate) fn install_dw_timers_and_fetch_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    for name in ["setTimeout", "setInterval"] {
        if let Some(orig) = prop_fn(scope, global, name) {
            let pack = v8::Array::new(scope, 2);
            let nv = v8_str(scope, name);
            let _ = pack.set_index(scope, 0, orig.into());
            let _ = pack.set_index(scope, 1, nv.into());
            let wrapped = mk_fn(scope, cb_dw_timer_guard, name, 2, pack.into());
            set_prop(scope, global, name, wrapped.into());
        }
    }
    if let Some(orig_fetch) = prop_fn(scope, global, "fetch") {
        let has_worker_csp = priv_get_fn(scope, global, b"diting#g:checkWorkerCsp").is_some()
            && (!prop_str(scope, global, "_respCsp")
                .unwrap_or_default()
                .trim()
                .is_empty()
                || !prop_str(scope, global, "_respCspReportOnly")
                    .unwrap_or_default()
                    .trim()
                    .is_empty());
        let pack = v8::Array::new(scope, 2);
        let hv = v8::Boolean::new(scope, has_worker_csp);
        let _ = pack.set_index(scope, 0, orig_fetch.into());
        let _ = pack.set_index(scope, 1, hv.into());
        let wrapped = mk_fn(scope, cb_dw_fetch, "fetch", 1, pack.into());
        let wgs_proto = prop_obj(scope, global, "WorkerGlobalScope")
            .and_then(|c| prop_obj(scope, c, "prototype"));
        if let Some(wp) = wgs_proto {
            let fk = v8_str(scope, "fetch");
            let _ = global.delete(scope, fk.into());
            set_prop(scope, wp, "fetch", wrapped.into());
        } else {
            set_prop(scope, global, "fetch", wrapped.into());
        }
    }
}
