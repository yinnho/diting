//! Extended CSP3 runtime wrappers: `report-uri` network deduplication,
//! `frame-ancestors`-blocked `HTMLIFrameElement.{contentDocument,contentWindow}`
//! handling, and synchronous `HTMLImageElement.prototype.src` CSP enforcement
//! (preserving JS callsite, covering `data:`/`blob:` images, and preventing
//! duplicate parser subresource-boot reports).

use super::{check_element_csp, get_priv, mk_runtime_fn, set_priv};
use crate::webidl::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::convert::throw_type_error;
use crate::webidl::finalize::{get_own_desc, obj_helpers};
use crate::webidl::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, RawCb,
};
use crate::webidl::worker_d1m::call_method;
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

const PRIV_SENT_CSP_REPORTS: &str = "diting:sent_csp_reports";
const PRIV_IMG_CSP_PRECHECKED: &str = "diting:img_csp_prechecked";
const MAX_SENT_REPORT_KEYS: usize = 512;

pub(super) const EXT_REFS: [RawCb; 5] = [
    cb_csp_iframe_cdoc_get,
    cb_csp_iframe_cwin_get,
    cb_csp_img_src_set,
    cb_csp_img_error_dispatch,
    cb_wasm_streaming_entry,
];

/// CSP3 §5.3.2: suppress duplicate `report-uri` POSTs with identical endpoint
/// and serialized JSON report body within the same document realm.
pub(super) fn should_suppress_duplicate_csp_report(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    endpoint_url: &str,
    body_json: &str,
) -> bool {
    let set = if let Some(existing) = get_priv(scope, global, PRIV_SENT_CSP_REPORTS)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        existing
    } else {
        let s = v8::Set::new(scope);
        set_priv(scope, global, PRIV_SENT_CSP_REPORTS, s.into());
        s
    };
    let key_s = format!("{endpoint_url}\0{body_json}");
    let key = v8_str(scope, &key_s);
    if set.has(scope, key.into()).unwrap_or(false) {
        return true;
    }
    if set.size() >= MAX_SENT_REPORT_KEYS {
        set.clear();
    }
    let _ = set.add(scope, key.into());
    false
}

fn record_prechecked_img_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    full_url: &str,
) {
    let map = if let Some(existing) = get_priv(scope, global, PRIV_IMG_CSP_PRECHECKED)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        existing
    } else {
        let m = v8::Map::new(scope);
        set_priv(scope, global, PRIV_IMG_CSP_PRECHECKED, m.into());
        m
    };
    if map.size() >= 256 {
        map.clear();
    }
    let k = v8_str(scope, full_url);
    let prev = map
        .get(scope, k.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let next = v8::Integer::new(scope, prev.saturating_add(1));
    let _ = map.set(scope, k.into(), next.into());
}

/// Consume a one-shot skip token recorded by `HTMLImageElement.prototype.src`
/// so `cb_img_fetch_start` does not double-check/double-report an image whose
/// CSP check already ran synchronously at the JS callsite.
pub(super) fn consume_prechecked_img_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url: &str,
) -> bool {
    let Some(map) = get_priv(scope, global, PRIV_IMG_CSP_PRECHECKED)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return false;
    };
    let k = v8_str(scope, url);
    let count = map
        .get(scope, k.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if count <= 0 {
        return false;
    }
    if count == 1 {
        let _ = map.delete(scope, k.into());
    } else {
        let next = v8::Integer::new(scope, count - 1);
        let _ = map.set(scope, k.into(), next.into());
    }
    true
}

fn is_iframe_connected_or_nested(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    if get_prop(scope, el, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        return true;
    }
    let mut cur = el;
    for _ in 0..64 {
        let Some(p) = get_prop(scope, cur, "parentNode")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return false;
        };
        if get_prop(scope, p, "nodeType").and_then(|v| v.int32_value(scope)) == Some(9) {
            return true;
        }
        cur = p;
    }
    false
}

/// Detect iframes blocked by `frame-ancestors` or `X-Frame-Options` even during
/// the synchronous `load` event fired inside `finish_empty_iframe_load` (which
/// runs right before `_iframeBlocked = true` is stamped).
fn detect_and_stamp_iframe_blocked(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    if get_prop(scope, el, "_iframeBlocked").is_some_and(|v| v.boolean_value(scope)) {
        return true;
    }
    let doc_url = get_prop(scope, el, "_iframeDoc")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "_url"))
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if doc_url != "data:text/html," {
        return false;
    }
    let src_attr = {
        let sk = v8_str(scope, "src");
        call_method(scope, el, "getAttribute", &[sk.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default()
    };
    let src_low = src_attr.trim_start().to_ascii_lowercase();
    if src_low.starts_with("data:") {
        return false;
    }
    let tv = v8::Boolean::new(scope, true);
    let k = v8_str(scope, "_iframeBlocked");
    let _ = el.define_own_property(scope, k.into(), tv.into(), PropertyAttribute::DONT_ENUM);
    true
}

unsafe extern "C" fn cb_csp_iframe_cdoc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig_get) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    if detect_and_stamp_iframe_blocked(scope, this) {
        rv.set_null();
        return;
    }
    if let Some(res) = orig_get.call(scope, this.into(), &[]) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_csp_iframe_cwin_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig_get) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    if detect_and_stamp_iframe_blocked(scope, this) {
        if !is_iframe_connected_or_nested(scope, this) {
            rv.set_null();
            return;
        }
        if get_prop(scope, global, "__diting_frameWindowFace").is_some_and(|v| v.is_function()) {
            if let Some(face) =
                call_global(scope, global, "__diting_frameWindowFace", &[this.into()])
            {
                rv.set(face);
                return;
            }
        }
        rv.set_null();
        return;
    }
    if let Some(res) = orig_get.call(scope, this.into(), &[]) {
        rv.set(res);
    }
}

unsafe extern "C" fn cb_csp_img_error_dispatch(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(img) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    if let Some(ev_ctor) =
        get_prop(tc, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ev_ty = v8_str(tc, "error");
        if let Some(ev) = ev_ctor.new_instance(tc, &[ev_ty.into()]) {
            let _ = call_method(tc, img, "dispatchEvent", &[ev.into()]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

unsafe extern "C" fn cb_csp_img_src_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(orig_set) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    let is_img = get_prop(scope, this, "localName")
        .or_else(|| get_prop(scope, this, "tagName"))
        .filter(|v| v.is_string())
        .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("img"));
    if !is_img {
        let _ = orig_set.call(scope, this.into(), &[args.get(0)]);
        return;
    }
    let val_arg = args.get(0);
    let Some(val_v8_s) = val_arg.to_string(scope) else {
        return;
    };
    let raw_str = val_v8_s.to_rust_string_lossy(scope);
    // Mark as JS-managed so `PARSER_SUBRESOURCE_BOOT_JS` will not re-check and
    // emit a duplicate CSP report for this image element.
    let bk = v8_str(scope, "_ditingRtBooted");
    let tv = v8::Boolean::new(scope, true);
    let _ = this.define_own_property(scope, bk.into(), tv.into(), PropertyAttribute::DONT_ENUM);

    let trimmed = raw_str.trim();
    if trimmed.is_empty() {
        let _ = orig_set.call(scope, this.into(), &[val_v8_s.into()]);
        return;
    }
    let global = scope.get_current_context().global(scope);
    let full_url = call_global(scope, global, "_resolveUrl", &[val_v8_s.into()])
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| trimmed.to_string());

    let allowed = check_element_csp(scope, global, "img", &full_url, "");
    if !allowed {
        let sk = v8_str(scope, "src");
        let _ = call_method(scope, this, "setAttribute", &[sk.into(), val_v8_s.into()]);
        if let Some(st) = get_prop(scope, global, "__diting_imgState")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|wm| call_method(scope, wm, "get", &[this.into()]))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let fv = v8::Boolean::new(scope, false);
            set_prop(scope, st, "complete", fv.into());
        }
        if let Some(cb) = mk_runtime_fn(scope, cb_csp_img_error_dispatch, this.into(), 0) {
            let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
        }
        return;
    }
    let low = full_url.to_ascii_lowercase();
    if !low.starts_with("data:") && !low.starts_with("blob:") {
        record_prechecked_img_csp(scope, global, &full_url);
    }
    let _ = orig_set.call(scope, this.into(), &[val_v8_s.into()]);
}

pub(super) fn install_csp_extra_wrappers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let gk = v8_str(scope, "get");
    let sk = v8_str(scope, "set");
    let ek = v8_str(scope, "enumerable");
    let ck = v8_str(scope, "configurable");

    if let Some(iframe_proto) = get_prop(scope, global, "HTMLIFrameElement")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for (prop, cb, gname) in [
            (
                "contentDocument",
                cb_csp_iframe_cdoc_get as RawCb,
                "get contentDocument",
            ),
            (
                "contentWindow",
                cb_csp_iframe_cwin_get as RawCb,
                "get contentWindow",
            ),
        ] {
            let pk: Local<Name> = v8_str(scope, prop).into();
            if let Some(d) = get_own_desc(scope, &h, iframe_proto, pk) {
                if let Some(orig_g) = d
                    .get(scope, gk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let orig_s = d
                        .get(scope, sk.into())
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
                    let enum_b = d
                        .get(scope, ek.into())
                        .is_none_or(|v| v.boolean_value(scope));
                    let cfg_b = d
                        .get(scope, ck.into())
                        .is_none_or(|v| v.boolean_value(scope));
                    let slot = alloc_patch_slot(scope, global, orig_g.into());
                    if let Some(new_g) = make_native_fn(scope, cb, gname, 0, Some(slot)) {
                        let k: Local<Name> = v8_str(scope, prop).into();
                        define_accessor(
                            scope,
                            &h,
                            iframe_proto,
                            k,
                            Some(new_g),
                            orig_s,
                            enum_b,
                            cfg_b,
                        );
                    }
                }
            }
        }
    }

    if let Some(img_proto) = get_prop(scope, global, "HTMLImageElement")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let sk_name: Local<Name> = v8_str(scope, "src").into();
        if let Some(d) = get_own_desc(scope, &h, img_proto, sk_name) {
            if let Some(orig_s) = d
                .get(scope, sk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let orig_g = d
                    .get(scope, gk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok());
                let enum_b = d
                    .get(scope, ek.into())
                    .is_none_or(|v| v.boolean_value(scope));
                let cfg_b = d
                    .get(scope, ck.into())
                    .is_none_or(|v| v.boolean_value(scope));
                let slot = alloc_patch_slot(scope, global, orig_s.into());
                if let Some(new_s) =
                    make_native_fn(scope, cb_csp_img_src_set, "set src", 1, Some(slot))
                {
                    let k: Local<Name> = v8_str(scope, "src").into();
                    define_accessor(scope, &h, img_proto, k, orig_g, Some(new_s), enum_b, cfg_b);
                }
            }
        }
    }
}

unsafe extern "C" fn cb_wasm_streaming_entry(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);

    if let Ok(step_arr) = Local::<v8::Array>::try_from(args.data()) {
        let step = step_arr
            .get_index(scope, 0)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        let import_obj = step_arr
            .get_index(scope, 1)
            .unwrap_or_else(|| v8::undefined(scope).into());
        if step == 10 || step == 11 {
            let Ok(resp) = Local::<v8::Object>::try_from(args.get(0)) else {
                throw_type_error(scope, "Argument 0 must be a Response");
                return;
            };
            if !get_prop(scope, resp, "ok").is_some_and(|v| v.boolean_value(scope)) {
                throw_type_error(
                    scope,
                    "HTTP error status code in WebAssembly streaming compilation",
                );
                return;
            }
            let ct = get_prop(scope, resp, "headers")
                .and_then(|h| Local::<v8::Object>::try_from(h).ok())
                .and_then(|h| {
                    let ck = v8_str(scope, "content-type");
                    call_method(scope, h, "get", &[ck.into()])
                })
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !ct
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/wasm")
            {
                throw_type_error(
                    scope,
                    "Incorrect response MIME type. Expected 'application/wasm'.",
                );
                return;
            }
            let Some(ab_p) = call_method(scope, resp, "arrayBuffer", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                throw_type_error(scope, "Response missing arrayBuffer()");
                return;
            };
            let next_data = v8::Array::new(scope, 2);
            let next_step = v8::Integer::new(scope, if step == 10 { 20 } else { 21 });
            next_data.set_index(scope, 0, next_step.into());
            next_data.set_index(scope, 1, import_obj);
            if let Some(cb) = mk_runtime_fn(scope, cb_wasm_streaming_entry, next_data.into(), 1) {
                if let Some(p2) = call_method(scope, ab_p, "then", &[cb.into()]) {
                    rv.set(p2);
                }
            }
            return;
        }
        let Some(wasm) = get_prop(scope, global, "WebAssembly")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        let bytes = args.get(0);
        let res = if step == 20 {
            call_method(scope, wasm, "compile", &[bytes])
        } else if import_obj.is_undefined() {
            call_method(scope, wasm, "instantiate", &[bytes])
        } else {
            call_method(scope, wasm, "instantiate", &[bytes, import_obj])
        };
        if let Some(p) = res {
            rv.set(p);
        }
        return;
    }

    let is_inst = args.data().int32_value(scope).unwrap_or(0) == 1;
    let Some(resolved) = get_prop(scope, global, "Promise")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|pc| call_method(scope, pc, "resolve", &[args.get(0)]))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let step_data = v8::Array::new(scope, 2);
    let step_v = v8::Integer::new(scope, if is_inst { 11 } else { 10 });
    step_data.set_index(scope, 0, step_v.into());
    step_data.set_index(scope, 1, args.get(1));
    if let Some(cb) = mk_runtime_fn(scope, cb_wasm_streaming_entry, step_data.into(), 1) {
        if let Some(p) = call_method(scope, resolved, "then", &[cb.into()]) {
            rv.set(p);
        }
    }
}

pub fn install_wasm_compile_streaming(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(wasm) =
        get_prop(scope, global, "WebAssembly").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    for (name, flag) in [("compileStreaming", 0i32), ("instantiateStreaming", 1i32)] {
        if !get_prop(scope, wasm, name).is_some_and(|v| v.is_function()) {
            let dv: Local<v8::Value> = v8::Integer::new(scope, flag).into();
            if let Some(f) = make_native_fn(scope, cb_wasm_streaming_entry, name, 1, Some(dv)) {
                let k = v8_str(scope, name);
                let _ =
                    wasm.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            }
        }
    }
}
