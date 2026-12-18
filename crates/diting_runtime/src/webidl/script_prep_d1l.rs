//! Phase D1l: Native dynamic `<script>` preparation (`__prepareInsertedScript`,
//! `_decodeDataScriptUrl`, in-order execution queue drain, import maps,
//! retryable fetch, data:/blob: decoding, dynamic `import()`).
//!
//! Replaces: `script_prep.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::mk_fn;
use super::fetch_helpers_d1j::encode_base64;
use super::finalize_window::RawCb;
use super::tail_dom_canvas::alloc_patch_slot;

pub(crate) fn script_prep_d1l_external_refs() -> [RawCb; 4] {
    [
        cb_decode_data_script_url,
        cb_prepare_inserted_script,
        cb_sp_microtask_err,
        cb_sp_async_step,
    ]
}

// Shared state slot layout (Array len 3):
// 0: iorderBodies Map (nid -> { body, failed, url })
// 1: _OPS Object (Deno.core.ops captured at install time)
// 2: dynImport Function (`new Function('u', 'return import(u)')`)

use super::v8_util::read_slot_arr as sp_state;

pub use super::iframe_scripts_d1l::{decode_data_text_url_rust, decode_data_url_bytes_rust};

unsafe extern "C" fn cb_decode_data_script_url(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let url = args
        .get(0)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    match decode_data_text_url_rust(&url) {
        Ok(text) => rv.set(v8_str(scope, &text).into()),
        Err(msg) => throw_type_error(scope, msg),
    }
}

fn push_script_ctx(
    scope: &mut v8::PinScope<'_, '_>,
    ops: Local<'_, v8::Object>,
    base_url: &str,
    nonce: &str,
    referrer: Option<&str>,
) {
    let op_push = v8_str(scope, "script_ctx_push");
    let bv = v8_str(scope, base_url);
    let nv = v8_str(scope, nonce);
    let _ = call_method(
        scope,
        ops,
        "op_dom",
        &[op_push.into(), bv.into(), nv.into()],
    );
    if let Some(rf) = referrer.filter(|r| !r.is_empty()) {
        let op_reg = v8_str(scope, "script_ctx_reg");
        let rv = v8_str(scope, rf);
        let payload = format!("{base_url}\x00{nonce}");
        let pv = v8_str(scope, &payload);
        let _ = call_method(scope, ops, "op_dom", &[op_reg.into(), rv.into(), pv.into()]);
    }
}

fn pop_script_ctx(scope: &mut v8::PinScope<'_, '_>, ops: Local<'_, v8::Object>) {
    let op_pop = v8_str(scope, "script_ctx_pop");
    let em = v8_str(scope, "");
    let _ = call_method(scope, ops, "op_dom", &[op_pop.into(), em.into(), em.into()]);
}

fn doc_base_url_for_script(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    script: Option<Local<'_, v8::Object>>,
) -> String {
    script
        .and_then(|s| get_prop(scope, s, "baseURI"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            get_prop(scope, global, "document")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(scope, d, "baseURI"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
        })
        .or_else(|| {
            get_prop(scope, global, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "about:blank".to_string())
}

#[allow(clippy::too_many_arguments)]
fn global_eval_code(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ops: Local<'_, v8::Object>,
    nid: Local<'_, v8::Value>,
    code: Local<'_, v8::Value>,
    url: Option<Local<'_, v8::Value>>,
    nonce: &str,
) {
    let prev = call_method(scope, ops, "op_current_script_swap", &[nid])
        .unwrap_or_else(|| v8::undefined(scope).into());
    let url_s = url
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty());
    let base_s = url_s
        .clone()
        .unwrap_or_else(|| doc_base_url_for_script(scope, global, None));
    let origin_name = url_s.as_deref().unwrap_or(&base_s).to_string();
    push_script_ctx(scope, ops, &base_s, nonce, Some(&origin_name));
    let caught = {
        v8::tc_scope!(let tc, scope);
        if let Some(code_str) = code.to_string(tc) {
            let name_v = v8_str(tc, &origin_name);
            let origin = v8::ScriptOrigin::new(
                tc,
                name_v.into(),
                0,
                0,
                false,
                -1,
                None,
                false,
                false,
                false,
                None,
            );
            if let Some(compiled) =
                crate::vm::code_cache::compile_classic_v8_str_cached(tc, code_str, Some(&origin))
            {
                let _ = compiled.run(tc);
            }
        }
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            ex
        } else {
            None
        }
    };
    pop_script_ctx(scope, ops);
    if let Some(e) = caught {
        if let Some(u) = url {
            let _ = call_global(scope, global, "__diting_reportUncaughtError", &[e, u]);
        } else {
            let _ = call_global(scope, global, "__diting_reportUncaughtError", &[e]);
        }
    }
    let _ = call_method(scope, ops, "op_current_script_swap", &[prev]);
}

fn dispatch_simple_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ev_type: &str,
) {
    v8::tc_scope!(let tc, scope);
    if let Some(ec) =
        get_prop(tc, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ty = v8_str(tc, ev_type);
        if let Some(ev) = ec.new_instance(tc, &[ty.into()]) {
            let _ = call_global(tc, global, "__diting_markTrusted", &[ev.into()]);
            let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
        }
    }
}

fn drain_iorder(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    nid: Local<'_, v8::Value>,
) {
    let Some(st) = sp_state(scope, global, slot) else {
        return;
    };
    let (Some(map), Some(ops)) = (
        st.get_index(scope, 0)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
        st.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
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
        let entry = map
            .get(scope, enid_v)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let _ = map.delete(scope, enid_v);
        let Some(entry) = entry else {
            continue;
        };
        let el = if get_prop(scope, global, "_wrapEl").is_some_and(|v| v.is_function()) {
            call_global(scope, global, "_wrapEl", &[enid_v])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        } else {
            None
        };
        if el.is_some_and(|e| {
            super::iframe_scripts_d1l::is_script_moved_from_prep_doc(scope, global, e, None)
        }) {
            continue;
        }
        let body = get_prop(scope, entry, "body").filter(|v| !v.is_null_or_undefined());
        let failed = get_prop(scope, entry, "failed").is_some_and(|v| v.boolean_value(scope));
        let is_mod = get_prop(scope, entry, "module").is_some_and(|v| v.boolean_value(scope));
        let nonce_s = get_prop(scope, entry, "nonce")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if !failed && (body.is_some() || is_mod) {
            if let (Some(b), false) = (body, is_mod) {
                let url = get_prop(scope, entry, "url");
                global_eval_code(scope, global, ops, enid_v, b, url, &nonce_s);
            }
            if let Some(e) = el {
                dispatch_simple_event(scope, global, e, "load");
            }
        } else if let Some(e) = el {
            dispatch_simple_event(scope, global, e, "error");
        }
    }
}

unsafe extern "C" fn cb_sp_microtask_err(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(script) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if super::iframe_scripts_d1l::is_script_moved_from_prep_doc(scope, global, script, None) {
        return;
    }
    dispatch_simple_event(scope, global, script, "error");
}

fn handle_script_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    script: Local<'_, v8::Object>,
    full_url: &str,
    inorder: bool,
    err: Local<'_, v8::Value>,
) {
    let msg = Local::<v8::Object>::try_from(err)
        .ok()
        .and_then(|o| get_prop(scope, o, "message"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let Some(cons) =
        get_prop(scope, global, "console").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let label = v8_str(scope, &format!("Dynamic script fetch error ({full_url}):"));
        let _ = call_method(scope, cons, "error", &[label.into(), msg]);
    }
    if inorder {
        if let Some(map) = sp_state(scope, global, slot)
            .and_then(|s| s.get_index(scope, 0))
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            if let Some(nid) = get_prop(scope, script, "_nid") {
                let entry = v8::Object::new(scope);
                let tv = v8::Boolean::new(scope, true);
                let uv = v8_str(scope, full_url);
                set_prop(scope, entry, "failed", tv.into());
                set_prop(scope, entry, "url", uv.into());
                let _ = map.set(scope, nid, entry.into());
                drain_iorder(scope, global, slot, nid);
            }
        }
    } else if !super::iframe_scripts_d1l::is_script_moved_from_prep_doc(scope, global, script, None)
    {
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
) {
    let Some(st) = sp_state(scope, global, slot) else {
        return;
    };
    let (Some(map), Some(ops)) = (
        st.get_index(scope, 0)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
        st.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let nid = get_prop(scope, script, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
    let uv = v8_str(scope, full_url);
    if inorder {
        let entry = v8::Object::new(scope);
        let nv = v8_str(scope, nonce);
        set_prop(scope, entry, "body", body);
        set_prop(scope, entry, "url", uv.into());
        set_prop(scope, entry, "nonce", nv.into());
        let _ = map.set(scope, nid, entry.into());
        drain_iorder(scope, global, slot, nid);
    } else {
        if super::iframe_scripts_d1l::is_script_moved_from_prep_doc(scope, global, script, None) {
            return;
        }
        if body.boolean_value(scope) {
            global_eval_code(scope, global, ops, nid, body, Some(uv.into()), nonce);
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
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
    let slot = fctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let (Some(script), Some(url_v), Some(orig_v)) = (
        fctx.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        fctx.get_index(scope, 2),
        fctx.get_index(scope, 3),
    ) else {
        return;
    };
    let full_url = url_v.to_rust_string_lossy(scope);
    let inorder = fctx
        .get_index(scope, 4)
        .is_some_and(|v| v.boolean_value(scope));
    let co_attr = fctx
        .get_index(scope, 6)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let Some(ops) = sp_state(scope, global, slot)
        .and_then(|s| s.get_index(scope, 1))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let _ = call_method(scope, ops, "op_dyn_script_fetch_begin", &[]);
    let t0 = get_prop(scope, global, "performance")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
        get_prop(scope, global, "__diting_scriptPreloads")
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
            .and_then(|map| {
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

    let op_p = if let Some(p) = preloaded_p {
        Ok(Some(p))
    } else {
        let m = v8_str(scope, "GET");
        let h = v8_str(scope, r#"{"__diting_preload_dest":"script"}"#);
        let b = v8_str(scope, "");
        let mode = v8_str(scope, mode_s);
        let cred = v8_str(scope, cred_s);
        let refp = v8_str(scope, "\0about:client");

        v8::tc_scope!(let tc, scope);
        let res = call_method(
            tc,
            ops,
            "op_fetch_url",
            &[
                url_v,
                m.into(),
                h.into(),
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
    match op_p {
        Ok(Some(p_val)) if p_val.is_object() => {
            if let Ok(p_obj) = Local::<v8::Object>::try_from(p_val) {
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
            let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
            if attempt == 0 {
                schedule_retry(scope, global, fctx);
            } else {
                let err_v = ex.unwrap_or_else(|| v8_str(scope, "fetch error").into());
                handle_script_error(scope, global, slot, script, &full_url, inorder, err_v);
            }
        }
        _ => {
            let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
        }
    }
}

fn schedule_retry(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    fctx: Local<'_, v8::Array>,
) {
    let cur = get_prop(scope, global, "__dynScriptRetries")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        + 1;
    let cv = v8::Integer::new(scope, cur);
    set_prop(scope, global, "__dynScriptRetries", cv.into());
    let rctx = v8::Array::new(scope, 2);
    let k3 = v8::Integer::new(scope, 3);
    rctx.set_index(scope, 0, k3.into());
    rctx.set_index(scope, 1, fctx.into());
    let cb = mk_fn(scope, cb_sp_async_step, "", 0, rctx.into());
    let delay = v8::Integer::new(scope, 75);
    let _ = call_global(scope, global, "setTimeout", &[cb.into(), delay.into()]);
}

unsafe extern "C" fn cb_sp_async_step(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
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
        // 0: initial microtask start for external script (data:, blob:, http(s):, module)
        0 => {
            let Some(fctx) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let is_mod = ctx
                .get_index(scope, 2)
                .is_some_and(|v| v.boolean_value(scope));
            let slot = fctx
                .get_index(scope, 0)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            let (Some(script), Some(url_v)) = (
                fctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                fctx.get_index(scope, 2),
            ) else {
                return;
            };
            let full_url = url_v.to_rust_string_lossy(scope);
            let inorder = fctx
                .get_index(scope, 4)
                .is_some_and(|v| v.boolean_value(scope));
            let nonce_s = fctx
                .get_index(scope, 7)
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if is_mod {
                if super::iframe_scripts_d1l::is_script_moved_from_prep_doc(
                    scope, global, script, None,
                ) {
                    if inorder {
                        if let Some(nid) = get_prop(scope, script, "_nid") {
                            drain_iorder(scope, global, slot, nid);
                        }
                    }
                    return;
                }
                if let Some(st) = sp_state(scope, global, slot) {
                    let ops = st
                        .get_index(scope, 1)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    if let Some(imp) = st
                        .get_index(scope, 2)
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        if let Some(ops_o) = ops {
                            push_script_ctx(scope, ops_o, &full_url, &nonce_s, Some(&full_url));
                        }
                        let undef: Local<v8::Value> = v8::undefined(scope).into();
                        let imp_res = imp
                            .call(scope, undef, &[url_v])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                        if let Some(ops_o) = ops {
                            pop_script_ctx(scope, ops_o);
                        }
                        if let Some(p) = imp_res {
                            let okc = v8::Array::new(scope, 2);
                            let k4 = v8::Integer::new(scope, 4);
                            okc.set_index(scope, 0, k4.into());
                            okc.set_index(scope, 1, fctx.into());
                            let on_ok = mk_fn(scope, cb_sp_async_step, "", 0, okc.into());

                            let erc = v8::Array::new(scope, 2);
                            let k5 = v8::Integer::new(scope, 5);
                            erc.set_index(scope, 0, k5.into());
                            erc.set_index(scope, 1, fctx.into());
                            let on_er = mk_fn(scope, cb_sp_async_step, "", 1, erc.into());
                            let _ = call_method(scope, p, "then", &[on_ok.into(), on_er.into()]);
                        }
                    }
                }
                return;
            }
            if full_url.starts_with("data:") || full_url.starts_with("blob:") {
                if let Some(ops) = sp_state(scope, global, slot)
                    .and_then(|s| s.get_index(scope, 1))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let _ = call_method(scope, ops, "op_dyn_script_fetch_begin", &[]);
                }
                let tctx = v8::Array::new(scope, 2);
                tctx.set_index(scope, 0, v8::Integer::new(scope, 7).into());
                tctx.set_index(scope, 1, fctx.into());
                let cb = mk_fn(scope, cb_sp_async_step, "", 0, tctx.into());
                let z = v8::Integer::new(scope, 0);
                let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
                return;
            }
            start_fetch_attempt(scope, global, fctx, 0);
        }
        // 7: deferred task for data:/blob: classic external script
        7 => {
            let Some(fctx) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let slot = fctx
                .get_index(scope, 0)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            if let Some(ops) = sp_state(scope, global, slot)
                .and_then(|s| s.get_index(scope, 1))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
            }
            let (Some(script), Some(url_v)) = (
                fctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                fctx.get_index(scope, 2),
            ) else {
                return;
            };
            let full_url = url_v.to_rust_string_lossy(scope);
            let inorder = fctx
                .get_index(scope, 4)
                .is_some_and(|v| v.boolean_value(scope));
            let integrity = fctx
                .get_index(scope, 5)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let nonce_s = fctx
                .get_index(scope, 7)
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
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
                            return;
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
                        );
                    }
                    Err(msg) => {
                        let em = v8_str(scope, msg);
                        let err = v8::Exception::type_error(scope, em);
                        handle_script_error(scope, global, slot, script, &full_url, inorder, err);
                    }
                }
                return;
            }
            if full_url.starts_with("blob:") {
                let bytes_val = get_prop(scope, global, "__blobObjs")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|m| get_prop(scope, m, &full_url))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|b| get_prop(scope, b, "_bytes"))
                    .filter(|v| v.is_uint8_array());
                let Some(bv) = bytes_val else {
                    let em = v8_str(scope, &format!("Failed to fetch script: {full_url}"));
                    let err = v8::Exception::type_error(scope, em);
                    handle_script_error(scope, global, slot, script, &full_url, inorder, err);
                    return;
                };
                let body_v = get_prop(scope, global, "TextDecoder")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|td| td.new_instance(scope, &[]))
                    .and_then(|td| call_method(scope, td, "decode", &[bv]))
                    .unwrap_or_else(|| v8_str(scope, "").into());
                if !verify_script_sri(scope, global, slot, body_v, false, &integrity) {
                    let em = v8_str(scope, "Subresource Integrity check failed");
                    let err = v8::Exception::error(scope, em);
                    handle_script_error(scope, global, slot, script, &full_url, inorder, err);
                    return;
                }
                handle_script_body(
                    scope, global, slot, script, &full_url, inorder, body_v, &nonce_s,
                );
            }
        }
        // 1: fetch resolved(raw)
        1 => {
            let Some(fctx) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let attempt = ctx
                .get_index(scope, 2)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let t0 = ctx
                .get_index(scope, 3)
                .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
            let slot = fctx
                .get_index(scope, 0)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            let (Some(script), Some(url_v)) = (
                fctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                fctx.get_index(scope, 2),
            ) else {
                return;
            };
            let full_url = url_v.to_rust_string_lossy(scope);
            let inorder = fctx
                .get_index(scope, 4)
                .is_some_and(|v| v.boolean_value(scope));
            if let Some(ops) = sp_state(scope, global, slot)
                .and_then(|s| s.get_index(scope, 1))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
            }
            let parsed_res = {
                v8::tc_scope!(let tc, scope);
                let p = args
                    .get(0)
                    .to_string(tc)
                    .and_then(|s| v8::json::parse(tc, s))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
                    let ev = ex.unwrap_or_else(|| v8_str(scope, "JSON parse error").into());
                    handle_script_error(scope, global, slot, script, &full_url, inorder, ev);
                    return;
                }
                _ => return,
            };
            let init_s = v8_str(scope, "script");
            let _ = call_global(
                scope,
                global,
                "__recordFetchTiming",
                &[t0, url_v, init_s.into(), parsed.into()],
            );
            let status = get_prop(scope, parsed, "status")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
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
                let retryable = status == 0 || (500..=599).contains(&status);
                if retryable && attempt == 0 {
                    schedule_retry(scope, global, fctx);
                    return;
                }
                let mv = v8_str(scope, &msg);
                let err = v8::Exception::error(scope, mv);
                handle_script_error(scope, global, slot, script, &full_url, inorder, err);
                return;
            }
            // CSP3 post-redirect check: re-validate final URL after redirect.
            let final_url = get_prop(scope, parsed, "final_url")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| get_prop(scope, parsed, "url").filter(|v| v.boolean_value(scope)))
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|f| !f.is_empty());
            if let Some(ref fin) = final_url {
                if *fin != full_url {
                    let nonce_s = get_prop(scope, script, "nonce")
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let ok = super::csp_report_d2::check_element_csp(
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
                        return;
                    }
                }
            }
            let integrity = fctx
                .get_index(scope, 5)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !integrity.trim().is_empty() {
                let co_attr = fctx
                    .get_index(scope, 6)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let cors_tainted =
                    get_prop(scope, parsed, "corsTainted").is_some_and(|v| v.boolean_value(scope));
                if cors_tainted && co_attr.is_empty() {
                    let mv = v8_str(
                        scope,
                        "Subresource Integrity requires CORS ('crossorigin' attribute) for cross-origin scripts",
                    );
                    let err = v8::Exception::error(scope, mv);
                    handle_script_error(scope, global, slot, script, &full_url, inorder, err);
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
                if !verify_script_sri(scope, global, slot, payload_v, is_b64, &integrity) {
                    let mv = v8_str(scope, "Subresource Integrity check failed");
                    let err = v8::Exception::error(scope, mv);
                    handle_script_error(scope, global, slot, script, &full_url, inorder, err);
                    return;
                }
            }
            let fallback_cs = fctx
                .get_index(scope, 8)
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let body = super::iframe_scripts_d1l::decode_script_body_with_fallback_charset(
                scope,
                global,
                parsed,
                &fallback_cs,
            );
            let eff_url = final_url.as_deref().unwrap_or(&full_url);
            let nonce_s = fctx
                .get_index(scope, 7)
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            handle_script_body(
                scope, global, slot, script, eff_url, inorder, body, &nonce_s,
            );
        }
        // 2: fetch rejected(transport)
        2 => {
            let Some(fctx) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let attempt = ctx
                .get_index(scope, 2)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let slot = fctx
                .get_index(scope, 0)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            if let Some(ops) = sp_state(scope, global, slot)
                .and_then(|s| s.get_index(scope, 1))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
            }
            if attempt == 0 {
                schedule_retry(scope, global, fctx);
                return;
            }
            let (Some(script), Some(url_v)) = (
                fctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                fctx.get_index(scope, 2),
            ) else {
                return;
            };
            let full_url = url_v.to_rust_string_lossy(scope);
            let inorder = fctx
                .get_index(scope, 4)
                .is_some_and(|v| v.boolean_value(scope));
            let tr = args.get(0);
            let msg = Local::<v8::Object>::try_from(tr)
                .ok()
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
            if let Some(fctx) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                start_fetch_attempt(scope, global, fctx, 1);
            }
        }
        // 4: external module import resolved
        4 => {
            if let Some(fctx) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let inorder = fctx
                    .get_index(scope, 4)
                    .is_some_and(|v| v.boolean_value(scope));
                if let Some(script) = fctx
                    .get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if inorder {
                        let slot = fctx
                            .get_index(scope, 0)
                            .and_then(|v| v.int32_value(scope))
                            .unwrap_or(-1);
                        if let Some(map) = sp_state(scope, global, slot)
                            .and_then(|s| s.get_index(scope, 0))
                            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                        {
                            if let Some(nid) = get_prop(scope, script, "_nid") {
                                let entry = v8::Object::new(scope);
                                let tv = v8::Boolean::new(scope, true);
                                set_prop(scope, entry, "module", tv.into());
                                let _ = map.set(scope, nid, entry.into());
                                drain_iorder(scope, global, slot, nid);
                            }
                        }
                    } else if !super::iframe_scripts_d1l::is_script_moved_from_prep_doc(
                        scope, global, script, None,
                    ) {
                        dispatch_simple_event(scope, global, script, "load");
                    }
                }
            }
        }
        // 5: external module import rejected
        5 => {
            if let Some(fctx) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let slot = fctx
                    .get_index(scope, 0)
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(-1);
                let (Some(script), Some(url_v)) = (
                    fctx.get_index(scope, 1)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                    fctx.get_index(scope, 2),
                ) else {
                    return;
                };
                let full_url = url_v.to_rust_string_lossy(scope);
                let inorder = fctx
                    .get_index(scope, 4)
                    .is_some_and(|v| v.boolean_value(scope));
                let err = args.get(0);
                if !super::iframe_scripts_d1l::is_dynamic_module_fetch_error(scope, err) {
                    let _ =
                        call_global(scope, global, "__diting_reportUncaughtError", &[err, url_v]);
                    if !super::iframe_scripts_d1l::is_script_moved_from_prep_doc(
                        scope, global, script, None,
                    ) {
                        dispatch_simple_event(scope, global, script, "load");
                    }
                    return;
                }
                handle_script_error(scope, global, slot, script, &full_url, inorder, err);
            }
        }
        // 6: inline module import rejected
        6 => {
            let script_opt = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if script_opt.is_some_and(|s| {
                super::iframe_scripts_d1l::is_script_moved_from_prep_doc(scope, global, s, None)
            }) {
                return;
            }
            let err = args.get(0);
            if super::iframe_scripts_d1l::is_dynamic_module_fetch_error(scope, err) {
                if let Some(s) = script_opt {
                    dispatch_simple_event(scope, global, s, "error");
                    return;
                }
            }
            let _ = call_global(scope, global, "__diting_reportUncaughtError", &[err]);
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_prepare_inserted_script(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Ok(script) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let no_csp_fast = args.length() >= 2 && args.get(1).is_true();
    if get_prop(scope, script, "_ditingIframeScriptStarted").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, script, "_ditingMovedDoc").is_some_and(|v| v.boolean_value(scope))
        || !get_prop(scope, script, "isConnected").is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let global = scope.get_current_context().global(scope);
    if super::iframe_scripts_d1l::is_script_moved_from_prep_doc(scope, global, script, None) {
        return;
    }
    let Some(st) = sp_state(scope, global, slot) else {
        return;
    };
    let Some(ops) = st
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let nid = get_prop(scope, script, "_nid").unwrap_or_else(|| v8::undefined(scope).into());
    if get_prop(scope, script, "_ditingScriptStarted").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let (is_svg_script, attr_src_opt) =
        super::iframe_scripts_d1l::script_src_or_svg_href(scope, script);
    let child_text = if attr_src_opt.is_none() {
        let ct = super::iframe_scripts_d1l::script_child_text_content(scope, script);
        if ct.is_empty() {
            return;
        }
        Some(ct)
    } else {
        None
    };
    if let Some(ref raw_s) = attr_src_opt {
        if raw_s.is_empty() {
            if !get_prop(scope, script, "_ditingScriptStarted")
                .is_some_and(|v| v.boolean_value(scope))
                && super::iframe_scripts_d1l::is_script_type_executable(scope, script)
            {
                let tr = v8::Boolean::new(scope, true);
                set_prop(scope, script, "_ditingScriptStarted", tr.into());
                let _ = call_method(scope, ops, "op_script_mark_started", &[nid]);
                let cb = mk_fn(scope, cb_sp_microtask_err, "", 0, script.into());
                let z = v8::Integer::new(scope, 0);
                let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
            }
            return;
        }
    }
    let raw_prep = call_method(scope, ops, "op_script_prepare", &[nid])
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "{}".to_string());
    let prep_s = v8_str(scope, &raw_prep);
    let Some(prep) =
        v8::json::parse(scope, prep_s).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let kind = get_prop(scope, prep, "kind")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "inert".to_string());
    let svg_ext_href = if is_svg_script && attr_src_opt.is_some() {
        if kind == "claimed"
            || get_prop(scope, script, "_ditingScriptStarted")
                .is_some_and(|v| v.boolean_value(scope))
            || !super::iframe_scripts_d1l::is_script_type_executable(scope, script)
        {
            return;
        }
        let _ = call_method(scope, ops, "op_script_mark_started", &[nid]);
        attr_src_opt.clone()
    } else {
        if matches!(kind.as_str(), "inert" | "empty" | "claimed") {
            if kind == "empty"
                && super::iframe_scripts_d1l::is_script_type_executable(scope, script)
                && !super::iframe_scripts_d1l::script_child_text_content(scope, script).is_empty()
            {
                let tr = v8::Boolean::new(scope, true);
                set_prop(scope, script, "_ditingScriptStarted", tr.into());
                let _ = call_method(scope, ops, "op_script_mark_started", &[nid]);
            }
            return;
        }
        None
    };
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, script, "_ditingScriptStarted", tr.into());
    super::iframe_scripts_d1l::stamp_script_prep_doc(scope, global, script, None);
    if kind == "importmap" {
        let has_src = get_prop(scope, prep, "src").is_some_and(|v| v.boolean_value(scope));
        let err_s = if has_src {
            "External import maps are not supported".to_string()
        } else {
            let base = get_prop(scope, script, "baseURI")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| {
                    get_prop(scope, global, "location")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
                    Local::<v8::Object>::try_from(e)
                        .ok()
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
            if let Some(cons) = get_prop(scope, global, "console")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let lbl = v8_str(scope, "Import map error:");
                let em = v8_str(scope, &err_s);
                let _ = call_method(scope, cons, "error", &[lbl.into(), em.into()]);
            }
            let cb = mk_fn(scope, cb_sp_microtask_err, "", 0, script.into());
            let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
        }
        return;
    }

    let is_module = kind.starts_with("module");
    // HTML5 §2.6.9 / CSP3 §6.6.1.1: read the element's `[[CryptographicNonce]]`
    // IDL slot (`el.nonce`) first, falling back to the DOM `nonce` attribute
    // (`prep.nonce`). Without this, scripts setting `a.nonce = "..."` (e.g.
    // Cloudflare Turnstile, Webpack `__webpack_nonce__`, Next.js) pass an empty
    // nonce to CSP and get silently blocked.
    let nonce_s = get_prop(scope, script, "nonce")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            get_prop(scope, prep, "nonce")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_default();
    let integrity_s = get_prop(scope, prep, "integrity")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let src = svg_ext_href.or_else(|| {
        get_prop(scope, prep, "src")
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
    });
    if let Some(src_s) = src {
        let inorder = get_prop(scope, prep, "inorder").is_some_and(|v| v.boolean_value(scope));
        let base_href = doc_base_url_for_script(scope, global, Some(script));
        let Some(full_url) =
            super::iframe_scripts_d1l::script_resolve_url_safe(scope, global, &base_href, &src_s)
        else {
            if inorder {
                let em = v8_str(scope, "Invalid script URL");
                let err = v8::Exception::type_error(scope, em);
                handle_script_error(scope, global, slot, script, &src_s, true, err);
            } else {
                let cb = mk_fn(scope, cb_sp_microtask_err, "", 0, script.into());
                let z = v8::Integer::new(scope, 0);
                let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
            }
            return;
        };
        // CSP3 `script-src-elem` / `script-src` / `default-src` check
        // (non-parser-inserted so `'strict-dynamic'` propagates trust).
        let kv = v8_str(scope, "script-dynamic");
        let uv_csp = v8_str(scope, &full_url);
        let nv_csp = v8_str(scope, &nonce_s);
        let csp_ok = call_method(
            scope,
            ops,
            "op_csp_allows_url",
            &[kv.into(), uv_csp.into(), nv_csp.into()],
        )
        .is_none_or(|v| v.boolean_value(scope));
        super::csp_report_d2::flush_csp_violations(scope, global);
        if !csp_ok {
            if inorder {
                let em = v8_str(scope, "Blocked by Content-Security-Policy");
                let err = v8::Exception::error(scope, em);
                handle_script_error(scope, global, slot, script, &full_url, true, err);
            } else {
                let cb = mk_fn(scope, cb_sp_microtask_err, "", 0, script.into());
                let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
            }
            return;
        }
        let page_origin = {
            v8::tc_scope!(let tc, scope);
            let loc_href = get_prop(tc, global, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|l| get_prop(tc, l, "href"))
                .filter(|v| v.boolean_value(tc))
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_else(|| "about:blank".to_string());
            get_prop(tc, global, "URL")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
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
            super::iframe_scripts_d1l::capture_script_fallback_charset(scope, global, script);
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
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = run_fn.call(scope, undef, &[]);
    } else if let Some(raw_code) = child_text.filter(|s| !s.is_empty()) {
        let code_v: Local<v8::Value> = v8_str(scope, &raw_code).into();
        let code_v = if no_csp_fast {
            code_v
        } else {
            let Some(code_v) = super::trusted_types_d2::check_script_text_on_prepare(
                scope, global, script, code_v,
            ) else {
                return;
            };
            let kv = v8_str(scope, "script");
            let nv_csp = v8_str(scope, &nonce_s);
            let inline_ok = call_method(
                scope,
                ops,
                "op_csp_allows_inline",
                &[kv.into(), nv_csp.into(), code_v],
            )
            .is_none_or(|v| v.boolean_value(scope));
            super::csp_report_d2::flush_csp_violations(scope, global);
            if !inline_ok {
                return;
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
            if let Some(imp) = st
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                if let Some(p) = imp
                    .call(scope, undef, &[du.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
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
            global_eval_code(scope, global, ops, nid, code_v, None, &nonce_s);
        }
    }
}

pub fn install_script_prep(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let state = v8::Array::new(scope, 3);
    let iorder = v8::Map::new(scope);
    state.set_index(scope, 0, iorder.into());
    if let Some(ops) = get_prop(scope, global, "Deno")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "core"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "ops"))
    {
        state.set_index(scope, 1, ops);
    }
    if let Some(fn_ctor) =
        get_prop(scope, global, "Function").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let p = v8_str(scope, "u");
        let b = v8_str(scope, "return import(u);");
        if let Some(imp) = crate::vm::with_internal_codegen_allowed(scope, |s| {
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
