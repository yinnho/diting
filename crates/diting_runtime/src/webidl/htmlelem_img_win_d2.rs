//! Phase D2a split partner: `Image` & `Audio` constructors/state loaders
//! (`__diting_imgState`, `__diting_attachImgState`) and body-window reflecting
//! `on*` event handlers (`_BODY_WINDOW_EVENT_SET`, `_bodyWindowInline`,
//! `__diting_installWindowOnHandlers`).

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyDescriptor, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::set_bool;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, mark_native, new_weak_map, read_patch_slot, wm_set, RawCb,
};
use super::htmlelem_core_d2::push_hide_list;
use super::htmlelem_media_img_d2::{base64_encode_u8, dispatch_simple_ev};
use super::svg_values_d1q::{
    el_get_attr, el_set_attr, get_num, set_num, svg_dacc, svg_proto, svg_throw_type,
};

// ---------- Image & Audio ---------------------------------------------------

fn dims_from_b64(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    b64: &str,
) -> String {
    v8::tc_scope!(let tc, scope);
    let Some(ops) =
        get_prop(tc, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return "{}".to_string();
    };
    let bv = v8_str(tc, b64);
    call_method(tc, ops, "op_image_info", &[bv.into()])
        .and_then(|v| v.to_string(tc))
        .map(|s| s.to_rust_string_lossy(tc))
        .unwrap_or_else(|| "{}".to_string())
}

fn img_succeed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    dims_json: &str,
) {
    set_bool(scope, st, "complete", true);
    {
        v8::tc_scope!(let tc, scope);
        let ds = v8_str(
            tc,
            if dims_json.is_empty() {
                "{}"
            } else {
                dims_json
            },
        );
        if let Some(d_obj) =
            v8::json::parse(tc, ds).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(dw) = get_num(tc, d_obj, "width").filter(|&w| w > 0.0) {
                let dh = get_num(tc, d_obj, "height").unwrap_or(0.0);
                set_num(tc, st, "naturalWidth", dw);
                set_num(tc, st, "naturalHeight", dh);
            }
        }
    }
    let nw = get_num(scope, img, "naturalWidth")
        .filter(|&v| v != 0.0 && !v.is_nan())
        .or_else(|| get_num(scope, img, "width").filter(|&v| v != 0.0 && !v.is_nan()))
        .unwrap_or(0.0);
    let nh = get_num(scope, img, "naturalHeight")
        .filter(|&v| v != 0.0 && !v.is_nan())
        .or_else(|| get_num(scope, img, "height").filter(|&v| v != 0.0 && !v.is_nan()))
        .unwrap_or(0.0);
    set_num(scope, st, "naturalWidth", nw);
    set_num(scope, st, "naturalHeight", nh);
    v8::tc_scope!(let tc, scope);
    dispatch_simple_ev(tc, global, img, "load");
}

fn img_fail(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) {
    set_bool(scope, st, "complete", false);
    v8::tc_scope!(let tc, scope);
    dispatch_simple_ev(tc, global, img, "error");
}

// ctx = [img, st, fullUrl, is_blob_bool]
pub(super) unsafe extern "C" fn cb_img_timer_data_blob(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(img) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(st) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let full_url = ctx
        .get_index(scope, 2)
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let is_blob = ctx
        .get_index(scope, 3)
        .is_some_and(|v| v.boolean_value(scope));
    let global = scope.get_current_context().global(scope);
    if !is_blob {
        let b64 = full_url.split_once(',').map(|(_, p)| p).unwrap_or("");
        let dj = dims_from_b64(scope, global, b64);
        img_succeed(scope, global, img, st, &dj);
        return;
    }
    let Some(u8a) = get_prop(scope, global, "__blobObjs")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|bo| get_prop(scope, bo, &full_url))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|b| get_prop(scope, b, "_bytes"))
        .and_then(|v| Local::<v8::Uint8Array>::try_from(v).ok())
    else {
        img_fail(scope, global, img, st);
        return;
    };
    let mut bytes = vec![0u8; u8a.byte_length()];
    u8a.copy_contents(&mut bytes);
    let dj = dims_from_b64(scope, global, &base64_encode_u8(&bytes));
    img_succeed(scope, global, img, st, &dj);
}

// ctx = [img, st, fullUrl, pageOrigin, start_t, isCors, seq]
pub(super) unsafe extern "C" fn cb_img_fetch_start(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(img) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(st) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(full_url) = ctx.get_index(scope, 2) else {
        return;
    };
    let Some(page_origin) = ctx.get_index(scope, 3) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(check) = get_prop(scope, global, "__diting_checkElementCsp")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let kind_v = v8_str(scope, "img");
        v8::tc_scope!(let tc, scope);
        let allowed = check
            .call(tc, global.into(), &[kind_v.into(), full_url])
            .is_none_or(|v| v.boolean_value(tc));
        if !allowed {
            img_fail(tc, global, img, st);
            rv.set(v8_str(tc, "__diting_csp_blocked").into());
            return;
        }
    }
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let co_attr = el_get_attr(scope, img, "crossorigin");
    let (mode_str, cred_str) = match co_attr.as_deref() {
        Some(v) if v.trim().eq_ignore_ascii_case("use-credentials") => ("cors", "include"),
        Some(_) => ("cors", "same-origin"),
        None => ("no-cors", "include"),
    };
    let get_s = v8_str(scope, "GET");
    let hdr_s = v8_str(
        scope,
        "{\"__diting_resource_type\":\"Image\",\"Sec-Fetch-Dest\":\"image\"}",
    );
    let empty_s = v8_str(scope, "");
    let mode_s = v8_str(scope, mode_str);
    let cred_s = v8_str(scope, cred_str);
    let ref_s = v8_str(scope, "\0about:client");
    if let Some(p) = call_method(
        scope,
        ops,
        "op_fetch_url",
        &[
            full_url,
            get_s.into(),
            hdr_s.into(),
            empty_s.into(),
            page_origin,
            mode_s.into(),
            cred_s.into(),
            ref_s.into(),
        ],
    ) {
        rv.set(p);
    }
}

pub(super) unsafe extern "C" fn cb_img_fetch_ok(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(img) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(st) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(raw_str) = args.get(0).to_string(scope) {
        if raw_str.to_rust_string_lossy(scope) == "__diting_csp_blocked" {
            return;
        }
    }
    let req_seq = ctx
        .get_index(scope, 6)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let cur_seq = get_num(scope, st, "_seq").unwrap_or(0.0);
    if req_seq != 0.0 && cur_seq != req_seq {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let mut ok = false;
    let mut body_b64 = String::new();
    let parsed_obj = args
        .get(0)
        .to_string(scope)
        .and_then(|raw_s| {
            v8::tc_scope!(let tc, scope);
            v8::json::parse(tc, raw_s)
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(parsed) = parsed_obj {
        let status_code = get_prop(scope, parsed, "status")
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        ok = (200..=299).contains(&status_code);
        body_b64 = get_prop(scope, parsed, "bodyBase64")
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let is_cors = ctx
            .get_index(scope, 5)
            .is_some_and(|v| v.boolean_value(scope));
        if !is_cors {
            let page_origin = ctx
                .get_index(scope, 3)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let full_url_s = ctx
                .get_index(scope, 2)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let is_cross = {
                v8::tc_scope!(let tc, scope);
                get_prop(tc, global, "URL")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    .and_then(|uc| {
                        let uv = v8_str(tc, &full_url_s);
                        uc.new_instance(tc, &[uv.into()])
                    })
                    .and_then(|uo| get_prop(tc, uo, "origin"))
                    .map(|v| v.to_rust_string_lossy(tc))
                    .is_some_and(|o| !o.is_empty() && o != page_origin)
            };
            if is_cross {
                set_bool(scope, parsed, "isOpaqueNoCors", true);
            }
        }
    }
    if let Some(full_url_v) = ctx.get_index(scope, 2).filter(|v| v.is_string()) {
        let start_t = ctx
            .get_index(scope, 4)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let stv = v8::Number::new(scope, start_t);
        let init_v = v8_str(scope, "img");
        let parsed_v: Local<v8::Value> = parsed_obj
            .map(|p| p.into())
            .unwrap_or_else(|| v8::null(scope).into());
        v8::tc_scope!(let tc, scope);
        let _ = call_global(
            tc,
            global,
            "__recordFetchTiming",
            &[stv.into(), full_url_v, init_v.into(), parsed_v],
        );
    }
    if ok {
        let dj = dims_from_b64(scope, global, &body_b64);
        img_succeed(scope, global, img, st, &dj);
    } else {
        img_fail(scope, global, img, st);
    }
}

pub(super) unsafe extern "C" fn cb_img_fetch_err(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(img) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(st) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    img_fail(scope, global, img, st);
}

// data = [img, st]
pub(super) unsafe extern "C" fn cb_img_st_load(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(pair) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(img) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(st) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(src) = el_get_attr(scope, img, "src").filter(|s| !s.is_empty()) else {
        return;
    };
    set_bool(scope, st, "complete", false);
    let global = scope.get_current_context().global(scope);
    let src_v = v8_str(scope, &src);
    let full_url = call_global(scope, global, "_resolveUrl", &[src_v.into()])
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or(src);

    if full_url.starts_with("data:") || full_url.starts_with("blob:") {
        let is_blob = full_url.starts_with("blob:");
        let ctx = v8::Array::new(scope, 4);
        ctx.set_index(scope, 0, img.into());
        ctx.set_index(scope, 1, st.into());
        let fuv = v8_str(scope, &full_url);
        let ibv = v8::Boolean::new(scope, is_blob);
        ctx.set_index(scope, 2, fuv.into());
        ctx.set_index(scope, 3, ibv.into());
        if let Some(cb) = v8::Function::builder_raw(cb_img_timer_data_blob)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            let z = v8::Integer::new(scope, 0);
            let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
        }
        return;
    }

    let page_origin = {
        v8::tc_scope!(let tc, scope);
        let cmd = v8_str(tc, "document_url");
        let raw = call_global(tc, global, "_domParse", &[cmd.into()])
            .filter(|v| v.boolean_value(tc))
            .and_then(|v| v.to_string(tc))
            .map(|s| s.to_rust_string_lossy(tc))
            .unwrap_or_else(|| "about:blank".to_string());
        get_prop(tc, global, "URL")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|uc| {
                let uv = v8_str(tc, &raw);
                uc.new_instance(tc, &[uv.into()])
            })
            .and_then(|uo| get_prop(tc, uo, "origin"))
            .and_then(|v| v.to_string(tc))
            .map(|s| s.to_rust_string_lossy(tc))
            .unwrap_or_default()
    };

    let next_seq = get_num(scope, st, "_seq").unwrap_or(0.0) + 1.0;
    set_num(scope, st, "_seq", next_seq);
    let is_cors = el_get_attr(scope, img, "crossorigin").is_some();

    let ctx = v8::Array::new(scope, 7);
    ctx.set_index(scope, 0, img.into());
    ctx.set_index(scope, 1, st.into());
    let fuv = v8_str(scope, &full_url);
    let pov = v8_str(scope, &page_origin);
    ctx.set_index(scope, 2, fuv.into());
    ctx.set_index(scope, 3, pov.into());
    let start_t = get_prop(scope, global, "performance")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| call_method(scope, p, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    ctx.set_index(scope, 4, v8::Number::new(scope, start_t).into());
    ctx.set_index(scope, 5, v8::Boolean::new(scope, is_cors).into());
    ctx.set_index(scope, 6, v8::Number::new(scope, next_seq).into());

    let Some(res0) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let p0 = res0.get_promise(scope);
    let u = v8::undefined(scope);
    let _ = res0.resolve(scope, u.into());
    let (Some(f_start), Some(f_ok), Some(f_err)) = (
        v8::Function::builder_raw(cb_img_fetch_start)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
        v8::Function::builder_raw(cb_img_fetch_ok)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
        v8::Function::builder_raw(cb_img_fetch_err)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
    ) else {
        return;
    };
    if let Some(p1) = p0.then(scope, f_start) {
        let _ = p1.then2(scope, f_ok, f_err);
    }
}

fn attach_img_state_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    w_arg: Local<'_, v8::Value>,
    h_arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let wm = get_prop(scope, global, "__diting_imgState")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let st = v8::Object::new(scope);
    set_bool(scope, st, "complete", true);
    set_num(scope, st, "naturalWidth", 0.0);
    set_num(scope, st, "naturalHeight", 0.0);
    let w_v: Local<v8::Value> = if w_arg.is_undefined() {
        v8::null(scope).into()
    } else {
        let u = w_arg.uint32_value(scope)?;
        v8::Integer::new_from_unsigned(scope, u).into()
    };
    let h_v: Local<v8::Value> = if h_arg.is_undefined() {
        v8::null(scope).into()
    } else {
        let u = h_arg.uint32_value(scope)?;
        v8::Integer::new_from_unsigned(scope, u).into()
    };
    set_prop(scope, st, "w", w_v);
    set_prop(scope, st, "h", h_v);
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, img.into());
    pair.set_index(scope, 1, st.into());
    if let Some(load_fn) = v8::Function::builder_raw(cb_img_st_load)
        .data(pair.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        set_prop(scope, st, "load", load_fn.into());
    }
    wm_set(scope, wm, img.into(), st.into());
    Some(st)
}

pub(super) unsafe extern "C" fn cb_attach_img_state_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(img) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    if let Some(st) = attach_img_state_impl(scope, global, img, args.get(1), args.get(2)) {
        rv.set(st.into());
    }
}

pub(super) unsafe extern "C" fn cb_image_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.new_target().is_undefined() {
        svg_throw_type(
            scope,
            "Failed to construct 'Image': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let tag = v8_str(scope, "img");
    let Some(img) = call_method(scope, doc, "createElement", &[tag.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let w_arg = args.get(0);
    let h_arg = args.get(1);
    let Some(st) = attach_img_state_impl(scope, global, img, w_arg, h_arg) else {
        return;
    };
    if !w_arg.is_undefined() {
        if let Some(u) = get_prop(scope, st, "w").and_then(|v| v.uint32_value(scope)) {
            el_set_attr(scope, img, "width", &u.to_string());
        }
    }
    if !h_arg.is_undefined() {
        if let Some(u) = get_prop(scope, st, "h").and_then(|v| v.uint32_value(scope)) {
            el_set_attr(scope, img, "height", &u.to_string());
        }
    }
    rv.set(img.into());
}

pub(super) unsafe extern "C" fn cb_audio_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.new_target().is_undefined() {
        svg_throw_type(
            scope,
            "Failed to construct 'Audio': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(doc) =
        get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let tag = v8_str(scope, "audio");
    let Some(aud) = call_method(scope, doc, "createElement", &[tag.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    el_set_attr(scope, aud, "preload", "auto");
    let src = args.get(0);
    if !src.is_undefined() {
        let Some(s_js) = src.to_string(scope) else {
            return;
        };
        let s = s_js.to_rust_string_lossy(scope);
        el_set_attr(scope, aud, "src", &s);
    }
    rv.set(aud.into());
}

// ---------- Body-Window reflecting on* cluster ------------------------------

const BODY_WIN_EVENTS: [&str; 24] = [
    "afterprint",
    "beforeprint",
    "beforeunload",
    "blur",
    "error",
    "focus",
    "gamepadconnected",
    "gamepaddisconnected",
    "hashchange",
    "languagechange",
    "load",
    "message",
    "messageerror",
    "offline",
    "online",
    "pagehide",
    "pageshow",
    "popstate",
    "rejectionhandled",
    "resize",
    "scroll",
    "storage",
    "unhandledrejection",
    "unload",
];

fn body_window_inline<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(body) = get_prop(scope, global, "document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "body"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let is_body = get_prop(scope, body, "localName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| matches!(s.to_rust_string_lossy(scope).as_str(), "body" | "frameset"));
        if is_body {
            if let Some(res) = call_global(
                scope,
                global,
                "__diting_resolveInlineHandler",
                &[body.into(), key],
            ) {
                return res;
            }
        }
    }
    v8::null(scope).into()
}

pub(crate) fn sync_body_frameset_inline_handler(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    attr_name: &str,
    ks: Local<'_, v8::Value>,
    was_present: bool,
) {
    let is_body_or_fs = get_prop(scope, el, "localName")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| matches!(s.to_rust_string_lossy(scope).as_str(), "body" | "frameset"));
    if !is_body_or_fs {
        return;
    }
    let is_main_doc = get_prop(scope, global, "document").is_some_and(|md| {
        get_prop(scope, el, "ownerDocument").is_some_and(|od| od.strict_equals(md))
    });
    if !is_main_doc {
        return;
    }
    let ev_name_str = &attr_name[2..];
    let ev_name = v8_str(scope, ev_name_str);
    let in_body_set = get_prop(scope, global, "_BODY_WINDOW_EVENT_SET")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        .is_some_and(|set| set.has(scope, ev_name.into()).unwrap_or(false));
    if !in_body_set {
        return;
    }
    let store = get_prop(scope, global, "__windowOnHandlers")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| {
            let s = v8::Object::new(scope);
            set_prop(scope, global, "__windowOnHandlers", s.into());
            s
        });
    let g = scope.get_current_context().global(scope);
    if was_present {
        let compiled = call_global(
            scope,
            global,
            "__diting_resolveInlineHandler",
            &[el.into(), ks],
        )
        .filter(|v| v.is_function())
        .unwrap_or_else(|| v8::null(scope).into());
        let _ = store.set(scope, ks, compiled);
        crate::native::event_target::sync_on_handler_listener(scope, g, ev_name_str, compiled);
    } else {
        let nl: Local<v8::Value> = v8::null(scope).into();
        let _ = store.delete(scope, ks);
        crate::native::event_target::sync_on_handler_listener(scope, g, ev_name_str, nl);
    }
}

pub(super) unsafe extern "C" fn cb_body_win_inline_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    rv.set(body_window_inline(scope, global, args.get(0)));
}

pub(super) unsafe extern "C" fn cb_body_win_on_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(key_v) = read_patch_slot(scope, args.data()) else {
        rv.set_null();
        return;
    };
    if let Ok(key_nm) = Local::<Name>::try_from(key_v) {
        if let Some(store) = get_prop(scope, global, "__windowOnHandlers")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if store.has_own_property(scope, key_nm).unwrap_or(false) {
                if let Some(hit) = store.get(scope, key_v) {
                    rv.set(hit);
                    return;
                }
            }
        }
    }
    rv.set(body_window_inline(scope, global, key_v));
}

pub(super) unsafe extern "C" fn cb_plain_win_on_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(key_v) = read_patch_slot(scope, args.data()) else {
        rv.set_null();
        return;
    };
    if let Ok(key_nm) = Local::<Name>::try_from(key_v) {
        if let Some(store) = get_prop(scope, global, "__windowOnHandlers")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if store.has_own_property(scope, key_nm).unwrap_or(false) {
                if let Some(hit) = store.get(scope, key_v) {
                    rv.set(hit);
                    return;
                }
            }
        }
    }
    rv.set_null();
}

pub(super) unsafe extern "C" fn cb_body_win_on_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(key_v) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let fn_v: Local<v8::Value> = if args.get(0).is_function() {
        crate::native::event_target::stamp_incumbent_on_handler(scope, args.get(0));
        args.get(0)
    } else {
        v8::null(scope).into()
    };
    let store = get_prop(scope, global, "__windowOnHandlers")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| {
            let s = v8::Object::new(scope);
            set_prop(scope, global, "__windowOnHandlers", s.into());
            s
        });
    let _ = store.set(scope, key_v, fn_v);
    let prop = key_v.to_rust_string_lossy(scope);
    if let Some(ev_name) = prop.strip_prefix("on") {
        crate::native::event_target::sync_on_handler_listener(scope, global, ev_name, fn_v);
    }
}

pub(super) unsafe extern "C" fn cb_install_win_on_handlers(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(names_arr) = get_prop(scope, global, "_WINDOW_EVENT_NAMES")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let body_set = get_prop(scope, global, "_BODY_WINDOW_EVENT_SET")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok());
    let get_k = v8_str(scope, "get");

    for i in 0..names_arr.length() {
        let Some(nv) = names_arr.get_index(scope, i) else {
            continue;
        };
        let Some(ns) = nv.to_string(scope) else {
            continue;
        };
        let n_str = ns.to_rust_string_lossy(scope);
        let key_str = format!("on{n_str}");
        let key_v = v8_str(scope, &key_str);
        let key_nm: Local<Name> = key_v.into();

        if let Some(cur_d) = global
            .get_own_property_descriptor(scope, key_nm)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let has_get = cur_d.has(scope, get_k.into()).unwrap_or(false);
            let val_is_fn = get_prop(scope, cur_d, "value").is_some_and(|v| v.is_function());
            if !has_get && val_is_fn {
                continue;
            }
        }

        let is_body_refl = body_set.and_then(|s| s.has(scope, nv)).unwrap_or(false);
        let slot = alloc_patch_slot(scope, global, key_v.into());
        let g_cb: RawCb = if is_body_refl {
            cb_body_win_on_get
        } else {
            cb_plain_win_on_get
        };
        let (Some(gfn), Some(sfn)) = (
            make_native_fn(scope, g_cb, "get", 0, Some(slot)),
            make_native_fn(scope, cb_body_win_on_set, "set", 1, Some(slot)),
        ) else {
            continue;
        };
        let mut d = PropertyDescriptor::new_from_get_set(gfn.into(), sfn.into());
        if is_body_refl {
            d.set_enumerable(true);
        }
        d.set_configurable(true);
        let _ = global.define_property(scope, key_nm, &d);
    }
}

pub(super) fn install_image_audio_and_body_win(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    // Image & Audio
    if get_prop(scope, global, "Image").is_none_or(|v| v.is_undefined()) {
        if let Some(wm) = new_weak_map(scope, global) {
            install_hidden_val(scope, global, "__diting_imgState", wm.into());
        }
        if let Some(af) = make_native_fn(scope, cb_attach_img_state_fn, "", 3, None) {
            install_hidden_val(scope, global, "__diting_attachImgState", af.into());
        }
        if let Some(img_c) = v8::Function::builder_raw(cb_image_ctor)
            .length(0)
            .build(scope)
        {
            let nm = v8_str(scope, "Image");
            img_c.set_name(nm);
            mark_native(scope, global, img_c);
            if let Some((_, img_p)) = svg_proto(scope, global, "HTMLImageElement") {
                let co: Local<v8::Object> = img_c.into();
                set_prop(scope, co, "prototype", img_p.into());
            }
            set_prop(scope, global, "Image", img_c.into());
        }
    }

    if get_prop(scope, global, "Audio").is_none_or(|v| v.is_undefined()) {
        if let Some(aud_c) = v8::Function::builder_raw(cb_audio_ctor)
            .length(0)
            .build(scope)
        {
            let nm = v8_str(scope, "Audio");
            aud_c.set_name(nm);
            mark_native(scope, global, aud_c);
            if let Some((_, aud_p)) = svg_proto(scope, global, "HTMLAudioElement") {
                let co: Local<v8::Object> = aud_c.into();
                set_prop(scope, co, "prototype", aud_p.into());
            }
            set_prop(scope, global, "Audio", aud_c.into());
        }
    }

    // Body-Window reflecting on* cluster
    let bw_set = v8::Set::new(scope);
    for ev in BODY_WIN_EVENTS {
        let es = v8_str(scope, ev);
        let _ = bw_set.add(scope, es.into());
    }
    install_hidden_val(scope, global, "_BODY_WINDOW_EVENT_SET", bw_set.into());
    push_hide_list(scope, global, "_BODY_WINDOW_EVENT_SET");

    if let Some(bi_fn) = make_native_fn(scope, cb_body_win_inline_fn, "_bodyWindowInline", 1, None)
    {
        install_hidden_val(scope, global, "_bodyWindowInline", bi_fn.into());
        push_hide_list(scope, global, "_bodyWindowInline");
    }
    if let Some(iw_fn) = make_native_fn(scope, cb_install_win_on_handlers, "", 0, None) {
        install_hidden_val(
            scope,
            global,
            "__diting_installWindowOnHandlers",
            iw_fn.into(),
        );
    }

    for iface in ["HTMLBodyElement", "HTMLFrameSetElement"] {
        if let Some((_, body_p)) = svg_proto(scope, global, iface) {
            for ev in BODY_WIN_EVENTS {
                let on_k = format!("on{ev}");
                let kv = v8_str(scope, &on_k);
                let slot = alloc_patch_slot(scope, global, kv.into());
                svg_dacc(
                    scope,
                    body_p,
                    &on_k,
                    cb_body_win_on_get,
                    Some(cb_body_win_on_set),
                    Some(slot),
                );
            }
        }
    }
}

pub(super) fn eval_valid_invalid_pseudo(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    want_valid: bool,
) -> Option<bool> {
    let ln = get_prop(scope, el, "localName")
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if matches!(ln.as_str(), "input" | "select" | "textarea" | "button") {
        let wv = get_prop(scope, el, "willValidate").is_some_and(|v| v.boolean_value(scope));
        if !wv {
            return Some(false);
        }
        let valid = get_prop(scope, el, "validity")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|vs| get_prop(scope, vs, "valid"))
            .is_some_and(|v| v.boolean_value(scope));
        return Some(if want_valid { valid } else { !valid });
    }
    if matches!(ln.as_str(), "form" | "fieldset") {
        let sel = v8_str(scope, "input, select, textarea, button");
        let list = call_method(scope, el, "querySelectorAll", &[sel.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let mut all_valid = true;
        if let Some(lo) = list {
            let len = get_prop(scope, lo, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            for i in 0..len {
                if let Some(ctrl) = lo
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if get_prop(scope, ctrl, "willValidate").is_some_and(|v| v.boolean_value(scope))
                    {
                        let ok = get_prop(scope, ctrl, "validity")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|vs| get_prop(scope, vs, "valid"))
                            .is_some_and(|v| v.boolean_value(scope));
                        if !ok {
                            all_valid = false;
                            break;
                        }
                    }
                }
            }
        }
        return Some(if want_valid { all_valid } else { !all_valid });
    }
    Some(false)
}
