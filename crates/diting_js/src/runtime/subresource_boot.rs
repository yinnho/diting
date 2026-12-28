//! Native V8 subresource boot and paint-demanded CSS background-image loader
//! (Phase E3 / F1).
//!
//! Replaces the former `PARSER_SUBRESOURCE_BOOT_JS` (200L in `diting_page`)
//! and `BG_LOAD_JS` (127L in `diting-browser`) with direct V8 C++ API calls
//! and native Rust callbacks — zero JS script compilation, zero outer
//! `_OPS.op_` references, and zero JSON header round-trips.

use v8::Local;

use super::JsRuntime;

const MAX_SUBRES_ROOTS: usize = 128;
const MAX_SUBRES_SCAN_PER_ROOT: u32 = 4000;
const MAX_SUBRES_ITEMS: usize = 64;

const FLAG_IS_IMG: u32 = 1 << 0;
const FLAG_IS_MEDIA: u32 = 1 << 1;
const FLAG_IS_POSTER: u32 = 1 << 2;
const FLAG_IS_CORS: u32 = 1 << 3;
const FLAG_DELAYS_LOAD: u32 = 1 << 4;

fn adjust_inflight_parser_subres(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    delta: i32,
) {
    let cur = diting_webidl::global_priv_get(scope, global, b"diting#g:inflightParserSubres")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let next = (cur + delta).max(0);
    let nv = v8::Integer::new(scope, next);
    diting_webidl::global_priv_set(scope, global, b"diting#g:inflightParserSubres", nv.into());
}

fn cb_font_ready_done(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, _args, _rv| {
        let global = scope.get_current_context().global(scope);
        adjust_inflight_parser_subres(scope, global, -1);
    });
}

#[inline]
fn s_key<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str) -> Local<'s, v8::String> {
    v8::String::new_from_utf8(scope, name.as_bytes(), v8::NewStringType::Internalized)
        .unwrap_or_else(|| v8::String::empty(scope))
}

#[inline]
pub(super) fn s_val<'s>(scope: &mut v8::PinScope<'s, '_>, val: &str) -> Local<'s, v8::String> {
    v8::String::new(scope, val).unwrap_or_else(|| v8::String::empty(scope))
}

#[inline]
pub(super) fn get_prop<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
) -> Option<Local<'s, v8::Value>> {
    let k = s_key(scope, key);
    obj.get(scope, k.into())
}

#[inline]
pub(super) fn set_prop(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
    val: Local<'_, v8::Value>,
) {
    let k = s_key(scope, key);
    let _ = obj.set(scope, k.into(), val);
}

#[inline]
pub(super) fn get_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
) -> Option<Local<'s, v8::Object>> {
    get_prop(scope, obj, key).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

#[inline]
pub(super) fn get_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
) -> Option<Local<'s, v8::Function>> {
    get_prop(scope, obj, key).and_then(|v| Local::<v8::Function>::try_from(v).ok())
}

#[inline]
pub(super) fn get_str_opt(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
) -> Option<String> {
    let v = get_prop(scope, obj, key)?;
    if v.is_null_or_undefined() {
        return None;
    }
    Some(v.to_rust_string_lossy(scope))
}

#[inline]
fn is_rt_booted(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    diting_webidl::global_priv_get(scope, el, b"diting#rtBooted")
        .is_some_and(|v| v.boolean_value(scope))
        || get_bool(scope, el, "_ditingRtBooted")
}

#[inline]
fn mark_rt_booted(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) {
    let tv = v8::Boolean::new(scope, true);
    diting_webidl::global_priv_set(scope, el, b"diting#rtBooted", tv.into());
}

#[inline]
pub(super) fn get_bool(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
) -> bool {
    get_prop(scope, obj, key).is_some_and(|v| v.boolean_value(scope))
}

#[inline]
pub(super) fn call_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    recv: Local<'_, v8::Object>,
    method: &str,
    args: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let f = get_fn(scope, recv, method)?;
    f.call(scope, recv.into(), args)
}

#[inline]
pub(super) fn el_get_attr(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr: &str,
) -> Option<String> {
    let av = s_val(scope, attr);
    let v = call_method(scope, el, "getAttribute", &[av.into()])?;
    if v.is_null_or_undefined() {
        return None;
    }
    Some(v.to_rust_string_lossy(scope))
}

#[inline]
pub(super) fn el_has_attr(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr: &str,
) -> bool {
    let av = s_val(scope, attr);
    call_method(scope, el, "hasAttribute", &[av.into()]).is_some_and(|v| v.boolean_value(scope))
}

#[inline]
pub(super) fn as_obj_or_parse_json<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if let Ok(obj) = Local::<v8::Object>::try_from(val) {
        return Some(Local::new(scope, obj));
    }
    let s = Local::<v8::String>::try_from(val).ok()?;
    v8::tc_scope!(let tc, scope);
    let parsed = v8::json::parse(tc, s);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return None;
    }
    parsed.and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn record_failed_img_url(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    url: &str,
) {
    if !url.is_empty() {
        let uv: Local<v8::Value> = s_val(scope, url).into();
        diting_webidl::global_priv_set(scope, target, diting_webidl::PRIV_IMG_LAST_FAILED_URL, uv);
    }
}

fn dispatch_simple_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    name: &str,
) {
    let is_err = name == "error";
    let prev_in_err = if is_err {
        let prev = diting_webidl::global_priv_get(scope, target, diting_webidl::PRIV_IMG_IN_ERR)
            .is_some_and(|v| v.boolean_value(scope));
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        diting_webidl::global_priv_set(scope, target, diting_webidl::PRIV_IMG_IN_ERR, tv);
        prev
    } else {
        false
    };
    v8::tc_scope!(let tc, scope);
    if let Some(ev_ctor) = get_fn(tc, global, "Event") {
        let nv = s_val(tc, name);
        if let Some(ev) = ev_ctor.new_instance(tc, &[nv.into()]) {
            let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
        }
    }
    if is_err {
        let rv_b: Local<v8::Value> = v8::Boolean::new(tc, prev_in_err).into();
        diting_webidl::global_priv_set(tc, target, diting_webidl::PRIV_IMG_IN_ERR, rv_b);
    }
    if tc.has_caught() && !tc.has_terminated() {
        tc.reset();
    }
}

fn schedule_microtask_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ev_name: &str,
) {
    let Some(promise_ctor) = get_obj(scope, global, "Promise") else {
        return;
    };
    let Some(resolved) = call_method(scope, promise_ctor, "resolve", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let data = v8::Array::new(scope, 2);
    data.set_index(scope, 0, target.into());
    let nv = s_val(scope, ev_name);
    data.set_index(scope, 1, nv.into());
    if let Some(cb) = v8::Function::builder(cb_dispatch_ev)
        .data(data.into())
        .build(scope)
    {
        let _ = call_method(scope, resolved, "then", &[cb.into()]);
    }
}

fn cb_dispatch_ev(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, args, _rv| {
        let Ok(data) = Local::<v8::Array>::try_from(args.data()) else {
            return;
        };
        let Some(target) = data
            .get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        let Some(name) = data
            .get_index(scope, 1)
            .map(|v| v.to_rust_string_lossy(scope))
        else {
            return;
        };
        let global = scope.get_current_context().global(scope);
        dispatch_simple_event(scope, global, target, &name);
    });
}

fn check_element_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    kind: &str,
    url: &str,
) -> bool {
    let Some(chk) = diting_webidl::global_priv_get(scope, global, b"diting#g:checkElementCsp")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return true;
    };
    v8::tc_scope!(let tc, scope);
    let kv = s_val(tc, kind);
    let uv = s_val(tc, url);
    let res = chk.call(tc, global.into(), &[kv.into(), uv.into()]);
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return true;
    }
    res.is_none_or(|v| v.boolean_value(tc))
}

fn resolve_subres_url(raw: &str, base: Option<&url::Url>) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let low = s.get(..11).unwrap_or(s).to_ascii_lowercase();
    if low.starts_with("javascript:") || low.starts_with("about:") {
        return None;
    }
    let u = match base {
        Some(b) => b.join(s).ok()?,
        None => url::Url::parse(s).ok()?,
    };
    if matches!(u.scheme(), "javascript" | "about") {
        return None;
    }
    Some(u.into())
}

fn pick_img_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
) -> Option<String> {
    diting_webidl::pick_img_source_url(scope, global, img)
}

struct SubresItem<'s> {
    el: Local<'s, v8::Object>,
    err_target: Local<'s, v8::Object>,
    url: String,
    init: &'static str,
    csp: &'static str,
    rt: &'static str,
    dest: &'static str,
    flags: u32,
    csp_only: bool,
}

// ctx = [el, errTgt, url, init, csp, rt, dest, pageOrigin, mode, cred, t0, flags]
fn cb_subres_start(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, cb_subres_start_inner);
}

fn cb_subres_start_inner(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    mut rv: v8::ReturnValue<'_>,
) {
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(ops) = diting_webidl::ops_obj(scope, global) else {
        return;
    };
    let Some(url_v) = ctx.get_index(scope, 2) else {
        return;
    };
    let Some(rt_v) = ctx.get_index(scope, 5) else {
        return;
    };
    let Some(dest_v) = ctx.get_index(scope, 6) else {
        return;
    };
    let Some(origin_v) = ctx.get_index(scope, 7) else {
        return;
    };
    let Some(mode_v) = ctx.get_index(scope, 8) else {
        return;
    };
    let Some(cred_v) = ctx.get_index(scope, 9) else {
        return;
    };
    let hdr_obj = v8::Object::new(scope);
    set_prop(scope, hdr_obj, "__diting_resource_type", rt_v);
    set_prop(scope, hdr_obj, "Sec-Fetch-Dest", dest_v);
    if let Some(ck_v) = ctx
        .get_index(scope, 4)
        .filter(|v| v.is_string() && v.boolean_value(scope))
    {
        set_prop(scope, hdr_obj, "__diting_csp_kind", ck_v);
    }
    let get_v = s_val(scope, "GET");
    let empty_v = s_val(scope, "");
    let ref_v = s_val(scope, "\0about:client");
    if let Some(p) = call_method(
        scope,
        ops,
        "op_fetch_url",
        &[
            url_v,
            get_v.into(),
            hdr_obj.into(),
            empty_v.into(),
            origin_v,
            mode_v,
            cred_v,
            ref_v.into(),
        ],
    ) {
        rv.set(p);
    }
}

fn cb_subres_done(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, cb_subres_done_inner);
}

fn cb_subres_done_inner(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    _rv: v8::ReturnValue<'_>,
) {
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let flags = ctx
        .get_index(scope, 11)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    if (flags & FLAG_DELAYS_LOAD) != 0 {
        adjust_inflight_parser_subres(scope, global, -1);
    }
    let Some(el) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(err_tgt) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let url = ctx
        .get_index(scope, 2)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let init_v = ctx
        .get_index(scope, 3)
        .unwrap_or_else(|| s_val(scope, "").into());
    let csp = ctx
        .get_index(scope, 4)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let page_origin = ctx
        .get_index(scope, 7)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let t0_v = ctx
        .get_index(scope, 10)
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let is_img = (flags & FLAG_IS_IMG) != 0;
    let is_media = (flags & FLAG_IS_MEDIA) != 0;
    let is_poster = (flags & FLAG_IS_POSTER) != 0;
    let is_cors = (flags & FLAG_IS_CORS) != 0;

    let parsed_opt = as_obj_or_parse_json(scope, args.get(0));
    if let Some(parsed) = parsed_opt
        && let Some(final_url) = get_str_opt(scope, parsed, "url")
        && !final_url.is_empty()
        && final_url != url
    {
        let redir_kind = format!("{csp}:redirect");
        if !check_element_csp(scope, global, &redir_kind, &final_url) {
            if !is_poster {
                record_failed_img_url(scope, err_tgt, &url);
                dispatch_simple_event(scope, global, err_tgt, "error");
            }
            return;
        }
    }
    let ok = parsed_opt
        .and_then(|p| get_prop(scope, p, "status"))
        .and_then(|v| v.int32_value(scope))
        .is_some_and(|st| (200..=299).contains(&st));
    if let Some(parsed) = parsed_opt
        && !is_cors
        && let Ok(u) = url::Url::parse(&url)
    {
        let u_orig = u.origin().ascii_serialization();
        if u_orig != page_origin {
            let tv = v8::Boolean::new(scope, true);
            set_prop(scope, parsed, "isOpaqueNoCors", tv.into());
        }
    }
    if let Some(rec_fn) = get_fn(scope, global, "__recordFetchTiming") {
        v8::tc_scope!(let tc, scope);
        let url_v = s_val(tc, &url);
        let parsed_v: Local<v8::Value> = parsed_opt
            .map(|p| Local::new(tc, p).into())
            .unwrap_or_else(|| v8::null(tc).into());
        let _ = rec_fn.call(tc, global.into(), &[t0_v, url_v.into(), init_v, parsed_v]);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    if is_img {
        if ok {
            diting_webidl::set_img_current_src(scope, global, el, &url);
        }
        if let Some(img_map) = diting_webidl::global_priv_get(scope, global, b"diting#g:imgState")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            && let Some(st) = call_method(scope, img_map, "get", &[el.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let ok_v = v8::Boolean::new(scope, ok);
            set_prop(scope, st, "complete", ok_v.into());
            if ok {
                let mut img_dims: Option<(f64, f64)> = None;
                if let Some(b64_v) = parsed_opt
                    .and_then(|p| get_prop(scope, p, "bodyBase64"))
                    .filter(|v| v.is_string() && v.boolean_value(scope))
                    && let Some(ops) = diting_webidl::ops_obj(scope, global)
                {
                    v8::tc_scope!(let tc, scope);
                    if let Some(info) = call_method(tc, ops, "op_image_info", &[b64_v])
                        .and_then(|v| as_obj_or_parse_json(tc, v))
                    {
                        let w = get_prop(tc, info, "width")
                            .and_then(|v| v.number_value(tc))
                            .unwrap_or(0.0);
                        if w > 0.0 {
                            let h = get_prop(tc, info, "height")
                                .and_then(|v| v.number_value(tc))
                                .unwrap_or(0.0);
                            let wv = v8::Number::new(tc, w);
                            let hv = v8::Number::new(tc, h);
                            set_prop(tc, st, "naturalWidth", wv.into());
                            set_prop(tc, st, "naturalHeight", hv.into());
                            img_dims = Some((w, h));
                        }
                    }
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                    }
                }
                let has_no_store = parsed_opt
                    .and_then(|p| get_obj(scope, p, "headers"))
                    .is_some_and(|hdrs| {
                        hdrs.get_own_property_names(scope, Default::default())
                            .is_some_and(|names| {
                                (0..names.length()).any(|i| {
                                    names.get_index(scope, i).is_some_and(|k| {
                                        k.to_rust_string_lossy(scope)
                                            .eq_ignore_ascii_case("cache-control")
                                            && hdrs.get(scope, k).is_some_and(|v| {
                                                v.to_rust_string_lossy(scope)
                                                    .to_ascii_lowercase()
                                                    .contains("no-store")
                                            })
                                    })
                                })
                            })
                    });
                if !has_no_store {
                    let cors_key = match el_get_attr(scope, el, "crossorigin").as_deref() {
                        Some(v) if v.trim().eq_ignore_ascii_case("use-credentials") => {
                            "use-credentials"
                        }
                        Some(_) => "anonymous",
                        None => "no-cors",
                    };
                    diting_webidl::record_main_doc_avail_image(
                        scope, global, &url, cors_key, img_dims,
                    );
                }
            }
        }
    }
    if !is_poster {
        if ok {
            let ev_name = if is_media { "loadeddata" } else { "load" };
            dispatch_simple_event(scope, global, el, ev_name);
        } else {
            record_failed_img_url(scope, err_tgt, &url);
            dispatch_simple_event(scope, global, err_tgt, "error");
        }
    }
}

fn cb_subres_fail(
    scope: &mut v8::PinScope<'_, '_>,
    args: v8::FunctionCallbackArguments<'_>,
    rv: v8::ReturnValue<'_>,
) {
    diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, args, _rv| {
        let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
            return;
        };
        let flags = ctx
            .get_index(scope, 11)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        let global = scope.get_current_context().global(scope);
        if (flags & FLAG_DELAYS_LOAD) != 0 {
            adjust_inflight_parser_subres(scope, global, -1);
        }
        if (flags & FLAG_IS_POSTER) != 0 {
            return;
        }
        let Some(err_tgt) = ctx
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        if let Some(url) = ctx
            .get_index(scope, 2)
            .map(|v| v.to_rust_string_lossy(scope))
        {
            record_failed_img_url(scope, err_tgt, &url);
        }
        dispatch_simple_event(scope, global, err_tgt, "error");
    });
}

impl JsRuntime {
    /// Boot parser-discovered subresources (`<img>`/`<picture><source>`/`srcset`,
    /// `<input type="image">`, `<audio>`, `<video>`/`poster`, `<track>`, `<embed>`,
    /// `<object>`, `<svg><image>`) natively via V8 APIs with zero JS compilation.
    pub fn boot_parser_subresources(&mut self, has_shadow: bool) {
        self.recover_heap_limit();
        self.runtime.with_scope(|scope| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let Some(loc) = get_obj(tc, global, "location") else {
                return;
            };
            let proto = get_str_opt(tc, loc, "protocol").unwrap_or_default();
            if proto != "http:" && proto != "https:" {
                return;
            }
            let Some(ops) = diting_webidl::ops_obj(tc, global) else {
                return;
            };
            if get_fn(tc, ops, "op_fetch_url").is_none() {
                return;
            }
            let Some(doc) = get_obj(tc, global, "document") else {
                return;
            };
            let page_origin = get_str_opt(tc, loc, "origin").unwrap_or_default();
            let base_href = get_str_opt(tc, doc, "baseURI")
                .filter(|s| !s.is_empty())
                .or_else(|| get_str_opt(tc, loc, "href"))
                .unwrap_or_default();
            let base_parsed = url::Url::parse(&base_href).ok();

            let selector = if has_shadow {
                "*"
            } else {
                r#"img,input[type="image"],audio,video,track,embed,object,image,use,body[background],link[rel][href]"#
            };
            let sel_v = s_val(tc, selector);

            let mut roots: std::collections::VecDeque<Local<'_, v8::Object>> =
                std::collections::VecDeque::new();
            roots.push_back(doc);
            let seen = v8::Set::new(tc);
            let mut items: Vec<SubresItem<'_>> = Vec::new();

            while let Some(root) = roots.pop_front() {
                if seen.size() >= MAX_SUBRES_ROOTS || items.len() >= MAX_SUBRES_ITEMS {
                    break;
                }
                if seen.has(tc, root.into()).unwrap_or(false) {
                    continue;
                }
                let _ = seen.add(tc, root.into());
                let Some(all_obj) = call_method(tc, root, "querySelectorAll", &[sel_v.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                    }
                    continue;
                };
                let all_len = get_prop(tc, all_obj, "length")
                    .and_then(|v| v.uint32_value(tc))
                    .unwrap_or(0)
                    .min(MAX_SUBRES_SCAN_PER_ROOT);

                for j in 0..all_len {
                    if items.len() >= MAX_SUBRES_ITEMS {
                        break;
                    }
                    let Some(el) = all_obj
                        .get_index(tc, j)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        continue;
                    };
                    if has_shadow
                        && let Some(sr) =
                            get_obj(tc, el, "_shadowRoot").or_else(|| get_obj(tc, el, "shadowRoot"))
                            && !seen.has(tc, sr.into()).unwrap_or(false) {
                                roots.push_back(sr);
                            }
                    if is_rt_booted(tc, el) {
                        continue;
                    }
                    let tag = get_str_opt(tc, el, "tagName")
                        .unwrap_or_default()
                        .to_ascii_lowercase();
                    let ns = get_str_opt(tc, el, "namespaceURI").unwrap_or_default();

                    if tag == "img" && ns != "http://www.w3.org/2000/svg" {
                        let loading = el_get_attr(tc, el, "loading")
                            .unwrap_or_default()
                            .trim()
                            .to_ascii_lowercase();
                        if loading == "lazy" {
                            continue;
                        }
                        if let Some(raw) = pick_img_url(tc, global, el)
                            && let Some(u) = resolve_subres_url(&raw, base_parsed.as_ref()) {
                                items.push(SubresItem {
                                    el,
                                    err_target: el,
                                    url: u,
                                    init: "img",
                                    csp: "img",
                                    rt: "Image",
                                    dest: "image",
                                    flags: FLAG_IS_IMG,
                                    csp_only: false,
                                });
                            }
                    } else if tag == "input"
                        && el_get_attr(tc, el, "type")
                            .unwrap_or_default()
                            .trim()
                            .eq_ignore_ascii_case("image")
                    {
                        if let Some(raw) = el_get_attr(tc, el, "src")
                            && let Some(u) = resolve_subres_url(&raw, base_parsed.as_ref()) {
                                items.push(SubresItem {
                                    el,
                                    err_target: el,
                                    url: u,
                                    init: "input",
                                    csp: "img",
                                    rt: "Image",
                                    dest: "image",
                                    flags: 0,
                                    csp_only: false,
                                });
                            }
                    } else if tag == "audio" {
                        let own_src = el_get_attr(tc, el, "src").filter(|s| !s.is_empty());
                        let mut asrc: Option<Local<'_, v8::Object>> = None;
                        let au = if own_src.is_some() {
                            own_src.clone()
                        } else {
                            let qv = s_val(tc, "source[src]");
                            asrc = call_method(tc, el, "querySelector", &[qv.into()])
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                            asrc.filter(|s| !is_rt_booted(tc, *s))
                                .and_then(|s| el_get_attr(tc, s, "src"))
                        };
                        if let Some(raw) = au
                            && let Some(u) = resolve_subres_url(&raw, base_parsed.as_ref()) {
                                let err_target = if own_src.is_none() {
                                    asrc.unwrap_or(el)
                                } else {
                                    el
                                };
                                items.push(SubresItem {
                                    el,
                                    err_target,
                                    url: u,
                                    init: "audio",
                                    csp: "media",
                                    rt: "Media",
                                    dest: "audio",
                                    flags: FLAG_IS_MEDIA,
                                    csp_only: false,
                                });
                            }
                    } else if tag == "video" {
                        if let Some(raw_p) = el_get_attr(tc, el, "poster")
                            && let Some(pu) = resolve_subres_url(&raw_p, base_parsed.as_ref()) {
                                items.push(SubresItem {
                                    el,
                                    err_target: el,
                                    url: pu,
                                    init: "video",
                                    csp: "img",
                                    rt: "Image",
                                    dest: "image",
                                    flags: FLAG_IS_POSTER,
                                    csp_only: false,
                                });
                            }
                        let own_src = el_get_attr(tc, el, "src").filter(|s| !s.is_empty());
                        let mut vsrc: Option<Local<'_, v8::Object>> = None;
                        let vu = if own_src.is_some() {
                            own_src.clone()
                        } else {
                            let qv = s_val(tc, "source[src]");
                            vsrc = call_method(tc, el, "querySelector", &[qv.into()])
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                            vsrc.filter(|s| !is_rt_booted(tc, *s))
                                .and_then(|s| el_get_attr(tc, s, "src"))
                        };
                        if let Some(raw) = vu
                            && let Some(u) = resolve_subres_url(&raw, base_parsed.as_ref()) {
                                let v_preload = el_get_attr(tc, el, "preload")
                                    .unwrap_or_default()
                                    .trim()
                                    .to_ascii_lowercase();
                                let v_has_handler = el_has_attr(tc, el, "onloadeddata")
                                    || el_has_attr(tc, el, "oncanplay")
                                    || el_has_attr(tc, el, "onloadedmetadata")
                                    || el_has_attr(tc, el, "onerror")
                                    || get_fn(tc, el, "onloadeddata").is_some()
                                    || get_fn(tc, el, "onerror").is_some()
                                    || vsrc.is_some_and(|s| {
                                        el_has_attr(tc, s, "onerror")
                                            || get_fn(tc, s, "onerror").is_some()
                                    });
                                let v_auto_fetch = el_has_attr(tc, el, "autoplay")
                                    || v_preload == "auto"
                                    || v_has_handler;
                                let err_target = if own_src.is_none() {
                                    vsrc.unwrap_or(el)
                                } else {
                                    el
                                };
                                items.push(SubresItem {
                                    el,
                                    err_target,
                                    url: u,
                                    init: "video",
                                    csp: "media",
                                    rt: "Media",
                                    dest: "video",
                                    flags: FLAG_IS_MEDIA,
                                    csp_only: !v_auto_fetch,
                                });
                            }
                    } else if tag == "track" {
                        if let Some(raw) = el_get_attr(tc, el, "src")
                            && let Some(u) = resolve_subres_url(&raw, base_parsed.as_ref()) {
                                items.push(SubresItem {
                                    el,
                                    err_target: el,
                                    url: u,
                                    init: "track",
                                    csp: "media",
                                    rt: "Other",
                                    dest: "track",
                                    flags: 0,
                                    csp_only: false,
                                });
                            }
                    } else if tag == "embed" {
                        if let Some(raw) = el_get_attr(tc, el, "src")
                            && resolve_subres_url(&raw, base_parsed.as_ref()).is_some() {
                                let ty = el_get_attr(tc, el, "type")
                                    .unwrap_or_default()
                                    .trim()
                                    .to_ascii_lowercase();
                                let is_media_type = ty.starts_with("image/")
                                    || ty.starts_with("audio/")
                                    || ty.starts_with("video/")
                                    || ty.starts_with("font/");
                                if !is_media_type {
                                    diting_webidl::maybe_prepare_object_or_embed(
                                        tc,
                                        global,
                                        el.into(),
                                    );
                                } else if let Some(u) =
                                    resolve_subres_url(&raw, base_parsed.as_ref())
                                {
                                    items.push(SubresItem {
                                        el,
                                        err_target: el,
                                        url: u,
                                        init: "embed",
                                        csp: "object",
                                        rt: "Other",
                                        dest: "embed",
                                        flags: 0,
                                        csp_only: false,
                                    });
                                }
                            }
                    } else if tag == "object" {
                        if let Some(raw) = el_get_attr(tc, el, "data")
                            && resolve_subres_url(&raw, base_parsed.as_ref()).is_some() {
                                let ty = el_get_attr(tc, el, "type")
                                    .unwrap_or_default()
                                    .trim()
                                    .to_ascii_lowercase();
                                let is_media_type = ty.starts_with("image/")
                                    || ty.starts_with("audio/")
                                    || ty.starts_with("video/")
                                    || ty.starts_with("font/");
                                if !is_media_type {
                                    diting_webidl::maybe_prepare_object_or_embed(
                                        tc,
                                        global,
                                        el.into(),
                                    );
                                } else if let Some(u) =
                                    resolve_subres_url(&raw, base_parsed.as_ref())
                                {
                                    items.push(SubresItem {
                                        el,
                                        err_target: el,
                                        url: u,
                                        init: "object",
                                        csp: "object",
                                        rt: "Other",
                                        dest: "object",
                                        flags: 0,
                                        csp_only: false,
                                    });
                                }
                            }
                    } else if tag == "image" && ns == "http://www.w3.org/2000/svg" {
                        let raw = el_get_attr(tc, el, "href")
                            .filter(|s| !s.is_empty())
                            .or_else(|| el_get_attr(tc, el, "xlink:href"));
                        if let Some(raw) = raw
                            && let Some(u) = resolve_subres_url(&raw, base_parsed.as_ref()) {
                                items.push(SubresItem {
                                    el,
                                    err_target: el,
                                    url: u,
                                    init: "image",
                                    csp: "img",
                                    rt: "Image",
                                    dest: "image",
                                    flags: 0,
                                    csp_only: false,
                                });
                            }
                    } else if tag == "use" && ns == "http://www.w3.org/2000/svg" {
                        let raw = el_get_attr(tc, el, "href")
                            .filter(|s| !s.is_empty())
                            .or_else(|| el_get_attr(tc, el, "xlink:href"));
                        if let Some(raw) = raw.filter(|s| !s.trim().starts_with('#'))
                            && let Some(u) = resolve_subres_url(&raw, base_parsed.as_ref()) {
                                let clean_u = url::Url::parse(&u)
                                    .map(|mut parsed| {
                                        parsed.set_fragment(None);
                                        parsed.to_string()
                                    })
                                    .unwrap_or(u);
                                items.push(SubresItem {
                                    el,
                                    err_target: el,
                                    url: clean_u,
                                    init: "other",
                                    csp: "default",
                                    rt: "Other",
                                    dest: "",
                                    flags: 0,
                                    csp_only: false,
                                });
                            }
                    } else if tag == "body" {
                        if let Some(raw) = el_get_attr(tc, el, "background")
                            && let Some(u) = resolve_subres_url(&raw, base_parsed.as_ref()) {
                                items.push(SubresItem {
                                    el,
                                    err_target: el,
                                    url: u,
                                    init: "body",
                                    csp: "img",
                                    rt: "Image",
                                    dest: "image",
                                    flags: 0,
                                    csp_only: false,
                                });
                            }
                    } else if tag == "link" {
                        let rel = el_get_attr(tc, el, "rel")
                            .unwrap_or_default()
                            .to_ascii_lowercase();
                        let is_prefetch = rel.split_ascii_whitespace().any(|t| t == "prefetch");
                        let is_manifest = rel.split_ascii_whitespace().any(|t| t == "manifest");
                        if (is_prefetch || is_manifest)
                            && let Some(raw) = el_get_attr(tc, el, "href")
                                && let Some(u) = resolve_subres_url(&raw, base_parsed.as_ref()) {
                                    items.push(SubresItem {
                                        el,
                                        err_target: el,
                                        url: u,
                                        init: "link",
                                        csp: if is_manifest { "manifest" } else { "default" },
                                        rt: "Other",
                                        dest: if is_manifest { "manifest" } else { "" },
                                        flags: 0,
                                        csp_only: false,
                                    });
                                }
                    }
                }
            }

            let tv = v8::Boolean::new(tc, true);
            let promise_ctor = get_obj(tc, global, "Promise");
            let perf_obj = get_obj(tc, global, "performance");

            for it in items {
                mark_rt_booted(tc, it.el);
                if !it.err_target.same_value(it.el.into()) {
                    mark_rt_booted(tc, it.err_target);
                }
                let is_img = (it.flags & FLAG_IS_IMG) != 0;
                let is_media = (it.flags & FLAG_IS_MEDIA) != 0;
                let is_poster = (it.flags & FLAG_IS_POSTER) != 0;

                if !check_element_csp(tc, global, it.csp, &it.url) {
                    if !is_poster {
                        record_failed_img_url(tc, it.err_target, &it.url);
                        schedule_microtask_event(tc, global, it.err_target, "error");
                    }
                    continue;
                }
                if it.csp_only {
                    continue;
                }
                let scheme_low = it.url.get(..6).unwrap_or(&it.url).to_ascii_lowercase();
                if scheme_low.starts_with("data:") || scheme_low.starts_with("blob:") {
                    if is_img
                        && let Some(img_map) =
                            diting_webidl::global_priv_get(tc, global, b"diting#g:imgState")
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            && let Some(st) = call_method(tc, img_map, "get", &[it.el.into()])
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                set_prop(tc, st, "complete", tv.into());
                            }
                    if !is_poster {
                        let ev0 = if is_media { "loadeddata" } else { "load" };
                        schedule_microtask_event(tc, global, it.el, ev0);
                    }
                    continue;
                }
                if !scheme_low.starts_with("http:") && !scheme_low.starts_with("https:") {
                    continue;
                }
                let co = el_get_attr(tc, it.el, "crossorigin");
                let is_cors = co.is_some();
                let mode = if is_cors { "cors" } else { "no-cors" };
                let cred = match co.as_deref() {
                    Some(v) if v.trim().eq_ignore_ascii_case("use-credentials") => "include",
                    Some(_) => "same-origin",
                    None => "include",
                };
                let t0 = perf_obj
                    .and_then(|p| call_method(tc, p, "now", &[]))
                    .and_then(|v| v.number_value(tc))
                    .unwrap_or(0.0);
                let delays_load = it.rt == "Image" && !is_poster;
                let flags = it.flags
                    | if is_cors { FLAG_IS_CORS } else { 0 }
                    | if delays_load { FLAG_DELAYS_LOAD } else { 0 };

                let ctx = v8::Array::new(tc, 12);
                ctx.set_index(tc, 0, it.el.into());
                ctx.set_index(tc, 1, it.err_target.into());
                let uv = s_val(tc, &it.url);
                ctx.set_index(tc, 2, uv.into());
                let iv = s_val(tc, it.init);
                ctx.set_index(tc, 3, iv.into());
                let cv = s_val(tc, it.csp);
                ctx.set_index(tc, 4, cv.into());
                let rtv = s_val(tc, it.rt);
                ctx.set_index(tc, 5, rtv.into());
                let dv = s_val(tc, it.dest);
                ctx.set_index(tc, 6, dv.into());
                let ov = s_val(tc, &page_origin);
                ctx.set_index(tc, 7, ov.into());
                let mv = s_val(tc, mode);
                ctx.set_index(tc, 8, mv.into());
                let crv = s_val(tc, cred);
                ctx.set_index(tc, 9, crv.into());
                let t0v = v8::Number::new(tc, t0);
                ctx.set_index(tc, 10, t0v.into());
                let flv = v8::Integer::new_from_unsigned(tc, flags);
                ctx.set_index(tc, 11, flv.into());

                if let Some(p_ctor) = promise_ctor
                    && let (Some(p0), Some(cb_start), Some(cb_done), Some(cb_fail)) = (
                        call_method(tc, p_ctor, "resolve", &[])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                        v8::Function::builder(cb_subres_start)
                            .data(ctx.into())
                            .build(tc),
                        v8::Function::builder(cb_subres_done)
                            .data(ctx.into())
                            .build(tc),
                        v8::Function::builder(cb_subres_fail)
                            .data(ctx.into())
                            .build(tc),
                    )
                        && let Some(p1) = call_method(tc, p0, "then", &[cb_start.into()])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            && call_method(tc, p1, "then", &[cb_done.into(), cb_fail.into()])
                                .is_some()
                                && delays_load
                            {
                                adjust_inflight_parser_subres(tc, global, 1);
                            }
            }
            // CSS Fonts 4 §4.4 & CSS Images / SVG2: trigger demand-loading for
            // parser-loaded `@font-face` rules and matched CSS image/SVG URLs.
            // HTML §13.2.7: CSS-demanded `@font-face` loads started during
            // initial document load delay `window.onload` until
            // `document.fonts.ready` settles.
            if let Some(fonts_obj) = get_obj(tc, doc, "fonts") {
                let is_loading = get_prop(tc, fonts_obj, "status")
                    .is_some_and(|v| v.to_rust_string_lossy(tc) == "loading");
                if is_loading
                    && let Some(ready_p) = get_prop(tc, fonts_obj, "ready")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    && let Some(cb_done) = v8::Function::builder(cb_font_ready_done).build(tc)
                    && call_method(tc, ready_p, "then", &[cb_done.into(), cb_done.into()])
                        .is_some()
                {
                    adjust_inflight_parser_subres(tc, global, 1);
                }
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
            diting_webidl::boot_doc_css_resources(tc, global, doc);
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        });
    }
}
