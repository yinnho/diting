//! Split partner: `Image` & `Audio` constructors/state loaders
//! (`__diting_imgState`, `__diting_attachImgState`) and body-window reflecting
//! `on*` event handlers (`_BODY_WINDOW_EVENT_SET`, `_bodyWindowInline`,
//! `__diting_installWindowOnHandlers`).

use crate::webidl::core::v8_helpers::{priv_set_fn, rv_opt};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_bool, idx_f64, idx_obj, idx_str_lossy, priv_call, priv_get, priv_set,
    prop_arr, prop_bool, prop_fn, prop_i32, prop_obj, prop_set, prop_to_str, prop_u32, webidl_cb,
};
use v8::{Local, Name, PropertyDescriptor};

use super::htmlelem_core::push_hide_list;
use super::htmlelem_media_img::{base64_encode_u8, dispatch_simple_ev};
use crate::webidl::crypto::crypto_keys::set_bool;
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{make_native_fn, mark_native, RawCb};
use crate::webidl::svg::svg_values::{
    el_get_attr, el_set_attr, get_num, set_num, svg_dacc, svg_proto, svg_throw_type,
};

pub(crate) const PRIV_IMG_STATE: &[u8] = b"diting#img_state";

webidl_cb!(pub(crate) fn cb_img_state_lookup(scope, args, mut rv) {
    rv_opt(&mut rv, as_obj(args.get(0)).and_then(|o| priv_get(scope, o, PRIV_IMG_STATE)));
});

// ---------- Image & Audio ---------------------------------------------------

fn dims_from_b64(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    b64: &str,
) -> Option<(f64, f64)> {
    v8::tc_scope!(let tc, scope);
    let ops = prop_obj(tc, global, "_OPS")?;
    let bv = v8_str(tc, b64);
    let raw = call_method(tc, ops, "op_image_info", &[bv.into()])?;
    let d_obj = crate::webidl::core::v8_util::as_obj_or_parse_json(tc, raw)?;
    let dw = get_num(tc, d_obj, "width").filter(|&w| w > 0.0)?;
    let dh = get_num(tc, d_obj, "height").unwrap_or(0.0);
    Some((dw, dh))
}

fn img_owner_iframe_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    img: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let od = crate::webidl::core::v8_util::owner_doc_get(scope, img.into())
        .and_then(as_obj)
        .or_else(|| prop_obj(scope, img, "ownerDocument"))?;
    prop_obj(scope, od, "_iframeEl").map(|_| od)
}

fn dispatch_img_ev_in_realm(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    ev_name: &str,
) {
    let iframe_win = img_owner_iframe_doc(scope, img)
        .and_then(|od| prop_obj(scope, od, "_iframeEl"))
        .and_then(|el| prop_obj(scope, el, "_iframeWin"));
    if let Some(w) = iframe_win {
        let saved =
            crate::webidl::iframe::iframe_nav::swap_incumbent_window(scope, global, w.into());
        {
            v8::tc_scope!(let tc, scope);
            dispatch_simple_ev(tc, global, img, ev_name);
        }
        crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, saved);
    } else {
        v8::tc_scope!(let tc, scope);
        dispatch_simple_ev(tc, global, img, ev_name);
    }
}

fn img_succeed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    dims: Option<(f64, f64)>,
) {
    set_bool(scope, st, "complete", true);
    if let Some((dw, dh)) = dims {
        set_num(scope, st, "naturalWidth", dw);
        set_num(scope, st, "naturalHeight", dh);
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
    dispatch_img_ev_in_realm(scope, global, img, "load");
}

fn img_fail(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) {
    set_bool(scope, st, "complete", false);
    dispatch_img_ev_in_realm(scope, global, img, "error");
}

fn check_img_load_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    full_url: &str,
    connected_at_req: bool,
) -> bool {
    if crate::webidl::security::csp_report::consume_prechecked_img_csp(scope, global, full_url) {
        return true;
    }
    if let Some(od) = img_owner_iframe_doc(scope, img) {
        let tgt = (connected_at_req || prop_bool(scope, img, "isConnected")).then_some(img);
        return crate::webidl::security::csp_report::check_iframe_subresource_csp(
            scope, global, od, tgt, "img", full_url,
        );
    }
    if let Some(check) =
        crate::webidl::core::v8_util::priv_get_fn(scope, global, b"diting#g:checkElementCsp")
    {
        let kind_v = v8_str(scope, "img");
        let url_v = v8_str(scope, full_url);
        v8::tc_scope!(let tc, scope);
        return check
            .call(tc, global.into(), &[kind_v.into(), url_v.into()])
            .is_none_or(|v| v.boolean_value(tc));
    }
    true
}

// ctx = [img, st, fullUrl, is_blob_bool]
webidl_cb!(pub(crate) fn cb_img_timer_data_blob(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let img = idx_obj(scope, ctx, 0)?;
    let st = idx_obj(scope, ctx, 1)?;
    let full_url = ctx
        .get_index(scope, 2)
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let is_blob = idx_bool(scope, ctx, 3);
    let global = scope.get_current_context().global(scope);
    if !check_img_load_csp(scope, global, img, &full_url, true) {
        img_fail(scope, global, img, st);
        return None;
    }
    if !is_blob {
        let b64 = full_url.split_once(',').map(|(_, p)| p).unwrap_or("");
        let dims = dims_from_b64(scope, global, b64);
        img_succeed(scope, global, img, st, dims);
        return None;
    }
    let Some(u8a) = prop_obj(scope, global, "__blobObjs")
        .and_then(|bo| get_prop(scope, bo, &full_url))
        .and_then(as_obj)
        .and_then(|b| get_prop(scope, b, "_bytes"))
        .and_then(|v| Local::<v8::Uint8Array>::try_from(v).ok())
    else {
        img_fail(scope, global, img, st);
        return None;
    };
    let mut bytes = vec![0u8; u8a.byte_length()];
    u8a.copy_contents(&mut bytes);
    let dims = dims_from_b64(scope, global, &base64_encode_u8(&bytes));
    img_succeed(scope, global, img, st, dims);
});

// ctx = [img, st, fullUrl, pageOrigin, start_t, isCors, seq, connectedAtReq]
webidl_cb!(pub(crate) fn cb_img_fetch_start(scope, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let img = idx_obj(scope, ctx, 0)?;
    let st = idx_obj(scope, ctx, 1)?;
    let full_url = ctx.get_index(scope, 2)?;
    let page_origin = ctx.get_index(scope, 3)?;
    let connected_at_req = idx_bool(scope, ctx, 7);
    let global = scope.get_current_context().global(scope);
    let full_url_s = full_url
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let is_iframe_img = img_owner_iframe_doc(scope, img).is_some();
    if !check_img_load_csp(scope, global, img, &full_url_s, connected_at_req) {
        img_fail(scope, global, img, st);
        rv.set(v8_str(scope, "__diting_csp_blocked").into());
        return None;
    }
    let co_attr = el_get_attr(scope, img, "crossorigin");
    let (mode_str, cred_str) = match co_attr.as_deref() {
        Some(v) if v.trim().eq_ignore_ascii_case("use-credentials") => ("cors", "include"),
        Some(_) => ("cors", "same-origin"),
        None => ("no-cors", "include"),
    };
    if let Some((sw_entry, cid)) =
        crate::webidl::worker::service_worker_fetch::sw_entry_for_element_or_incumbent(
            scope,
            global,
            Some(img),
        )
    {
        if let Some(sw_p) =
            crate::webidl::worker::service_worker_fetch::try_dispatch_sw_for_op_fetch(
                scope,
                global,
                sw_entry,
                &full_url_s,
                "GET",
                mode_str,
                "image",
                false,
                false,
                &cid,
            )
        {
            rv.set(sw_p);
            return None;
        }
    }
    let ops = prop_obj(scope, global, "_OPS")?;
    let get_s = v8_str(scope, "GET");
    let hdr_s = v8_str(
        scope,
        if is_iframe_img {
            "{\"__diting_resource_type\":\"Image\",\"Sec-Fetch-Dest\":\"image\",\"__diting_skip_doc_csp\":\"1\"}"
        } else {
            "{\"__diting_resource_type\":\"Image\",\"Sec-Fetch-Dest\":\"image\"}"
        },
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
});

webidl_cb!(pub(crate) fn cb_img_fetch_ok(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let img = idx_obj(scope, ctx, 0)?;
    let st = idx_obj(scope, ctx, 1)?;
    if let Some(raw_str) = args.get(0).to_string(scope) {
        if raw_str.to_rust_string_lossy(scope) == "__diting_csp_blocked" {
            return None;
        }
    }
    let req_seq = idx_f64(scope, ctx, 6).unwrap_or(0.0);
    let cur_seq = get_num(scope, st, "_seq").unwrap_or(0.0);
    if req_seq != 0.0 && cur_seq != req_seq {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let mut ok = false;
    let mut body_b64 = String::new();
    let parsed_obj = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0));
    if let Some(parsed) = parsed_obj {
        let status_code = prop_i32(scope, parsed, "status").unwrap_or(0);
        ok = (200..=299).contains(&status_code);
        body_b64 = prop_to_str(scope, parsed, "bodyBase64").unwrap_or_default();
        let is_cors = idx_bool(scope, ctx, 5);
        if !is_cors {
            let page_origin = idx_str_lossy(scope, ctx, 3).unwrap_or_default();
            let full_url_s = idx_str_lossy(scope, ctx, 2).unwrap_or_default();
            let is_cross = {
                v8::tc_scope!(let tc, scope);
                prop_fn(tc, global, "URL")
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
        let start_t = idx_f64(scope, ctx, 4).unwrap_or(0.0);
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
        let dims = dims_from_b64(scope, global, &body_b64);
        img_succeed(scope, global, img, st, dims);
    } else {
        img_fail(scope, global, img, st);
    }
});

webidl_cb!(pub(crate) fn cb_img_fetch_err(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let img = idx_obj(scope, ctx, 0)?;
    let st = idx_obj(scope, ctx, 1)?;
    let global = scope.get_current_context().global(scope);
    img_fail(scope, global, img, st);
});

// data = [img, st]
webidl_cb!(pub(crate) fn cb_img_st_load(scope, args) {
    let Some(pair) = as_arr(args.data()) else {
        return;
    };
    let Some(img) = idx_obj(scope, pair, 0) else {
        return;
    };
    let Some(st) = idx_obj(scope, pair, 1) else {
        return;
    };
    let Some(src) = el_get_attr(scope, img, "src").filter(|s| !s.is_empty()) else {
        return;
    };
    set_bool(scope, st, "complete", false);
    let global = scope.get_current_context().global(scope);
    let full_url = if let Some(od) = img_owner_iframe_doc(scope, img) {
        let base = crate::webidl::iframe::iframe_scripts::iframe_doc_base_url(scope, global, od);
        let trimmed = src.trim();
        url::Url::parse(trimmed)
            .ok()
            .or_else(|| {
                url::Url::parse(&base)
                    .ok()
                    .and_then(|b| b.join(trimmed).ok())
            })
            .map(|u| u.to_string())
            .unwrap_or(src)
    } else {
        let src_v = v8_str(scope, &src);
        call_global(scope, global, "_resolveUrl", &[src_v.into()])
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or(src)
    };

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
        let raw = crate::document::document_url(tc)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "about:blank".to_string());
        prop_fn(tc, global, "URL")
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

    let ctx = v8::Array::new(scope, 8);
    ctx.set_index(scope, 0, img.into());
    ctx.set_index(scope, 1, st.into());
    let fuv = v8_str(scope, &full_url);
    let pov = v8_str(scope, &page_origin);
    ctx.set_index(scope, 2, fuv.into());
    ctx.set_index(scope, 3, pov.into());
    let start_t = prop_obj(scope, global, "performance")
        .and_then(|p| call_method(scope, p, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    ctx.set_index(scope, 4, v8::Number::new(scope, start_t).into());
    ctx.set_index(scope, 5, v8::Boolean::new(scope, is_cors).into());
    ctx.set_index(scope, 6, v8::Number::new(scope, next_seq).into());
    let conn_now = prop_bool(scope, img, "isConnected");
    ctx.set_index(scope, 7, v8::Boolean::new(scope, conn_now).into());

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
});

fn attach_img_state_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    w_arg: Local<'_, v8::Value>,
    h_arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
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
    priv_set(scope, img, PRIV_IMG_STATE, st.into());
    Some(st)
}

webidl_cb!(pub(crate) fn cb_attach_img_state_fn(scope, args, mut rv) -> Option<()> {
    let img = as_obj(args.get(0))?;
    let global = scope.get_current_context().global(scope);
    rv_opt(&mut rv, attach_img_state_impl(scope, global, img, args.get(1), args.get(2)));
});

/// Single-stack image loader entry point for parser-inserted `<img src>`
/// elements inside iframes, auxiliary popups, and `innerHTML`/`document.write`.
pub(crate) fn trigger_img_load(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
) {
    let st = priv_get(scope, img, PRIV_IMG_STATE)
        .and_then(as_obj)
        .or_else(|| {
            let u: Local<v8::Value> = v8::undefined(scope).into();
            attach_img_state_impl(scope, global, img, u, u)
        });
    if let Some(st_obj) = st {
        let _ = call_method(scope, st_obj, "load", &[]);
    }
}

webidl_cb!(pub(crate) fn cb_image_ctor(scope, args, mut rv) -> Option<()> {
    if args.new_target().is_undefined() {
        svg_throw_type(
            scope,
            "Failed to construct 'Image': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let doc = prop_obj(scope, global, "document")?;
    let tag = v8_str(scope, "img");
    let img = call_method(scope, doc, "createElement", &[tag.into()]).and_then(as_obj)?;
    let w_arg = args.get(0);
    let h_arg = args.get(1);
    let st = attach_img_state_impl(scope, global, img, w_arg, h_arg)?;
    if !w_arg.is_undefined() {
        if let Some(u) = prop_u32(scope, st, "w") {
            el_set_attr(scope, img, "width", &u.to_string());
        }
    }
    if !h_arg.is_undefined() {
        if let Some(u) = prop_u32(scope, st, "h") {
            el_set_attr(scope, img, "height", &u.to_string());
        }
    }
    rv.set(img.into());
});

webidl_cb!(pub(crate) fn cb_audio_ctor(scope, args, mut rv) -> Option<()> {
    if args.new_target().is_undefined() {
        svg_throw_type(
            scope,
            "Failed to construct 'Audio': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let doc = prop_obj(scope, global, "document")?;
    let tag = v8_str(scope, "audio");
    let aud = call_method(scope, doc, "createElement", &[tag.into()]).and_then(as_obj)?;
    el_set_attr(scope, aud, "preload", "auto");
    let src = args.get(0);
    if !src.is_undefined() {
        let s_js = src.to_string(scope)?;
        let s = s_js.to_rust_string_lossy(scope);
        el_set_attr(scope, aud, "src", &s);
    }
    rv.set(aud.into());
});

// ---------- Body-Window reflecting on* cluster ------------------------------

#[rustfmt::skip]
const BODY_WIN_EVENTS: [&str; 24] = [
    "afterprint", "beforeprint", "beforeunload", "blur", "error", "focus", "gamepadconnected",
    "gamepaddisconnected", "hashchange", "languagechange", "load", "message", "messageerror",
    "offline", "online", "pagehide", "pageshow", "popstate", "rejectionhandled", "resize",
    "scroll", "storage", "unhandledrejection", "unload",
];

fn body_window_inline<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Some(body) = prop_obj(scope, global, "document")
        .and_then(|d| get_prop(scope, d, "body"))
        .and_then(as_obj)
    {
        let is_body = get_prop(scope, body, "localName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| matches!(s.to_rust_string_lossy(scope).as_str(), "body" | "frameset"));
        if is_body {
            if let Some(res) = priv_call(
                scope,
                global,
                b"diting#g:resolveInlineHandler",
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
    let in_body_set = prop_set(scope, global, "_BODY_WINDOW_EVENT_SET")
        .is_some_and(|set| set.has(scope, ev_name.into()).unwrap_or(false));
    if !in_body_set {
        return;
    }
    let store = get_prop(scope, global, "__windowOnHandlers")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj)
        .unwrap_or_else(|| {
            let s = v8::Object::new(scope);
            set_prop(scope, global, "__windowOnHandlers", s.into());
            s
        });
    let g = scope.get_current_context().global(scope);
    if was_present {
        let compiled = priv_call(
            scope,
            global,
            b"diting#g:resolveInlineHandler",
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

webidl_cb!(pub(crate) fn cb_body_win_inline_fn(scope, global, args, mut rv) {
    rv.set(body_window_inline(scope, global, args.get(0)));
});

webidl_cb!(pub(crate) fn cb_body_win_on_get(scope, global, args, mut rv) {
    let key_v = args.data();
    if !key_v.is_string() {
        rv.set_null();
        return;
    }
    if let Ok(key_nm) = Local::<Name>::try_from(key_v) {
        if let Some(store) = prop_obj(scope, global, "__windowOnHandlers") {
            if store.has_own_property(scope, key_nm).unwrap_or(false) {
                if let Some(hit) = store.get(scope, key_v) {
                    rv.set(hit);
                    return;
                }
            }
        }
    }
    rv.set(body_window_inline(scope, global, key_v));
});

webidl_cb!(pub(crate) fn cb_plain_win_on_get(scope, global, args, mut rv) {
    let key_v = args.data();
    if !key_v.is_string() {
        rv.set_null();
        return;
    }
    if let Ok(key_nm) = Local::<Name>::try_from(key_v) {
        if let Some(store) = prop_obj(scope, global, "__windowOnHandlers") {
            if store.has_own_property(scope, key_nm).unwrap_or(false) {
                if let Some(hit) = store.get(scope, key_v) {
                    rv.set(hit);
                    return;
                }
            }
        }
    }
    rv.set_null();
});

webidl_cb!(pub(crate) fn cb_body_win_on_set(scope, global, args) {
    let key_v = args.data();
    if !key_v.is_string() {
        return;
    }
    let fn_v: Local<v8::Value> = if args.get(0).is_function() {
        crate::native::event_target::stamp_incumbent_on_handler(scope, args.get(0));
        args.get(0)
    } else {
        v8::null(scope).into()
    };
    let store = get_prop(scope, global, "__windowOnHandlers")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj)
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
});

webidl_cb!(pub(crate) fn cb_install_win_on_handlers(scope, global, _) -> Option<()> {
    let names_arr = prop_arr(scope, global, "_WINDOW_EVENT_NAMES")?;
    let body_set = prop_set(scope, global, "_BODY_WINDOW_EVENT_SET");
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
            .and_then(as_obj)
        {
            let has_get = cur_d.has(scope, get_k.into()).unwrap_or(false);
            let val_is_fn = get_prop(scope, cur_d, "value").is_some_and(|v| v.is_function());
            if !has_get && val_is_fn {
                continue;
            }
        }

        let is_body_refl = body_set.and_then(|s| s.has(scope, nv)).unwrap_or(false);
        let slot: Local<v8::Value> = key_v.into();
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
});

pub(crate) fn install_image_audio_and_body_win(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    // Image & Audio
    if get_prop(scope, global, "Image").is_none_or(|v| v.is_undefined()) {
        // Bridge object exposing `.get(el)` over PRIV_IMG_STATE for page/load.rs (retired in Track F1).
        if let Some(gf) = make_native_fn(scope, cb_img_state_lookup, "get", 1, None) {
            let bridge = v8::Object::new(scope);
            set_prop(scope, bridge, "get", gf.into());
            priv_set(scope, global, b"diting#g:imgState", bridge.into());
        }
        priv_set_fn(
            scope,
            global,
            b"diting#g:attachImgState",
            "",
            3,
            cb_attach_img_state_fn,
        );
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
        priv_set(
            scope,
            global,
            b"diting#g:installWindowOnHandlers",
            iw_fn.into(),
        );
    }

    for iface in ["HTMLBodyElement", "HTMLFrameSetElement"] {
        if let Some((_, body_p)) = svg_proto(scope, global, iface) {
            for ev in BODY_WIN_EVENTS {
                let on_k = format!("on{ev}");
                let kv = v8_str(scope, &on_k);
                let slot: Local<v8::Value> = kv.into();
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

pub(crate) fn eval_valid_invalid_pseudo(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    want_valid: bool,
) -> Option<bool> {
    let ln = prop_to_str(scope, el, "localName").unwrap_or_default();
    if matches!(ln.as_str(), "input" | "select" | "textarea" | "button") {
        let wv = prop_bool(scope, el, "willValidate");
        if !wv {
            return Some(false);
        }
        let valid = prop_obj(scope, el, "validity")
            .and_then(|vs| get_prop(scope, vs, "valid"))
            .is_some_and(|v| v.boolean_value(scope));
        return Some(if want_valid { valid } else { !valid });
    }
    if matches!(ln.as_str(), "form" | "fieldset") {
        let sel = v8_str(scope, "input, select, textarea, button");
        let list = call_method(scope, el, "querySelectorAll", &[sel.into()]).and_then(as_obj);
        let mut all_valid = true;
        if let Some(lo) = list {
            let len = prop_u32(scope, lo, "length").unwrap_or(0);
            for i in 0..len {
                if let Some(ctrl) = idx_obj(scope, lo, i) {
                    if prop_bool(scope, ctrl, "willValidate") {
                        let ok = prop_obj(scope, ctrl, "validity")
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
