//! Native dynamic `<script>` preparation (`__prepareInsertedScript`,
//! `_decodeDataScriptUrl`, in-order execution queue drain, import maps,
//! retryable fetch, data:/blob: decoding, dynamic `import()`).
//!
//! Replaces: `script_prep.js`

use crate::webidl::core::v8_util::priv_get_map;
use v8::{self, Local};

use crate::webidl::core::convert::throw_type_error;
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::dom::dom_wrap_sel::mk_fn;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::fetch::fetch_helpers::encode_base64;
use crate::webidl::window::tail_dom_canvas::alloc_patch_slot;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_decode_data_script_url, cb_prepare_inserted_script, cb_sp_microtask_err,
    cb_sp_async_step,
);

// Shared state slot layout (Array len 4):
// 0: iorderBodies Map (nid -> { body, failed, url })
// 1: _OPS Object (Deno.core.ops captured at install time)
// 2: dynImport Function (`new Function('u', 'return import(u)')`)
// 3: iorderPendingMods Map (nid -> fctx deferred until nid reaches iorder head)

use crate::webidl::core::v8_util::{
    as_arr, as_map, as_obj, idx_arr, idx_bool, idx_fn, idx_i32, idx_map, idx_obj, idx_str,
    idx_str_lossy, prop_bool, prop_fn, prop_i32, prop_obj, prop_str, read_slot_arr as sp_state,
    set_prop_bool, set_prop_i32, set_prop_str, webidl_cb,
};

pub use crate::webidl::iframe::iframe_scripts::{
    decode_data_text_url_rust, decode_data_url_bytes_rust,
};

webidl_cb!(fn cb_decode_data_script_url(scope, args, mut rv) {
    let url = args
        .get(0)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    match decode_data_text_url_rust(&url) {
        Ok(text) => rv.set(v8_str(scope, &text).into()),
        Err(msg) => throw_type_error(scope, msg),
    }
});

use super::script_prep_eval::{
    dispatch_simple_event, dispatch_written_script_event, doc_base_url_for_script,
    global_eval_code, global_eval_code_opts, is_retryable_http_url, pop_script_ctx,
    push_script_ctx, release_script_rb, store_written_defer_result,
};
pub use super::script_prep_eval::{flush_written_defer_scripts, has_pending_written_defer_scripts};

fn drain_iorder(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    nid: Local<'_, v8::Value>,
) {
    let Some(st) = sp_state(scope, global, slot) else {
        return;
    };
    let (Some(map), Some(ops)) = (idx_map(scope, st, 0), idx_obj(scope, st, 1)) else {
        return;
    };
    let runlist = call_method(scope, ops, "op_script_iorder_complete", &[nid])
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    for rn in runlist.split(',') {
        if rn.is_empty() {
            continue;
        }
        let Ok(enid_n) = rn.parse::<f64>() else {
            continue;
        };
        let enid_v: Local<v8::Value> = v8::Number::new(scope, enid_n).into();
        let entry = map.get(scope, enid_v).and_then(as_obj);
        let _ = map.delete(scope, enid_v);
        let Some(entry) = entry else {
            continue;
        };
        let el = crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, enid_v);
        if el.is_some_and(|e| {
            crate::webidl::iframe::iframe_scripts::is_script_moved_from_prep_doc(
                scope, global, e, None,
            )
        }) {
            continue;
        }
        let enid_i = enid_n as i32;
        let outer_tail = crate::webidl::dom::domcore_doc_ops::on_write_blocking_script_begin_exec(
            scope, global, enid_i,
        );
        let is_blocking = outer_tail.is_some();
        let body = get_prop(scope, entry, "body").filter(|v| !v.is_null_or_undefined());
        let failed = prop_bool(scope, entry, "failed");
        let is_mod = prop_bool(scope, entry, "module");
        let nonce_s = prop_str(scope, entry, "nonce").unwrap_or_default();
        let muted = prop_bool(scope, entry, "muted");
        if !failed && (body.is_some() || is_mod) {
            if let (Some(b), false) = (body, is_mod) {
                let url = get_prop(scope, entry, "url");
                global_eval_code_opts(
                    scope,
                    global,
                    ops,
                    enid_v,
                    b,
                    url,
                    &nonce_s,
                    muted,
                    !is_blocking,
                );
            }
            if let Some(e) = el {
                dispatch_written_script_event(scope, global, e, "load", enid_i, is_blocking);
            }
        } else if let Some(e) = el {
            dispatch_written_script_event(scope, global, e, "error", enid_i, is_blocking);
        }
        if let Some(tail) = outer_tail {
            crate::webidl::dom::domcore_doc_ops::on_write_blocking_script_after_event(
                scope, global, enid_i, tail,
            );
        }
    }
    if let Some(pmod) = idx_map(scope, st, 3) {
        if pmod.size() > 0 {
            let z = v8::Integer::new(scope, 0);
            let head_s = call_method(scope, ops, "op_script_iorder_complete", &[z.into()])
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if let Ok(hn) = head_s.parse::<f64>() {
                let hv: Local<v8::Value> = v8::Number::new(scope, hn).into();
                if let Some(fctx) = pmod.get(scope, hv).and_then(as_arr) {
                    let _ = pmod.delete(scope, hv);
                    let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
                    start_module_import(scope, global, fctx);
                }
            }
        }
    }
}

fn start_module_import(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    fctx: Local<'_, v8::Array>,
) {
    let slot = idx_i32(scope, fctx, 0).unwrap_or(-1);
    let (Some(script), Some(url_v)) = (idx_obj(scope, fctx, 1), fctx.get_index(scope, 2)) else {
        return;
    };
    let full_url = url_v.to_rust_string_lossy(scope);
    let inorder = idx_bool(scope, fctx, 4);
    let nonce_s = idx_str(scope, fctx, 7).unwrap_or_default();
    if crate::webidl::iframe::iframe_scripts::is_script_moved_from_prep_doc(
        scope, global, script, None,
    ) {
        if inorder {
            if let Some(nid) = crate::dom_wrapper::dom_node_nid_opt(scope, script) {
                drain_iorder(scope, global, slot, nid);
            }
        }
        return;
    }
    if let Some(st) = sp_state(scope, global, slot) {
        let ops = idx_obj(scope, st, 1);
        if let Some(imp) = idx_fn(scope, st, 2) {
            if crate::webidl::perf::perf_api::elem_is_blocking_render(scope, script) {
                crate::document::mark_script_render_blocking(scope, &full_url);
                set_prop_bool(scope, script, "_ditingScriptRB", true);
                crate::webidl::perf::perf_api::bump_render_blockers(scope, global, 1);
            }
            if let Some(ops_o) = ops {
                push_script_ctx(scope, ops_o, &full_url, &nonce_s, Some(&full_url));
            }
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let imp_res = imp.call(scope, undef, &[url_v]).and_then(as_obj);
            if let Some(ops_o) = ops {
                pop_script_ctx(scope, ops_o);
            }
            if let Some(p) = imp_res {
                let okc = v8::Array::new(scope, 2);
                okc.set_index(scope, 0, v8::Integer::new(scope, 4).into());
                okc.set_index(scope, 1, fctx.into());
                let on_ok = mk_fn(scope, cb_sp_async_step, "", 0, okc.into());
                let erc = v8::Array::new(scope, 2);
                erc.set_index(scope, 0, v8::Integer::new(scope, 5).into());
                erc.set_index(scope, 1, fctx.into());
                let on_er = mk_fn(scope, cb_sp_async_step, "", 1, erc.into());
                let _ = call_method(scope, p, "then", &[on_ok.into(), on_er.into()]);
            }
        }
    }
}

webidl_cb!(fn cb_sp_microtask_err(scope, args) -> Option<()> {
    let script = as_obj(args.data())?;
    let global = scope.get_current_context().global(scope);
    if crate::webidl::iframe::iframe_scripts::is_script_moved_from_prep_doc(scope, global, script, None) {
        return None;
    }
    dispatch_simple_event(scope, global, script, "error");
});

fn handle_script_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    script: Local<'_, v8::Object>,
    full_url: &str,
    inorder: bool,
    err: Local<'_, v8::Value>,
) {
    let msg = as_obj(err)
        .and_then(|o| get_prop(scope, o, "message"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(cons) = prop_obj(scope, global, "console") {
        let label = v8_str(scope, &format!("Dynamic script fetch error ({full_url}):"));
        let _ = call_method(scope, cons, "error", &[label.into(), msg]);
    }
    if store_written_defer_result(scope, global, script, None, full_url, "", false, true) {
        return;
    }
    if inorder {
        if let Some(map) = sp_state(scope, global, slot)
            .and_then(|s| s.get_index(scope, 0))
            .and_then(as_map)
        {
            if let Some(nid) = crate::dom_wrapper::dom_node_nid_opt(scope, script) {
                let entry = v8::Object::new(scope);
                let tv = v8::Boolean::new(scope, true);
                let uv = v8_str(scope, full_url);
                set_prop(scope, entry, "failed", tv.into());
                set_prop(scope, entry, "url", uv.into());
                let _ = map.set(scope, nid, entry.into());
                drain_iorder(scope, global, slot, nid);
            }
        }
    } else if !crate::webidl::iframe::iframe_scripts::is_script_moved_from_prep_doc(
        scope, global, script, None,
    ) {
        dispatch_simple_event(scope, global, script, "error");
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_script_body(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    script: Local<'_, v8::Object>,
    full_url: &str,
    inorder: bool,
    body: Local<'_, v8::Value>,
    nonce: &str,
    muted_errors: bool,
) {
    let Some(st) = sp_state(scope, global, slot) else {
        return;
    };
    let (Some(map), Some(ops)) = (idx_map(scope, st, 0), idx_obj(scope, st, 1)) else {
        return;
    };
    let nid = crate::dom_wrapper::dom_node_nid_val(scope, script);
    let uv = v8_str(scope, full_url);
    if store_written_defer_result(
        scope,
        global,
        script,
        Some(body),
        full_url,
        nonce,
        muted_errors,
        false,
    ) {
        return;
    }
    if inorder {
        let entry = v8::Object::new(scope);
        let nv = v8_str(scope, nonce);
        set_prop(scope, entry, "body", body);
        set_prop(scope, entry, "url", uv.into());
        set_prop(scope, entry, "nonce", nv.into());
        set_prop_bool(scope, entry, "muted", muted_errors);
        let _ = map.set(scope, nid, entry.into());
        drain_iorder(scope, global, slot, nid);
    } else {
        if crate::webidl::iframe::iframe_scripts::is_script_moved_from_prep_doc(
            scope, global, script, None,
        ) {
            return;
        }
        if body.boolean_value(scope) {
            global_eval_code(
                scope,
                global,
                ops,
                nid,
                body,
                Some(uv.into()),
                nonce,
                muted_errors,
            );
        }
        dispatch_simple_event(scope, global, script, "load");
    }
}

fn verify_script_sri(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    payload: Local<'_, v8::Value>,
    is_b64: bool,
    integrity: &str,
) -> bool {
    if integrity.trim().is_empty() {
        return true;
    }
    let Some(ops) = sp_state(scope, global, slot)
        .and_then(|s| s.get_index(scope, 1))
        .and_then(as_obj)
    else {
        return true;
    };
    let bv = v8::Boolean::new(scope, is_b64);
    let iv = v8_str(scope, integrity);
    call_method(
        scope,
        ops,
        "op_sri_verify",
        &[payload, bv.into(), iv.into()],
    )
    .is_none_or(|v| v.boolean_value(scope))
}

fn start_fetch_attempt(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    fctx: Local<'_, v8::Array>,
    attempt: i32,
) {
    // fctx: [0: slot, 1: script, 2: fullUrl, 3: pageOrigin, 4: inorder, 5: integrity, 6: crossoriginMode]
    let slot = idx_i32(scope, fctx, 0).unwrap_or(-1);
    let (Some(script), Some(url_v), Some(orig_v)) = (
        idx_obj(scope, fctx, 1),
        fctx.get_index(scope, 2),
        fctx.get_index(scope, 3),
    ) else {
        return;
    };
    let full_url = url_v.to_rust_string_lossy(scope);
    let inorder = idx_bool(scope, fctx, 4);
    let co_attr = idx_str_lossy(scope, fctx, 6).unwrap_or_default();
    let Some(ops) = sp_state(scope, global, slot)
        .and_then(|s| s.get_index(scope, 1))
        .and_then(as_obj)
    else {
        return;
    };
    if attempt == 0 {
        let _ = call_method(scope, ops, "op_dyn_script_fetch_begin", &[]);
    }
    let t0 = prop_obj(scope, global, "performance")
        .and_then(|p| call_method(scope, p, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let (mode_s, cred_s) = if co_attr == "use-credentials" {
        ("cors", "include")
    } else if co_attr == "anonymous" {
        ("cors", "same-origin")
    } else {
        ("no-cors", "include")
    };

    // W3C Preload §3: consume a matching `<link rel="preload" as="script">`
    // in-flight or resolved Promise on the initial attempt instead of opening
    // a duplicate wire fetch for the same URL + CORS/credentials pair.
    let preloaded_p = if attempt == 0 {
        priv_get_map(scope, global, b"diting#g:scriptPreloads").and_then(|map| {
            let key = format!("{full_url}\0{mode_s}\0{cred_s}");
            let kv = v8_str(scope, &key);
            let hit = map.get(scope, kv.into()).filter(|v| v.is_object());
            if hit.is_some() {
                let _ = map.delete(scope, kv.into());
            }
            hit
        })
    } else {
        None
    };

    let sw_p = if preloaded_p.is_none() {
        let script_el = idx_obj(scope, fctx, 1);
        let url_s = url_v.to_rust_string_lossy(scope);
        crate::webidl::worker::service_worker_fetch::sw_entry_for_element_or_incumbent(
            scope, global, script_el,
        )
        .and_then(|(sw_entry, cid)| {
            crate::webidl::worker::service_worker_fetch::try_dispatch_sw_for_op_fetch(
                scope, global, sw_entry, &url_s, "GET", mode_s, "script", false, false, &cid,
            )
        })
    } else {
        None
    };

    let op_p = if let Some(p) = preloaded_p.or(sw_p) {
        Ok(Some(p))
    } else {
        let m = v8_str(scope, "GET");
        let fallback_cs = idx_str(scope, fctx, 8).unwrap_or_default();
        let need_b64 = !fallback_cs.is_empty()
            && !fallback_cs.eq_ignore_ascii_case("utf-8")
            && !fallback_cs.eq_ignore_ascii_case("utf8");
        let h_obj = v8::Object::new(scope);
        let is_parser_script =
            idx_obj(scope, fctx, 1).is_some_and(|s| prop_bool(scope, s, "_ditingParserInserted"));
        set_prop_str(scope, h_obj, "__diting_preload_dest", "script");
        set_prop_str(
            scope,
            h_obj,
            "__diting_csp_kind",
            if is_parser_script {
                "script"
            } else {
                "script-dynamic"
            },
        );
        let nonce_h = idx_str(scope, fctx, 7).unwrap_or_default();
        if !nonce_h.is_empty() {
            set_prop_str(scope, h_obj, "__diting_csp_nonce", &nonce_h);
        }
        if need_b64 {
            set_prop_str(scope, h_obj, "__diting_require_b64", "1");
        }
        let b = v8_str(scope, "");
        let mode = v8_str(scope, mode_s);
        let cred = v8_str(scope, cred_s);
        let rp_tok = prop_str(scope, script, "referrerPolicy")
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let refp_s = format!("{rp_tok}\0about:client");
        let refp = v8_str(scope, &refp_s);

        v8::tc_scope!(let tc, scope);
        let res = call_method(
            tc,
            ops,
            "op_fetch_url",
            &[
                url_v,
                m.into(),
                h_obj.into(),
                b.into(),
                orig_v,
                mode.into(),
                cred.into(),
                refp.into(),
            ],
        );
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            Err(ex)
        } else {
            Ok(res)
        }
    };
    if attempt == 0 && crate::webidl::perf::perf_api::elem_is_blocking_render(scope, script) {
        set_prop_bool(scope, script, "_ditingScriptRB", true);
        crate::webidl::perf::perf_api::bump_render_blockers(scope, global, 1);
    }
    match op_p {
        Ok(Some(p_val)) if p_val.is_object() => {
            if let Some(p_obj) = as_obj(p_val) {
                let ok_ctx = v8::Array::new(scope, 4);
                let k1 = v8::Integer::new(scope, 1);
                let av = v8::Integer::new(scope, attempt);
                let tv = v8::Number::new(scope, t0);
                ok_ctx.set_index(scope, 0, k1.into());
                ok_ctx.set_index(scope, 1, fctx.into());
                ok_ctx.set_index(scope, 2, av.into());
                ok_ctx.set_index(scope, 3, tv.into());
                let on_ok = mk_fn(scope, cb_sp_async_step, "", 1, ok_ctx.into());

                let err_ctx = v8::Array::new(scope, 3);
                let k2 = v8::Integer::new(scope, 2);
                err_ctx.set_index(scope, 0, k2.into());
                err_ctx.set_index(scope, 1, fctx.into());
                err_ctx.set_index(scope, 2, av.into());
                let on_err = mk_fn(scope, cb_sp_async_step, "", 1, err_ctx.into());

                let _ = call_method(scope, p_obj, "then", &[on_ok.into(), on_err.into()]);
            }
        }
        Err(ex) => {
            if attempt == 0 && is_retryable_http_url(&full_url) {
                schedule_retry(scope, global, fctx);
            } else {
                let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
                release_script_rb(scope, global, script);
                let err_v = ex.unwrap_or_else(|| v8_str(scope, "fetch error").into());
                handle_script_error(scope, global, slot, script, &full_url, inorder, err_v);
            }
        }
        _ => {
            release_script_rb(scope, global, script);
            let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
        }
    }
}

fn schedule_retry(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    fctx: Local<'_, v8::Array>,
) {
    let cur = prop_i32(scope, global, "__dynScriptRetries").unwrap_or(0) + 1;
    set_prop_i32(scope, global, "__dynScriptRetries", cur);
    let rctx = v8::Array::new(scope, 2);
    let k3 = v8::Integer::new(scope, 3);
    rctx.set_index(scope, 0, k3.into());
    rctx.set_index(scope, 1, fctx.into());
    let cb = mk_fn(scope, cb_sp_async_step, "", 0, rctx.into());
    let delay = v8::Integer::new(scope, 75);
    let _ = call_global(scope, global, "setTimeout", &[cb.into(), delay.into()]);
}

webidl_cb!(fn cb_sp_async_step(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let kind = idx_i32(scope, ctx, 0).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    match kind {
        // 0: initial microtask start for external script (data:, blob:, http(s):, module)
        0 => {
            let fctx = idx_arr(scope, ctx, 1)?;
            let is_mod = idx_bool(scope, ctx, 2);
            let slot = idx_i32(scope, fctx, 0).unwrap_or(-1);
            let (Some(script), Some(url_v)) = (idx_obj(scope, fctx, 1), fctx.get_index(scope, 2))
            else {
                return None;
            };
            let full_url = url_v.to_rust_string_lossy(scope);
            let inorder = idx_bool(scope, fctx, 4);
            if is_mod {
                if inorder {
                    if let Some(st) = sp_state(scope, global, slot) {
                        if let (Some(ops), Some(pmod), Some(nid)) = (
                            idx_obj(scope, st, 1),
                            idx_map(scope, st, 3),
                            crate::dom_wrapper::dom_node_nid_opt(scope, script),
                        ) {
                            let z = v8::Integer::new(scope, 0);
                            let head_s =
                                call_method(scope, ops, "op_script_iorder_complete", &[z.into()])
                                    .filter(|v| v.boolean_value(scope))
                                    .map(|v| v.to_rust_string_lossy(scope))
                                    .unwrap_or_default();
                            if let (Ok(hn), Some(mn)) = (head_s.parse::<f64>(), nid.number_value(scope)) {
                                if hn != 0.0 && hn != mn {
                                    let _ = pmod.set(scope, nid, fctx.into());
                                    let _ = call_method(scope, ops, "op_dyn_script_fetch_begin", &[]);
                                    return None;
                                }
                            }
                        }
                    }
                }
                start_module_import(scope, global, fctx);
                return None;
            }
            if full_url.starts_with("data:")
                || full_url.starts_with("blob:")
                || full_url.starts_with("filesystem:")
            {
                if let Some(ops) = sp_state(scope, global, slot)
                    .and_then(|s| s.get_index(scope, 1))
                    .and_then(as_obj)
                {
                    let _ = call_method(scope, ops, "op_dyn_script_fetch_begin", &[]);
                }
                let snap_bytes: Local<v8::Value> = if full_url.starts_with("blob:")
                    || full_url.starts_with("filesystem:")
                {
                    let (co, cp) =
                        crate::webidl::worker::worker_core::context_partition_key(scope, global);
                    if let Some(entry) = crate::worker_bridge::blob_registry_get_for_context(
                        scope, &full_url, &co, &cp,
                    ) {
                        let ab = v8::ArrayBuffer::new(scope, entry.bytes.len());
                        if !entry.bytes.is_empty() {
                            let store = ab.get_backing_store();
                            for (i, &b) in entry.bytes.iter().enumerate() {
                                store[i].set(b);
                            }
                        }
                        v8::Uint8Array::new(scope, ab, 0, entry.bytes.len())
                            .map(Local::<v8::Value>::from)
                            .unwrap_or_else(|| v8::null(scope).into())
                    } else {
                        prop_obj(scope, global, "__blobObjs")
                            .and_then(|m| get_prop(scope, m, &full_url))
                            .and_then(as_obj)
                            .and_then(|b| get_prop(scope, b, "_bytes"))
                            .filter(|v| v.is_uint8_array())
                            .unwrap_or_else(|| v8::null(scope).into())
                    }
                } else {
                    v8::null(scope).into()
                };
                let tctx = v8::Array::new(scope, 3);
                tctx.set_index(scope, 0, v8::Integer::new(scope, 7).into());
                tctx.set_index(scope, 1, fctx.into());
                tctx.set_index(scope, 2, snap_bytes);
                let cb = mk_fn(scope, cb_sp_async_step, "", 0, tctx.into());
                let z = v8::Integer::new(scope, 0);
                let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
                return None;
            }
            start_fetch_attempt(scope, global, fctx, 0);
        }
        // 7: deferred task for data:/blob: classic external script
        7 => {
            let fctx = idx_arr(scope, ctx, 1)?;
            let slot = idx_i32(scope, fctx, 0).unwrap_or(-1);
            if let Some(ops) = sp_state(scope, global, slot)
                .and_then(|s| s.get_index(scope, 1))
                .and_then(as_obj)
            {
                let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
            }
            let (Some(script), Some(url_v)) = (idx_obj(scope, fctx, 1), fctx.get_index(scope, 2))
            else {
                return None;
            };
            let full_url = url_v.to_rust_string_lossy(scope);
            let inorder = idx_bool(scope, fctx, 4);
            let integrity = idx_str_lossy(scope, fctx, 5).unwrap_or_default();
            let nonce_s = idx_str(scope, fctx, 7).unwrap_or_default();
            if full_url.starts_with("data:") {
                match decode_data_text_url_rust(&full_url) {
                    Ok(body_s) => {
                        let bv = v8_str(scope, &body_s);
                        if !verify_script_sri(scope, global, slot, bv.into(), false, &integrity) {
                            let em = v8_str(scope, "Subresource Integrity check failed");
                            let err = v8::Exception::error(scope, em);
                            handle_script_error(
                                scope, global, slot, script, &full_url, inorder, err,
                            );
                            return None;
                        }
                        handle_script_body(
                            scope,
                            global,
                            slot,
                            script,
                            &full_url,
                            inorder,
                            bv.into(),
                            &nonce_s,
                            false,
                        );
                    }
                    Err(msg) => {
                        let em = v8_str(scope, msg);
                        let err = v8::Exception::type_error(scope, em);
                        handle_script_error(scope, global, slot, script, &full_url, inorder, err);
                    }
                }
                return None;
            }
            if full_url.starts_with("blob:") || full_url.starts_with("filesystem:") {
                let bytes_val = ctx
                    .get_index(scope, 2)
                    .filter(|v| v.is_uint8_array())
                    .or_else(|| {
                        prop_obj(scope, global, "__blobObjs")
                            .and_then(|m| get_prop(scope, m, &full_url))
                            .and_then(as_obj)
                            .and_then(|b| get_prop(scope, b, "_bytes"))
                            .filter(|v| v.is_uint8_array())
                    });
                let Some(bv) = bytes_val else {
                    let em = v8_str(scope, &format!("Failed to fetch script: {full_url}"));
                    let err = v8::Exception::type_error(scope, em);
                    handle_script_error(scope, global, slot, script, &full_url, inorder, err);
                    return None;
                };
                let body_v = prop_fn(scope, global, "TextDecoder")
                    .and_then(|td| td.new_instance(scope, &[]))
                    .and_then(|td| call_method(scope, td, "decode", &[bv]))
                    .unwrap_or_else(|| v8_str(scope, "").into());
                if !verify_script_sri(scope, global, slot, body_v, false, &integrity) {
                    let em = v8_str(scope, "Subresource Integrity check failed");
                    let err = v8::Exception::error(scope, em);
                    handle_script_error(scope, global, slot, script, &full_url, inorder, err);
                    return None;
                }
                handle_script_body(
                    scope, global, slot, script, &full_url, inorder, body_v, &nonce_s, false,
                );
            }
        }
        // 1: fetch resolved(raw)
        1 => {
            let fctx = idx_arr(scope, ctx, 1)?;
            let attempt = idx_i32(scope, ctx, 2).unwrap_or(0);
            let t0 = ctx
                .get_index(scope, 3)
                .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
            let slot = idx_i32(scope, fctx, 0).unwrap_or(-1);
            let (Some(script), Some(url_v)) = (idx_obj(scope, fctx, 1), fctx.get_index(scope, 2))
            else {
                return None;
            };
            let full_url = url_v.to_rust_string_lossy(scope);
            let inorder = idx_bool(scope, fctx, 4);
            let ops_opt = sp_state(scope, global, slot)
                .and_then(|s| s.get_index(scope, 1))
                .and_then(as_obj);
            let parsed_res = {
                v8::tc_scope!(let tc, scope);
                let p = crate::webidl::core::v8_util::as_obj_or_parse_json(tc, args.get(0));
                if tc.has_caught() {
                    let ex = tc.exception();
                    tc.reset();
                    Err(ex)
                } else {
                    Ok(p)
                }
            };
            let parsed = match parsed_res {
                Ok(Some(o)) => o,
                Err(ex) => {
                    if let Some(ops) = ops_opt {
                        let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
                    }
                    release_script_rb(scope, global, script);
                    let ev = ex.unwrap_or_else(|| v8_str(scope, "JSON parse error").into());
                    handle_script_error(scope, global, slot, script, &full_url, inorder, ev);
                    return None;
                }
                _ => {
                    if let Some(ops) = ops_opt {
                        let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
                    }
                    release_script_rb(scope, global, script);
                    return None;
                }
            };
            let is_rb = prop_bool(scope, script, "_ditingScriptRB")
                || crate::webidl::perf::perf_api::elem_is_blocking_render(scope, script);
            release_script_rb(scope, global, script);
            let init_s = v8_str(scope, "script");
            let opts = v8::Object::new(scope);
            set_prop_bool(scope, opts, "renderBlocking", is_rb);
            let _ = call_global(
                scope,
                global,
                "__recordFetchTiming",
                &[t0, url_v, init_s.into(), parsed.into(), opts.into()],
            );
            let status = prop_i32(scope, parsed, "status").unwrap_or(0);
            if !(200..=299).contains(&status) {
                let why = get_prop(scope, parsed, "error")
                    .filter(|v| v.boolean_value(scope))
                    .or_else(|| {
                        get_prop(scope, parsed, "corsError").filter(|v| v.boolean_value(scope))
                    })
                    .map(|v| v.to_rust_string_lossy(scope));
                let mut msg = match why {
                    Some(w) => format!("HTTP {status}: {w}"),
                    None => format!("HTTP {status}"),
                };
                let fin = get_prop(scope, parsed, "final_url")
                    .filter(|v| v.boolean_value(scope))
                    .or_else(|| get_prop(scope, parsed, "url").filter(|v| v.boolean_value(scope)))
                    .map(|v| v.to_rust_string_lossy(scope));
                if let Some(f) = fin {
                    if f != full_url {
                        msg.push_str(" -> ");
                        msg.push_str(&f);
                    }
                }
                let is_csp_blocked = msg.contains("Content-Security-Policy");
                if is_csp_blocked {
                    crate::webidl::security::csp_report::flush_csp_violations(scope, global);
                }
                let retryable = !is_csp_blocked
                    && is_retryable_http_url(&full_url)
                    && (status == 0 || (500..=599).contains(&status));
                if retryable && attempt == 0 {
                    schedule_retry(scope, global, fctx);
                    return None;
                }
                if let Some(ops) = ops_opt {
                    let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
                }
                let mv = v8_str(scope, &msg);
                let err = v8::Exception::error(scope, mv);
                handle_script_error(scope, global, slot, script, &full_url, inorder, err);
                return None;
            }
            if let Some(ops) = ops_opt {
                let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
            }
            // CSP3 post-redirect check: re-validate final URL after redirect.
            let final_url = get_prop(scope, parsed, "final_url")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| get_prop(scope, parsed, "url").filter(|v| v.boolean_value(scope)))
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|f| !f.is_empty());
            if let Some(ref fin) = final_url {
                if *fin != full_url {
                    let nonce_s = prop_str(scope, script, "nonce").unwrap_or_default();
                    let ok = crate::webidl::security::csp_report::check_element_csp(
                        scope,
                        global,
                        "script-dynamic:redirect",
                        fin,
                        &nonce_s,
                    );
                    if !ok {
                        let mv = v8_str(
                            scope,
                            "Blocked redirected script by Content-Security-Policy",
                        );
                        let err = v8::Exception::error(scope, mv);
                        handle_script_error(scope, global, slot, script, &full_url, inorder, err);
                        return None;
                    }
                }
            }
            let integrity = idx_str_lossy(scope, fctx, 5).unwrap_or_default();
            if !integrity.trim().is_empty() {
                let co_attr = idx_str_lossy(scope, fctx, 6).unwrap_or_default();
                let cors_tainted = prop_bool(scope, parsed, "corsTainted");
                if cors_tainted && co_attr.is_empty() {
                    let mv = v8_str(
                        scope,
                        "Subresource Integrity requires CORS ('crossorigin' attribute) for cross-origin scripts",
                    );
                    let err = v8::Exception::error(scope, mv);
                    handle_script_error(scope, global, slot, script, &full_url, inorder, err);
                    return None;
                }
                let (payload_v, is_b64) = if let Some(b64) = get_prop(scope, parsed, "bodyBase64")
                    .filter(|v| v.is_string() && v.boolean_value(scope))
                {
                    (b64, true)
                } else {
                    (
                        get_prop(scope, parsed, "body").unwrap_or_else(|| v8_str(scope, "").into()),
                        false,
                    )
                };
                if !verify_script_sri(scope, global, slot, payload_v, is_b64, &integrity) {
                    let mv = v8_str(scope, "Subresource Integrity check failed");
                    let err = v8::Exception::error(scope, mv);
                    handle_script_error(scope, global, slot, script, &full_url, inorder, err);
                    return None;
                }
            }
            // Fetch §4.1.10: unconditionally block `audio/*`, `video/*`, `image/*`,
            // and `text/csv` MIME essences for `script` destination even without `nosniff`.
            if let Some(ct_raw) = prop_obj(scope, parsed, "headers")
                .and_then(|hdrs| {
                    get_prop(scope, hdrs, "content-type")
                        .or_else(|| get_prop(scope, hdrs, "Content-Type"))
                })
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
            {
                let essence = ct_raw
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                if essence == "text/csv"
                    || essence.starts_with("audio/")
                    || essence.starts_with("video/")
                    || essence.starts_with("image/")
                {
                    let mv = v8_str(
                        scope,
                        &format!("Refused to execute script with MIME type '{essence}'"),
                    );
                    let err = v8::Exception::error(scope, mv);
                    handle_script_error(scope, global, slot, script, &full_url, inorder, err);
                    return None;
                }
            }
            let fallback_cs = idx_str(scope, fctx, 8).unwrap_or_default();
            let body = crate::webidl::iframe::iframe_scripts::decode_script_body_with_fallback_charset(
                scope,
                global,
                parsed,
                &fallback_cs,
            );
            let eff_url = final_url.as_deref().unwrap_or(&full_url);
            let nonce_s = idx_str(scope, fctx, 7).unwrap_or_default();
            let co_attr = idx_str_lossy(scope, fctx, 6).unwrap_or_default();
            let page_origin = idx_str_lossy(scope, fctx, 3).unwrap_or_default();
            let muted_errors = co_attr.is_empty()
                && !full_url.starts_with("data:")
                && !full_url.starts_with("blob:")
                && (prop_bool(scope, parsed, "corsTainted")
                    || (!page_origin.is_empty()
                        && (url::Url::parse(&full_url)
                            .ok()
                            .is_some_and(|u| u.origin().ascii_serialization() != page_origin)
                            || url::Url::parse(eff_url)
                                .ok()
                                .is_some_and(|u| u.origin().ascii_serialization() != page_origin))));
            let script_url = if muted_errors {
                full_url.split('#').next().unwrap_or(&full_url)
            } else {
                eff_url
            };
            handle_script_body(
                scope,
                global,
                slot,
                script,
                script_url,
                inorder,
                body,
                &nonce_s,
                muted_errors,
            );
        }
        // 2: fetch rejected(transport)
        2 => {
            let fctx = idx_arr(scope, ctx, 1)?;
            let attempt = idx_i32(scope, ctx, 2).unwrap_or(0);
            let slot = idx_i32(scope, fctx, 0).unwrap_or(-1);
            let (Some(script), Some(url_v)) = (idx_obj(scope, fctx, 1), fctx.get_index(scope, 2))
            else {
                if let Some(ops) = sp_state(scope, global, slot)
                    .and_then(|s| s.get_index(scope, 1))
                    .and_then(as_obj)
                {
                    let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
                }
                return None;
            };
            let full_url = url_v.to_rust_string_lossy(scope);
            if attempt == 0 && is_retryable_http_url(&full_url) {
                schedule_retry(scope, global, fctx);
                return None;
            }
            if let Some(ops) = sp_state(scope, global, slot)
                .and_then(|s| s.get_index(scope, 1))
                .and_then(as_obj)
            {
                let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
            }
            let inorder = idx_bool(scope, fctx, 4);
            let tr = args.get(0);
            let msg = as_obj(tr)
                .and_then(|o| get_prop(scope, o, "message"))
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| tr.to_rust_string_lossy(scope));
            let mv = v8_str(scope, &msg);
            let err = v8::Exception::error(scope, mv);
            handle_script_error(scope, global, slot, script, &full_url, inorder, err);
        }
        // 3: retry timer fired
        3 => {
            if let Some(fctx) = idx_arr(scope, ctx, 1) {
                start_fetch_attempt(scope, global, fctx, 1);
            }
        }
        // 4: external module import resolved
        4 => {
            if let Some(fctx) = idx_arr(scope, ctx, 1) {
                let inorder = idx_bool(scope, fctx, 4);
                if let Some(script) = idx_obj(scope, fctx, 1) {
                    release_script_rb(scope, global, script);
                    if inorder {
                        let slot = idx_i32(scope, fctx, 0).unwrap_or(-1);
                        if let Some(map) = sp_state(scope, global, slot)
                            .and_then(|s| s.get_index(scope, 0))
                            .and_then(as_map)
                        {
                            if let Some(nid) = crate::dom_wrapper::dom_node_nid_opt(scope, script) {
                                let entry = v8::Object::new(scope);
                                set_prop_bool(scope, entry, "module", true);
                                let _ = map.set(scope, nid, entry.into());
                                drain_iorder(scope, global, slot, nid);
                            }
                        }
                    } else if !crate::webidl::iframe::iframe_scripts::is_script_moved_from_prep_doc(
                        scope, global, script, None,
                    ) {
                        dispatch_simple_event(scope, global, script, "load");
                    }
                }
            }
        }
        // 5: external module import rejected
        5 => {
            if let Some(fctx) = idx_arr(scope, ctx, 1) {
                let slot = idx_i32(scope, fctx, 0).unwrap_or(-1);
                let (Some(script), Some(url_v)) =
                    (idx_obj(scope, fctx, 1), fctx.get_index(scope, 2))
                else {
                    return None;
                };
                release_script_rb(scope, global, script);
                let full_url = url_v.to_rust_string_lossy(scope);
                let inorder = idx_bool(scope, fctx, 4);
                let err = args.get(0);
                if !crate::webidl::iframe::iframe_scripts::is_dynamic_module_fetch_error(scope, err) {
                    let _ =
                        crate::webidl::core::v8_util::priv_call(scope, global, b"diting#g:reportUncaughtError", &[err, url_v]);
                    if inorder {
                        if let Some(map) = sp_state(scope, global, slot)
                            .and_then(|s| s.get_index(scope, 0))
                            .and_then(as_map)
                        {
                            if let Some(nid) = crate::dom_wrapper::dom_node_nid_opt(scope, script) {
                                let entry = v8::Object::new(scope);
                                set_prop_bool(scope, entry, "module", true);
                                let _ = map.set(scope, nid, entry.into());
                                drain_iorder(scope, global, slot, nid);
                            }
                        }
                    } else if !crate::webidl::iframe::iframe_scripts::is_script_moved_from_prep_doc(
                        scope, global, script, None,
                    ) {
                        dispatch_simple_event(scope, global, script, "load");
                    }
                    return None;
                }
                handle_script_error(scope, global, slot, script, &full_url, inorder, err);
            }
        }
        // 6: inline module import rejected
        6 => {
            let script_opt = idx_obj(scope, ctx, 1);
            if script_opt.is_some_and(|s| {
                crate::webidl::iframe::iframe_scripts::is_script_moved_from_prep_doc(scope, global, s, None)
            }) {
                return None;
            }
            let err = args.get(0);
            if crate::webidl::iframe::iframe_scripts::is_dynamic_module_fetch_error(scope, err) {
                if let Some(s) = script_opt {
                    dispatch_simple_event(scope, global, s, "error");
                    return None;
                }
            }
            let _ = crate::webidl::core::v8_util::priv_call(scope, global, b"diting#g:reportUncaughtError", &[err]);
        }
        _ => {}
    }
});

webidl_cb!(fn cb_prepare_inserted_script(scope, args) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let script = as_obj(args.get(0))?;
    let no_csp_fast = args.length() >= 2 && args.get(1).is_true();
    if prop_bool(scope, script, "_ditingIframeScriptStarted")
        || prop_bool(scope, script, "_ditingMovedDoc")
        || prop_bool(scope, script, "_ditingWriteScriptPending")
        || !prop_bool(scope, script, "isConnected")
    {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    if crate::webidl::iframe::iframe_scripts::is_script_moved_from_prep_doc(scope, global, script, None) {
        return None;
    }
    let st = sp_state(scope, global, slot)?;
    let ops = idx_obj(scope, st, 1)?;
    let nid = crate::dom_wrapper::dom_node_nid_val(scope, script);
    if prop_bool(scope, script, "_ditingScriptStarted") {
        return None;
    }
    crate::webidl::dom::domhit_prep::maybe_hide_inserted_nonce(scope, script);
    let (is_svg_script, attr_src_opt) =
        crate::webidl::iframe::iframe_scripts::script_src_or_svg_href(scope, script);
    let child_text = if attr_src_opt.is_none() {
        let ct = crate::webidl::iframe::iframe_scripts::script_child_text_content(scope, script);
        if ct.is_empty() {
            return None;
        }
        Some(ct)
    } else {
        None
    };
    if let Some(ref raw_s) = attr_src_opt {
        if raw_s.is_empty() {
            if !prop_bool(scope, script, "_ditingScriptStarted")
                && crate::webidl::iframe::iframe_scripts::is_script_type_executable(scope, script)
            {
                set_prop_bool(scope, script, "_ditingScriptStarted", true);
                if let Some(nid_i) = nid.int32_value(scope) {
                    let _ = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
                        c.mark_script_started(dom, nid_i)
                    });
                }
                let cb = mk_fn(scope, cb_sp_microtask_err, "", 0, script.into());
                let z = v8::Integer::new(scope, 0);
                let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
            }
            return None;
        }
    }
    let prep = call_method(scope, ops, "op_script_prepare", &[nid])
        .and_then(|v| crate::webidl::core::v8_util::as_obj_or_parse_json(scope, v))?;
    let kind = get_prop(scope, prep, "kind")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "inert".to_string());
    let svg_ext_href = if is_svg_script && attr_src_opt.is_some() {
        if kind == "claimed"
            || prop_bool(scope, script, "_ditingScriptStarted")
            || !crate::webidl::iframe::iframe_scripts::is_script_type_executable(scope, script)
        {
            return None;
        }
        if let Some(nid_i) = nid.int32_value(scope) {
            let _ = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
                c.mark_script_started(dom, nid_i)
            });
        }
        attr_src_opt.clone()
    } else {
        if matches!(kind.as_str(), "inert" | "empty" | "claimed") {
            if kind == "empty"
                && crate::webidl::iframe::iframe_scripts::is_script_type_executable(scope, script)
                && !crate::webidl::iframe::iframe_scripts::script_child_text_content(scope, script).is_empty()
            {
                set_prop_bool(scope, script, "_ditingScriptStarted", true);
                if let Some(nid_i) = nid.int32_value(scope) {
                    let _ = crate::dom_core::with_dom_core_and_tree(scope, |c, dom| {
                        c.mark_script_started(dom, nid_i)
                    });
                }
            }
            return None;
        }
        None
    };
    set_prop_bool(scope, script, "_ditingScriptStarted", true);
    crate::webidl::iframe::iframe_scripts::stamp_script_prep_doc(scope, global, script, None);
    if kind == "importmap" {
        let has_src = prop_bool(scope, prep, "src");
        let err_s = if has_src {
            "External import maps are not supported".to_string()
        } else {
            let base = get_prop(scope, script, "baseURI")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| {
                    prop_obj(scope, global, "location")
                        .and_then(|l| get_prop(scope, l, "href"))
                        .filter(|v| v.boolean_value(scope))
                })
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "about:blank".to_string());
            let code_v = get_prop(scope, prep, "code")
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "").into());
            let base_v = v8_str(scope, &base);
            v8::tc_scope!(let tc, scope);
            let res = call_method(tc, ops, "op_add_import_map", &[code_v, base_v.into()]);
            if tc.has_caught() {
                let ex = tc.exception();
                tc.reset();
                ex.and_then(|e| {
                    as_obj(e)
                        .and_then(|o| get_prop(tc, o, "message"))
                        .filter(|v| v.boolean_value(tc))
                        .map(|v| v.to_rust_string_lossy(tc))
                        .or_else(|| Some(e.to_rust_string_lossy(tc)))
                })
                .unwrap_or_default()
            } else {
                res.filter(|v| v.boolean_value(tc))
                    .map(|v| v.to_rust_string_lossy(tc))
                    .unwrap_or_default()
            }
        };
        if !err_s.is_empty() {
            if let Some(cons) = prop_obj(scope, global, "console") {
                let lbl = v8_str(scope, "Import map error:");
                let em = v8_str(scope, &err_s);
                let _ = call_method(scope, cons, "error", &[lbl.into(), em.into()]);
            }
            let cb = mk_fn(scope, cb_sp_microtask_err, "", 0, script.into());
            let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
        }
        return None;
    }

    let is_module = kind.starts_with("module");
    // HTML5 §2.6.9 / CSP3 §6.6.1.1: read the element's `[[CryptographicNonce]]`
    // IDL slot (`el.nonce`) first, falling back to the DOM `nonce` attribute
    // (`prep.nonce`). Without this, scripts setting `a.nonce = "..."` (e.g.
    // Cloudflare Turnstile, Webpack `__webpack_nonce__`, Next.js) pass an empty
    // nonce to CSP and get silently blocked.
    let nonce_s = prop_str(scope, script, "nonce")
        .filter(|s| !s.is_empty())
        .or_else(|| prop_str(scope, prep, "nonce"))
        .unwrap_or_default();
    let integrity_s = prop_str(scope, prep, "integrity").unwrap_or_default();
    let src = svg_ext_href.or_else(|| {
        get_prop(scope, prep, "src")
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
    });
    if let Some(src_s) = src {
        let is_parser_ins = prop_bool(scope, script, "_ditingParserInserted");
        let k_defer = v8_str(scope, "defer");
        let k_async = v8_str(scope, "async");
        let has_defer = call_method(scope, script, "hasAttribute", &[k_defer.into()])
            .is_some_and(|v| v.boolean_value(scope));
        let has_async = call_method(scope, script, "hasAttribute", &[k_async.into()])
            .is_some_and(|v| v.boolean_value(scope));
        let doc_loading = prop_obj(scope, global, "document")
            .and_then(|d| prop_str(scope, d, "readyState"))
            .is_some_and(|rs| rs == "loading");
        let is_written_defer =
            is_parser_ins && !is_module && has_defer && !has_async && doc_loading;
        let is_write_blocking = is_parser_ins && !is_module && !has_defer && !has_async;
        let inorder = prop_bool(scope, prep, "inorder") && !is_written_defer;
        if is_written_defer {
            set_prop_bool(scope, script, "_ditingWrittenDefer", true);
            let q = match crate::webidl::core::v8_util::priv_get_arr(
                scope,
                global,
                b"diting#g:writtenDeferQueue",
            ) {
                Some(a) => a,
                None => {
                    let a = v8::Array::new(scope, 0);
                    crate::webidl::core::v8_util::priv_set(
                        scope,
                        global,
                        b"diting#g:writtenDeferQueue",
                        a.into(),
                    );
                    a
                }
            };
            let entry = v8::Object::new(scope);
            set_prop(scope, entry, "script", script.into());
            set_prop(scope, entry, "nid", nid);
            set_prop_bool(scope, entry, "ready", false);
            set_prop_bool(scope, entry, "failed", false);
            let idx = q.length();
            q.set_index(scope, idx, entry.into());
        }
        let base_href = doc_base_url_for_script(scope, global, Some(script));
        let Some(full_url) =
            crate::webidl::iframe::iframe_scripts::script_resolve_url_safe(scope, global, &base_href, &src_s)
        else {
            if store_written_defer_result(scope, global, script, None, &src_s, &nonce_s, false, true)
            {
                return None;
            }
            if inorder {
                let em = v8_str(scope, "Invalid script URL");
                let err = v8::Exception::type_error(scope, em);
                handle_script_error(scope, global, slot, script, &src_s, true, err);
            } else {
                let cb = mk_fn(scope, cb_sp_microtask_err, "", 0, script.into());
                let z = v8::Integer::new(scope, 0);
                let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
            }
            return None;
        };
        // CSP3 `script-src-elem` / `script-src` / `default-src` check:
        // `document.write()`-emitted `<script>` elements are parser-inserted (`"script"`),
        // whereas DOM-inserted `<script>` elements are non-parser-inserted (`"script-dynamic"`).
        if !no_csp_fast && crate::webidl::security::csp_report::doc_has_csp_fast(scope, ops) {
            let csp_kind = if prop_bool(scope, script, "_ditingParserInserted") {
                "script"
            } else {
                "script-dynamic"
            };
            let kv = v8_str(scope, csp_kind);
            let uv_csp = v8_str(scope, &full_url);
            let nv_csp = v8_str(scope, &nonce_s);
            let csp_ok = call_method(
                scope,
                ops,
                "op_csp_allows_url",
                &[kv.into(), uv_csp.into(), nv_csp.into()],
            )
            .is_none_or(|v| v.boolean_value(scope));
            crate::webidl::security::csp_report::flush_csp_violations(scope, global);
            if !csp_ok {
                if store_written_defer_result(
                    scope, global, script, None, &full_url, &nonce_s, false, true,
                ) {
                    return None;
                }
                if inorder {
                    let em = v8_str(scope, "Blocked by Content-Security-Policy");
                    let err = v8::Exception::error(scope, em);
                    handle_script_error(scope, global, slot, script, &full_url, true, err);
                } else {
                    let cb = mk_fn(scope, cb_sp_microtask_err, "", 0, script.into());
                    let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
                }
                return None;
            }
        }
        let page_origin = {
            v8::tc_scope!(let tc, scope);
            let loc_href = prop_obj(tc, global, "location")
                .and_then(|l| get_prop(tc, l, "href"))
                .filter(|v| v.boolean_value(tc))
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_else(|| "about:blank".to_string());
            prop_fn(tc, global, "URL")
                .and_then(|u| {
                    let bv = v8_str(tc, &loc_href);
                    u.new_instance(tc, &[bv.into()])
                })
                .and_then(|u| get_prop(tc, u, "origin"))
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_default()
        };
        let co_mode = {
            let co_k = v8_str(scope, "crossorigin");
            let has_co = call_method(scope, script, "hasAttribute", &[co_k.into()])
                .is_some_and(|v| v.boolean_value(scope));
            if !has_co {
                String::new()
            } else {
                let raw_co = call_method(scope, script, "getAttribute", &[co_k.into()])
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope).trim().to_ascii_lowercase())
                    .unwrap_or_default();
                if raw_co == "use-credentials" {
                    "use-credentials".to_string()
                } else {
                    "anonymous".to_string()
                }
            }
        };
        let script_cs =
            crate::webidl::iframe::iframe_scripts::capture_script_fallback_charset(scope, global, script);
        let fctx = v8::Array::new(scope, 9);
        let sv = v8::Integer::new(scope, slot);
        let uv = v8_str(scope, &full_url);
        let ov = v8_str(scope, &page_origin);
        let iob = v8::Boolean::new(scope, inorder);
        let int_v = v8_str(scope, &integrity_s);
        let co_v = v8_str(scope, &co_mode);
        let nv_ctx = v8_str(scope, &nonce_s);
        let cs_v = v8_str(scope, &script_cs);
        fctx.set_index(scope, 0, sv.into());
        fctx.set_index(scope, 1, script.into());
        fctx.set_index(scope, 2, uv.into());
        fctx.set_index(scope, 3, ov.into());
        fctx.set_index(scope, 4, iob.into());
        fctx.set_index(scope, 5, int_v.into());
        fctx.set_index(scope, 6, co_v.into());
        fctx.set_index(scope, 7, nv_ctx.into());
        fctx.set_index(scope, 8, cs_v.into());

        // Match `(async () => { ... })()` semantics: synchronous entry up to first await!
        // For module: invoke dynamic import immediately; for data:/blob: run synchronously;
        // for http(s): call op_dyn_script_fetch_begin + op_fetch_url immediately.
        let sctx = v8::Array::new(scope, 3);
        let k0 = v8::Integer::new(scope, 0);
        let mb = v8::Boolean::new(scope, is_module);
        sctx.set_index(scope, 0, k0.into());
        sctx.set_index(scope, 1, fctx.into());
        sctx.set_index(scope, 2, mb.into());
        let run_fn = mk_fn(scope, cb_sp_async_step, "", 0, sctx.into());
        if is_write_blocking {
            if let Some(nid_i) = nid.int32_value(scope).filter(|&n| n > 0) {
                crate::webidl::core::v8_util::priv_set_i32(
                    scope,
                    global,
                    b"diting#g:writeBlockingScript",
                    nid_i,
                );
            }
        }
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = run_fn.call(scope, undef, &[]);
    } else if let Some(raw_code) = child_text.filter(|s| !s.is_empty()) {
        let code_v: Local<v8::Value> = v8_str(scope, &raw_code).into();
        let code_v = if no_csp_fast {
            code_v
        } else {
            let code_v = crate::webidl::security::trusted_types::check_script_text_on_prepare(
                scope, global, script, code_v,
            )?;
            let kv = v8_str(scope, "script");
            let nv_csp = v8_str(scope, &nonce_s);
            let inline_ok = call_method(
                scope,
                ops,
                "op_csp_allows_inline",
                &[kv.into(), nv_csp.into(), code_v],
            )
            .is_none_or(|v| v.boolean_value(scope));
            crate::webidl::security::csp_report::flush_csp_violations(scope, global);
            if !inline_ok {
                return None;
            }
            code_v
        };
        if is_module {
            let code_s = code_v.to_rust_string_lossy(scope);
            let b64 = encode_base64(code_s.as_bytes());
            let data_url = format!("data:text/javascript;base64,{b64}");
            let du = v8_str(scope, &data_url);
            let doc_base = doc_base_url_for_script(scope, global, Some(script));
            push_script_ctx(scope, ops, &doc_base, &nonce_s, Some(&data_url));
            if let Some(imp) = idx_fn(scope, st, 2) {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                if let Some(p) = imp.call(scope, undef, &[du.into()]).and_then(as_obj) {
                    let ec = v8::Array::new(scope, 2);
                    let k6 = v8::Integer::new(scope, 6);
                    ec.set_index(scope, 0, k6.into());
                    ec.set_index(scope, 1, script.into());
                    let on_er = mk_fn(scope, cb_sp_async_step, "", 1, ec.into());
                    let _ = call_method(scope, p, "catch", &[on_er.into()]);
                }
            }
            pop_script_ctx(scope, ops);
        } else {
            global_eval_code(scope, global, ops, nid, code_v, None, &nonce_s, false);
        }
    }
});

pub fn install_script_prep(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let state = v8::Array::new(scope, 4);
    let iorder = v8::Map::new(scope);
    state.set_index(scope, 0, iorder.into());
    let pmod = v8::Map::new(scope);
    state.set_index(scope, 3, pmod.into());
    if let Some(ops) = get_prop(scope, global, "_OPS") {
        state.set_index(scope, 1, ops);
    }
    if let Some(fn_ctor) = prop_fn(scope, global, "Function") {
        let p = v8_str(scope, "u");
        let b = v8_str(scope, "return import(u);");
        if let Some(imp) = diting_runtime::vm::with_internal_codegen_allowed(scope, |s| {
            fn_ctor.new_instance(s, &[p.into(), b.into()])
        }) {
            state.set_index(scope, 2, imp.into());
        }
    }
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    let f_dec = mk_fn(
        scope,
        cb_decode_data_script_url,
        "_decodeDataScriptUrl",
        1,
        slot_v,
    );
    let f_prep = mk_fn(
        scope,
        cb_prepare_inserted_script,
        "__prepareInsertedScript",
        1,
        slot_v,
    );
    install_hidden_val(scope, global, "_decodeDataScriptUrl", f_dec.into());
    install_hidden_val(scope, global, "__prepareInsertedScript", f_prep.into());
}
