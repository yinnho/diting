//! Native Rust implementation of `VideoPlaybackQuality`, `HTMLMediaElement`,
//! `HTMLVideoElement`, `HTMLImageElement`, and `new Image()` emulation state
//! (Phase C3c-4a, replaces `platform/htmlmedia.impl.js`,
//! `platform/gen/htmlmedia.gen.js`, and `platform/imagestate.impl.js`).
//!
//! All snapshot-time callbacks pass ONLY Smi indices into `.data(...)` (never
//! heap JS objects), keeping V8 152 snapshot serialization safe.

use super::convert::{dom_string, fail, throw_dom_exception};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::htmlelement_api::{get_own_desc, has_own, install_on_handler, reseat_proto};
use super::reflect::{install_elem_reflector, to_uint32};
use super::value_families::{
    build_iface, define_method_on, is_instance_of_global, require_args, seal_iface,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn htmlmedia_external_refs() -> [RawCb; 11] {
    [
        cb_vpq_ctor,
        cb_media_const,
        cb_chain_get,
        cb_chain_set,
        cb_media_get,
        cb_media_set,
        cb_media_call,
        cb_tt_length,
        cb_img_state_get,
        cb_img_state_dim_set,
        cb_img_state_src_set,
    ]
}

fn new_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, "WeakMap").unwrap();
    let ctor = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
    ctor.new_instance(scope, &[])
}

fn get_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    name: &str,
) -> Option<Local<'s, v8::Object>> {
    let k = v8::String::new(scope, name).unwrap();
    let ctor = Local::<v8::Object>::try_from(global.get(scope, k.into())?).ok()?;
    let pk = v8::String::new(scope, "prototype").unwrap();
    Local::<v8::Object>::try_from(ctor.get(scope, pk.into())?).ok()
}

fn object_create<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    proto: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let ok = v8::String::new(scope, "Object").unwrap();
    let ck = v8::String::new(scope, "create").unwrap();
    let oc = Local::<v8::Object>::try_from(global.get(scope, ok.into())?).ok()?;
    let cf = Local::<v8::Function>::try_from(oc.get(scope, ck.into())?).ok()?;
    Local::<v8::Object>::try_from(cf.call(scope, oc.into(), &[proto.into()])?).ok()
}

fn media_st<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    wm: Local<v8::Object>,
    el: Local<v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(s) =
        wm_get(scope, wm, el.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return s;
    }
    let s = v8::Object::new(scope);
    let one: Local<v8::Value> = v8::Number::new(scope, 1.0).into();
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let fls: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    let tru: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let nul: Local<v8::Value> = v8::null(scope).into();
    for (k, v) in [
        ("volume", one),
        ("muted", fls),
        ("preservesPitch", tru),
        ("defaultPlaybackRate", one),
        ("mediaKeys", nul),
        ("srcObject", nul),
        ("ttList", nul),
        ("tracks", nul),
        ("remote", nul),
        ("controlsList", nul),
        ("vfc", zero),
    ] {
        let ks = v8::String::new(scope, k).unwrap();
        s.set(scope, ks.into(), v);
    }
    wm_set(scope, wm, el.into(), s.into());
    s
}

fn fmt_num(scope: &mut v8::PinScope<'_, '_>, n: f64) -> String {
    let global = scope.get_current_context().global(scope);
    let nk = v8::String::new(scope, "Number").unwrap();
    let pk = v8::String::new(scope, "prototype").unwrap();
    let tpk = v8::String::new(scope, "toPrecision").unwrap();
    let raw = global
        .get(scope, nk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| c.get(scope, pk.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| p.get(scope, tpk.into()))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|f| {
            let nv: Local<v8::Value> = v8::Number::new(scope, n).into();
            let six: Local<v8::Value> = v8::Integer::new(scope, 6).into();
            f.call(scope, nv, &[six])
        })
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| format!("{n}"));
    if let Some(ei) = raw.find('e') {
        let mant = raw[..ei].trim_end_matches('0').trim_end_matches('.');
        format!("{mant}{}", &raw[ei..])
    } else if raw.contains('.') {
        raw.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        raw
    }
}

fn to_double(scope: &mut v8::PinScope<'_, '_>, v: Local<v8::Value>, prop: &str) -> Option<f64> {
    let pre = format!("Failed to set the '{prop}' property on 'HTMLMediaElement'");
    if v.is_symbol() {
        fail(
            scope,
            "Cannot convert a Symbol value to a number",
            Some(&pre),
        );
        return None;
    }
    let n = v.number_value(scope)?;
    if !n.is_finite() {
        fail(
            scope,
            "The provided double value is non-finite.",
            Some(&pre),
        );
        return None;
    }
    Some(n)
}

fn make_dom_exc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    msg: &str,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let dk = v8::String::new(scope, "DOMException").unwrap();
    let ctor = Local::<v8::Function>::try_from(global.get(scope, dk.into())?).ok()?;
    let m = v8::String::new(scope, msg).unwrap();
    let n = v8::String::new(scope, name).unwrap();
    ctor.new_instance(scope, &[m.into(), n.into()])
        .map(Into::into)
}

fn promise_resolve_undef<'s>(scope: &mut v8::PinScope<'s, '_>) -> Option<Local<'s, v8::Value>> {
    let r = v8::PromiseResolver::new(scope)?;
    let u = v8::undefined(scope);
    r.resolve(scope, u.into());
    Some(r.get_promise(scope).into())
}

fn promise_reject_dom<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    msg: &str,
    name: &str,
) -> Option<Local<'s, v8::Value>> {
    let err = make_dom_exc(scope, msg, name)?;
    let r = v8::PromiseResolver::new(scope)?;
    r.reject(scope, err);
    Some(r.get_promise(scope).into())
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_vpq_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    fail(
        scope,
        "Illegal constructor",
        Some("Failed to construct 'VideoPlaybackQuality'"),
    );
}

// 0=null, 1="", 2=0
unsafe extern "C" fn cb_media_const(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let v: Local<v8::Value> = match args.data().int32_value(scope).unwrap_or(0) {
        1 => v8::String::empty(scope).into(),
        2 => v8::Integer::new(scope, 0).into(),
        _ => v8::null(scope).into(),
    };
    ReturnValue::from_function_callback_info(info).set(v);
}

unsafe extern "C" fn cb_chain_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Some(f) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(res) = f.call(scope, args.this().into(), &[]) {
            ReturnValue::from_function_callback_info(info).set(res);
        }
    }
}

unsafe extern "C" fn cb_chain_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Some(f) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let _ = f.call(scope, args.this().into(), &[args.get(0)]);
    }
}

unsafe extern "C" fn cb_tt_length(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(s) = Local::<v8::Object>::try_from(args.data()) {
        let tk = v8::String::new(scope, "tracks").unwrap();
        let len = s
            .get(scope, tk.into())
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .map(|a| a.length())
            .unwrap_or(0);
        ReturnValue::from_function_callback_info(info)
            .set(v8::Integer::new_from_unsigned(scope, len).into());
    }
}

fn ensure_text_tracks<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    s: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let ttk = v8::String::new(scope, "ttList").unwrap();
    if let Some(v) = s.get(scope, ttk.into()) {
        if !v.is_null_or_undefined() {
            return Some(v);
        }
    }
    let global = scope.get_current_context().global(scope);
    let h = obj_helpers(scope, global)?;
    let proto = get_proto(scope, global, "TextTrackList")?;
    let tracks = v8::Array::new(scope, 0);
    let tk = v8::String::new(scope, "tracks").unwrap();
    s.set(scope, tk.into(), tracks.into());
    let list = object_create(scope, proto)?;
    let g = make_native_fn(scope, cb_tt_length, "get length", 0, Some(s.into()));
    let lk: Local<Name> = v8::String::new(scope, "length").unwrap().into();
    define_accessor(scope, &h, list, lk, g, None, true, true);
    s.set(scope, ttk.into(), list.into());
    Some(list.into())
}

// getter tags:
// 0=volume, 1=muted, 2=preservesPitch, 3=defaultPlaybackRate, 4=mediaKeys,
// 5=srcObject, 6=textTracks, 7=remote, 8=controlsList, 9=complete
unsafe extern "C" fn cb_media_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(wm) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let el = args.this();
    let mut rv = ReturnValue::from_function_callback_info(info);
    if tag == 9 {
        rv.set(v8::Boolean::new(scope, true).into());
        return;
    }
    let s = media_st(scope, wm, el);
    match tag {
        0..=5 => {
            let key = match tag {
                0 => "volume",
                1 => "muted",
                2 => "preservesPitch",
                3 => "defaultPlaybackRate",
                4 => "mediaKeys",
                _ => "srcObject",
            };
            let ks = v8::String::new(scope, key).unwrap();
            if let Some(v) = s.get(scope, ks.into()) {
                rv.set(v);
            }
        }
        6 => {
            if let Some(v) = ensure_text_tracks(scope, s) {
                rv.set(v);
            }
        }
        7 => {
            let rk = v8::String::new(scope, "remote").unwrap();
            if let Some(v) = s.get(scope, rk.into()) {
                if !v.is_null_or_undefined() {
                    rv.set(v);
                    return;
                }
            }
            let global = scope.get_current_context().global(scope);
            if let Some(rp) = get_proto(scope, global, "RemotePlayback") {
                if let Some(r) = object_create(scope, rp) {
                    s.set(scope, rk.into(), r.into());
                    rv.set(r.into());
                }
            }
        }
        8 => {
            let ck = v8::String::new(scope, "controlsList").unwrap();
            if let Some(v) = s.get(scope, ck.into()) {
                if !v.is_null_or_undefined() {
                    rv.set(v);
                    return;
                }
            }
            let global = scope.get_current_context().global(scope);
            let dk = v8::String::new(scope, "DOMTokenList").unwrap();
            if let Some(ctor) = global
                .get(scope, dk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let ak = v8::String::new(scope, "controlslist").unwrap();
                let sup = v8::Array::new(scope, 3);
                for (i, t) in ["nodownload", "nofullscreen", "noremoteplayback"]
                    .iter()
                    .enumerate()
                {
                    let tv = v8::String::new(scope, t).unwrap();
                    sup.set_index(scope, i as u32, tv.into());
                }
                if let Some(dtl) = ctor.new_instance(scope, &[el.into(), ak.into(), sup.into()]) {
                    s.set(scope, ck.into(), dtl.into());
                    rv.set(dtl.into());
                }
            }
        }
        _ => {}
    }
}

// setter tags: 0=volume, 1=muted, 2=preservesPitch, 3=defaultPlaybackRate,
// 4=mediaKeys, 5=srcObject, 8=controlsList
unsafe extern "C" fn cb_media_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(wm) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let el = args.this();
    let v = args.get(0);
    match tag {
        0 => {
            let Some(n) = to_double(scope, v, "volume") else {
                return;
            };
            if !(0.0..=1.0).contains(&n) {
                let ns = fmt_num(scope, n);
                throw_dom_exception(
                    scope,
                    &format!("Failed to set the 'volume' property on 'HTMLMediaElement': The volume provided ({ns}) is outside the range [0, 1]."),
                    "IndexSizeError",
                );
                return;
            }
            let s = media_st(scope, wm, el);
            let k = v8::String::new(scope, "volume").unwrap();
            let nv: Local<v8::Value> = v8::Number::new(scope, n).into();
            s.set(scope, k.into(), nv);
        }
        1 => {
            let s = media_st(scope, wm, el);
            let k = v8::String::new(scope, "muted").unwrap();
            let bv: Local<v8::Value> = v8::Boolean::new(scope, v.boolean_value(scope)).into();
            s.set(scope, k.into(), bv);
        }
        2 => {
            let s = media_st(scope, wm, el);
            let k = v8::String::new(scope, "preservesPitch").unwrap();
            let bv: Local<v8::Value> = v8::Boolean::new(scope, v.boolean_value(scope)).into();
            s.set(scope, k.into(), bv);
        }
        3 => {
            let Some(n) = to_double(scope, v, "defaultPlaybackRate") else {
                return;
            };
            if (0.0..=16.0).contains(&n) {
                let s = media_st(scope, wm, el);
                let k = v8::String::new(scope, "defaultPlaybackRate").unwrap();
                let nv: Local<v8::Value> = v8::Number::new(scope, n).into();
                s.set(scope, k.into(), nv);
            }
        }
        4 => {
            let s = media_st(scope, wm, el);
            let k = v8::String::new(scope, "mediaKeys").unwrap();
            let mv: Local<v8::Value> = if v.is_undefined() {
                v8::null(scope).into()
            } else {
                v
            };
            s.set(scope, k.into(), mv);
        }
        5 => {
            let s = media_st(scope, wm, el);
            let k = v8::String::new(scope, "srcObject").unwrap();
            if v.is_null_or_undefined() {
                let nv: Local<v8::Value> = v8::null(scope).into();
                s.set(scope, k.into(), nv);
                return;
            }
            let global = scope.get_current_context().global(scope);
            let ok = is_instance_of_global(scope, global, v, "MediaStream")
                || is_instance_of_global(scope, global, v, "MediaSourceHandle");
            if !ok {
                fail(
                    scope,
                    "The provided value is not of type '(MediaSourceHandle or MediaStream)'.",
                    Some("Failed to set the 'srcObject' property on 'HTMLMediaElement'"),
                );
                return;
            }
            s.set(scope, k.into(), v);
        }
        8 => {
            let Some(val) = dom_string(
                scope,
                v,
                "Failed to set the 'controlsList' property on 'HTMLMediaElement'",
            ) else {
                return;
            };
            let sk = v8::String::new(scope, "setAttribute").unwrap();
            if let Some(f) = el
                .get(scope, sk.into())
                .and_then(|x| Local::<v8::Function>::try_from(x).ok())
            {
                let a0 = v8::String::new(scope, "controlslist").unwrap();
                let a1 = v8::String::new(scope, &val).unwrap();
                let _ = f.call(scope, el.into(), &[a0.into(), a1.into()]);
            }
        }
        _ => {}
    }
}

// call tags:
// 0=addTextTrack(1), 1=captureStream(0), 2=setSinkId(1), 3=setMediaKeys(1),
// 4=getVideoPlaybackQuality(0), 5=requestVideoFrameCallback(1),
// 6=cancelVideoFrameCallback(1), 7=requestPictureInPicture(0), 8=decode(0)
unsafe extern "C" fn cb_media_call(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(wm) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let el = args.this();
    let global = scope.get_current_context().global(scope);
    let mut rv = ReturnValue::from_function_callback_info(info);
    match tag {
        0 => {
            let ctx = "Failed to execute 'addTextTrack' on 'HTMLMediaElement'";
            if !require_args(scope, args.length(), 1, ctx) {
                return;
            }
            let Some(ks) = args.get(0).to_string(scope) else {
                return;
            };
            let kind = ks.to_rust_string_lossy(scope);
            if !matches!(
                kind.as_str(),
                "subtitles" | "captions" | "descriptions" | "chapters" | "metadata"
            ) {
                fail(
                    scope,
                    &format!("The provided value '{kind}' is not a valid enum value of type TextTrackKind."),
                    Some(ctx),
                );
                return;
            }
            let s = media_st(scope, wm, el);
            let _ = ensure_text_tracks(scope, s);
            let Some(tt_proto) = get_proto(scope, global, "TextTrack") else {
                return;
            };
            let Some(tt) = object_create(scope, tt_proto) else {
                return;
            };
            let label = if args.get(1).is_undefined() {
                String::new()
            } else {
                args.get(1)
                    .to_string(scope)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            };
            let lang = if args.get(2).is_undefined() {
                String::new()
            } else {
                args.get(2)
                    .to_string(scope)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            };
            for (k, v) in [
                ("kind", kind.as_str()),
                ("label", label.as_str()),
                ("language", lang.as_str()),
                ("mode", "hidden"),
            ] {
                let kk = v8::String::new(scope, k).unwrap();
                let vv = v8::String::new(scope, v).unwrap();
                let _ =
                    tt.define_own_property(scope, kk.into(), vv.into(), PropertyAttribute::NONE);
            }
            let tk = v8::String::new(scope, "tracks").unwrap();
            if let Some(arr) = s
                .get(scope, tk.into())
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let idx = arr.length();
                arr.set_index(scope, idx, tt.into());
            }
            rv.set(tt.into());
        }
        1 => {
            let mk = v8::String::new(scope, "MediaStream").unwrap();
            if let Some(ctor) = global
                .get(scope, mk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(ms) = ctor.new_instance(scope, &[]) {
                    rv.set(ms.into());
                }
            }
        }
        2 => {
            if !require_args(
                scope,
                args.length(),
                1,
                "Failed to execute 'setSinkId' on 'HTMLMediaElement'",
            ) {
                return;
            }
            if let Some(p) = promise_reject_dom(
                scope,
                "No permission to use requested device",
                "SecurityError",
            ) {
                rv.set(p);
            }
        }
        3 => {
            if !require_args(
                scope,
                args.length(),
                1,
                "Failed to execute 'setMediaKeys' on 'HTMLMediaElement'",
            ) {
                return;
            }
            let s = media_st(scope, wm, el);
            let k = v8::String::new(scope, "mediaKeys").unwrap();
            let mv: Local<v8::Value> = if args.get(0).is_undefined() {
                v8::null(scope).into()
            } else {
                args.get(0)
            };
            s.set(scope, k.into(), mv);
            if let Some(p) = promise_resolve_undef(scope) {
                rv.set(p);
            }
        }
        4 => {
            if let Some(vp) = get_proto(scope, global, "VideoPlaybackQuality") {
                if let Some(o) = object_create(scope, vp) {
                    rv.set(o.into());
                }
            }
        }
        5 => {
            if !require_args(
                scope,
                args.length(),
                1,
                "Failed to execute 'requestVideoFrameCallback' on 'HTMLVideoElement'",
            ) {
                return;
            }
            let s = media_st(scope, wm, el);
            let vk = v8::String::new(scope, "vfc").unwrap();
            let next = s
                .get(scope, vk.into())
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0)
                + 1;
            let nv: Local<v8::Value> = v8::Integer::new(scope, next).into();
            s.set(scope, vk.into(), nv);
            rv.set(nv);
        }
        6 => {
            let _ = require_args(
                scope,
                args.length(),
                1,
                "Failed to execute 'cancelVideoFrameCallback' on 'HTMLVideoElement'",
            );
        }
        7 => {
            if let Some(p) = promise_reject_dom(
                scope,
                "Metadata for the video element are not loaded yet.",
                "InvalidStateError",
            ) {
                rv.set(p);
            }
        }
        8 => {
            let gk = v8::String::new(scope, "getAttribute").unwrap();
            let (mut has_src, mut has_srcset) = (false, false);
            if let Some(gf) = el
                .get(scope, gk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let a0 = v8::String::new(scope, "src").unwrap();
                let a1 = v8::String::new(scope, "srcset").unwrap();
                has_src = gf
                    .call(scope, el.into(), &[a0.into()])
                    .map(|v| !v.is_null())
                    .unwrap_or(false);
                has_srcset = gf
                    .call(scope, el.into(), &[a1.into()])
                    .map(|v| !v.is_null())
                    .unwrap_or(false);
            }
            let p = if !has_src && !has_srcset {
                promise_reject_dom(
                    scope,
                    "The source image cannot be decoded.",
                    "EncodingError",
                )
            } else {
                promise_resolve_undef(scope)
            };
            if let Some(p) = p {
                rv.set(p);
            }
        }
        _ => {}
    }
}

// ---- imagestate.impl.js wrappers
fn img_state_get_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let sk = v8::String::new(scope, "__diting_imgState").unwrap();
    let wm = Local::<v8::Object>::try_from(global.get(scope, sk.into())?).ok()?;
    wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn is_broken_dim(scope: &mut v8::PinScope<'_, '_>, el: Local<v8::Object>, dim_attr: &str) -> bool {
    let hak = v8::String::new(scope, "hasAttribute").unwrap();
    let Some(ha_fn) = el
        .get(scope, hak.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return false;
    };
    let dk = v8::String::new(scope, dim_attr).unwrap();
    let has_dim = ha_fn
        .call(scope, el.into(), &[dk.into()])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if has_dim {
        return false;
    }
    let ic = v8::String::new(scope, "isConnected").unwrap();
    if !el
        .get(scope, ic.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return false;
    }
    let gak = v8::String::new(scope, "getAttribute").unwrap();
    let has_src = el
        .get(scope, gak.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|f| {
            let sk = v8::String::new(scope, "src").unwrap();
            f.call(scope, el.into(), &[sk.into()])
        })
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !has_src {
        return false;
    }
    let ck = v8::String::new(scope, "complete").unwrap();
    if el
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return false;
    }
    let nwk = v8::String::new(scope, "naturalWidth").unwrap();
    el.get(scope, nwk.into())
        .and_then(|v| v.number_value(scope))
        == Some(0.0)
}

// img state get tags: 0=complete, 1=naturalWidth, 2=naturalHeight, 3=width, 4=height
unsafe extern "C" fn cb_img_state_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(orig_get) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let el = args.this();
    let mut rv = ReturnValue::from_function_callback_info(info);
    match tag {
        0..=2 => {
            if let Some(q) = img_state_get_rec(scope, el) {
                let k = match tag {
                    0 => "complete",
                    1 => "naturalWidth",
                    _ => "naturalHeight",
                };
                let ks = v8::String::new(scope, k).unwrap();
                if let Some(v) = q.get(scope, ks.into()) {
                    rv.set(v);
                    return;
                }
            }
            if let Some(v) = orig_get.call(scope, el.into(), &[]) {
                rv.set(v);
            }
        }
        3 | 4 => {
            let (dim_k, fld_k, nat_k) = if tag == 3 {
                ("width", "w", "naturalWidth")
            } else {
                ("height", "h", "naturalHeight")
            };
            let nat_ks = v8::String::new(scope, nat_k).unwrap();
            if let Some(q) = img_state_get_rec(scope, el) {
                let fk = v8::String::new(scope, fld_k).unwrap();
                if let Some(fv) = q.get(scope, fk.into()) {
                    if !fv.is_null() {
                        rv.set(fv);
                        return;
                    }
                }
                let nat_v = el.get(scope, nat_ks.into());
                if let Some(nv) = nat_v {
                    if nv.boolean_value(scope) {
                        rv.set(nv);
                        return;
                    }
                }
                let fallback = if is_broken_dim(scope, el, dim_k) {
                    16
                } else {
                    0
                };
                rv.set(v8::Integer::new(scope, fallback).into());
                return;
            }
            let hak = v8::String::new(scope, "hasAttribute").unwrap();
            let has_attr = el
                .get(scope, hak.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|f| {
                    let dk = v8::String::new(scope, dim_k).unwrap();
                    f.call(scope, el.into(), &[dk.into()])
                })
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false);
            if !has_attr {
                if let Some(nv) = el.get(scope, nat_ks.into()) {
                    if nv.number_value(scope).unwrap_or(0.0) > 0.0 {
                        rv.set(nv);
                        return;
                    }
                }
                if is_broken_dim(scope, el, dim_k) {
                    rv.set(v8::Integer::new(scope, 16).into());
                    return;
                }
            }
            if let Some(v) = orig_get.call(scope, el.into(), &[]) {
                rv.set(v);
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_img_state_dim_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let is_w = pair.get_index(scope, 0).and_then(|v| v.int32_value(scope)) == Some(3);
    let orig_set = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let el = args.this();
    let v = args.get(0);
    if let Some(q) = img_state_get_rec(scope, el) {
        let Some(n) = v.number_value(scope) else {
            return;
        };
        let u = to_uint32(n);
        let fk = v8::String::new(scope, if is_w { "w" } else { "h" }).unwrap();
        let uv: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, u).into();
        q.set(scope, fk.into(), uv);
    } else if let Some(sf) = orig_set {
        let _ = sf.call(scope, el.into(), &[v]);
    }
}

unsafe extern "C" fn cb_img_state_src_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let el = args.this();
    if let Some(orig_set) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if orig_set.call(scope, el.into(), &[args.get(0)]).is_none() {
            return;
        }
    }
    if let Some(q) = img_state_get_rec(scope, el) {
        let lk = v8::String::new(scope, "load").unwrap();
        if let Some(lf) = q
            .get(scope, lk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let _ = lf.call(scope, q.into(), &[]);
        }
    }
}

fn tag_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<v8::Object>,
    tag: i32,
    wm: Local<v8::Object>,
) -> Local<'s, v8::Value> {
    let p = v8::Array::new(scope, 2);
    let tv: Local<v8::Value> = v8::Integer::new(scope, tag).into();
    p.set_index(scope, 0, tv);
    p.set_index(scope, 1, wm.into());
    alloc_patch_slot(scope, global, p.into())
}

/// Install `VideoPlaybackQuality`, `HTMLMediaElement`/`HTMLVideoElement`/
/// `HTMLImageElement` members, and `imagestate` wrappers.
pub fn install_htmlmedia_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    if let Some((ctor, proto)) =
        build_iface(scope, global, "VideoPlaybackQuality", 0, cb_vpq_ctor, None)
    {
        seal_iface(scope, ctor, proto);
    }

    let (Some(med), Some(vid), Some(img), Some(el)) = (
        get_proto(scope, global, "HTMLMediaElement"),
        get_proto(scope, global, "HTMLVideoElement"),
        get_proto(scope, global, "HTMLImageElement"),
        get_proto(scope, global, "Element"),
    ) else {
        return;
    };
    let Some(wm) = new_wm(scope, global) else {
        return;
    };

    let gk = v8::String::new(scope, "get").unwrap();
    let sk = v8::String::new(scope, "set").unwrap();

    let add_const =
        |sc: &mut v8::PinScope<'_, '_>, proto: Local<v8::Object>, name: &str, c: i32| {
            if !has_own(sc, proto, name) {
                let d: Local<v8::Value> = v8::Integer::new(sc, c).into();
                let g = make_native_fn(sc, cb_media_const, &format!("get {name}"), 0, Some(d));
                let k: Local<Name> = v8::String::new(sc, name).unwrap().into();
                define_accessor(sc, &h, proto, k, g, None, true, true);
            }
        };
    let add_chain = |sc: &mut v8::PinScope<'_, '_>, proto: Local<v8::Object>, name: &str| {
        if !has_own(sc, proto, name) {
            if let Some(d) = get_own_desc(sc, &h, el, name) {
                if let (Some(dg), Some(ds)) = (
                    d.get(sc, gk.into())
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                    d.get(sc, sk.into())
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                ) {
                    let gs = alloc_patch_slot(sc, global, dg.into());
                    let ss = alloc_patch_slot(sc, global, ds.into());
                    let g = make_native_fn(sc, cb_chain_get, &format!("get {name}"), 0, Some(gs));
                    let s = make_native_fn(sc, cb_chain_set, &format!("set {name}"), 1, Some(ss));
                    let k: Local<Name> = v8::String::new(sc, name).unwrap().into();
                    define_accessor(sc, &h, proto, k, g, s, true, true);
                }
            }
        }
    };
    let add_refl = |sc: &mut v8::PinScope<'_, '_>,
                    proto: Local<v8::Object>,
                    iface: &str,
                    name: &str,
                    force: bool| {
        if force {
            let k = v8::String::new(sc, name).unwrap();
            let _ = proto.delete(sc, k.into());
        }
        if !has_own(sc, proto, name) {
            install_elem_reflector(sc, &h, proto, iface, name);
        }
    };
    let add_acc =
        |sc: &mut v8::PinScope<'_, '_>, proto: Local<v8::Object>, name: &str, tag: i32| {
            if !has_own(sc, proto, name) {
                let slot = tag_wm(sc, global, tag, wm);
                let g = make_native_fn(sc, cb_media_get, &format!("get {name}"), 0, Some(slot));
                let s = make_native_fn(sc, cb_media_set, &format!("set {name}"), 1, Some(slot));
                let k: Local<Name> = v8::String::new(sc, name).unwrap().into();
                define_accessor(sc, &h, proto, k, g, s, true, true);
            }
        };
    let add_get =
        |sc: &mut v8::PinScope<'_, '_>, proto: Local<v8::Object>, name: &str, tag: i32| {
            if !has_own(sc, proto, name) {
                let slot = tag_wm(sc, global, tag, wm);
                let g = make_native_fn(sc, cb_media_get, &format!("get {name}"), 0, Some(slot));
                let k: Local<Name> = v8::String::new(sc, name).unwrap().into();
                define_accessor(sc, &h, proto, k, g, None, true, true);
            }
        };
    let add_fn = |sc: &mut v8::PinScope<'_, '_>,
                  proto: Local<v8::Object>,
                  name: &str,
                  len: i32,
                  tag: i32| {
        if !has_own(sc, proto, name) {
            let slot = tag_wm(sc, global, tag, wm);
            define_method_on(sc, proto, name, len, cb_media_call, Some(slot));
        }
    };

    // ---- HTMLMediaElement.prototype
    add_const(scope, med, "error", 0);
    add_chain(scope, med, "src");
    add_const(scope, med, "currentSrc", 1);
    add_refl(scope, med, "HTMLMediaElement", "crossOrigin", false);
    add_refl(scope, med, "HTMLMediaElement", "preload", false);
    if let Some(d) = get_own_desc(scope, &h, med, "duration") {
        let gf = d
            .get(scope, gk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok());
        let has_s = d
            .get(scope, sk.into())
            .map(|v| !v.is_undefined())
            .unwrap_or(false);
        if gf.is_some() && has_s {
            let k: Local<Name> = v8::String::new(scope, "duration").unwrap().into();
            define_accessor(scope, &h, med, k, gf, None, true, true);
        }
    }
    add_acc(scope, med, "defaultPlaybackRate", 3);
    add_refl(scope, med, "HTMLMediaElement", "autoplay", false);
    add_refl(scope, med, "HTMLMediaElement", "loop", false);
    add_acc(scope, med, "preservesPitch", 2);
    add_refl(scope, med, "HTMLMediaElement", "controls", false);
    add_acc(scope, med, "controlsList", 8);
    add_acc(scope, med, "volume", 0);
    add_acc(scope, med, "muted", 1);
    add_refl(scope, med, "HTMLMediaElement", "defaultMuted", false);
    add_get(scope, med, "textTracks", 6);
    add_const(scope, med, "webkitAudioDecodedByteCount", 2);
    add_const(scope, med, "webkitVideoDecodedByteCount", 2);
    for on in ["onencrypted", "onwaitingforkey"] {
        let k = v8::String::new(scope, on).unwrap();
        let _ = med.delete(scope, k.into());
        install_on_handler(scope, global, &h, med, on, true);
    }
    add_acc(scope, med, "srcObject", 5);
    add_fn(scope, med, "addTextTrack", 1, 0);
    add_fn(scope, med, "captureStream", 0, 1);
    add_const(scope, med, "sinkId", 1);
    add_get(scope, med, "remote", 7);
    add_refl(
        scope,
        med,
        "HTMLMediaElement",
        "disableRemotePlayback",
        false,
    );
    add_fn(scope, med, "setSinkId", 1, 2);
    add_get(scope, med, "mediaKeys", 4);
    add_fn(scope, med, "setMediaKeys", 1, 3);
    reseat_proto(
        scope,
        &h,
        med,
        &[
            "error",
            "src",
            "currentSrc",
            "crossOrigin",
            "networkState",
            "preload",
            "buffered",
            "readyState",
            "seeking",
            "currentTime",
            "duration",
            "paused",
            "defaultPlaybackRate",
            "playbackRate",
            "played",
            "seekable",
            "ended",
            "autoplay",
            "loop",
            "preservesPitch",
            "controls",
            "controlsList",
            "volume",
            "muted",
            "defaultMuted",
            "textTracks",
            "webkitAudioDecodedByteCount",
            "webkitVideoDecodedByteCount",
            "onencrypted",
            "onwaitingforkey",
            "srcObject",
            "NETWORK_EMPTY",
            "NETWORK_IDLE",
            "NETWORK_LOADING",
            "NETWORK_NO_SOURCE",
            "HAVE_NOTHING",
            "HAVE_METADATA",
            "HAVE_CURRENT_DATA",
            "HAVE_FUTURE_DATA",
            "HAVE_ENOUGH_DATA",
            "addTextTrack",
            "canPlayType",
            "captureStream",
            "load",
            "pause",
            "play",
            "loading",
            "sinkId",
            "remote",
            "disableRemotePlayback",
            "setSinkId",
            "constructor",
            "mediaKeys",
            "setMediaKeys",
        ],
    );

    // ---- HTMLVideoElement.prototype
    add_refl(scope, vid, "HTMLVideoElement", "width", false);
    add_refl(scope, vid, "HTMLVideoElement", "height", false);
    add_const(scope, vid, "videoWidth", 2);
    add_const(scope, vid, "videoHeight", 2);
    add_refl(scope, vid, "HTMLVideoElement", "poster", false);
    add_const(scope, vid, "webkitDecodedFrameCount", 2);
    add_const(scope, vid, "webkitDroppedFrameCount", 2);
    add_refl(scope, vid, "HTMLVideoElement", "playsInline", false);
    for on in ["onenterpictureinpicture", "onleavepictureinpicture"] {
        let k = v8::String::new(scope, on).unwrap();
        let _ = vid.delete(scope, k.into());
        install_on_handler(scope, global, &h, vid, on, true);
    }
    add_refl(
        scope,
        vid,
        "HTMLVideoElement",
        "disablePictureInPicture",
        false,
    );
    add_fn(scope, vid, "cancelVideoFrameCallback", 1, 6);
    add_fn(scope, vid, "getVideoPlaybackQuality", 0, 4);
    add_fn(scope, vid, "requestPictureInPicture", 0, 7);
    add_fn(scope, vid, "requestVideoFrameCallback", 1, 5);
    reseat_proto(
        scope,
        &h,
        vid,
        &[
            "width",
            "height",
            "videoWidth",
            "videoHeight",
            "poster",
            "webkitDecodedFrameCount",
            "webkitDroppedFrameCount",
            "playsInline",
            "onenterpictureinpicture",
            "onleavepictureinpicture",
            "disablePictureInPicture",
            "cancelVideoFrameCallback",
            "getVideoPlaybackQuality",
            "requestPictureInPicture",
            "requestVideoFrameCallback",
            "constructor",
        ],
    );

    // ---- HTMLImageElement.prototype
    add_refl(scope, img, "HTMLImageElement", "alt", false);
    add_refl(scope, img, "HTMLImageElement", "srcset", false);
    add_refl(scope, img, "HTMLImageElement", "sizes", true);
    add_refl(scope, img, "HTMLImageElement", "crossOrigin", false);
    add_refl(scope, img, "HTMLImageElement", "useMap", false);
    add_refl(scope, img, "HTMLImageElement", "isMap", false);
    add_refl(scope, img, "HTMLImageElement", "width", false);
    add_refl(scope, img, "HTMLImageElement", "height", false);
    add_const(scope, img, "naturalWidth", 2);
    add_const(scope, img, "naturalHeight", 2);
    add_get(scope, img, "complete", 9);
    add_const(scope, img, "currentSrc", 1);
    add_refl(scope, img, "HTMLImageElement", "referrerPolicy", false);
    add_refl(scope, img, "HTMLImageElement", "decoding", false);
    add_refl(scope, img, "HTMLImageElement", "fetchPriority", false);
    add_refl(scope, img, "HTMLImageElement", "loading", false);
    add_chain(scope, img, "name");
    add_refl(scope, img, "HTMLImageElement", "lowsrc", false);
    add_refl(scope, img, "HTMLImageElement", "align", false);
    add_refl(scope, img, "HTMLImageElement", "hspace", false);
    add_refl(scope, img, "HTMLImageElement", "vspace", false);
    add_refl(scope, img, "HTMLImageElement", "longDesc", false);
    add_refl(scope, img, "HTMLImageElement", "border", false);
    add_const(scope, img, "x", 2);
    add_const(scope, img, "y", 2);
    add_fn(scope, img, "decode", 0, 8);
    add_refl(scope, img, "HTMLImageElement", "browsingTopics", false);
    add_refl(scope, img, "HTMLImageElement", "attributionSrc", false);
    reseat_proto(
        scope,
        &h,
        img,
        &[
            "alt",
            "src",
            "srcset",
            "sizes",
            "crossOrigin",
            "useMap",
            "isMap",
            "width",
            "height",
            "naturalWidth",
            "naturalHeight",
            "complete",
            "currentSrc",
            "referrerPolicy",
            "decoding",
            "fetchPriority",
            "loading",
            "name",
            "lowsrc",
            "align",
            "hspace",
            "vspace",
            "longDesc",
            "border",
            "x",
            "y",
            "decode",
            "constructor",
            "browsingTopics",
            "attributionSrc",
        ],
    );

    // ---- imagestate.impl.js: wrap HTMLImageElement.prototype.{complete,
    // naturalWidth, naturalHeight, width, height, src} around __diting_imgState
    let ek = v8::String::new(scope, "enumerable").unwrap();
    let ck = v8::String::new(scope, "configurable").unwrap();
    for (name, tag) in [
        ("complete", 0),
        ("naturalWidth", 1),
        ("naturalHeight", 2),
        ("width", 3),
        ("height", 4),
    ] {
        if let Some(d) = get_own_desc(scope, &h, img, name) {
            if let Some(orig_g) = d
                .get(scope, gk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let enum_b = d
                    .get(scope, ek.into())
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(true);
                let cfg_b = d
                    .get(scope, ck.into())
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(true);
                let gp = v8::Array::new(scope, 2);
                let tv: Local<v8::Value> = v8::Integer::new(scope, tag).into();
                gp.set_index(scope, 0, tv);
                gp.set_index(scope, 1, orig_g.into());
                let gslot = alloc_patch_slot(scope, global, gp.into());
                let new_g = make_native_fn(
                    scope,
                    cb_img_state_get,
                    &format!("get {name}"),
                    0,
                    Some(gslot),
                );
                let orig_s = d
                    .get(scope, sk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok());
                let new_s = if tag >= 3 {
                    let sp = v8::Array::new(scope, 2);
                    sp.set_index(scope, 0, tv);
                    let sv: Local<v8::Value> = orig_s
                        .map(Into::into)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    sp.set_index(scope, 1, sv);
                    let sslot = alloc_patch_slot(scope, global, sp.into());
                    make_native_fn(
                        scope,
                        cb_img_state_dim_set,
                        &format!("set {name}"),
                        1,
                        Some(sslot),
                    )
                } else {
                    orig_s
                };
                let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
                define_accessor(scope, &h, img, k, new_g, new_s, enum_b, cfg_b);
            }
        }
    }
    if let Some(d) = get_own_desc(scope, &h, img, "src") {
        if let Some(orig_g) = d
            .get(scope, gk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let enum_b = d
                .get(scope, ek.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(true);
            let cfg_b = d
                .get(scope, ck.into())
                .map(|v| v.boolean_value(scope))
                .unwrap_or(true);
            let new_s = d
                .get(scope, sk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|os| {
                    let sslot = alloc_patch_slot(scope, global, os.into());
                    make_native_fn(scope, cb_img_state_src_set, "set src", 1, Some(sslot))
                });
            let k: Local<Name> = v8::String::new(scope, "src").unwrap().into();
            define_accessor(scope, &h, img, k, Some(orig_g), new_s, enum_b, cfg_b);
        }
    }
}
