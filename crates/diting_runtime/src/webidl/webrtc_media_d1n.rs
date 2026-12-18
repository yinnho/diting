//! Phase D1n-3b: Native `MediaStream`, `MediaStreamTrack`, `SpeechSynthesisUtterance`,
//! `CacheStorage` (`globalThis.caches`), and `setHTMLUnsafe`/`getHTML`/`parseHTMLUnsafe`
//! (`webrtc.js` part 1).

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, new_weak_map, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::value_families::{build_iface, seal_iface};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn webrtc_media_external_refs() -> [RawCb; 12] {
    [
        cb_ms_ctor,
        cb_ms_active_get,
        cb_ms_method,
        cb_mst_ctor,
        cb_mst_member,
        cb_html_unsafe,
        cb_ssu_ctor,
        cb_ssu_acc,
        cb_is_utterance,
        cb_caches_method,
        cb_cache_method,
        cb_mst_on_acc,
    ]
}

pub(super) use super::v8_util::lift_slot;

pub(super) use super::v8_util::mk_op;

pub(super) fn read_op_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    data: Local<'_, v8::Value>,
) -> Option<(Local<'s, v8::Array>, i32)> {
    let pair = read_patch_slot(scope, data).and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let st_slot = pair.get_index(scope, 0)?;
    let op = pair.get_index(scope, 1)?.int32_value(scope)?;
    let st = read_patch_slot(scope, st_slot).and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    Some((st, op))
}

use super::convert::throw_type_error as throw_type_err;

fn random_uid64(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> String {
    const ALPHA: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(64);
    let math = get_prop(scope, global, "Math").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    for _ in 0..64 {
        let r = math
            .and_then(|m| call_method(scope, m, "random", &[]))
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let idx = ((r * 64.0).floor() as usize).min(63);
        out.push(ALPHA[idx] as char);
    }
    out
}

use super::v8_util::promise_resolve;

use super::v8_util::promise_reject;

// ---- MediaStream ----

unsafe extern "C" fn cb_ms_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(ms) = lift_slot(scope, global, this) else {
        return;
    };
    let uuid = get_prop(scope, global, "crypto")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| call_method(scope, c, "randomUUID", &[]))
        .unwrap_or_else(|| v8_str(scope, "").into());
    set_prop(scope, ms, "id", uuid);
    let tracks = v8::Array::new(scope, 0);
    set_prop(scope, ms, "tracks", tracks.into());

    if let Ok(src) = Local::<v8::Object>::try_from(args.get(0)) {
        if get_prop(scope, src, "getTracks").is_some_and(|v| v.is_function()) {
            if let Some(arr) = call_method(scope, src, "getTracks", &[])
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                for i in 0..arr.length() {
                    if let Some(t) = arr.get_index(scope, i) {
                        let item = if let Ok(to) = Local::<v8::Object>::try_from(t) {
                            if get_prop(scope, to, "clone").is_some_and(|v| v.is_function()) {
                                call_method(scope, to, "clone", &[]).unwrap_or(t)
                            } else {
                                t
                            }
                        } else {
                            t
                        };
                        let _ = call_method(scope, this, "addTrack", &[item]);
                    }
                }
            }
        } else if let Some(len) = get_prop(scope, src, "length")
            .filter(|v| v.is_number())
            .and_then(|v| v.uint32_value(scope))
        {
            for i in 0..len {
                if let Some(t) = src.get_index(scope, i) {
                    let _ = call_method(scope, this, "addTrack", &[t]);
                }
            }
        }
    }
}

unsafe extern "C" fn cb_ms_active_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let mut active = false;
    if let Some(list) = lift_slot(scope, global, args.this())
        .and_then(|ms| get_prop(scope, ms, "tracks"))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..list.length() {
            if let Some(t) = list
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let rs = get_prop(scope, t, "readyState")
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if rs != "ended" {
                    active = true;
                    break;
                }
            }
        }
    }
    rv.set(v8::Boolean::new(scope, active).into());
}

unsafe extern "C" fn cb_ms_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let list = lift_slot(scope, global, this)
        .and_then(|ms| get_prop(scope, ms, "tracks"))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    match op {
        0 => {
            // getTracks()
            let out = v8::Array::new(scope, 0);
            if let Some(l) = list {
                for i in 0..l.length() {
                    if let Some(t) = l.get_index(scope, i) {
                        out.set_index(scope, i, t);
                    }
                }
            }
            rv.set(out.into());
        }
        1 | 2 => {
            // getAudioTracks / getVideoTracks
            let want = if op == 1 { "audio" } else { "video" };
            let out = v8::Array::new(scope, 0);
            let mut oi = 0u32;
            if let Some(l) = list {
                for i in 0..l.length() {
                    if let Some(t) = l
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let k = get_prop(scope, t, "kind")
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        if k == want {
                            out.set_index(scope, oi, t.into());
                            oi += 1;
                        }
                    }
                }
            }
            rv.set(out.into());
        }
        3 => {
            // addTrack(track)
            let Ok(track) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let k = get_prop(scope, track, "kind")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if k != "audio" && k != "video" {
                return;
            }
            let Some(l) = list else {
                return;
            };
            for i in 0..l.length() {
                if l.get_index(scope, i)
                    .is_some_and(|v| v.strict_equals(track.into()))
                {
                    return;
                }
            }
            let len = l.length();
            l.set_index(scope, len, track.into());
        }
        4 => {
            // removeTrack(track)
            let target = args.get(0);
            let Some(l) = list else {
                return;
            };
            for i in 0..l.length() {
                if l.get_index(scope, i)
                    .is_some_and(|v| v.strict_equals(target))
                {
                    let iv = v8::Integer::new(scope, i as i32);
                    let one = v8::Integer::new(scope, 1);
                    let _ = call_method(scope, l.into(), "splice", &[iv.into(), one.into()]);
                    break;
                }
            }
        }
        5 => {
            // clone()
            if let Some(ctor) = get_prop(scope, global, "MediaStream")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(c) = ctor.new_instance(scope, &[this.into()]) {
                    rv.set(c.into());
                }
            }
        }
        _ => {}
    }
}

// ---- MediaStreamTrack ----

unsafe extern "C" fn cb_mst_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    throw_type_err(
        scope,
        "Failed to construct 'MediaStreamTrack': Illegal constructor",
    );
}

fn mst_bag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    lift_slot(scope, global, this)
}

unsafe extern "C" fn cb_mst_on_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(bag) = mst_bag(scope, global, args.this()) else {
        return;
    };
    let code = args.data().int32_value(scope).unwrap_or(-1);
    let is_set = (code & 1) == 1;
    let name = match code >> 1 {
        0 => "onmute",
        1 => "onunmute",
        2 => "onended",
        3 => "oncapturehandlechange",
        _ => return,
    };
    if is_set {
        let v = args.get(0);
        let val: Local<v8::Value> = if v.is_function() {
            v
        } else {
            v8::null(scope).into()
        };
        set_prop(scope, bag, name, val);
    } else {
        let val = get_prop(scope, bag, name)
            .filter(|v| !v.is_undefined())
            .unwrap_or_else(|| v8::null(scope).into());
        rv.set(val);
    }
}

unsafe extern "C" fn cb_mst_member(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(bag) = mst_bag(scope, global, this) else {
        return;
    };
    match args.data().int32_value(scope).unwrap_or(-1) {
        0 => {
            // get kind (check liftSlot first, fallback to own __kind for AudioContext)
            let s = get_prop(scope, bag, "__kind")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| get_prop(scope, this, "__kind").filter(|v| v.boolean_value(scope)))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            rv.set(v8_str(scope, &s).into());
        }
        1 => {
            // get id
            if let Some(id) = get_prop(scope, bag, "__id").filter(|v| !v.is_undefined()) {
                rv.set(id);
                return;
            }
            let uid = random_uid64(scope, global);
            let uv = v8_str(scope, &uid);
            set_prop(scope, bag, "__id", uv.into());
            rv.set(uv.into());
        }
        2 => {
            // get label
            let s = get_prop(scope, bag, "__label")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            rv.set(v8_str(scope, &s).into());
        }
        3 => {
            // get enabled
            let b = get_prop(scope, bag, "__enabled")
                .filter(|v| !v.is_undefined())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(true);
            rv.set(v8::Boolean::new(scope, b).into());
        }
        4 => {
            // set enabled
            let b = args.get(0).boolean_value(scope);
            let bv = v8::Boolean::new(scope, b);
            set_prop(scope, bag, "__enabled", bv.into());
        }
        5 => rv.set(v8::Boolean::new(scope, false).into()),
        6 => {
            // get readyState
            let s = get_prop(scope, bag, "__rs")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "live".to_string());
            rv.set(v8_str(scope, &s).into());
        }
        7 | 16 => rv.set(v8::null(scope).into()),
        8 => {
            // get contentHint
            let s = get_prop(scope, bag, "__ch")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            rv.set(v8_str(scope, &s).into());
        }
        9 => {
            // set contentHint
            let s = args.get(0).to_rust_string_lossy(scope);
            let sv = v8_str(scope, &s);
            set_prop(scope, bag, "__ch", sv.into());
        }
        10 => {
            // applyConstraints
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if let Some(p) = promise_resolve(scope, global, undef) {
                rv.set(p);
            }
        }
        11 => {
            // clone()
            super::webrtc_sats_d1n::ensure_rtc_sats_filled(scope, global);
            let (Some(proto), Some(oc)) = (
                get_prop(scope, global, "MediaStreamTrack")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|c| get_prop(scope, c, "prototype")),
                get_prop(scope, global, "Object")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) else {
                return;
            };
            let Some(c) = call_method(scope, oc, "create", &[proto])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            if let Some(cbag) = mst_bag(scope, global, c) {
                let kind = get_prop(scope, bag, "__kind")
                    .filter(|v| v.boolean_value(scope))
                    .or_else(|| get_prop(scope, this, "__kind").filter(|v| v.boolean_value(scope)))
                    .unwrap_or_else(|| v8_str(scope, "").into());
                set_prop(scope, cbag, "__kind", kind);
                let lbl = get_prop(scope, bag, "__label")
                    .filter(|v| v.boolean_value(scope))
                    .unwrap_or_else(|| v8_str(scope, "").into());
                set_prop(scope, cbag, "__label", lbl);
                let rs = get_prop(scope, bag, "__rs")
                    .filter(|v| v.boolean_value(scope))
                    .unwrap_or_else(|| v8_str(scope, "live").into());
                set_prop(scope, cbag, "__rs", rs);
                if let Some(en) = get_prop(scope, bag, "__enabled").filter(|v| !v.is_undefined()) {
                    set_prop(scope, cbag, "__enabled", en);
                }
                if let Some(ch) = get_prop(scope, bag, "__ch").filter(|v| !v.is_undefined()) {
                    set_prop(scope, cbag, "__ch", ch);
                }
            }
            rv.set(c.into());
        }
        12..=14 => {
            // getCapabilities / getConstraints / getSettings
            rv.set(v8::Object::new(scope).into());
        }
        15 => {
            // stop()
            let ended = v8_str(scope, "ended");
            set_prop(scope, bag, "__rs", ended.into());
        }
        _ => {}
    }
}

// ---- setHTMLUnsafe / getHTML / parseHTMLUnsafe ----

unsafe extern "C" fn cb_html_unsafe(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    match args.data().int32_value(scope).unwrap_or(-1) {
        0 => {
            // Element.prototype.setHTMLUnsafe(html)
            if !super::finalize_ladders::check_min_args(
                scope,
                args.length(),
                1,
                "Element",
                "setHTMLUnsafe",
            ) {
                return;
            }
            let a0 = args.get(0);
            let s = if a0.is_null_or_undefined() {
                v8_str(scope, "")
            } else {
                let Some(js_s) = a0.to_string(scope) else {
                    return;
                };
                js_s
            };
            super::domcore_elem_d2::set_element_html_native_with_cmd(
                scope,
                global,
                args.this(),
                s,
                "set_html_unsafe",
            );
        }
        1 => {
            // Element.prototype.getHTML(options)
            if let Some(v) = super::domcore_elem_d2::get_node_html_with_options_native(
                scope,
                global,
                args.this(),
                args.get(0),
            ) {
                rv.set(v);
            }
        }
        2 => {
            // Document.parseHTMLUnsafe(html)
            let a0 = args.get(0);
            let s = if a0.is_null_or_undefined() {
                v8_str(scope, "")
            } else {
                let Some(js_s) = a0.to_string(scope) else {
                    return;
                };
                js_s
            };
            if let Some(dp_ctor) = get_prop(scope, global, "DOMParser")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(dp) = dp_ctor.new_instance(scope, &[]) {
                    let bt = v8::Boolean::new(scope, true);
                    set_prop(scope, global, "__diting_parseHtmlUnsafe", bt.into());
                    let mime = v8_str(scope, "text/html");
                    let doc = call_method(scope, dp, "parseFromString", &[s.into(), mime.into()]);
                    let bf = v8::Boolean::new(scope, false);
                    set_prop(scope, global, "__diting_parseHtmlUnsafe", bf.into());
                    if let Some(doc) = doc {
                        rv.set(doc);
                    }
                }
            }
        }
        _ => {}
    }
}

// ---- SpeechSynthesisUtterance ----

fn to_string_strict<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    val: Local<'_, v8::Value>,
    err_prefix: &str,
) -> Option<Local<'s, v8::String>> {
    let mut err_msg: Option<String> = None;
    let out = {
        v8::tc_scope!(let tc, scope);
        let r = val.to_string(tc);
        if let Some(ex) = tc.exception() {
            let msg = Local::<v8::Object>::try_from(ex)
                .ok()
                .and_then(|o| get_prop(tc, o, "message"))
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_else(|| "Cannot convert value to string".to_string());
            err_msg = Some(msg);
            tc.reset();
            None
        } else {
            r
        }
    };
    if let Some(m) = err_msg {
        throw_type_err(scope, &format!("{err_prefix}{m}"));
        return None;
    }
    out
}

fn to_number_strict(
    scope: &mut v8::PinScope<'_, '_>,
    val: Local<'_, v8::Value>,
    err_prefix: &str,
) -> Option<f64> {
    let mut err_msg: Option<String> = None;
    let out = {
        v8::tc_scope!(let tc, scope);
        let r = val.number_value(tc);
        if let Some(ex) = tc.exception() {
            let msg = Local::<v8::Object>::try_from(ex)
                .ok()
                .and_then(|o| get_prop(tc, o, "message"))
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_else(|| "Cannot convert value to number".to_string());
            err_msg = Some(msg);
            tc.reset();
            None
        } else {
            r
        }
    };
    if let Some(m) = err_msg {
        throw_type_err(scope, &format!("{err_prefix}{m}"));
        return None;
    }
    out
}

unsafe extern "C" fn cb_ssu_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.new_target().is_undefined() {
        throw_type_err(
            scope,
            "Failed to construct 'SpeechSynthesisUtterance': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let (Some(refl), Some(et)) = (
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, global, "EventTarget"),
    ) else {
        return;
    };
    let empty_args = v8::Array::new(scope, 0);
    let Some(self_obj) = call_method(
        scope,
        refl,
        "construct",
        &[et, empty_args.into(), args.new_target()],
    )
    .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
        return;
    };
    let text_v = if args.length() > 0 && !args.get(0).is_undefined() {
        let Some(s) = to_string_strict(
            scope,
            args.get(0),
            "Failed to construct 'SpeechSynthesisUtterance': ",
        ) else {
            return;
        };
        s
    } else {
        v8_str(scope, "")
    };
    let st = v8::Object::new(scope);
    set_prop(scope, st, "text", text_v.into());
    let emp = v8_str(scope, "");
    set_prop(scope, st, "lang", emp.into());
    let null_v: Local<v8::Value> = v8::null(scope).into();
    set_prop(scope, st, "voice", null_v);
    let one = v8::Number::new(scope, 1.0);
    set_prop(scope, st, "volume", one.into());
    set_prop(scope, st, "rate", one.into());
    set_prop(scope, st, "pitch", one.into());
    let h = v8::Object::new(scope);
    set_prop(scope, st, "h", h.into());
    wm_set(scope, wm, self_obj.into(), st.into());
    rv.set(self_obj.into());
}

unsafe extern "C" fn cb_ssu_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some((arr, op)) = read_op_arr(scope, args.data()) else {
        return;
    };
    let Some(wm) = arr
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let this_v: Local<v8::Value> = args.this().into();
    let Some(st) = wm_get(scope, wm, this_v).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        throw_type_err(scope, "Illegal invocation");
        return;
    };
    let global = scope.get_current_context().global(scope);
    match op {
        0 | 2 => {
            let k = if op == 0 { "text" } else { "lang" };
            if let Some(v) = get_prop(scope, st, k) {
                rv.set(v);
            }
        }
        1 | 3 => {
            let k = if op == 1 { "text" } else { "lang" };
            let prefix =
                format!("Failed to set the '{k}' property on 'SpeechSynthesisUtterance': ");
            if let Some(s) = to_string_strict(scope, args.get(0), &prefix) {
                set_prop(scope, st, k, s.into());
            }
        }
        4 | 6 | 8 => {
            let k = match op {
                4 => "volume",
                6 => "rate",
                _ => "pitch",
            };
            if let Some(v) = get_prop(scope, st, k) {
                rv.set(v);
            }
        }
        5 | 7 | 9 => {
            let (k, lo, hi) = match op {
                5 => ("volume", 0.0_f64, 1.0_f64),
                7 => ("rate", 0.1_f64, 10.0_f64),
                _ => ("pitch", 0.0_f64, 2.0_f64),
            };
            let prefix =
                format!("Failed to set the '{k}' property on 'SpeechSynthesisUtterance': ");
            let Some(n) = to_number_strict(scope, args.get(0), &prefix) else {
                return;
            };
            if !n.is_finite() {
                throw_type_err(
                    scope,
                    &format!("{prefix}The provided float value is non-finite."),
                );
                return;
            }
            let clamped = (n.clamp(lo, hi) as f32) as f64;
            let nv = v8::Number::new(scope, clamped);
            set_prop(scope, st, k, nv.into());
        }
        10 => {
            if let Some(v) = get_prop(scope, st, "voice") {
                rv.set(v);
            }
        }
        11 => {
            let v = args.get(0);
            if v.is_null_or_undefined() {
                let null_v: Local<v8::Value> = v8::null(scope).into();
                set_prop(scope, st, "voice", null_v);
                return;
            }
            let ok = call_global(scope, global, "__diting_isSpeechVoice", &[v])
                .is_some_and(|r| r.boolean_value(scope));
            if !ok {
                throw_type_err(
                    scope,
                    "Failed to set the 'voice' property on 'SpeechSynthesisUtterance': Failed to convert value to 'SpeechSynthesisVoice'.",
                );
                return;
            }
            set_prop(scope, st, "voice", v);
        }
        20..=33 => {
            let idx = (op - 20) / 2;
            let is_set = (op - 20) % 2 == 1;
            let name = [
                "start", "end", "error", "pause", "resume", "mark", "boundary",
            ]
            .get(idx as usize)
            .copied()
            .unwrap_or("start");
            let Some(h) =
                get_prop(scope, st, "h").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            if is_set {
                let v = args.get(0);
                let val: Local<v8::Value> = if v.is_function() || (!v.is_null() && v.is_object()) {
                    v
                } else {
                    v8::null(scope).into()
                };
                set_prop(scope, h, name, val);
            } else {
                let val = get_prop(scope, h, name)
                    .filter(|v| v.boolean_value(scope))
                    .unwrap_or_else(|| v8::null(scope).into());
                rv.set(val);
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_is_utterance(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let v = args.get(0);
    if v.is_null_or_undefined() || (!v.is_object() && !v.is_function()) {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|x| Local::<v8::Object>::try_from(x).ok())
    else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    let ok = call_method(scope, wm, "has", &[v]).is_some_and(|r| r.boolean_value(scope));
    rv.set(v8::Boolean::new(scope, ok).into());
}

// ---- CacheStorage (`globalThis.caches`) ----

use super::cache_match_d1n::{
    cache_array_retain_indices, cache_entries_list, cache_item_matches, make_cache_entry,
    normalize_req, parse_cache_opts,
};

fn clone_req_without_signal<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    req: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(rc) =
        get_prop(scope, global, "Request").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let init = v8::Object::new(scope);
        let nv: Local<v8::Value> = v8::null(scope).into();
        set_prop(scope, init, "signal", nv);
        v8::tc_scope!(let tc, scope);
        if let Some(cloned) = rc.new_instance(tc, &[req.into(), init.into()]) {
            if !tc.has_caught() {
                return cloned;
            }
        }
    }
    req
}

fn clone_resp<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    res: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Ok(ro) = Local::<v8::Object>::try_from(res) {
        if get_prop(scope, ro, "clone").is_some_and(|v| v.is_function()) {
            v8::tc_scope!(let tc, scope);
            if let Some(c) = call_method(tc, ro, "clone", &[]) {
                if !tc.has_caught() {
                    return c;
                }
            }
        }
    }
    res
}

fn make_cache_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    entries: Local<'s, v8::Array>,
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    for (name, len, op) in [
        ("match", 1, 0),
        ("matchAll", 0, 1),
        ("put", 2, 2),
        ("delete", 1, 3),
        ("keys", 0, 4),
    ] {
        let cfg = v8::Array::new(scope, 2);
        cfg.set_index(scope, 0, entries.into());
        let ov = v8::Integer::new(scope, op);
        cfg.set_index(scope, 1, ov.into());
        if let Some(f) = make_native_fn(scope, cb_cache_method, name, len, Some(cfg.into())) {
            set_prop(scope, o, name, f.into());
        }
    }
    o
}

unsafe extern "C" fn cb_cache_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(entries) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let op = cfg
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    match op {
        0 => {
            // match(request, options)
            let opts = parse_cache_opts(scope, args.get(1));
            let val = if let Some(qreq) = normalize_req(scope, global, args.get(0)) {
                let mut found: Option<Local<v8::Value>> = None;
                for (_, sreq, sres) in cache_entries_list(scope, entries) {
                    if let Ok(sres_obj) = Local::<v8::Object>::try_from(sres) {
                        if cache_item_matches(scope, qreq, sreq, sres_obj, &opts) {
                            found = Some(clone_resp(scope, sres));
                            break;
                        }
                    }
                }
                found.unwrap_or_else(|| v8::undefined(scope).into())
            } else {
                v8::undefined(scope).into()
            };
            if let Some(p) = promise_resolve(scope, global, val) {
                rv.set(p);
            }
        }
        1 => {
            // matchAll(request?, options?)
            let req_arg = args.get(0);
            let opts = parse_cache_opts(scope, args.get(1));
            let arr = v8::Array::new(scope, 0);
            let mut oi = 0u32;
            if req_arg.is_undefined() {
                for (_, _, sres) in cache_entries_list(scope, entries) {
                    let c = clone_resp(scope, sres);
                    arr.set_index(scope, oi, c);
                    oi += 1;
                }
            } else if let Some(qreq) = normalize_req(scope, global, req_arg) {
                for (_, sreq, sres) in cache_entries_list(scope, entries) {
                    if let Ok(sres_obj) = Local::<v8::Object>::try_from(sres) {
                        if cache_item_matches(scope, qreq, sreq, sres_obj, &opts) {
                            let c = clone_resp(scope, sres);
                            arr.set_index(scope, oi, c);
                            oi += 1;
                        }
                    }
                }
            }
            if let Some(p) = promise_resolve(scope, global, arr.into()) {
                rv.set(p);
            }
        }
        2 => {
            // put(request, response)
            let res = args.get(1);
            if !res.boolean_value(scope) {
                let msg = v8_str(
                    scope,
                    "Failed to execute 'put' on 'Cache': 2 arguments required.",
                );
                let err = v8::Exception::type_error(scope, msg);
                if let Some(p) = promise_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            }
            if let Some(qreq) = normalize_req(scope, global, args.get(0)) {
                let undef = v8::undefined(scope);
                let default_opts = parse_cache_opts(scope, undef.into());
                let list = cache_entries_list(scope, entries);
                let mut keep: Vec<u32> = Vec::with_capacity(list.len());
                for (idx, sreq, sres) in list {
                    let matches = Local::<v8::Object>::try_from(sres)
                        .ok()
                        .is_some_and(|ro| cache_item_matches(scope, qreq, sreq, ro, &default_opts));
                    if !matches {
                        keep.push(idx);
                    }
                }
                cache_array_retain_indices(scope, entries, &keep);
                const MAX_CACHE_ENTRIES: u32 = 2048;
                if entries.length() >= MAX_CACHE_ENTRIES {
                    let err = super::convert::new_dom_exception(
                        scope,
                        "Cache entry quota exceeded.",
                        "QuotaExceededError",
                    );
                    if let Some(p) = promise_reject(scope, global, err) {
                        rv.set(p);
                    }
                    return;
                }
                let c = clone_resp(scope, res);
                let stored_req = clone_req_without_signal(scope, global, qreq);
                let entry = make_cache_entry(scope, stored_req, c);
                let end = entries.length();
                entries.set_index(scope, end, entry.into());
            }
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if let Some(p) = promise_resolve(scope, global, undef) {
                rv.set(p);
            }
        }
        3 => {
            // delete(request, options?)
            let opts = parse_cache_opts(scope, args.get(1));
            let mut deleted = false;
            if let Some(qreq) = normalize_req(scope, global, args.get(0)) {
                let list = cache_entries_list(scope, entries);
                let mut keep: Vec<u32> = Vec::with_capacity(list.len());
                for (idx, sreq, sres) in list {
                    let matches = Local::<v8::Object>::try_from(sres)
                        .ok()
                        .is_some_and(|ro| cache_item_matches(scope, qreq, sreq, ro, &opts));
                    if matches {
                        deleted = true;
                    } else {
                        keep.push(idx);
                    }
                }
                if deleted {
                    cache_array_retain_indices(scope, entries, &keep);
                }
            }
            let bv = v8::Boolean::new(scope, deleted);
            if let Some(p) = promise_resolve(scope, global, bv.into()) {
                rv.set(p);
            }
        }
        4 => {
            // keys(request?, options?)
            let req_arg = args.get(0);
            let opts = parse_cache_opts(scope, args.get(1));
            let out = v8::Array::new(scope, 0);
            let mut oi = 0u32;
            if req_arg.is_undefined() {
                for (_, sreq, _) in cache_entries_list(scope, entries) {
                    let cloned_req = clone_req_without_signal(scope, global, sreq);
                    out.set_index(scope, oi, cloned_req.into());
                    oi += 1;
                }
            } else if let Some(qreq) = normalize_req(scope, global, req_arg) {
                for (_, sreq, sres) in cache_entries_list(scope, entries) {
                    if let Ok(sres_obj) = Local::<v8::Object>::try_from(sres) {
                        if cache_item_matches(scope, qreq, sreq, sres_obj, &opts) {
                            let cloned_req = clone_req_without_signal(scope, global, sreq);
                            out.set_index(scope, oi, cloned_req.into());
                            oi += 1;
                        }
                    }
                }
            }
            if let Some(p) = promise_resolve(scope, global, out.into()) {
                rv.set(p);
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_caches_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some((arr, op)) = read_op_arr(scope, args.data()) else {
        return;
    };
    let Some(by_name) = arr
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    match op {
        0 => {
            let ks = args.get(0).to_rust_string_lossy(scope);
            let kv = v8_str(scope, &ks);
            const MAX_CACHES: usize = 128;
            let entries = match by_name
                .get(scope, kv.into())
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                Some(existing) => existing,
                None => {
                    if by_name.size() >= MAX_CACHES {
                        let err = super::convert::new_dom_exception(
                            scope,
                            "CacheStorage cache count quota exceeded.",
                            "QuotaExceededError",
                        );
                        if let Some(p) = promise_reject(scope, global, err) {
                            rv.set(p);
                        }
                        return;
                    }
                    let list = v8::Array::new(scope, 0);
                    let _ = by_name.set(scope, kv.into(), list.into());
                    list
                }
            };
            let cobj = make_cache_obj(scope, entries);
            if let Some(p) = promise_resolve(scope, global, cobj.into()) {
                rv.set(p);
            }
        }
        1 => {
            let opts = parse_cache_opts(scope, args.get(1));
            let cache_name = Local::<v8::Object>::try_from(args.get(1))
                .ok()
                .and_then(|o| get_prop(scope, o, "cacheName"))
                .filter(|v| !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope));
            let mut found: Option<Local<v8::Value>> = None;
            if let Some(qreq) = normalize_req(scope, global, args.get(0)) {
                let flat = by_name.as_array(scope);
                let mut i = 0u32;
                while i + 1 < flat.length() {
                    let cname_ok = match &cache_name {
                        Some(cn) => flat
                            .get_index(scope, i)
                            .is_some_and(|k| k.to_rust_string_lossy(scope) == *cn),
                        None => true,
                    };
                    if cname_ok {
                        if let Some(entries) = flat
                            .get_index(scope, i + 1)
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        {
                            for (_, sreq, sres) in cache_entries_list(scope, entries) {
                                if let Ok(sres_obj) = Local::<v8::Object>::try_from(sres) {
                                    if cache_item_matches(scope, qreq, sreq, sres_obj, &opts) {
                                        found = Some(clone_resp(scope, sres));
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    if found.is_some() {
                        break;
                    }
                    i += 2;
                }
            }
            let val = found.unwrap_or_else(|| v8::undefined(scope).into());
            if let Some(p) = promise_resolve(scope, global, val) {
                rv.set(p);
            }
        }
        2 => {
            let ks = args.get(0).to_rust_string_lossy(scope);
            let kv = v8_str(scope, &ks);
            let has = by_name.has(scope, kv.into()).unwrap_or(false);
            let bv = v8::Boolean::new(scope, has);
            if let Some(p) = promise_resolve(scope, global, bv.into()) {
                rv.set(p);
            }
        }
        3 => {
            let ks = args.get(0).to_rust_string_lossy(scope);
            let kv = v8_str(scope, &ks);
            let del = by_name.delete(scope, kv.into()).unwrap_or(false);
            let bv = v8::Boolean::new(scope, del);
            if let Some(p) = promise_resolve(scope, global, bv.into()) {
                rv.set(p);
            }
        }
        4 => {
            let flat = by_name.as_array(scope);
            let out = v8::Array::new(scope, 0);
            let mut oi = 0u32;
            let mut i = 0u32;
            while i < flat.length() {
                if let Some(k) = flat.get_index(scope, i) {
                    out.set_index(scope, oi, k);
                    oi += 1;
                }
                i += 2;
            }
            if let Some(p) = promise_resolve(scope, global, out.into()) {
                rv.set(p);
            }
        }
        _ => {}
    }
}

pub(super) fn install_webrtc_media(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    // 1. MediaStream
    if let Some((ctor, proto)) = build_iface(scope, global, "MediaStream", 0, cb_ms_ctor, None) {
        if let Some(gf) = make_native_fn(scope, cb_ms_active_get, "get active", 0, None) {
            def_acc_on(scope, global, proto, "active", gf, None);
        }
        for (name, len, op) in [
            ("getTracks", 0, 0),
            ("getAudioTracks", 0, 1),
            ("getVideoTracks", 0, 2),
            ("addTrack", 1, 3),
            ("removeTrack", 1, 4),
            ("clone", 0, 5),
        ] {
            let ov = v8::Integer::new(scope, op);
            if let Some(f) = make_native_fn(scope, cb_ms_method, name, len, Some(ov.into())) {
                let k = v8_str(scope, name);
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            }
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNative", &[ctor.into()]);
    }

    // 2. MediaStreamTrack (20 own proto members in Chrome raw order, constructor LAST)
    if let (Some(et_proto), Some(oc)) = (
        get_prop(scope, global, "EventTarget")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype")),
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) {
        if let Some(p) = call_method(scope, oc, "create", &[et_proto])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let add_g = |sc: &mut v8::PinScope<'_, '_>, name: &str, gop: i32, sop: Option<i32>| {
                let gov = v8::Integer::new(sc, gop);
                if let Some(gf) = make_native_fn(sc, cb_mst_member, name, 0, Some(gov.into())) {
                    let sf = sop.and_then(|so| {
                        let sov = v8::Integer::new(sc, so);
                        make_native_fn(sc, cb_mst_member, name, 1, Some(sov.into()))
                    });
                    def_acc_on(sc, global, p, name, gf, sf);
                }
            };
            let add_on = |sc: &mut v8::PinScope<'_, '_>, name: &str, idx: i32| {
                let gop = v8::Integer::new(sc, idx * 2);
                let sop = v8::Integer::new(sc, idx * 2 + 1);
                if let (Some(gf), Some(sf)) = (
                    make_native_fn(sc, cb_mst_on_acc, "", 0, Some(gop.into())),
                    make_native_fn(sc, cb_mst_on_acc, "", 1, Some(sop.into())),
                ) {
                    def_acc_on(sc, global, p, name, gf, Some(sf));
                }
            };
            let add_fn = |sc: &mut v8::PinScope<'_, '_>, name: &str, len: i32, op: i32| {
                let ov = v8::Integer::new(sc, op);
                if let Some(f) = make_native_fn(sc, cb_mst_member, name, len, Some(ov.into())) {
                    let _ = call_global(sc, global, "_markNative", &[f.into()]);
                    let k = v8_str(sc, name);
                    let _ = p.define_own_property(sc, k.into(), f.into(), PropertyAttribute::NONE);
                }
            };
            add_g(scope, "kind", 0, None);
            add_g(scope, "id", 1, None);
            add_g(scope, "label", 2, None);
            add_g(scope, "enabled", 3, Some(4));
            add_g(scope, "muted", 5, None);
            add_on(scope, "onmute", 0);
            add_on(scope, "onunmute", 1);
            add_g(scope, "readyState", 6, None);
            add_on(scope, "onended", 2);
            add_g(scope, "stats", 7, None);
            add_g(scope, "contentHint", 8, Some(9));
            add_fn(scope, "applyConstraints", 1, 10);
            add_fn(scope, "clone", 0, 11);
            add_fn(scope, "getCapabilities", 0, 12);
            add_fn(scope, "getConstraints", 0, 13);
            add_fn(scope, "getSettings", 0, 14);
            add_fn(scope, "stop", 0, 15);
            add_on(scope, "oncapturehandlechange", 3);
            add_fn(scope, "getCaptureHandle", 0, 16);

            let mst_ctor = v8::Function::builder_raw(cb_mst_ctor)
                .length(0)
                .build(scope);
            if let Some(ctor) = mst_ctor {
                let nk = v8_str(scope, "name");
                let nv = v8_str(scope, "MediaStreamTrack");
                let _ = ctor.define_own_property(
                    scope,
                    nk.into(),
                    nv.into(),
                    PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                );
                set_prop(scope, ctor.into(), "prototype", p.into());
                let ck = v8_str(scope, "constructor");
                let _ = p.define_own_property(
                    scope,
                    ck.into(),
                    ctor.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                let gk = v8_str(scope, "MediaStreamTrack");
                let _ = global.define_own_property(
                    scope,
                    gk.into(),
                    ctor.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                let _ = call_global(scope, global, "_markNative", &[ctor.into()]);
            }
        }
    }
}

pub(super) fn install_webrtc_tail(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    // 1. setHTMLUnsafe / getHTML / parseHTMLUnsafe
    if let Some(ep) = get_prop(scope, global, "Element")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for (name, len, op) in [("setHTMLUnsafe", 1, 0), ("getHTML", 0, 1)] {
            let ov = v8::Integer::new(scope, op);
            if let Some(f) = make_native_fn(scope, cb_html_unsafe, name, len, Some(ov.into())) {
                let _ = call_global(scope, global, "_markNative", &[f.into()]);
                set_prop(scope, ep, name, f.into());
                if op == 0 {
                    super::finalize_ladders::mark_self_arity(scope, f, "Element", name, 1, false);
                }
            }
        }
    }
    if let Some(doc_ctor) =
        get_prop(scope, global, "Document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if !get_prop(scope, doc_ctor, "parseHTMLUnsafe").is_some_and(|v| v.is_function()) {
            let ov = v8::Integer::new(scope, 2);
            if let Some(f) =
                make_native_fn(scope, cb_html_unsafe, "parseHTMLUnsafe", 1, Some(ov.into()))
            {
                let _ = call_global(scope, global, "_markNative", &[f.into()]);
                set_prop(scope, doc_ctor, "parseHTMLUnsafe", f.into());
            }
        }
    }

    // 2. SpeechSynthesisUtterance
    if let (Some(wm), Some(et_proto), Some(oc)) = (
        new_weak_map(scope, global),
        get_prop(scope, global, "EventTarget")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype")),
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) {
        let wm_slot = alloc_patch_slot(scope, global, wm.into());
        let st_arr = v8::Array::new(scope, 1);
        st_arr.set_index(scope, 0, wm.into());
        let arr_slot = alloc_patch_slot(scope, global, st_arr.into());
        if let Some(ctor) = v8::Function::builder_raw(cb_ssu_ctor)
            .data(wm_slot)
            .length(0)
            .build(scope)
        {
            let nk = v8_str(scope, "name");
            let nv = v8_str(scope, "SpeechSynthesisUtterance");
            let _ = ctor.define_own_property(
                scope,
                nk.into(),
                nv.into(),
                PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
            );
            if let Some(p) = call_method(scope, oc, "create", &[et_proto])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let ck = v8_str(scope, "constructor");
                let _ = p.define_own_property(
                    scope,
                    ck.into(),
                    ctor.into(),
                    PropertyAttribute::DONT_ENUM,
                );
                set_prop(scope, ctor.into(), "prototype", p.into());
                let mut pairs: Vec<(&str, i32, i32)> = vec![
                    ("text", 0, 1),
                    ("lang", 2, 3),
                    ("volume", 4, 5),
                    ("rate", 6, 7),
                    ("pitch", 8, 9),
                    ("voice", 10, 11),
                ];
                for (i, name) in [
                    "onstart",
                    "onend",
                    "onerror",
                    "onpause",
                    "onresume",
                    "onmark",
                    "onboundary",
                ]
                .iter()
                .enumerate()
                {
                    pairs.push((name, 20 + (i as i32) * 2, 21 + (i as i32) * 2));
                }
                for (name, gop, sop) in pairs {
                    let gos = mk_op(scope, global, arr_slot, gop);
                    let sos = mk_op(scope, global, arr_slot, sop);
                    let gn = format!("get {name}");
                    let sn = format!("set {name}");
                    if let (Some(gf), Some(sf)) = (
                        make_native_fn(scope, cb_ssu_acc, &gn, 0, Some(gos)),
                        make_native_fn(scope, cb_ssu_acc, &sn, 1, Some(sos)),
                    ) {
                        def_acc_on(scope, global, p, name, gf, Some(sf));
                    }
                }
                let tag_sym = v8::Symbol::get_to_string_tag(scope);
                let _ = p.define_own_property(
                    scope,
                    tag_sym.into(),
                    nv.into(),
                    PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                );
            }
            set_prop(scope, global, "SpeechSynthesisUtterance", ctor.into());
        }
        if let Some(iu) = make_native_fn(
            scope,
            cb_is_utterance,
            "__diting_isUtterance",
            1,
            Some(wm_slot),
        ) {
            let k = v8_str(scope, "__diting_isUtterance");
            let _ = global.define_own_property(
                scope,
                k.into(),
                iu.into(),
                PropertyAttribute::DONT_ENUM,
            );
        }
    }

    // 3. globalThis.caches
    let caches_arr = v8::Array::new(scope, 1);
    let by_name = v8::Map::new(scope);
    caches_arr.set_index(scope, 0, by_name.into());
    let cslot = alloc_patch_slot(scope, global, caches_arr.into());
    let caches_obj = v8::Object::new(scope);
    for (name, len, op) in [
        ("open", 1, 0),
        ("match", 1, 1),
        ("has", 1, 2),
        ("delete", 1, 3),
        ("keys", 0, 4),
    ] {
        let os = mk_op(scope, global, cslot, op);
        if let Some(f) = make_native_fn(scope, cb_caches_method, name, len, Some(os)) {
            set_prop(scope, caches_obj, name, f.into());
        }
    }
    set_prop(scope, global, "caches", caches_obj.into());
}
