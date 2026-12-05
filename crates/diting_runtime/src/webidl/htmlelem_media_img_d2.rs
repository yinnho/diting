//! Phase D2a: Native `HTMLMediaElement` / `HTMLVideoElement` state & blob MP4
//! metadata loader (`__ditingMediaMetaLoad`), `Image` & `Audio` constructors
//! (`__diting_imgState`, `__diting_attachImgState`), body-window reflecting `on*`
//! event handlers (`_BODY_WINDOW_EVENT_SET`, `_bodyWindowInline`,
//! `__diting_installWindowOnHandlers`), and [`install_htmlelem`].
//!
//! Replaces lines 1016–1373 of `htmlelem.js`.

use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute,
    PropertyDescriptor, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::crypto_keys_d1p::set_bool;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, mark_native, new_weak_map, read_patch_slot, wm_set, RawCb,
};
use super::htmlelem_core_d2::{def_own_hidden, install_htmlelem_core, push_hide_list};
use super::htmlelem_svg_canvas_d2::install_svg_and_canvas;
use super::svg_values_d1q::{
    el_get_attr, el_set_attr, get_num, set_num, svg_dacc, svg_dconst, svg_dmth, svg_proto,
    svg_throw_dom, svg_throw_type,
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

fn base64_encode_u8(bytes: &[u8]) -> String {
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

fn dispatch_simple_ev(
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
unsafe extern "C" fn cb_img_timer_data_blob(info: *const FunctionCallbackInfo) {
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

// ctx = [img, st, fullUrl, pageOrigin]
unsafe extern "C" fn cb_img_fetch_start(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(full_url) = ctx.get_index(scope, 2) else {
        return;
    };
    let Some(page_origin) = ctx.get_index(scope, 3) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let get_s = v8_str(scope, "GET");
    let hdr_s = v8_str(scope, "{}");
    let empty_s = v8_str(scope, "");
    let mode_s = v8_str(scope, "no-cors");
    let cred_s = v8_str(scope, "include");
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

unsafe extern "C" fn cb_img_fetch_ok(info: *const FunctionCallbackInfo) {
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
    let mut ok = false;
    let mut body_b64 = String::new();
    if let Some(raw_s) = args.get(0).to_string(scope) {
        v8::tc_scope!(let tc, scope);
        if let Some(parsed) =
            v8::json::parse(tc, raw_s).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let status = get_prop(tc, parsed, "status")
                .and_then(|v| v.int32_value(tc))
                .unwrap_or(0);
            ok = (200..=299).contains(&status);
            body_b64 = get_prop(tc, parsed, "bodyBase64")
                .and_then(|v| v.to_string(tc))
                .map(|s| s.to_rust_string_lossy(tc))
                .unwrap_or_default();
        }
    }
    if ok {
        let dj = dims_from_b64(scope, global, &body_b64);
        img_succeed(scope, global, img, st, &dj);
    } else {
        img_fail(scope, global, img, st);
    }
}

unsafe extern "C" fn cb_img_fetch_err(info: *const FunctionCallbackInfo) {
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
unsafe extern "C" fn cb_img_st_load(info: *const FunctionCallbackInfo) {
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

    let ctx = v8::Array::new(scope, 4);
    ctx.set_index(scope, 0, img.into());
    ctx.set_index(scope, 1, st.into());
    let fuv = v8_str(scope, &full_url);
    let pov = v8_str(scope, &page_origin);
    ctx.set_index(scope, 2, fuv.into());
    ctx.set_index(scope, 3, pov.into());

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

unsafe extern "C" fn cb_attach_img_state_fn(info: *const FunctionCallbackInfo) {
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

unsafe extern "C" fn cb_image_ctor(info: *const FunctionCallbackInfo) {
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

unsafe extern "C" fn cb_audio_ctor(info: *const FunctionCallbackInfo) {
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
            .is_some_and(|s| s.to_rust_string_lossy(scope) == "body");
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

unsafe extern "C" fn cb_body_win_inline_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    rv.set(body_window_inline(scope, global, args.get(0)));
}

unsafe extern "C" fn cb_body_win_on_get(info: *const FunctionCallbackInfo) {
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

unsafe extern "C" fn cb_plain_win_on_get(info: *const FunctionCallbackInfo) {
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

unsafe extern "C" fn cb_body_win_on_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(key_v) = read_patch_slot(scope, args.data()) else {
        return;
    };
    let fn_v: Local<v8::Value> = if args.get(0).is_function() {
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
}

unsafe extern "C" fn cb_install_win_on_handlers(info: *const FunctionCallbackInfo) {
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

    if let Some((_, body_p)) = svg_proto(scope, global, "HTMLBodyElement") {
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
