//! Phase D2a: Native `HTMLMediaElement` / `HTMLVideoElement` state & blob MP4
//! metadata loader (`__ditingMediaMetaLoad`), `Image` & `Audio` constructors
//! (`__diting_imgState`, `__diting_attachImgState`), body-window reflecting `on*`
//! event handlers (`_BODY_WINDOW_EVENT_SET`, `_bodyWindowInline`,
//! `__diting_installWindowOnHandlers`), and [`install_htmlelem`].
//!
//! Replaces lines 1016–1373 of `htmlelem.js`.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, v8_str};
use super::crypto_keys_d1p::set_bool;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, RawCb};
use super::htmlelem_core_d2::{def_own_hidden, install_htmlelem_core};
use super::htmlelem_img_win_d2::{
    cb_attach_img_state_fn, cb_audio_ctor, cb_body_win_inline_fn, cb_body_win_on_get,
    cb_body_win_on_set, cb_image_ctor, cb_img_fetch_err, cb_img_fetch_ok, cb_img_fetch_start,
    cb_img_st_load, cb_img_timer_data_blob, cb_install_win_on_handlers, cb_plain_win_on_get,
    install_image_audio_and_body_win,
};
use super::htmlelem_svg_canvas_d2::install_svg_and_canvas;
use super::svg_values_d1q::{
    el_get_attr, get_num, set_num, svg_dacc, svg_dconst, svg_dmth, svg_proto, svg_throw_dom,
    svg_throw_type,
};

pub(crate) fn htmlelem_media_img_external_refs() -> [RawCb; 27] {
    [
        cb_media_prop_get,
        cb_media_duration_set,
        cb_media_curtime_set,
        cb_media_rate_set,
        cb_media_meta_load_fn,
        cb_media_meta_timer,
        cb_media_play,
        cb_media_pause,
        cb_media_load,
        cb_media_play_pause_timer,
        cb_attach_img_state_fn,
        cb_img_st_load,
        cb_img_timer_data_blob,
        cb_img_fetch_start,
        cb_img_fetch_ok,
        cb_img_fetch_err,
        cb_image_ctor,
        cb_audio_ctor,
        cb_body_win_inline_fn,
        cb_body_win_on_get,
        cb_body_win_on_set,
        cb_plain_win_on_get,
        cb_install_win_on_handlers,
        cb_media_unused_1,
        cb_media_unused_2,
        cb_media_unused_3,
        cb_media_unused_4,
    ]
}

unsafe extern "C" fn cb_media_unused_1(_: *const FunctionCallbackInfo) {}
unsafe extern "C" fn cb_media_unused_2(_: *const FunctionCallbackInfo) {}
unsafe extern "C" fn cb_media_unused_3(_: *const FunctionCallbackInfo) {}
unsafe extern "C" fn cb_media_unused_4(_: *const FunctionCallbackInfo) {}

pub(super) fn base64_encode_u8(bytes: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    let mut i = 0;
    while i + 3 <= bytes.len() {
        let n =
            (u32::from(bytes[i]) << 16) | (u32::from(bytes[i + 1]) << 8) | u32::from(bytes[i + 2]);
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(T[((n >> 6) & 63) as usize] as char);
        out.push(T[(n & 63) as usize] as char);
        i += 3;
    }
    let rem = bytes.len() - i;
    if rem == 1 {
        let n = u32::from(bytes[i]) << 16;
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push_str("==");
    } else if rem == 2 {
        let n = (u32::from(bytes[i]) << 16) | (u32::from(bytes[i + 1]) << 8);
        out.push(T[((n >> 18) & 63) as usize] as char);
        out.push(T[((n >> 12) & 63) as usize] as char);
        out.push(T[((n >> 6) & 63) as usize] as char);
        out.push('=');
    }
    out
}

pub(super) fn dispatch_simple_ev(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    name: &str,
) {
    if let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let tv = v8_str(scope, name);
        if let Some(ev) = ev_ctor.new_instance(scope, &[tv.into()]) {
            let _ = call_method(scope, el, "dispatchEvent", &[ev.into()]);
        }
    }
}

// ---------- HTMLMediaElement & HTMLVideoElement -----------------------------
// Prop getter modes:
// 0=paused, 1=ended/seeking(false), 2=duration, 3=currentTime, 4=playbackRate,
// 5=readyState, 6=networkState, 7=buffered, 8=played, 9=seekable,
// 10=videoWidth, 11=videoHeight, 12=currentSrc

unsafe extern "C" fn cb_media_prop_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let mode = args.data().int32_value(scope).unwrap_or(0);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    match mode {
        0 => {
            let playing = get_prop(scope, this, "_playing")
                .is_some_and(|v| v.is_boolean() && v.boolean_value(scope));
            rv.set_bool(!playing);
        }
        1 => rv.set_bool(false),
        2 => {
            if let Some(d) =
                get_prop(scope, this, "_mediaDuration").filter(|v| !v.is_null_or_undefined())
            {
                rv.set(d);
                return;
            }
            if let Some(ms) = get_prop(scope, this, "_mediaSource")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(d) = get_prop(scope, ms, "duration") {
                    rv.set(d);
                    return;
                }
            }
            rv.set(v8::Number::new(scope, f64::NAN).into());
        }
        3 => {
            let ct = get_num(scope, this, "_currentTime")
                .filter(|n| !n.is_nan() && *n != 0.0)
                .unwrap_or(0.0);
            rv.set(v8::Number::new(scope, ct).into());
        }
        4 => {
            let pr = get_num(scope, this, "_playbackRate").unwrap_or(1.0);
            rv.set(v8::Number::new(scope, pr).into());
        }
        5 => {
            let rs = get_num(scope, this, "_mediaReadyState")
                .map(|n| n as i32)
                .unwrap_or(0);
            rv.set(v8::Integer::new(scope, rs).into());
        }
        6 => {
            let ns = get_num(scope, this, "_mediaNetworkState")
                .map(|n| n as i32)
                .unwrap_or(0);
            rv.set(v8::Integer::new(scope, ns).into());
        }
        7 => {
            let pairs = get_prop(scope, this, "_mediaSource")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|ms| call_method(scope, ms, "_unionBuffered", &[]))
                .unwrap_or_else(|| v8::Array::new(scope, 0).into());
            if let Some(tr) = call_global(scope, global, "_mediaRanges", &[pairs]) {
                rv.set(tr);
            }
        }
        8 => {
            let empty = v8::Array::new(scope, 0);
            if let Some(tr) = call_global(scope, global, "_mediaRanges", &[empty.into()]) {
                rv.set(tr);
            }
        }
        9 => {
            let Some(ms) = get_prop(scope, this, "_mediaSource")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                let empty = v8::Array::new(scope, 0);
                if let Some(tr) = call_global(scope, global, "_mediaRanges", &[empty.into()]) {
                    rv.set(tr);
                }
                return;
            };
            let d = get_num(scope, ms, "duration").unwrap_or(f64::NAN);
            if d.is_finite() && d > 0.0 {
                let outer = v8::Array::new(scope, 1);
                let pair = v8::Array::new(scope, 2);
                let z = v8::Integer::new(scope, 0);
                let dv = v8::Number::new(scope, d);
                pair.set_index(scope, 0, z.into());
                pair.set_index(scope, 1, dv.into());
                outer.set_index(scope, 0, pair.into());
                if let Some(tr) = call_global(scope, global, "_mediaRanges", &[outer.into()]) {
                    rv.set(tr);
                }
            } else if let Some(er) = get_prop(scope, global, "_EMPTY_RANGES") {
                rv.set(er);
            }
        }
        10 => {
            let w = get_num(scope, this, "_videoW")
                .map(|n| n as i32)
                .unwrap_or(0);
            rv.set(v8::Integer::new(scope, w).into());
        }
        11 => {
            let h = get_num(scope, this, "_videoH")
                .map(|n| n as i32)
                .unwrap_or(0);
            rv.set(v8::Integer::new(scope, h).into());
        }
        _ => {
            let cs = get_prop(scope, this, "_mediaCurrentSrc")
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "").into());
            rv.set(cs);
        }
    }
}

unsafe extern "C" fn cb_media_duration_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(nv) = args.get(0).number_value(scope) else {
        return;
    };
    set_num(scope, args.this(), "_mediaDuration", nv);
}

unsafe extern "C" fn cb_media_curtime_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(nv) = args.get(0).number_value(scope) else {
        return;
    };
    if !nv.is_finite() {
        svg_throw_type(
            scope,
            "Failed to set the 'currentTime' property on 'HTMLMediaElement': The provided double value is non-finite.",
        );
        return;
    }
    set_num(scope, args.this(), "_currentTime", nv);
}

fn fmt_playback_rate(scope: &mut v8::PinScope<'_, '_>, n: f64) -> String {
    let nv: Local<v8::Value> = v8::Number::new(scope, n).into();
    let p6 = nv
        .to_object(scope)
        .and_then(|no| {
            let six = v8::Integer::new(scope, 6);
            call_method(scope, no, "toPrecision", &[six.into()])
        })
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| format!("{n:.6}"));
    if let Some((mant, exp)) = p6.split_once('e') {
        let m = mant.trim_end_matches('0').trim_end_matches('.');
        format!("{m}e{exp}")
    } else if p6.contains('.') {
        p6.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        p6
    }
}

unsafe extern "C" fn cb_media_rate_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(nv) = args.get(0).number_value(scope) else {
        return;
    };
    if !nv.is_finite() {
        svg_throw_type(
            scope,
            "Failed to set the 'playbackRate' property on 'HTMLMediaElement': The provided double value is non-finite.",
        );
        return;
    }
    if !(0.0..=16.0).contains(&nv) {
        let s = fmt_playback_rate(scope, nv);
        svg_throw_dom(
            scope,
            &format!(
                "Failed to set the 'playbackRate' property on 'HTMLMediaElement': The provided playback rate ({s}) is not in the supported playback range."
            ),
            "NotSupportedError",
        );
        return;
    }
    set_num(scope, args.this(), "_playbackRate", nv);
}

fn media_meta_load_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    src_hint: Option<Local<'_, v8::Value>>,
) {
    let src = src_hint
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .or_else(|| el_get_attr(scope, el, "src"))
        .unwrap_or_default();
    if !src.starts_with("blob:") {
        return;
    }
    if get_prop(scope, el, "_mediaSource")
        .is_some_and(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
    {
        return;
    }
    if get_prop(scope, global, "__mediaSources")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ms| get_prop(scope, ms, &src))
        .is_some_and(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
    {
        return;
    }
    let Some(u8a) = get_prop(scope, global, "__blobObjs")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|bo| get_prop(scope, bo, &src))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|b| get_prop(scope, b, "_bytes"))
        .and_then(|v| Local::<v8::Uint8Array>::try_from(v).ok())
    else {
        return;
    };
    let mut bytes = vec![0u8; u8a.byte_length()];
    u8a.copy_contents(&mut bytes);
    let b64 = base64_encode_u8(&bytes);

    let info_obj = {
        v8::tc_scope!(let tc, scope);
        let Some(ops) =
            get_prop(tc, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        let bv = v8_str(tc, &b64);
        let Some(raw) =
            call_method(tc, ops, "op_video_info", &[bv.into()]).and_then(|v| v.to_string(tc))
        else {
            return;
        };
        v8::json::parse(tc, raw).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    };
    let Some(info_o) = info_obj else { return };
    if !get_prop(scope, info_o, "ok").is_some_and(|v| v.is_boolean() && v.boolean_value(scope)) {
        return;
    }
    let dur = match get_prop(scope, info_o, "duration") {
        Some(dv) if dv.is_object() => f64::INFINITY,
        Some(dv) => dv.number_value(scope).unwrap_or(f64::NAN),
        None => f64::NAN,
    };
    let vw = get_prop(scope, info_o, "width")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let vh = get_prop(scope, info_o, "height")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let prev_tok = get_num(scope, el, "_mediaMetaToken").unwrap_or(0.0);
    let tok = prev_tok + 1.0;
    let tok_v = v8::Number::new(scope, tok);
    def_own_hidden(scope, el, "_mediaMetaToken", tok_v.into());

    let ctx = v8::Array::new(scope, 6);
    ctx.set_index(scope, 0, el.into());
    ctx.set_index(scope, 1, tok_v.into());
    let sv = v8_str(scope, &src);
    ctx.set_index(scope, 2, sv.into());
    let wv = v8::Integer::new(scope, vw);
    let hv = v8::Integer::new(scope, vh);
    let dv = v8::Number::new(scope, dur);
    ctx.set_index(scope, 3, wv.into());
    ctx.set_index(scope, 4, hv.into());
    ctx.set_index(scope, 5, dv.into());

    if let Some(cb) = v8::Function::builder_raw(cb_media_meta_timer)
        .data(ctx.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
    }
}

unsafe extern "C" fn cb_media_meta_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(el) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let tok = ctx
        .get_index(scope, 1)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    if get_num(scope, el, "_mediaMetaToken") != Some(tok) {
        return;
    }
    let Some(src_v) = ctx.get_index(scope, 2) else {
        return;
    };
    let Some(vw_v) = ctx.get_index(scope, 3) else {
        return;
    };
    let Some(vh_v) = ctx.get_index(scope, 4) else {
        return;
    };
    let Some(dur_v) = ctx.get_index(scope, 5) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    dispatch_simple_ev(tc, global, el, "emptied");
    let z0 = v8::Integer::new(tc, 0);
    let undef = v8::undefined(tc);
    def_own_hidden(tc, el, "_mediaNetworkState", z0.into());
    def_own_hidden(tc, el, "_mediaReadyState", z0.into());
    def_own_hidden(tc, el, "_videoW", z0.into());
    def_own_hidden(tc, el, "_videoH", z0.into());
    def_own_hidden(tc, el, "_mediaDuration", undef.into());
    dispatch_simple_ev(tc, global, el, "loadstart");
    let i2 = v8::Integer::new(tc, 2);
    let i4 = v8::Integer::new(tc, 4);
    def_own_hidden(tc, el, "_mediaNetworkState", i2.into());
    def_own_hidden(tc, el, "_mediaCurrentSrc", src_v);
    def_own_hidden(tc, el, "_videoW", vw_v);
    def_own_hidden(tc, el, "_videoH", vh_v);
    def_own_hidden(tc, el, "_mediaDuration", dur_v);
    def_own_hidden(tc, el, "_mediaReadyState", i4.into());
    dispatch_simple_ev(tc, global, el, "durationchange");
    if get_prop(tc, el, "tagName")
        .and_then(|v| v.to_string(tc))
        .is_some_and(|s| s.to_rust_string_lossy(tc) == "VIDEO")
    {
        dispatch_simple_ev(tc, global, el, "resize");
    }
    dispatch_simple_ev(tc, global, el, "loadedmetadata");
    dispatch_simple_ev(tc, global, el, "progress");
    let i1 = v8::Integer::new(tc, 1);
    def_own_hidden(tc, el, "_mediaNetworkState", i1.into());
    for ev in ["suspend", "loadeddata", "canplay", "canplaythrough"] {
        dispatch_simple_ev(tc, global, el, ev);
    }
}

unsafe extern "C" fn cb_media_meta_load_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let hint = if args.length() > 1 {
        Some(args.get(1))
    } else {
        None
    };
    let global = scope.get_current_context().global(scope);
    media_meta_load_impl(scope, global, el, hint);
}

// mode in arr[1]: 0 = play+playing, 1 = pause
unsafe extern "C" fn cb_media_play_pause_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(arr) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(el) = arr
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let mode = arr
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    if mode == 0 {
        dispatch_simple_ev(tc, global, el, "play");
        dispatch_simple_ev(tc, global, el, "playing");
    } else {
        dispatch_simple_ev(tc, global, el, "pause");
    }
}

unsafe extern "C" fn cb_media_play(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let was_paused = !get_prop(scope, this, "_playing")
        .is_some_and(|v| v.is_boolean() && v.boolean_value(scope));
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, this, "_playing", bt.into());
    if was_paused {
        let global = scope.get_current_context().global(scope);
        let arr = v8::Array::new(scope, 2);
        arr.set_index(scope, 0, this.into());
        let z = v8::Integer::new(scope, 0);
        arr.set_index(scope, 1, z.into());
        if let Some(cb) = v8::Function::builder_raw(cb_media_play_pause_timer)
            .data(arr.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
        }
    }
    if let Some(res) = v8::PromiseResolver::new(scope) {
        let p = res.get_promise(scope);
        let u = v8::undefined(scope);
        let _ = res.resolve(scope, u.into());
        rv.set(p.into());
    }
}

unsafe extern "C" fn cb_media_pause(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let was_playing =
        get_prop(scope, this, "_playing").is_some_and(|v| v.is_boolean() && v.boolean_value(scope));
    set_bool(scope, this, "_playing", false);
    if was_playing {
        let global = scope.get_current_context().global(scope);
        let arr = v8::Array::new(scope, 2);
        arr.set_index(scope, 0, this.into());
        let m1 = v8::Integer::new(scope, 1);
        let z = v8::Integer::new(scope, 0);
        arr.set_index(scope, 1, m1.into());
        if let Some(cb) = v8::Function::builder_raw(cb_media_play_pause_timer)
            .data(arr.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
        }
    }
}

unsafe extern "C" fn cb_media_load(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    media_meta_load_impl(scope, global, args.this(), None);
}

// ---------- Top-level `install_htmlelem` ------------------------------------

pub fn install_htmlelem(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    install_htmlelem_core(scope, global);
    install_svg_and_canvas(scope, global);

    // HTMLMediaElement & HTMLVideoElement state + constants + methods
    if let Some((mc, mp)) = svg_proto(scope, global, "HTMLMediaElement") {
        let mc_obj: Local<v8::Object> = mc.into();
        for (prop, mode) in [("paused", 0), ("ended", 1), ("seeking", 1)] {
            let mv = v8::Integer::new(scope, mode);
            svg_dacc(scope, mp, prop, cb_media_prop_get, None, Some(mv.into()));
        }
        let m2 = v8::Integer::new(scope, 2);
        let m3 = v8::Integer::new(scope, 3);
        let m4 = v8::Integer::new(scope, 4);
        svg_dacc(
            scope,
            mp,
            "duration",
            cb_media_prop_get,
            Some(cb_media_duration_set),
            Some(m2.into()),
        );
        svg_dacc(
            scope,
            mp,
            "currentTime",
            cb_media_prop_get,
            Some(cb_media_curtime_set),
            Some(m3.into()),
        );
        svg_dacc(
            scope,
            mp,
            "playbackRate",
            cb_media_prop_get,
            Some(cb_media_rate_set),
            Some(m4.into()),
        );
        for (prop, mode) in [
            ("readyState", 5),
            ("networkState", 6),
            ("buffered", 7),
            ("played", 8),
            ("seekable", 9),
        ] {
            let mv = v8::Integer::new(scope, mode);
            svg_dacc(scope, mp, prop, cb_media_prop_get, None, Some(mv.into()));
        }

        for (k, v) in [
            ("HAVE_NOTHING", 0),
            ("HAVE_METADATA", 1),
            ("HAVE_CURRENT_DATA", 2),
            ("HAVE_FUTURE_DATA", 3),
            ("HAVE_ENOUGH_DATA", 4),
            ("NETWORK_EMPTY", 0),
            ("NETWORK_IDLE", 1),
            ("NETWORK_LOADING", 2),
            ("NETWORK_NO_SOURCE", 3),
        ] {
            let ks = v8_str(scope, k);
            let vi = v8::Integer::new(scope, v);
            let _ =
                mp.define_own_property(scope, ks.into(), vi.into(), PropertyAttribute::READ_ONLY);
        }
        for (k, v) in [
            ("NETWORK_EMPTY", 0),
            ("NETWORK_IDLE", 1),
            ("NETWORK_LOADING", 2),
            ("NETWORK_NO_SOURCE", 3),
            ("HAVE_NOTHING", 0),
            ("HAVE_METADATA", 1),
            ("HAVE_CURRENT_DATA", 2),
            ("HAVE_FUTURE_DATA", 3),
            ("HAVE_ENOUGH_DATA", 4),
        ] {
            svg_dconst(scope, mc_obj, k, v);
        }

        if let Some((_, vp)) = svg_proto(scope, global, "HTMLVideoElement") {
            let m10 = v8::Integer::new(scope, 10);
            let m11 = v8::Integer::new(scope, 11);
            svg_dacc(
                scope,
                vp,
                "videoWidth",
                cb_media_prop_get,
                None,
                Some(m10.into()),
            );
            svg_dacc(
                scope,
                vp,
                "videoHeight",
                cb_media_prop_get,
                None,
                Some(m11.into()),
            );
        }
        let m12 = v8::Integer::new(scope, 12);
        svg_dacc(
            scope,
            mp,
            "currentSrc",
            cb_media_prop_get,
            None,
            Some(m12.into()),
        );

        if let Some(mf) = make_native_fn(scope, cb_media_meta_load_fn, "", 2, None) {
            install_hidden_val(scope, global, "__ditingMediaMetaLoad", mf.into());
        }
        svg_dmth(scope, mp, "play", 0, cb_media_play, None);
        svg_dmth(scope, mp, "pause", 0, cb_media_pause, None);
        svg_dmth(scope, mp, "load", 0, cb_media_load, None);
    }

    install_image_audio_and_body_win(scope, global);
}
