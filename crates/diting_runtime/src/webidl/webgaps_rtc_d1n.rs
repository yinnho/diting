//! Phase D1n-3b: Native RTC satellite full faces (`web_api_gaps.js` part 2).
//!
//! Installs Chrome-probed whole prototype faces on `RTCDataChannel` and `RTCRtpTransceiver`
//! (with `constructor` last), and rebinds `RTCTrackEvent` &
//! `RTCPeerConnectionIceErrorEvent` as constructible `Event` subclasses.

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::{make_native_fn, RawCb};
use super::webrtc_media_d1n::lift_slot;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

const HDR_A: [(&str, &str); 5] = [
    ("urn:ietf:params:rtp-hdrext:ssrc-audio-level", "sendrecv"),
    (
        "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time",
        "sendrecv",
    ),
    (
        "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01",
        "sendrecv",
    ),
    ("urn:ietf:params:rtp-hdrext:sdes:mid", "sendrecv"),
    (
        "http://www.webrtc.org/experiments/rtp-hdrext/abs-capture-time",
        "stopped",
    ),
];

const HDR_V: [(&str, &str); 16] = [
    ("urn:ietf:params:rtp-hdrext:toffset", "sendrecv"),
    (
        "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time",
        "sendrecv",
    ),
    ("urn:3gpp:video-orientation", "sendrecv"),
    (
        "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01",
        "sendrecv",
    ),
    (
        "http://www.webrtc.org/experiments/rtp-hdrext/playout-delay",
        "sendrecv",
    ),
    (
        "http://www.webrtc.org/experiments/rtp-hdrext/video-content-type",
        "sendrecv",
    ),
    (
        "http://www.webrtc.org/experiments/rtp-hdrext/video-timing",
        "sendrecv",
    ),
    (
        "http://www.webrtc.org/experiments/rtp-hdrext/color-space",
        "sendrecv",
    ),
    ("urn:ietf:params:rtp-hdrext:sdes:mid", "sendrecv"),
    ("urn:ietf:params:rtp-hdrext:sdes:rtp-stream-id", "sendrecv"),
    (
        "urn:ietf:params:rtp-hdrext:sdes:repaired-rtp-stream-id",
        "sendrecv",
    ),
    (
        "http://www.webrtc.org/experiments/rtp-hdrext/corruption-detection",
        "stopped",
    ),
    (
        "http://www.webrtc.org/experiments/rtp-hdrext/abs-capture-time",
        "stopped",
    ),
    (
        "http://www.webrtc.org/experiments/rtp-hdrext/generic-frame-descriptor-00",
        "stopped",
    ),
    (
        "https://aomediacodec.github.io/av1-rtp-spec/#dependency-descriptor-rtp-header-extension",
        "stopped",
    ),
    (
        "http://www.webrtc.org/experiments/rtp-hdrext/video-layers-allocation00",
        "stopped",
    ),
];

pub(crate) fn webgaps_rtc_external_refs() -> [RawCb; 7] {
    [
        cb_dc_member,
        cb_dc_on_acc,
        cb_tr_member,
        cb_te_ctor,
        cb_te_get,
        cb_iee_ctor,
        cb_iee_get,
    ]
}

use super::convert::throw_type_error as throw_type_err;

fn throw_dom_exc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    msg: &str,
    name: &str,
) {
    if let Some(ctor) = get_prop(scope, global, "DOMException")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let mv = v8_str(scope, msg);
        let nv = v8_str(scope, name);
        if let Some(e) = ctor.new_instance(scope, &[mv.into(), nv.into()]) {
            scope.throw_exception(e.into());
            return;
        }
    }
    let s = v8_str(scope, msg);
    let e = v8::Exception::error(scope, s);
    scope.throw_exception(e);
}

fn clear_own_names(scope: &mut v8::PinScope<'_, '_>, p: Local<'_, v8::Object>) {
    if let Some(keys) = p.get_own_property_names(
        scope,
        v8::GetPropertyNamesArgs {
            property_filter: v8::PropertyFilter::ALL_PROPERTIES,
            ..Default::default()
        },
    ) {
        for i in 0..keys.length() {
            if let Some(k) = keys.get_index(scope, i) {
                v8::tc_scope!(let tc, scope);
                p.delete(tc, k);
            }
        }
    }
}

fn dc_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    lift_slot(scope, global, this)
        .and_then(|s| get_prop(scope, s, "__dc"))
        .or_else(|| get_prop(scope, this, "__dc"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

unsafe extern "C" fn cb_dc_on_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(ps) = lift_slot(scope, global, args.this()) else {
        return;
    };
    let code = args.data().int32_value(scope).unwrap_or(-1);
    let is_set = (code & 1) == 1;
    let names = [
        "onopen",
        "onbufferedamountlow",
        "onerror",
        "onclosing",
        "onclose",
        "onmessage",
    ];
    let Some(&name) = names.get((code >> 1) as usize) else {
        return;
    };
    if is_set {
        let on_obj = get_prop(scope, ps, "__on")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap_or_else(|| {
                let o = v8::Object::new(scope);
                set_prop(scope, ps, "__on", o.into());
                o
            });
        let v = args.get(0);
        let val: Local<v8::Value> = if v.is_function() {
            v
        } else {
            v8::null(scope).into()
        };
        set_prop(scope, on_obj, name, val);
    } else {
        let val = get_prop(scope, ps, "__on")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| get_prop(scope, o, name))
            .filter(|v| !v.is_undefined())
            .unwrap_or_else(|| v8::null(scope).into());
        rv.set(val);
    }
}

unsafe extern "C" fn cb_dc_member(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let d_opt = dc_slot(scope, global, args.this());
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let Some(d) = d_opt else {
        return;
    };
    match op {
        0 => {
            if let Some(v) = get_prop(scope, d, "label") {
                rv.set(v);
            }
        }
        1 => {
            let ord = get_prop(scope, d, "ordered")
                .map(|v| !v.is_false())
                .unwrap_or(true);
            rv.set(v8::Boolean::new(scope, ord).into());
        }
        2 => {
            if let Some(v) = get_prop(scope, d, "maxPacketLifeTime") {
                rv.set(v);
            }
        }
        3 => {
            if let Some(v) = get_prop(scope, d, "maxRetransmits") {
                rv.set(v);
            }
        }
        4 => {
            if let Some(v) = get_prop(scope, d, "protocol") {
                rv.set(v);
            }
        }
        5 => {
            if let Some(v) = get_prop(scope, d, "negotiated") {
                rv.set(v);
            }
        }
        6 => {
            if let Some(v) = get_prop(scope, d, "id") {
                rv.set(v);
            }
        }
        7 => {
            if let Some(v) = get_prop(scope, d, "rs") {
                rv.set(v);
            }
        }
        8 => {
            let ba = get_prop(scope, d, "ba")
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            rv.set(ba);
        }
        9 => {
            let bt = get_prop(scope, d, "batlt")
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            rv.set(bt);
        }
        10 => {
            let n = args.get(0).number_value(scope).unwrap_or(f64::NAN);
            let nv = v8::Number::new(scope, n);
            set_prop(scope, d, "batlt", nv.into());
        }
        11 => {
            let bt = get_prop(scope, d, "bt")
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "arraybuffer").into());
            rv.set(bt);
        }
        12 => {
            if args.get(0).is_string() {
                let s = args.get(0).to_rust_string_lossy(scope);
                if s == "blob" || s == "arraybuffer" {
                    let sv = v8_str(scope, &s);
                    set_prop(scope, d, "bt", sv.into());
                }
            }
        }
        13 => {
            let mplt_null = get_prop(scope, d, "maxPacketLifeTime")
                .map(|v| v.is_null_or_undefined())
                .unwrap_or(true);
            let mr_null = get_prop(scope, d, "maxRetransmits")
                .map(|v| v.is_null_or_undefined())
                .unwrap_or(true);
            rv.set(v8::Boolean::new(scope, mplt_null && mr_null).into());
        }
        14 => {
            let rs = get_prop(scope, d, "rs")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if rs != "closed" {
                let cl = v8_str(scope, "closing");
                set_prop(scope, d, "rs", cl.into());
            }
        }
        15 => {
            let rs = get_prop(scope, d, "rs")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if rs != "open" {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'send' on 'RTCDataChannel': The RTCDataChannel's readyState is not 'open'.",
                    "InvalidStateError",
                );
            }
        }
        _ => {}
    }
}

// ---- RTCRtpTransceiver ----

fn build_hdr_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    src: &[(&str, &str)],
    force_stopped: bool,
) -> Local<'s, v8::Array> {
    let arr = v8::Array::new(scope, src.len() as i32);
    for (i, &(uri, dir)) in src.iter().enumerate() {
        let o = v8::Object::new(scope);
        let uv = v8_str(scope, uri);
        let dv = v8_str(scope, if force_stopped { "stopped" } else { dir });
        set_prop(scope, o, "uri", uv.into());
        set_prop(scope, o, "direction", dv.into());
        arr.set_index(scope, i as u32, o.into());
    }
    arr
}

unsafe extern "C" fn cb_tr_member(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(ps) = lift_slot(scope, global, args.this()) else {
        return;
    };
    let op = args.data().int32_value(scope).unwrap_or(-1);
    match op {
        0 => {
            let v = get_prop(scope, ps, "__mid")
                .filter(|v| !v.is_undefined())
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(v);
        }
        1 => {
            let v = get_prop(scope, ps, "__sender")
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(v);
        }
        2 => {
            let v = get_prop(scope, ps, "__receiver")
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(v);
        }
        3 => {
            let st = get_prop(scope, ps, "__stopped").is_some_and(|v| v.boolean_value(scope));
            rv.set(v8::Boolean::new(scope, st).into());
        }
        4 => {
            let d = get_prop(scope, ps, "__dirOv")
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8_str(scope, "sendrecv").into());
            rv.set(d);
        }
        5 => {
            if get_prop(scope, ps, "__stopped").is_some_and(|v| v.boolean_value(scope)) {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to set the 'direction' property on 'RTCRtpTransceiver': The transceiver is stopped.",
                    "InvalidStateError",
                );
                return;
            }
            if args.get(0).is_string() {
                let s = args.get(0).to_rust_string_lossy(scope);
                if matches!(
                    s.as_str(),
                    "sendrecv" | "sendonly" | "recvonly" | "inactive"
                ) {
                    let sv = v8_str(scope, &s);
                    set_prop(scope, ps, "__dirOv", sv.into());
                }
            }
        }
        6 => {
            let v = get_prop(scope, ps, "__curDir")
                .filter(|v| !v.is_undefined())
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(v);
        }
        7 => {
            // getHeaderExtensionsToNegotiate
            if let Some(ov) =
                get_prop(scope, ps, "__hdrOv").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let out = v8::Array::new(scope, ov.length() as i32);
                for i in 0..ov.length() {
                    if let Some(e) = ov
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let c = v8::Object::new(scope);
                        if let Some(u) = get_prop(scope, e, "uri") {
                            set_prop(scope, c, "uri", u);
                        }
                        if let Some(d) = get_prop(scope, e, "direction") {
                            set_prop(scope, c, "direction", d);
                        }
                        out.set_index(scope, i, c.into());
                    }
                }
                rv.set(out.into());
                return;
            }
            let is_audio = get_prop(scope, ps, "__xkind")
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "audio");
            let src: &[(&str, &str)] = if is_audio { &HDR_A } else { &HDR_V };
            rv.set(build_hdr_array(scope, src, false).into());
        }
        8 => {
            // getNegotiatedHeaderExtensions
            let is_audio = get_prop(scope, ps, "__xkind")
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "audio");
            let src: &[(&str, &str)] = if is_audio { &HDR_A } else { &HDR_V };
            rv.set(build_hdr_array(scope, src, true).into());
        }
        9 => {
            // setCodecPreferences(codecs)
            let c = args.get(0);
            if !c.is_undefined() && !c.is_array() {
                throw_type_err(
                    scope,
                    "Failed to execute 'setCodecPreferences' on 'RTCRtpTransceiver': The provided value is not of type 'sequence'.",
                );
            }
        }
        10 => {
            // setHeaderExtensionsToNegotiate(extensions)
            let Ok(ext_arr) = Local::<v8::Array>::try_from(args.get(0)) else {
                throw_type_err(
                    scope,
                    "Failed to execute 'setHeaderExtensionsToNegotiate' on 'RTCRtpTransceiver': The provided value is not of type 'sequence'.",
                );
                return;
            };
            if ext_arr.length() == 0 {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'setHeaderExtensionsToNegotiate' on 'RTCRtpTransceiver': The list is empty.",
                    "InvalidModificationError",
                );
                return;
            }
            const MAX_HDR_EXTS: u32 = 4_096;
            if ext_arr.length() > MAX_HDR_EXTS {
                throw_type_err(
                    scope,
                    "Failed to execute 'setHeaderExtensionsToNegotiate' on 'RTCRtpTransceiver': Too many header extensions.",
                );
                return;
            }
            let copy = v8::Array::new(scope, 0);
            for i in 0..ext_arr.length() {
                let ok_item = ext_arr
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|e| {
                        let u = get_prop(scope, e, "uri").filter(|v| v.is_string())?;
                        let d = get_prop(scope, e, "direction").filter(|v| v.is_string())?;
                        let ds = d.to_rust_string_lossy(scope);
                        matches!(
                            ds.as_str(),
                            "sendrecv" | "sendonly" | "recvonly" | "inactive" | "stopped"
                        )
                        .then_some((u, d))
                    });
                let Some((u, d)) = ok_item else {
                    throw_type_err(
                        scope,
                        "Failed to execute 'setHeaderExtensionsToNegotiate' on 'RTCRtpTransceiver': The provided value is not of type 'sequence<RTCHeaderExtensionCapability>'.",
                    );
                    return;
                };
                let o = v8::Object::new(scope);
                set_prop(scope, o, "uri", u);
                set_prop(scope, o, "direction", d);
                copy.set_index(scope, i, o.into());
            }
            set_prop(scope, ps, "__hdrOv", copy.into());
        }
        11 => {
            // stop()
            if !get_prop(scope, ps, "__stopped").is_some_and(|v| v.boolean_value(scope)) {
                let t = v8::Boolean::new(scope, true);
                set_prop(scope, ps, "__stopped", t.into());
                let st = v8_str(scope, "stopped");
                set_prop(scope, ps, "__dirOv", st.into());
            }
        }
        _ => {}
    }
}

// ---- Constructible RTCTrackEvent & RTCPeerConnectionIceErrorEvent ----

unsafe extern "C" fn cb_te_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.new_target().is_undefined() {
        throw_type_err(
            scope,
            "Failed to construct 'RTCTrackEvent': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let i_opt = Local::<v8::Object>::try_from(args.get(1)).ok();
    fn check_rtc_inst<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        global: Local<'_, v8::Object>,
        i_opt: Option<Local<'_, v8::Object>>,
        prop: &str,
        iface: &str,
    ) -> Option<Local<'s, v8::Value>> {
        let v = i_opt.and_then(|o| get_prop(sc, o, prop))?;
        let vo = Local::<v8::Object>::try_from(v).ok()?;
        let ctor =
            get_prop(sc, global, iface).and_then(|x| Local::<v8::Object>::try_from(x).ok())?;
        vo.instance_of(sc, ctor).unwrap_or(false).then_some(v)
    }
    let Some(recv) = check_rtc_inst(scope, global, i_opt, "receiver", "RTCRtpReceiver") else {
        throw_type_err(
            scope,
            "Failed to construct 'RTCTrackEvent': Failed to read the 'receiver' property from 'RTCTrackEventInit': The provided value is not of type 'RTCRtpReceiver'.",
        );
        return;
    };
    let Some(track) = check_rtc_inst(scope, global, i_opt, "track", "MediaStreamTrack") else {
        throw_type_err(
            scope,
            "Failed to construct 'RTCTrackEvent': Failed to read the 'track' property from 'RTCTrackEventInit': The provided value is not of type 'MediaStreamTrack'.",
        );
        return;
    };
    let Some(trans) = check_rtc_inst(scope, global, i_opt, "transceiver", "RTCRtpTransceiver")
    else {
        throw_type_err(
            scope,
            "Failed to construct 'RTCTrackEvent': Failed to read the 'transceiver' property from 'RTCTrackEventInit': The provided value is not of type 'RTCRtpTransceiver'.",
        );
        return;
    };
    let streams_raw = i_opt.and_then(|o| get_prop(scope, o, "streams"));
    let streams_arr = if let Some(sv) = streams_raw.filter(|v| !v.is_undefined()) {
        let Ok(sa) = Local::<v8::Array>::try_from(sv) else {
            throw_type_err(
                scope,
                "Failed to construct 'RTCTrackEvent': Failed to read the 'streams' property from 'RTCTrackEventInit': The provided value is not of type 'sequence'.",
            );
            return;
        };
        call_method(scope, sa.into(), "slice", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .unwrap_or_else(|| v8::Array::new(scope, 0).into())
    } else {
        v8::Array::new(scope, 0).into()
    };
    if let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, oc, "freeze", &[streams_arr.into()]);
    }
    let (Some(refl), Some(ev_ctor), Some(te_ctor)) = (
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, global, "Event"),
        get_prop(scope, global, "RTCTrackEvent"),
    ) else {
        return;
    };
    let sargs = v8::Array::new(scope, 1);
    sargs.set_index(scope, 0, args.get(0));
    if let Some(ev) = call_method(scope, refl, "construct", &[ev_ctor, sargs.into(), te_ctor])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(ps) = lift_slot(scope, global, ev) {
            set_prop(scope, ps, "__teR", recv);
            set_prop(scope, ps, "__teT", track);
            set_prop(scope, ps, "__teX", trans);
            set_prop(scope, ps, "__teS", streams_arr.into());
        }
        rv.set(ev.into());
    }
}

unsafe extern "C" fn cb_te_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(ps) = lift_slot(scope, global, args.this()) else {
        return;
    };
    let key = match args.data().int32_value(scope).unwrap_or(-1) {
        0 => "__teR",
        1 => "__teT",
        2 => "__teS",
        3 => "__teX",
        _ => return,
    };
    if let Some(v) = get_prop(scope, ps, key) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_iee_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.new_target().is_undefined() {
        throw_type_err(
            scope,
            "Failed to construct 'RTCPeerConnectionIceErrorEvent': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let i_opt = Local::<v8::Object>::try_from(args.get(1)).ok();
    let Some(ec) = i_opt
        .and_then(|o| get_prop(scope, o, "errorCode"))
        .filter(|v| !v.is_undefined())
    else {
        throw_type_err(
            scope,
            "Failed to construct 'RTCPeerConnectionIceErrorEvent': Failed to read the 'errorCode' property from 'RTCPeerConnectionIceErrorEventInit': The provided value is not of type 'unsigned short'.",
        );
        return;
    };
    let global = scope.get_current_context().global(scope);
    let (Some(refl), Some(ev_ctor), Some(iee_ctor)) = (
        get_prop(scope, global, "Reflect").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, global, "Event"),
        get_prop(scope, global, "RTCPeerConnectionIceErrorEvent"),
    ) else {
        return;
    };
    let sargs = v8::Array::new(scope, 1);
    sargs.set_index(scope, 0, args.get(0));
    if let Some(ev) = call_method(scope, refl, "construct", &[ev_ctor, sargs.into(), iee_ctor])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(ps) = lift_slot(scope, global, ev) {
            let null_v: Local<v8::Value> = v8::null(scope).into();
            let emp: Local<v8::Value> = v8_str(scope, "").into();
            let addr = i_opt
                .and_then(|o| get_prop(scope, o, "address"))
                .filter(|v| !v.is_undefined())
                .unwrap_or(null_v);
            let port = i_opt
                .and_then(|o| get_prop(scope, o, "port"))
                .filter(|v| !v.is_undefined())
                .unwrap_or(null_v);
            let hc = i_opt
                .and_then(|o| get_prop(scope, o, "hostCandidate"))
                .filter(|v| !v.is_undefined())
                .unwrap_or(emp);
            let url = i_opt
                .and_then(|o| get_prop(scope, o, "url"))
                .filter(|v| !v.is_undefined())
                .unwrap_or(emp);
            let et = i_opt
                .and_then(|o| get_prop(scope, o, "errorText"))
                .filter(|v| !v.is_undefined())
                .unwrap_or(emp);
            set_prop(scope, ps, "__iA", addr);
            set_prop(scope, ps, "__iP", port);
            set_prop(scope, ps, "__iH", hc);
            set_prop(scope, ps, "__iU", url);
            set_prop(scope, ps, "__iC", ec);
            set_prop(scope, ps, "__iT", et);
        }
        rv.set(ev.into());
    }
}

unsafe extern "C" fn cb_iee_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(ps) = lift_slot(scope, global, args.this()) else {
        return;
    };
    let key = match args.data().int32_value(scope).unwrap_or(-1) {
        0 => "__iA",
        1 => "__iP",
        2 => "__iH",
        3 => "__iU",
        4 => "__iC",
        5 => "__iT",
        _ => return,
    };
    if let Some(v) = get_prop(scope, ps, key) {
        rv.set(v);
    }
}

fn rebind_rtc_event_class(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    ctor_cb: RawCb,
    get_cb: RawCb,
    props: &[&str],
) {
    let (Some(old_ctor), Some(ev_proto), Some(oc)) = (
        get_prop(scope, global, name).and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, global, "Event")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype")),
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let old_proto =
        get_prop(scope, old_ctor, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let syms = old_proto.and_then(|op| {
        call_method(scope, oc, "getOwnPropertySymbols", &[op.into()])
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    });

    let Some(new_ctor) = v8::Function::builder_raw(ctor_cb).length(2).build(scope) else {
        return;
    };
    let nk = v8_str(scope, "name");
    let nv = v8_str(scope, name);
    let _ = new_ctor.define_own_property(
        scope,
        nk.into(),
        nv.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    let Some(p) = get_prop(scope, new_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let _ = call_method(scope, oc, "setPrototypeOf", &[p.into(), ev_proto]);
    let ck = v8_str(scope, "constructor");
    {
        v8::tc_scope!(let tc, scope);
        p.delete(tc, ck.into());
    }
    for (idx, &prop) in props.iter().enumerate() {
        let ov = v8::Integer::new(scope, idx as i32);
        if let Some(gf) = make_native_fn(scope, get_cb, prop, 0, Some(ov.into())) {
            def_acc_on(scope, global, p, prop, gf, None);
        }
    }
    let _ = p.define_own_property(
        scope,
        ck.into(),
        new_ctor.into(),
        PropertyAttribute::DONT_ENUM,
    );
    if let (Some(op), Some(sa)) = (old_proto, syms) {
        for i in 0..sa.length() {
            if let Some(sym) = sa.get_index(scope, i) {
                if let Some(ds) =
                    call_method(scope, oc, "getOwnPropertyDescriptor", &[op.into(), sym])
                {
                    let _ = call_method(scope, oc, "defineProperty", &[p.into(), sym, ds]);
                }
            }
        }
    }
    set_prop(scope, global, name, new_ctor.into());
}

pub(super) fn install_webgaps_rtc(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    // 1. RTCDataChannel.prototype
    if let Some(dc_ctor) = get_prop(scope, global, "RTCDataChannel")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(p) = get_prop(scope, dc_ctor, "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            clear_own_names(scope, p);
            for (name, gop, sop) in [
                ("label", 0, None),
                ("ordered", 1, None),
                ("maxPacketLifeTime", 2, None),
                ("maxRetransmits", 3, None),
                ("protocol", 4, None),
                ("negotiated", 5, None),
                ("id", 6, None),
                ("readyState", 7, None),
                ("bufferedAmount", 8, None),
                ("bufferedAmountLowThreshold", 9, Some(10)),
            ] {
                let gov = v8::Integer::new(scope, gop);
                if let Some(gf) = make_native_fn(scope, cb_dc_member, name, 0, Some(gov.into())) {
                    let sf = sop.and_then(|so| {
                        let sov = v8::Integer::new(scope, so);
                        make_native_fn(scope, cb_dc_member, name, 1, Some(sov.into()))
                    });
                    def_acc_on(scope, global, p, name, gf, sf);
                }
            }
            for (idx, name) in [
                "onopen",
                "onbufferedamountlow",
                "onerror",
                "onclosing",
                "onclose",
                "onmessage",
            ]
            .iter()
            .enumerate()
            {
                let gop = v8::Integer::new(scope, (idx as i32) * 2);
                let sop = v8::Integer::new(scope, (idx as i32) * 2 + 1);
                if let (Some(gf), Some(sf)) = (
                    make_native_fn(scope, cb_dc_on_acc, "", 0, Some(gop.into())),
                    make_native_fn(scope, cb_dc_on_acc, "", 1, Some(sop.into())),
                ) {
                    def_acc_on(scope, global, p, name, gf, Some(sf));
                }
            }
            for (name, gop, sop) in [("binaryType", 11, Some(12)), ("reliable", 13, None)] {
                let gov = v8::Integer::new(scope, gop);
                if let Some(gf) = make_native_fn(scope, cb_dc_member, name, 0, Some(gov.into())) {
                    let sf = sop.and_then(|so| {
                        let sov = v8::Integer::new(scope, so);
                        make_native_fn(scope, cb_dc_member, name, 1, Some(sov.into()))
                    });
                    def_acc_on(scope, global, p, name, gf, sf);
                }
            }
            for (name, len, op) in [("close", 0, 14), ("send", 1, 15)] {
                let ov = v8::Integer::new(scope, op);
                if let Some(f) = make_native_fn(scope, cb_dc_member, name, len, Some(ov.into())) {
                    let _ = call_global(scope, global, "_markNative", &[f.into()]);
                    set_prop(scope, p, name, f.into());
                }
            }
            let ck = v8_str(scope, "constructor");
            let _ = p.define_own_property(
                scope,
                ck.into(),
                dc_ctor.into(),
                PropertyAttribute::DONT_ENUM,
            );
        }
    }

    // 2. RTCRtpTransceiver.prototype
    if let Some(tr_ctor) = get_prop(scope, global, "RTCRtpTransceiver")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(p) = get_prop(scope, tr_ctor, "prototype")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            clear_own_names(scope, p);
            for (name, gop, sop) in [
                ("mid", 0, None),
                ("sender", 1, None),
                ("receiver", 2, None),
                ("stopped", 3, None),
                ("direction", 4, Some(5)),
                ("currentDirection", 6, None),
            ] {
                let gov = v8::Integer::new(scope, gop);
                if let Some(gf) = make_native_fn(scope, cb_tr_member, name, 0, Some(gov.into())) {
                    let sf = sop.and_then(|so| {
                        let sov = v8::Integer::new(scope, so);
                        make_native_fn(scope, cb_tr_member, name, 1, Some(sov.into()))
                    });
                    def_acc_on(scope, global, p, name, gf, sf);
                }
            }
            for (name, len, op) in [
                ("getHeaderExtensionsToNegotiate", 0, 7),
                ("getNegotiatedHeaderExtensions", 0, 8),
                ("setCodecPreferences", 1, 9),
                ("setHeaderExtensionsToNegotiate", 1, 10),
                ("stop", 0, 11),
            ] {
                let ov = v8::Integer::new(scope, op);
                if let Some(f) = make_native_fn(scope, cb_tr_member, name, len, Some(ov.into())) {
                    let _ = call_global(scope, global, "_markNative", &[f.into()]);
                    set_prop(scope, p, name, f.into());
                }
            }
            let ck = v8_str(scope, "constructor");
            let _ = p.define_own_property(
                scope,
                ck.into(),
                tr_ctor.into(),
                PropertyAttribute::DONT_ENUM,
            );
        }
    }

    // 3. RTCTrackEvent & RTCPeerConnectionIceErrorEvent
    rebind_rtc_event_class(
        scope,
        global,
        "RTCTrackEvent",
        cb_te_ctor,
        cb_te_get,
        &["receiver", "track", "streams", "transceiver"],
    );
    rebind_rtc_event_class(
        scope,
        global,
        "RTCPeerConnectionIceErrorEvent",
        cb_iee_ctor,
        cb_iee_get,
        &[
            "address",
            "port",
            "hostCandidate",
            "url",
            "errorCode",
            "errorText",
        ],
    );
}
