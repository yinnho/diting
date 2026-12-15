//! Native WebIDL `Response`, shared Body methods, `__diting_mkResponse`,
//! and unified `Headers`/`Request`/`Response` installer (Phase C3c-3).
//! Replaces `platform/fetchapi.impl.js` (paired with `request_api.rs`, `headers_api.rs`, `fetchbody.rs`).

use super::convert::{dom_string, fail, illegal_invocation};
use super::fetchbody::{
    attach_consume_finish, clone_body, consume_body, encode_utf8, extract_body, follow_signal,
    is_disturbed, is_locked, make_bytes_body, make_rec, make_text_stream, own_stream,
    req_ctor_post_fixup, to_bytes_u8,
};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::headers_api::{
    headers_add_lenient, headers_add_raw, headers_copy, headers_get_raw, headers_has_raw,
    headers_make, headers_set_guard, install_headers_api,
};
use super::request_api::{cb_req_ctor, cb_req_getter, cb_req_take, get_req_slot};
use super::value_families::{
    build_iface, define_method_on, is_instance_of_global, object_create, push_hide_list,
    reflect_construct, require_args, require_new, seal_iface,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn fetchapi_external_refs() -> Vec<RawCb> {
    vec![
        cb_res_ctor,
        cb_res_getter,
        cb_body_async_method,
        cb_body_clone,
        cb_body_textstream,
        cb_res_static_error,
        cb_res_static_json,
        cb_res_static_redirect,
        cb_mk_response,
        cb_req_ctor_ext,
    ]
}

const SPRE: &str = "Failed to construct 'Response'";

pub(super) use super::v8_util::ctx_obj;

pub(super) fn ctx_hctx<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Array>> {
    Local::<v8::Array>::try_from(ctx.get_index(scope, 2)?).ok()
}

pub(super) fn set_str(scope: &mut v8::PinScope<'_, '_>, o: Local<v8::Object>, k: &str, v: &str) {
    let ks = v8::String::new(scope, k).unwrap();
    let vs: Local<v8::Value> = v8::String::new(scope, v).unwrap().into();
    o.set(scope, ks.into(), vs);
}

pub(super) fn get_str(scope: &mut v8::PinScope<'_, '_>, o: Local<v8::Object>, k: &str) -> String {
    let ks = v8::String::new(scope, k).unwrap();
    o.get(scope, ks.into())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn throw_range_err(scope: &mut v8::PinScope<'_, '_>, msg: &str, pre: &str) {
    let full = format!("{pre}: {msg}");
    let s = v8::String::new(scope, &full).unwrap();
    let e = v8::Exception::range_error(scope, s);
    scope.throw_exception(e);
}

fn doc_base(scope: &mut v8::PinScope<'_, '_>) -> String {
    let tc = std::pin::pin!(v8::TryCatch::new(scope));
    let tc = tc.init();
    let global = tc.get_current_context().global(&tc);
    let dk = v8::String::new(&tc, "document").unwrap();
    let bk = v8::String::new(&tc, "baseURI").unwrap();
    if let Some(u) = global
        .get(&tc, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| d.get(&tc, bk.into()))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(&tc))
        .filter(|s| !s.is_empty())
    {
        return u;
    }
    // Inside Worker / ServiceWorker callbacks `_maskMainThreadGlobals` masks
    // `document` to `undefined`; fall back to `_docBase()` / `location.href`.
    let dbk = v8::String::new(&tc, "_docBase").unwrap();
    if let Some(f) = global
        .get(&tc, dbk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(u) = f
            .call(&tc, global.into(), &[])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(&tc))
            .filter(|s| !s.is_empty())
        {
            return u;
        }
    }
    let lk = v8::String::new(&tc, "location").unwrap();
    let hk = v8::String::new(&tc, "href").unwrap();
    global
        .get(&tc, lk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|l| l.get(&tc, hk.into()))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(&tc))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "about:blank".to_string())
}

pub(super) fn parse_url<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    s: &str,
    pre: &str,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let inc = super::iframe_nav_d1n::active_incumbent_window(scope, global);
    let base = if inc.is_some() {
        super::iframe_nav_d1n::window_base_url(scope, global, inc)
    } else {
        doc_base(scope)
    };
    let res = {
        let tc = std::pin::pin!(v8::TryCatch::new(scope));
        let mut tc = tc.init();
        let global = tc.get_current_context().global(&tc);
        let uk = v8::String::new(&tc, "URL").unwrap();
        let url_ctor = global
            .get(&tc, uk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok());
        let s_js: Local<v8::Value> = v8::String::new(&tc, s).unwrap().into();
        let b_js: Local<v8::Value> = v8::String::new(&tc, &base).unwrap().into();
        let inst = url_ctor.and_then(|f| f.new_instance(&tc, &[s_js, b_js]));
        if tc.has_caught() || inst.is_none() {
            tc.reset();
            None
        } else {
            inst
        }
    };
    if res.is_none() {
        fail(scope, &format!("Failed to parse URL from {s}"), Some(pre));
    }
    res
}

fn ushort_val(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>, pre: &str) -> Option<u32> {
    if v.is_symbol() {
        fail(
            scope,
            "Cannot convert a Symbol value to a number",
            Some(pre),
        );
        return None;
    }
    let n = v.number_value(scope)?;
    if !n.is_finite() {
        return Some(0);
    }
    let m = 65536.0;
    Some((((n.trunc() % m) + m) % m) as u32)
}

fn valid_status_text(t: &str) -> bool {
    t.chars().all(|c| {
        let u = c as u32;
        u == 9 || u == 32 || (33..=126).contains(&u) || (128..=255).contains(&u)
    })
}

fn get_res_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    fctx: Local<'_, v8::Array>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if this.is_object() {
        if let Some(s) = ctx_obj(scope, fctx, 1)
            .and_then(|wm| wm_get(scope, wm, this))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return Some(s);
        }
    }
    illegal_invocation(scope);
    None
}

fn build_response<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    fctx: Local<'_, v8::Array>,
    new_target: Local<'_, v8::Value>,
    body_init: Local<'_, v8::Value>,
    init: Local<'_, v8::Value>,
    pre: &str,
    forced_ct: Option<&str>,
) -> Option<Local<'s, v8::Value>> {
    let init_obj = if init.is_undefined() || init.is_null() {
        None
    } else if init.is_object() || init.is_function() {
        Local::<v8::Object>::try_from(init).ok()
    } else {
        fail(
            scope,
            "The provided value is not of type 'ResponseInit'.",
            Some(pre),
        );
        return None;
    };

    let headers_init = if let Some(io) = init_obj {
        let hk = v8::String::new(scope, "headers").unwrap();
        io.get(scope, hk.into())?
    } else {
        v8::undefined(scope).into()
    };
    let status = if let Some(io) = init_obj {
        let sk = v8::String::new(scope, "status").unwrap();
        let sv = io.get(scope, sk.into())?;
        if sv.is_undefined() {
            200
        } else {
            ushort_val(
                scope,
                sv,
                &format!("{pre}: Failed to read the 'status' property from 'ResponseInit'"),
            )?
        }
    } else {
        200
    };
    let status_text = if let Some(io) = init_obj {
        let stk = v8::String::new(scope, "statusText").unwrap();
        let stv = io.get(scope, stk.into())?;
        if stv.is_undefined() {
            String::new()
        } else {
            let rd = format!("{pre}: Failed to read the 'statusText' property from 'ResponseInit'");
            let s = dom_string(scope, stv, &rd)?;
            if s.chars().any(|c| (c as u32) > 255) {
                fail(
                    scope,
                    "String contains non ISO-8859-1 code point.",
                    Some(&rd),
                );
                return None;
            }
            s
        }
    } else {
        String::new()
    };

    if !(200..=599).contains(&status) {
        throw_range_err(
            scope,
            &format!("The status provided ({status}) is outside the range [200, 599]."),
            pre,
        );
        return None;
    }
    if !valid_status_text(&status_text) {
        fail(scope, "Invalid statusText", Some(pre));
        return None;
    }
    let hctx = ctx_hctx(scope, fctx)?;
    let headers = headers_make(scope, hctx, headers_init, "response", pre)?;

    let rec = if !body_init.is_null_or_undefined() {
        if matches!(status, 101 | 204 | 205 | 304) {
            fail(
                scope,
                "Response with null body status cannot have body",
                Some(pre),
            );
            return None;
        }
        let (body_o, implied_ct) = extract_body(scope, body_init, pre)?;
        if let Some(ct_s) = forced_ct.or(implied_ct.as_deref()) {
            if !headers_has_raw(scope, hctx, headers, "content-type") {
                headers_add_raw(scope, hctx, headers, "content-type", ct_s);
            }
        }
        make_rec(scope, body_o)
    } else {
        make_rec(scope, None)
    };

    let global = scope.get_current_context().global(scope);
    let self_v = reflect_construct(scope, global, "Object", &[], new_target)?;
    let slot = v8::Object::new(scope);
    let stk = v8::String::new(scope, "status").unwrap();
    let st_v: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, status).into();
    slot.set(scope, stk.into(), st_v);
    set_str(scope, slot, "statusText", &status_text);
    let hk = v8::String::new(scope, "headers").unwrap();
    slot.set(scope, hk.into(), headers.into());
    let rk = v8::String::new(scope, "rec").unwrap();
    slot.set(scope, rk.into(), rec.into());
    set_str(scope, slot, "type", "default");
    set_str(scope, slot, "url", "");
    let redk = v8::String::new(scope, "redirected").unwrap();
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    slot.set(scope, redk.into(), fv);

    let res_wm = ctx_obj(scope, fctx, 1)?;
    wm_set(scope, res_wm, self_v, slot.into());
    Some(self_v)
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

/// Wrapper around `request_api::cb_req_ctor` enforcing Fetch §5.4 `RequestInit.window`
/// and independent body/stream ownership for `new Request(req)`.
unsafe extern "C" fn cb_req_ctor_ext(info: *const FunctionCallbackInfo) {
    let info_ref = unsafe { &*info };
    let parts = info_ref.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info_ref, &parts);
    v8::callback_scope!(unsafe scope, info_ref);
    let fctx =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let from_slot = fctx.and_then(|fc| {
        let input = args.get(0);
        input
            .is_object()
            .then(|| ctx_obj(scope, fc, 0))
            .flatten()
            .and_then(|wm| wm_get(scope, wm, input))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    });
    let from_rec = from_slot.and_then(|slot| {
        let rk = v8::String::new(scope, "rec").unwrap();
        slot.get(scope, rk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    });
    let uk = v8::String::new(scope, "used").unwrap();
    let was_used = from_rec
        .and_then(|r| r.get(scope, uk.into()))
        .is_some_and(|v| v.boolean_value(scope));

    let threw = {
        v8::tc_scope!(let tc, scope);
        unsafe { cb_req_ctor(info) };
        if tc.has_caught() {
            tc.rethrow();
            true
        } else {
            false
        }
    };
    if threw {
        return;
    }
    let init_obj = Local::<v8::Object>::try_from(args.get(1)).ok();
    let eff_cache = init_obj
        .and_then(|o| {
            let k = v8::String::new(scope, "cache").unwrap();
            o.get(scope, k.into()).filter(|v| !v.is_undefined())
        })
        .map(|v| v.to_rust_string_lossy(scope))
        .or_else(|| from_slot.map(|s| get_str(scope, s, "cache")))
        .unwrap_or_else(|| "default".to_string());
    let eff_mode = init_obj
        .and_then(|o| {
            let k = v8::String::new(scope, "mode").unwrap();
            o.get(scope, k.into()).filter(|v| !v.is_undefined())
        })
        .map(|v| v.to_rust_string_lossy(scope))
        .or_else(|| {
            from_slot.map(|s| {
                let m = get_str(scope, s, "mode");
                if m == "navigate" {
                    "same-origin".to_string()
                } else {
                    m
                }
            })
        })
        .unwrap_or_else(|| "cors".to_string());
    if eff_cache == "only-if-cached" && eff_mode != "same-origin" {
        if let Some(fr) = from_rec.filter(|_| !was_used) {
            let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
            fr.set(scope, uk.into(), fv);
        }
        fail(
            scope,
            "'only-if-cached' can be set only with 'same-origin' mode",
            Some("Failed to construct 'Request'"),
        );
        return;
    }
    req_ctor_post_fixup(scope, args.get(1), from_rec, was_used);
}

unsafe extern "C" fn cb_res_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !require_new(scope, &args, SPRE) {
        return;
    }
    let Some(fctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    if let Some(r) = build_response(
        scope,
        fctx,
        args.new_target(),
        args.get(0),
        args.get(1),
        SPRE,
        None,
    ) {
        ReturnValue::from_function_callback_info(info).set(r);
    }
}

unsafe extern "C" fn cb_res_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(tag_v) = pair.get_index(scope, 0) else {
        return;
    };
    let Some(fctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(s) = get_res_slot(scope, fctx, args.this().into()) else {
        return;
    };
    if tag_v.is_string() {
        if let Some(v) = s.get(scope, tag_v) {
            rv.set(v);
        }
        return;
    }
    let rk = v8::String::new(scope, "rec").unwrap();
    match tag_v.int32_value(scope).unwrap_or(-1) {
        1 => {
            let sk = v8::String::new(scope, "status").unwrap();
            let st = s
                .get(scope, sk.into())
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            rv.set(v8::Boolean::new(scope, (200..=299).contains(&st)).into());
        }
        2 => {
            if let Some(rec) = s
                .get(scope, rk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(st) = own_stream(scope, rec) {
                    rv.set(st);
                }
            }
        }
        3 => {
            let used = s
                .get(scope, rk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .map(|r| is_disturbed(scope, r))
                .unwrap_or(false);
            rv.set(v8::Boolean::new(scope, used).into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_body_async_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(tup) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let is_res = tup
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        != 0;
    let kind = tup
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(fctx) = tup
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let cls = if is_res { "Response" } else { "Request" };
    let method = match kind {
        0 => "arrayBuffer",
        1 => "blob",
        2 => "formData",
        3 => "json",
        4 => "text",
        _ => "bytes",
    };

    let tc = std::pin::pin!(v8::TryCatch::new(scope));
    let mut tc = tc.init();
    let slot = if is_res {
        get_res_slot(&mut tc, fctx, args.this().into())
    } else {
        get_req_slot(&mut tc, fctx, args.this().into())
    };
    let Some(s) = slot else {
        if let Some(exc) = tc.exception() {
            tc.reset();
            if let Some(res) = v8::PromiseResolver::new(&tc) {
                res.reject(&tc, exc);
                rv.set(res.get_promise(&tc).into());
            }
        }
        return;
    };
    let rk = v8::String::new(&tc, "rec").unwrap();
    let Some(rec) = s
        .get(&tc, rk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    // Fetch §5.2: if the Response's AbortSignal is already aborted, lock/disturb
    // the body and reject immediately with `signal.reason`.
    if is_res && !is_disturbed(&mut tc, rec) && !is_locked(&mut tc, rec) {
        let sig_k = v8::String::new(&tc, "__diting_abortSignal").unwrap();
        if let Some(sig) = args
            .this()
            .get(&tc, sig_k.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let ab_k = v8::String::new(&tc, "aborted").unwrap();
            if sig
                .get(&tc, ab_k.into())
                .is_some_and(|v| v.boolean_value(&tc))
            {
                let bk = v8::String::new(&tc, "body").unwrap();
                if rec.get(&tc, bk.into()).is_some_and(|v| !v.is_null()) {
                    let uk = v8::String::new(&tc, "used").unwrap();
                    let clk = v8::String::new(&tc, "consumedLocked").unwrap();
                    let tv: Local<v8::Value> = v8::Boolean::new(&tc, true).into();
                    rec.set(&tc, uk.into(), tv);
                    rec.set(&tc, clk.into(), tv);
                    let sk = v8::String::new(&tc, "stream").unwrap();
                    if let Some(st) = rec
                        .get(&tc, bk.into())
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|b| b.get(&tc, sk.into()))
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let _ = super::value_families::call_method(&mut tc, st, "getReader", &[]);
                    }
                }
                let reas_k = v8::String::new(&tc, "reason").unwrap();
                let reason = sig
                    .get(&tc, reas_k.into())
                    .filter(|v| !v.is_undefined())
                    .unwrap_or_else(|| {
                        let global = tc.get_current_context().global(&tc);
                        let dek = v8::String::new(&tc, "DOMException").unwrap();
                        let msg = v8::String::new(&tc, "The operation was aborted.").unwrap();
                        let nm = v8::String::new(&tc, "AbortError").unwrap();
                        global
                            .get(&tc, dek.into())
                            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                            .and_then(|c| c.new_instance(&tc, &[msg.into(), nm.into()]))
                            .map(Into::into)
                            .unwrap_or_else(|| v8::Exception::error(&tc, msg))
                    });
                if let Some(res) = v8::PromiseResolver::new(&tc) {
                    res.reject(&tc, reason);
                    rv.set(res.get_promise(&tc).into());
                }
                return;
            }
        }
    }
    let ct = if kind == 1 || kind == 2 {
        let hk = v8::String::new(&tc, "headers").unwrap();
        let hdr = s
            .get(&tc, hk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let hctx = ctx_hctx(&mut tc, fctx);
        match (hctx, hdr) {
            (Some(hc), Some(ho)) => {
                headers_get_raw(&mut tc, hc, ho, "content-type").unwrap_or_default()
            }
            _ => String::new(),
        }
    } else {
        String::new()
    };
    let p_opt = consume_body(&mut tc, rec, method, cls);
    if tc.has_caught() {
        if let Some(exc) = tc.exception() {
            tc.reset();
            if let Some(res) = v8::PromiseResolver::new(&tc) {
                res.reject(&tc, exc);
                rv.set(res.get_promise(&tc).into());
            }
        }
        return;
    }
    if let Some(p) = p_opt {
        if let Some(chained) = attach_consume_finish(&mut tc, p, kind, &ct) {
            rv.set(chained);
        }
    }
}

unsafe extern "C" fn cb_body_clone(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let is_res = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        != 0;
    let Some(fctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let cls = if is_res { "Response" } else { "Request" };
    let Some(s) = (if is_res {
        get_res_slot(scope, fctx, args.this().into())
    } else {
        get_req_slot(scope, fctx, args.this().into())
    }) else {
        return;
    };
    let rk = v8::String::new(scope, "rec").unwrap();
    let Some(rec) = s
        .get(scope, rk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Ok(new_body) = clone_body(scope, rec, cls) else {
        return;
    };
    let Some(hctx) = ctx_hctx(scope, fctx) else {
        return;
    };
    let hk = v8::String::new(scope, "headers").unwrap();
    let Some(old_h) = s
        .get(scope, hk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(new_h) = headers_copy(scope, hctx, old_h, None) else {
        return;
    };
    let new_rec = make_rec(scope, new_body);

    if is_res {
        let Some(sp) = ctx_obj(scope, fctx, 4) else {
            return;
        };
        let Some(c) = object_create(scope, sp) else {
            return;
        };
        let ns = v8::Object::new(scope);
        for k in ["status", "statusText", "type", "url", "redirected"] {
            let ks = v8::String::new(scope, k).unwrap();
            if let Some(v) = s.get(scope, ks.into()) {
                ns.set(scope, ks.into(), v);
            }
        }
        ns.set(scope, hk.into(), new_h.into());
        ns.set(scope, rk.into(), new_rec.into());
        if let Some(wm) = ctx_obj(scope, fctx, 1) {
            wm_set(scope, wm, c.into(), ns.into());
        }
        let sig_k = v8::String::new(scope, "__diting_abortSignal").unwrap();
        if let Some(sig_v) = args
            .this()
            .get(scope, sig_k.into())
            .filter(|v| v.is_object())
        {
            let _ =
                c.define_own_property(scope, sig_k.into(), sig_v, v8::PropertyAttribute::DONT_ENUM);
        }
        ReturnValue::from_function_callback_info(info).set(c.into());
    } else {
        let Some(rp) = ctx_obj(scope, fctx, 3) else {
            return;
        };
        let Some(c) = object_create(scope, rp) else {
            return;
        };
        let ns = v8::Object::new(scope);
        for k in [
            "url",
            "method",
            "referrer",
            "referrerPolicy",
            "mode",
            "credentials",
            "cache",
            "redirect",
            "integrity",
            "keepalive",
        ] {
            let ks = v8::String::new(scope, k).unwrap();
            if let Some(v) = s.get(scope, ks.into()) {
                ns.set(scope, ks.into(), v);
            }
        }
        let sk = v8::String::new(scope, "signal").unwrap();
        let Some(old_sig) = s
            .get(scope, sk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        let Some(new_sig) = follow_signal(scope, old_sig) else {
            return;
        };
        ns.set(scope, hk.into(), new_h.into());
        ns.set(scope, sk.into(), new_sig);
        ns.set(scope, rk.into(), new_rec.into());
        if let Some(wm) = ctx_obj(scope, fctx, 0) {
            wm_set(scope, wm, c.into(), ns.into());
        }
        let snap_k = v8::String::new(scope, "_blobSnap").unwrap();
        if let Some(sv) = args
            .this()
            .get(scope, snap_k.into())
            .filter(|v| v.is_object())
        {
            let _ =
                c.define_own_property(scope, snap_k.into(), sv, v8::PropertyAttribute::DONT_ENUM);
        }
        ReturnValue::from_function_callback_info(info).set(c.into());
    }
}

unsafe extern "C" fn cb_body_textstream(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let is_res = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        != 0;
    let Some(fctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let cls = if is_res { "Response" } else { "Request" };
    let Some(s) = (if is_res {
        get_res_slot(scope, fctx, args.this().into())
    } else {
        get_req_slot(scope, fctx, args.this().into())
    }) else {
        return;
    };
    let rk = v8::String::new(scope, "rec").unwrap();
    let Some(rec) = s
        .get(scope, rk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(st) = make_text_stream(scope, rec, cls) {
        ReturnValue::from_function_callback_info(info).set(st);
    }
}

unsafe extern "C" fn cb_res_static_error(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(fctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let rk = v8::String::new(scope, "Response").unwrap();
    let Some(res_ctor) = global.get(scope, rk.into()) else {
        return;
    };
    let init = v8::Object::new(scope);
    let sk = v8::String::new(scope, "status").unwrap();
    let s200: Local<v8::Value> = v8::Integer::new(scope, 200).into();
    init.set(scope, sk.into(), s200);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let Some(r) = build_response(scope, fctx, res_ctor, null_v, init.into(), SPRE, None) else {
        return;
    };
    if let (Some(wm), Some(hctx)) = (ctx_obj(scope, fctx, 1), ctx_hctx(scope, fctx)) {
        if let Some(s) = wm_get(scope, wm, r).and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
            let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
            s.set(scope, sk.into(), zero);
            set_str(scope, s, "type", "error");
            let hk = v8::String::new(scope, "headers").unwrap();
            if let Some(h) = s
                .get(scope, hk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                headers_set_guard(scope, hctx, h, "immutable");
            }
        }
    }
    ReturnValue::from_function_callback_info(info).set(r);
}

unsafe extern "C" fn cb_res_static_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(fctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let pre = "Failed to execute 'json' on 'Response'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    enum JsonRes<'s> {
        Ok(Option<Local<'s, v8::String>>),
        BigInt(String),
        Other(Local<'s, v8::Value>),
    }
    let global = scope.get_current_context().global(scope);
    let json_k = v8::String::new(scope, "JSON").unwrap();
    let stringify_k = v8::String::new(scope, "stringify").unwrap();
    let Some(json_obj) = global
        .get(scope, json_k.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(stringify_fn) = json_obj
        .get(scope, stringify_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let res = {
        let tc = std::pin::pin!(v8::TryCatch::new(scope));
        let mut tc = tc.init();
        let out = stringify_fn.call(&tc, json_obj.into(), &[args.get(0)]);
        if tc.has_caught() {
            let exc = tc.exception();
            tc.reset();
            if let Some(e) = exc {
                let bigint_msg = Local::<v8::Object>::try_from(e).ok().and_then(|o| {
                    let nk = v8::String::new(&tc, "name").unwrap();
                    let mk = v8::String::new(&tc, "message").unwrap();
                    let name = o
                        .get(&tc, nk.into())
                        .map(|v| v.to_rust_string_lossy(&tc))
                        .unwrap_or_default();
                    let msg = o
                        .get(&tc, mk.into())
                        .map(|v| v.to_rust_string_lossy(&tc))
                        .unwrap_or_default();
                    (name == "TypeError" && msg.contains("BigInt")).then_some(msg)
                });
                match bigint_msg {
                    Some(msg) => JsonRes::BigInt(msg),
                    None => JsonRes::Other(e),
                }
            } else {
                JsonRes::Ok(None)
            }
        } else {
            let ok_str = out.and_then(|v| Local::<v8::String>::try_from(v).ok());
            JsonRes::Ok(ok_str)
        }
    };
    let text = match res {
        JsonRes::BigInt(msg) => {
            fail(scope, &msg, Some(pre));
            return;
        }
        JsonRes::Other(e) => {
            scope.throw_exception(e);
            return;
        }
        JsonRes::Ok(Some(t)) => t,
        JsonRes::Ok(None) => {
            fail(scope, "The data is not JSON serializable", Some(pre));
            return;
        }
    };
    let rk = v8::String::new(scope, "Response").unwrap();
    let Some(res_ctor) = global.get(scope, rk.into()) else {
        return;
    };
    if let Some(r) = build_response(
        scope,
        fctx,
        res_ctor,
        text.into(),
        args.get(1),
        SPRE,
        Some("application/json"),
    ) {
        ReturnValue::from_function_callback_info(info).set(r);
    }
}

unsafe extern "C" fn cb_res_static_redirect(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(fctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let sx = "Failed to execute 'redirect' on 'Response'";
    if !require_args(scope, args.length(), 1, sx) {
        return;
    }
    let Some(raw) = dom_string(scope, args.get(0), sx) else {
        return;
    };
    let status = if args.get(1).is_undefined() {
        302
    } else {
        let Some(st) = ushort_val(scope, args.get(1), sx) else {
            return;
        };
        st
    };
    let Some(u) = parse_url(scope, &raw, sx) else {
        return;
    };
    if !matches!(status, 301 | 302 | 303 | 307 | 308) {
        throw_range_err(scope, "Invalid status code", sx);
        return;
    }
    let global = scope.get_current_context().global(scope);
    let rk = v8::String::new(scope, "Response").unwrap();
    let Some(res_ctor) = global.get(scope, rk.into()) else {
        return;
    };
    let init = v8::Object::new(scope);
    let sk = v8::String::new(scope, "status").unwrap();
    let st_v: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, status).into();
    init.set(scope, sk.into(), st_v);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let Some(r) = build_response(scope, fctx, res_ctor, null_v, init.into(), SPRE, None) else {
        return;
    };
    let href = get_str(scope, u, "href");
    if let (Some(wm), Some(hctx)) = (ctx_obj(scope, fctx, 1), ctx_hctx(scope, fctx)) {
        if let Some(s) = wm_get(scope, wm, r).and_then(|v| Local::<v8::Object>::try_from(v).ok()) {
            let hk = v8::String::new(scope, "headers").unwrap();
            if let Some(h) = s
                .get(scope, hk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                headers_add_raw(scope, hctx, h, "location", &href);
                headers_set_guard(scope, hctx, h, "immutable");
            }
        }
    }
    ReturnValue::from_function_callback_info(info).set(r);
}

unsafe extern "C" fn cb_mk_response(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(fctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(hctx) = ctx_hctx(scope, fctx) else {
        return;
    };
    let Some(sp) = ctx_obj(scope, fctx, 4) else {
        return;
    };
    let Some(r) = object_create(scope, sp) else {
        return;
    };

    let o = Local::<v8::Object>::try_from(args.get(1)).unwrap_or_else(|_| v8::Object::new(scope));
    let u: Local<v8::Value> = v8::undefined(scope).into();
    let Some(headers) = headers_make(scope, hctx, u, "response", SPRE) else {
        return;
    };
    let hk = v8::String::new(scope, "headers").unwrap();
    if let Some(src) = o
        .get(scope, hk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(keys) = src.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) {
            for i in 0..keys.length() {
                if let Some(kv) = keys.get_index(scope, i) {
                    if let Some(val) = src.get(scope, kv) {
                        let ks = kv.to_rust_string_lossy(scope);
                        let vs = val.to_rust_string_lossy(scope);
                        headers_add_lenient(scope, hctx, headers, &ks, &vs);
                    }
                }
            }
        }
    }
    headers_set_guard(scope, hctx, headers, "immutable");
    let body_arg = args.get(0);
    let global = scope.get_current_context().global(scope);
    let body_o = if body_arg.is_null_or_undefined() {
        None
    } else if is_instance_of_global(scope, global, body_arg, "ReadableStream") {
        let b = v8::Object::new(scope);
        let sk = v8::String::new(scope, "stream").unwrap();
        b.set(scope, sk.into(), body_arg);
        Some(b)
    } else if body_arg.is_string() {
        let s = body_arg.to_rust_string_lossy(scope);
        let u8a = encode_utf8(scope, &s);
        Some(make_bytes_body(scope, u8a))
    } else if let Ok(u8a) = Local::<v8::Uint8Array>::try_from(body_arg) {
        Some(make_bytes_body(scope, u8a))
    } else {
        let u8a = to_bytes_u8(scope, body_arg);
        Some(make_bytes_body(scope, u8a))
    };
    let rec = make_rec(scope, body_o);

    let slot = v8::Object::new(scope);
    let sk = v8::String::new(scope, "status").unwrap();
    let st_v = o
        .get(scope, sk.into())
        .filter(|v| !v.is_undefined())
        .unwrap_or_else(|| v8::Integer::new(scope, 200).into());
    slot.set(scope, sk.into(), st_v);
    let stk = v8::String::new(scope, "statusText").unwrap();
    let stt = o
        .get(scope, stk.into())
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| v8::String::new(scope, "").unwrap().into());
    slot.set(scope, stk.into(), stt);
    slot.set(scope, hk.into(), headers.into());
    let rk = v8::String::new(scope, "rec").unwrap();
    slot.set(scope, rk.into(), rec.into());
    let tk = v8::String::new(scope, "type").unwrap();
    let tv = o
        .get(scope, tk.into())
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| v8::String::new(scope, "default").unwrap().into());
    slot.set(scope, tk.into(), tv);
    let uk = v8::String::new(scope, "url").unwrap();
    let uv = o
        .get(scope, uk.into())
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| v8::String::new(scope, "").unwrap().into());
    slot.set(scope, uk.into(), uv);
    let redk = v8::String::new(scope, "redirected").unwrap();
    let redb = o
        .get(scope, redk.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let redv: Local<v8::Value> = v8::Boolean::new(scope, redb).into();
    slot.set(scope, redk.into(), redv);

    if let Some(wm) = ctx_obj(scope, fctx, 1) {
        wm_set(scope, wm, r.into(), slot.into());
    }
    ReturnValue::from_function_callback_info(info).set(r.into());
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn def_getter_key(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &super::finalize::ObjHelpers<'_>,
    proto: Local<v8::Object>,
    fctx: Local<v8::Array>,
    prop: &str,
    cb: RawCb,
    tag: Local<v8::Value>,
) {
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, tag);
    pair.set_index(scope, 1, fctx.into());
    let slot = alloc_patch_slot(scope, global, pair.into());
    if let Some(g) = make_native_fn(scope, cb, &format!("get {prop}"), 0, Some(slot)) {
        let k: Local<Name> = v8::String::new(scope, prop).unwrap().into();
        define_accessor(scope, h, proto, k, Some(g), None, true, true);
    }
}

fn def_body_methods(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    proto: Local<v8::Object>,
    fctx: Local<v8::Array>,
    is_res: i32,
) {
    let def_async = |sc: &mut v8::PinScope<'_, '_>, name: &str, kind: i32| {
        let t = v8::Array::new(sc, 3);
        t.set_index(sc, 0, v8::Integer::new(sc, is_res).into());
        t.set_index(sc, 1, v8::Integer::new(sc, kind).into());
        t.set_index(sc, 2, fctx.into());
        let sl = alloc_patch_slot(sc, global, t.into());
        define_method_on(sc, proto, name, 0, cb_body_async_method, Some(sl));
    };
    def_async(scope, "arrayBuffer", 0);
    def_async(scope, "blob", 1);
    {
        let p = v8::Array::new(scope, 2);
        p.set_index(scope, 0, v8::Integer::new(scope, is_res).into());
        p.set_index(scope, 1, fctx.into());
        let sl = alloc_patch_slot(scope, global, p.into());
        define_method_on(scope, proto, "clone", 0, cb_body_clone, Some(sl));
    }
    def_async(scope, "formData", 2);
    def_async(scope, "json", 3);
    def_async(scope, "text", 4);
}

pub fn install_fetchapi_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some(hctx) = install_headers_api(scope, global) else {
        return;
    };
    let (Some(req_wm), Some(res_wm)) = (new_weak_map(scope, global), new_weak_map(scope, global))
    else {
        return;
    };

    let fctx = v8::Array::new(scope, 5);
    fctx.set_index(scope, 0, req_wm.into());
    fctx.set_index(scope, 1, res_wm.into());
    fctx.set_index(scope, 2, hctx.into());
    let fctx_slot = alloc_patch_slot(scope, global, fctx.into());

    // Request
    let Some((req_ctor, rp)) = build_iface(
        scope,
        global,
        "Request",
        1,
        cb_req_ctor_ext,
        Some(fctx_slot),
    ) else {
        return;
    };
    fctx.set_index(scope, 3, rp.into());
    for m in ["method", "url", "headers"] {
        let mk: Local<v8::Value> = v8::String::new(scope, m).unwrap().into();
        def_getter_key(scope, global, &h, rp, fctx, m, cb_req_getter, mk);
    }
    let t1: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    def_getter_key(
        scope,
        global,
        &h,
        rp,
        fctx,
        "destination",
        cb_req_getter,
        t1,
    );
    for m in [
        "referrer",
        "referrerPolicy",
        "mode",
        "credentials",
        "cache",
        "redirect",
        "integrity",
        "keepalive",
        "signal",
    ] {
        let mk: Local<v8::Value> = v8::String::new(scope, m).unwrap().into();
        def_getter_key(scope, global, &h, rp, fctx, m, cb_req_getter, mk);
    }
    let t2: Local<v8::Value> = v8::Integer::new(scope, 2).into();
    let t3: Local<v8::Value> = v8::Integer::new(scope, 3).into();
    let t4: Local<v8::Value> = v8::Integer::new(scope, 4).into();
    let t5: Local<v8::Value> = v8::Integer::new(scope, 5).into();
    let t6: Local<v8::Value> = v8::Integer::new(scope, 6).into();
    def_getter_key(scope, global, &h, rp, fctx, "duplex", cb_req_getter, t2);
    def_getter_key(
        scope,
        global,
        &h,
        rp,
        fctx,
        "isHistoryNavigation",
        cb_req_getter,
        t3,
    );
    def_getter_key(scope, global, &h, rp, fctx, "bodyUsed", cb_req_getter, t5);
    def_body_methods(scope, global, rp, fctx, 0);
    def_getter_key(
        scope,
        global,
        &h,
        rp,
        fctx,
        "targetAddressSpace",
        cb_req_getter,
        t4,
    );
    def_getter_key(
        scope,
        global,
        &h,
        rp,
        fctx,
        "isReloadNavigation",
        cb_req_getter,
        t3,
    );
    def_getter_key(scope, global, &h, rp, fctx, "body", cb_req_getter, t6);
    {
        let t = v8::Array::new(scope, 3);
        t.set_index(scope, 0, v8::Integer::new(scope, 0).into());
        t.set_index(scope, 1, v8::Integer::new(scope, 5).into());
        t.set_index(scope, 2, fctx.into());
        let sl = alloc_patch_slot(scope, global, t.into());
        define_method_on(scope, rp, "bytes", 0, cb_body_async_method, Some(sl));
        let p = v8::Array::new(scope, 2);
        p.set_index(scope, 0, v8::Integer::new(scope, 0).into());
        p.set_index(scope, 1, fctx.into());
        let sl2 = alloc_patch_slot(scope, global, p.into());
        define_method_on(scope, rp, "textStream", 0, cb_body_textstream, Some(sl2));
    }
    seal_iface(scope, req_ctor, rp);

    // Response
    let Some((res_ctor, sp)) =
        build_iface(scope, global, "Response", 0, cb_res_ctor, Some(fctx_slot))
    else {
        return;
    };
    fctx.set_index(scope, 4, sp.into());
    for m in ["type", "url", "redirected", "status"] {
        let mk: Local<v8::Value> = v8::String::new(scope, m).unwrap().into();
        def_getter_key(scope, global, &h, sp, fctx, m, cb_res_getter, mk);
    }
    let rt1: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    let rt2: Local<v8::Value> = v8::Integer::new(scope, 2).into();
    let rt3: Local<v8::Value> = v8::Integer::new(scope, 3).into();
    def_getter_key(scope, global, &h, sp, fctx, "ok", cb_res_getter, rt1);
    for m in ["statusText", "headers"] {
        let mk: Local<v8::Value> = v8::String::new(scope, m).unwrap().into();
        def_getter_key(scope, global, &h, sp, fctx, m, cb_res_getter, mk);
    }
    def_getter_key(scope, global, &h, sp, fctx, "body", cb_res_getter, rt2);
    def_getter_key(scope, global, &h, sp, fctx, "bodyUsed", cb_res_getter, rt3);
    def_body_methods(scope, global, sp, fctx, 1);
    {
        let t = v8::Array::new(scope, 3);
        t.set_index(scope, 0, v8::Integer::new(scope, 1).into());
        t.set_index(scope, 1, v8::Integer::new(scope, 5).into());
        t.set_index(scope, 2, fctx.into());
        let sl = alloc_patch_slot(scope, global, t.into());
        define_method_on(scope, sp, "bytes", 0, cb_body_async_method, Some(sl));
        let p = v8::Array::new(scope, 2);
        p.set_index(scope, 0, v8::Integer::new(scope, 1).into());
        p.set_index(scope, 1, fctx.into());
        let sl2 = alloc_patch_slot(scope, global, p.into());
        define_method_on(scope, sp, "textStream", 0, cb_body_textstream, Some(sl2));
    }
    seal_iface(scope, res_ctor, sp);

    define_method_on(
        scope,
        res_ctor,
        "error",
        0,
        cb_res_static_error,
        Some(fctx_slot),
    );
    define_method_on(
        scope,
        res_ctor,
        "json",
        1,
        cb_res_static_json,
        Some(fctx_slot),
    );
    define_method_on(
        scope,
        res_ctor,
        "redirect",
        1,
        cb_res_static_redirect,
        Some(fctx_slot),
    );

    for (name, len, cb) in [
        ("__diting_mkResponse", 2, cb_mk_response as RawCb),
        ("__diting_reqTake", 1, cb_req_take as RawCb),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, len, Some(fctx_slot)) {
            let k = v8::String::new(scope, name).unwrap();
            let _ =
                global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
            push_hide_list(scope, global, name);
        }
    }
}
