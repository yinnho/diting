//! Phase D1n-3b: Native `RTCPeerConnection` (`webrtc.js` part 2).
//!
//! Preserves Chrome 157's exact 46-member prototype order, zero own instance keys
//! (state stored in `__diting_liftSlot(this)`), persona-seeded SDP & host UDP/TCP ICE
//! candidate gathering, `generateCertificate`, and Chrome 157 diagnostic logging statics.

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::{make_native_fn, RawCb};
use super::webrtc_media_d1n::lift_slot;
use super::webrtc_sats_d1n::{
    install_rtc_pc_statics, mint_proto_obj, mint_sender_or_recv, mint_track, mint_transceiver,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

const PC_ORDER: [&str; 46] = [
    "localDescription",
    "currentLocalDescription",
    "pendingLocalDescription",
    "remoteDescription",
    "currentRemoteDescription",
    "pendingRemoteDescription",
    "signalingState",
    "iceGatheringState",
    "iceConnectionState",
    "connectionState",
    "canTrickleIceCandidates",
    "onnegotiationneeded",
    "onicecandidate",
    "onsignalingstatechange",
    "oniceconnectionstatechange",
    "onconnectionstatechange",
    "onicegatheringstatechange",
    "onicecandidateerror",
    "ontrack",
    "sctp",
    "ondatachannel",
    "onaddstream",
    "onremovestream",
    "addIceCandidate",
    "addStream",
    "addTrack",
    "addTransceiver",
    "close",
    "createAnswer",
    "createDTMFSender",
    "createDataChannel",
    "createOffer",
    "getConfiguration",
    "getLocalStreams",
    "getReceivers",
    "getRemoteStreams",
    "getSenders",
    "getStats",
    "getTransceivers",
    "removeStream",
    "removeTrack",
    "restartIce",
    "setConfiguration",
    "setLocalDescription",
    "setRemoteDescription",
    "constructor",
];

pub(crate) fn webrtc_pc_external_refs() -> [RawCb; 5] {
    [
        cb_pc_ctor,
        cb_pc_state_get,
        cb_pc_on_acc,
        cb_pc_method,
        cb_pc_gather_microtask,
    ]
}

use super::convert::throw_type_error as throw_type_err;

fn make_dom_exc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    msg: &str,
    name: &str,
) -> Local<'s, v8::Value> {
    if let Some(ctor) = get_prop(scope, global, "DOMException")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let mv = v8_str(scope, msg);
        let nv = v8_str(scope, name);
        if let Some(e) = ctor.new_instance(scope, &[mv.into(), nv.into()]) {
            return e.into();
        }
    }
    let s = v8_str(scope, msg);
    v8::Exception::error(scope, s)
}

pub(super) fn throw_dom_exc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    msg: &str,
    name: &str,
) {
    let e = make_dom_exc(scope, global, msg, name);
    scope.throw_exception(e);
}

pub(super) use super::v8_util::promise_resolve;

use super::v8_util::promise_reject;

fn fp_rand(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, idx: i32) -> f64 {
    let iv = v8::Integer::new(scope, idx);
    call_global(scope, global, "_fpRand", &[iv.into()])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.5)
}

fn rtc_token(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, n: i32) -> String {
    const ALPHA: &[u8; 64] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789+/";
    let mut s = String::with_capacity(n as usize);
    for i in 0..n {
        let r = fp_rand(scope, global, 740 + i);
        let idx = ((r * 64.0).floor() as usize).min(63);
        s.push(ALPHA[idx] as char);
    }
    s
}

fn rtc_norm_config<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cfg_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let d = v8::Object::new(scope);
    let mut bundle = "balanced";
    let mut eis = false;
    let mut pool: i32 = 0;
    let mut itp = "all";
    let mut rmp = "require";
    let ice_out = v8::Array::new(scope, 0);

    if !cfg_val.is_null_or_undefined() {
        if let Ok(cfg) = Local::<v8::Object>::try_from(cfg_val) {
            if let Some(bp) = get_prop(scope, cfg, "bundlePolicy").filter(|v| v.is_string()) {
                let s = bp.to_rust_string_lossy(scope);
                match s.as_str() {
                    "balanced" => bundle = "balanced",
                    "max-compat" => bundle = "max-compat",
                    "max-bundle" => bundle = "max-bundle",
                    _ => {}
                }
            }
            if let Some(ev) =
                get_prop(scope, cfg, "encodedInsertableStreams").filter(|v| v.is_boolean())
            {
                eis = ev.boolean_value(scope);
            }
            if let Some(pv) = get_prop(scope, cfg, "iceCandidatePoolSize")
                .filter(|v| v.is_number())
                .and_then(|v| v.number_value(scope))
            {
                if pv.is_finite() && pv.fract() == 0.0 && pv >= 0.0 {
                    pool = pv as i32;
                }
            }
            if get_prop(scope, cfg, "iceTransportPolicy")
                .filter(|v| v.is_string())
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "relay")
            {
                itp = "relay";
            }
            if get_prop(scope, cfg, "rtcpMuxPolicy")
                .filter(|v| v.is_string())
                .is_some_and(|v| v.to_rust_string_lossy(scope) == "negotiate")
            {
                rmp = "negotiate";
            }
            if let Some(servers) = get_prop(scope, cfg, "iceServers")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                const MAX_ICE_SERVERS: u32 = 1_024;
                const MAX_ICE_URLS: u32 = 1_024;
                if servers.length() > MAX_ICE_SERVERS {
                    throw_dom_exc(
                        scope,
                        global,
                        "Failed to execute 'setConfiguration' on 'RTCPeerConnection': Too many ICE servers.",
                        "SyntaxError",
                    );
                    return None;
                }
                let url_ctor = get_prop(scope, global, "URL")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok());
                for i in 0..servers.length() {
                    let s_opt = servers
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    let urls_arr = v8::Array::new(scope, 0);
                    let mut ulen = 0u32;
                    if let Some(s_obj) = s_opt {
                        if let Some(u_raw) =
                            get_prop(scope, s_obj, "urls").filter(|v| !v.is_null_or_undefined())
                        {
                            if let Ok(ua) = Local::<v8::Array>::try_from(u_raw) {
                                if ua.length() > MAX_ICE_URLS {
                                    throw_dom_exc(
                                        scope,
                                        global,
                                        "Failed to execute 'setConfiguration' on 'RTCPeerConnection': Too many ICE server URLs.",
                                        "SyntaxError",
                                    );
                                    return None;
                                }
                                for j in 0..ua.length() {
                                    if let Some(item) = ua.get_index(scope, j) {
                                        urls_arr.set_index(scope, ulen, item);
                                        ulen += 1;
                                    }
                                }
                            } else {
                                urls_arr.set_index(scope, 0, u_raw);
                                ulen = 1;
                            }
                        }
                    }
                    for j in 0..ulen {
                        let Some(uv) = urls_arr.get_index(scope, j) else {
                            continue;
                        };
                        let u_str = uv.to_rust_string_lossy(scope);
                        let ok = {
                            v8::tc_scope!(let tc, scope);
                            let usv = v8_str(tc, &u_str);
                            let base = v8_str(tc, "http://example.invalid");
                            url_ctor
                                .and_then(|uc| uc.new_instance(tc, &[usv.into(), base.into()]))
                                .and_then(|uo| get_prop(tc, uo, "protocol"))
                                .filter(|_| !tc.has_caught())
                                .is_some_and(|pv| {
                                    let proto = pv.to_rust_string_lossy(tc);
                                    let valid_p = matches!(
                                        proto.as_str(),
                                        "stun:" | "stuns:" | "turn:" | "turns:"
                                    );
                                    let before_qh = u_str.split(['?', '#']).next().unwrap_or("");
                                    valid_p && before_qh.len() > proto.len()
                                })
                        };
                        if !ok {
                            throw_dom_exc(
                                scope,
                                global,
                                "Failed to execute 'setConfiguration' on 'RTCPeerConnection': The given configuration has a syntax error.",
                                "SyntaxError",
                            );
                            return None;
                        }
                    }
                    let entry = v8::Object::new(scope);
                    let cred = s_opt
                        .and_then(|o| get_prop(scope, o, "credential"))
                        .filter(|v| !v.is_undefined())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let user = s_opt
                        .and_then(|o| get_prop(scope, o, "username"))
                        .filter(|v| !v.is_undefined())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let cv = v8_str(scope, &cred);
                    let unv = v8_str(scope, &user);
                    set_prop(scope, entry, "credential", cv.into());
                    set_prop(scope, entry, "urls", urls_arr.into());
                    set_prop(scope, entry, "username", unv.into());
                    ice_out.set_index(scope, i, entry.into());
                }
            }
        }
    }

    let bpv = v8_str(scope, bundle);
    let eisv = v8::Boolean::new(scope, eis);
    let pv = v8::Integer::new(scope, pool);
    let itpv = v8_str(scope, itp);
    let rmpv = v8_str(scope, rmp);
    set_prop(scope, d, "bundlePolicy", bpv.into());
    set_prop(scope, d, "encodedInsertableStreams", eisv.into());
    set_prop(scope, d, "iceCandidatePoolSize", pv.into());
    set_prop(scope, d, "iceServers", ice_out.into());
    set_prop(scope, d, "iceTransportPolicy", itpv.into());
    set_prop(scope, d, "rtcpMuxPolicy", rmpv.into());
    Some(d)
}

fn mk_offer_sdp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ps: Local<'_, v8::Object>,
) -> String {
    let mut fp_parts = Vec::with_capacity(32);
    for i in 0..32 {
        let n = ((fp_rand(scope, global, 720 + i) * 256.0).floor() as u32).min(255);
        fp_parts.push(format!("{n:02X}"));
    }
    let sess_id = (1e15 + fp_rand(scope, global, 721) * 9e15).floor() as u64;
    let ufrag = get_prop(scope, ps, "__ufrag")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let pwd = get_prop(scope, ps, "__pwd")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    format!(
        "v=0\r\no=- {sess_id} 2 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\na=group:BUNDLE 0\r\na=extmap-allow-mixed\r\na=msid-semantic: WMS\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel\r\nc=IN IP4 0.0.0.0\r\na=ice-ufrag:{ufrag}\r\na=ice-pwd:{pwd}\r\na=ice-options:trickle\r\na=fingerprint:sha-256 {}\r\na=setup:actpass\r\na=mid:0\r\na=sctp-port:5000\r\na=max-message-size:262144\r\n",
        fp_parts.join(":")
    )
}

fn set_gather_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    pc: Local<'_, v8::Object>,
    rtc: Local<'_, v8::Object>,
    state: &str,
) {
    let cur = get_prop(scope, rtc, "igs")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if cur == state {
        return;
    }
    let sv = v8_str(scope, state);
    set_prop(scope, rtc, "igs", sv.into());
    v8::tc_scope!(let tc, scope);
    if let Some(ev_ctor) =
        get_prop(tc, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let tv = v8_str(tc, "icegatheringstatechange");
        if let Some(ev) = ev_ctor.new_instance(tc, &[tv.into()]) {
            let _ = call_method(tc, pc, "dispatchEvent", &[ev.into()]);
        }
    }
}

fn emit_cand(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    pc: Local<'_, v8::Object>,
    cand_str: Option<&str>,
) {
    v8::tc_scope!(let tc, scope);
    let cand_val: Local<v8::Value> = if let Some(cs) = cand_str {
        if let Some(ic_ctor) = get_prop(tc, global, "RTCIceCandidate")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let init = v8::Object::new(tc);
            let cv = v8_str(tc, cs);
            let mid = v8_str(tc, "0");
            let z = v8::Integer::new(tc, 0);
            set_prop(tc, init, "candidate", cv.into());
            set_prop(tc, init, "sdpMid", mid.into());
            set_prop(tc, init, "sdpMLineIndex", z.into());
            ic_ctor
                .new_instance(tc, &[init.into()])
                .map(Into::into)
                .unwrap_or_else(|| v8::null(tc).into())
        } else {
            v8::null(tc).into()
        }
    } else {
        v8::null(tc).into()
    };
    if let Some(ev_ctor) = get_prop(tc, global, "RTCPeerConnectionIceEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let tv = v8_str(tc, "icecandidate");
        let init = v8::Object::new(tc);
        set_prop(tc, init, "candidate", cand_val);
        if let Some(ev) = ev_ctor.new_instance(tc, &[tv.into(), init.into()]) {
            let _ = call_method(tc, pc, "dispatchEvent", &[ev.into()]);
        }
    }
}

unsafe extern "C" fn cb_pc_gather_microtask(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(pc) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(ps) = lift_slot(scope, global, pc) else {
        return;
    };
    if get_prop(scope, ps, "__closed").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let Some(rtc) =
        get_prop(scope, ps, "__rtc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let found = (1e8 + fp_rand(scope, global, 730) * 9e8).floor() as u64;
    let pri: u32 = 2122260223;
    let host = get_prop(scope, ps, "__host")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "192.168.1.2".to_string());
    let port = get_prop(scope, ps, "__port")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(45000);
    let ufrag = get_prop(scope, ps, "__ufrag")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let c1 = format!(
        "candidate:{found} 1 udp {pri} {host} {port} typ host generation 0 ufrag {ufrag} network-id 1 network-cost 10"
    );
    let c2 = format!(
        "candidate:{found} 1 tcp {} {host} 9 typ host tcptype active generation 0 ufrag {ufrag} network-id 1 network-cost 10",
        pri - 1
    );
    emit_cand(scope, global, pc, Some(&c1));
    emit_cand(scope, global, pc, Some(&c2));
    emit_cand(scope, global, pc, None);
    set_gather_state(scope, global, pc, rtc, "complete");
}

unsafe extern "C" fn cb_pc_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.new_target().is_undefined() {
        throw_type_err(
            scope,
            "Failed to construct 'RTCPeerConnection': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(cfg) = rtc_norm_config(scope, global, args.get(0)) else {
        return;
    };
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
    let Some(ps) = lift_slot(scope, global, self_obj) else {
        return;
    };
    let rtc = v8::Object::new(scope);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    for k in ["ld", "rd", "cld", "pld", "crd", "prd", "ctc", "sctp"] {
        set_prop(scope, rtc, k, null_v);
    }
    let s_stable = v8_str(scope, "stable");
    let s_new = v8_str(scope, "new");
    set_prop(scope, rtc, "sig", s_stable.into());
    set_prop(scope, rtc, "igs", s_new.into());
    set_prop(scope, rtc, "ics", s_new.into());
    set_prop(scope, rtc, "cs", s_new.into());
    for k in [
        "senders",
        "receivers",
        "transceivers",
        "lstreams",
        "rstreams",
    ] {
        let a = v8::Array::new(scope, 0);
        set_prop(scope, rtc, k, a.into());
    }
    set_prop(scope, rtc, "cfg", cfg.into());
    set_prop(scope, ps, "__rtc", rtc.into());
    let on_obj = v8::Object::new(scope);
    set_prop(scope, ps, "__on", on_obj.into());
    let f = v8::Boolean::new(scope, false);
    set_prop(scope, ps, "__closed", f.into());
    let ufrag = rtc_token(scope, global, 4);
    let pwd = rtc_token(scope, global, 24);
    let ufv = v8_str(scope, &ufrag);
    let pwv = v8_str(scope, &pwd);
    set_prop(scope, ps, "__ufrag", ufv.into());
    set_prop(scope, ps, "__pwd", pwv.into());
    let a = 1 + (fp_rand(scope, global, 710) * 254.0).floor() as i32;
    let b = 1 + (fp_rand(scope, global, 711) * 254.0).floor() as i32;
    let host = format!("192.168.{a}.{b}");
    let hv = v8_str(scope, &host);
    set_prop(scope, ps, "__host", hv.into());
    let port = 40000 + (fp_rand(scope, global, 712) * 20000.0).floor() as i32;
    let pv = v8::Integer::new(scope, port);
    set_prop(scope, ps, "__port", pv.into());
    rv.set(self_obj.into());
}

unsafe extern "C" fn cb_pc_state_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(rtc) = lift_slot(scope, global, args.this())
        .and_then(|ps| get_prop(scope, ps, "__rtc"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        throw_type_err(scope, "Cannot read properties of undefined");
        return;
    };
    let key = match args.data().int32_value(scope).unwrap_or(-1) {
        0 => "ld",
        1 => "cld",
        2 => "pld",
        3 => "rd",
        4 => "crd",
        5 => "prd",
        6 => "sig",
        7 => "igs",
        8 => "ics",
        9 => "cs",
        10 => "ctc",
        11 => "sctp",
        _ => return,
    };
    if let Some(v) = get_prop(scope, rtc, key) {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_pc_on_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(ps) = lift_slot(scope, global, args.this()) else {
        return;
    };
    let on_obj = get_prop(scope, ps, "__on")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| {
            let o = v8::Object::new(scope);
            set_prop(scope, ps, "__on", o.into());
            o
        });
    let code = args.data().int32_value(scope).unwrap_or(-1);
    let is_set = (code & 1) == 1;
    let names = [
        "onnegotiationneeded",
        "onicecandidate",
        "onsignalingstatechange",
        "oniceconnectionstatechange",
        "onconnectionstatechange",
        "onicegatheringstatechange",
        "onicecandidateerror",
        "ontrack",
        "ondatachannel",
        "onaddstream",
        "onremovestream",
    ];
    let Some(&name) = names.get((code >> 1) as usize) else {
        return;
    };
    if is_set {
        let v = args.get(0);
        let val: Local<v8::Value> = if v.is_function() {
            v
        } else {
            v8::null(scope).into()
        };
        set_prop(scope, on_obj, name, val);
    } else {
        let val = get_prop(scope, on_obj, name)
            .filter(|v| v.is_function())
            .unwrap_or_else(|| v8::null(scope).into());
        rv.set(val);
    }
}

unsafe extern "C" fn cb_pc_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let Some(ps) = lift_slot(scope, global, this) else {
        return;
    };
    let closed = get_prop(scope, ps, "__closed").is_some_and(|v| v.boolean_value(scope));
    let rtc = match get_prop(scope, ps, "__rtc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(r) => r,
        None if op == 5 => v8::Object::new(scope),
        None => {
            throw_type_err(scope, "Illegal invocation");
            return;
        }
    };

    match op {
        0 | 1 => {
            // createOffer / createAnswer
            if closed {
                let err = make_dom_exc(
                    scope,
                    global,
                    "The RTCPeerConnection's signalingState is 'closed'.",
                    "InvalidStateError",
                );
                if let Some(p) = promise_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            }
            let sdp = mk_offer_sdp(scope, global, ps);
            if let Some(sd_ctor) = get_prop(scope, global, "RTCSessionDescription")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let init = v8::Object::new(scope);
                let tv = v8_str(scope, if op == 0 { "offer" } else { "answer" });
                let sv = v8_str(scope, &sdp);
                set_prop(scope, init, "type", tv.into());
                set_prop(scope, init, "sdp", sv.into());
                if let Some(sd) = sd_ctor.new_instance(scope, &[init.into()]) {
                    if let Some(p) = promise_resolve(scope, global, sd.into()) {
                        rv.set(p);
                    }
                }
            }
        }
        2 => {
            // setLocalDescription(desc)
            if closed {
                let err = make_dom_exc(
                    scope,
                    global,
                    "The RTCPeerConnection's signalingState is 'closed'.",
                    "InvalidStateError",
                );
                if let Some(p) = promise_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            }
            let d_arg = args.get(0);
            let sd_ctor = get_prop(scope, global, "RTCSessionDescription")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok());
            let ld = if let (Ok(do_obj), Some(sc)) = (Local::<v8::Object>::try_from(d_arg), sd_ctor)
            {
                if do_obj.instance_of(scope, sc.into()).unwrap_or(false) {
                    Some(do_obj)
                } else if d_arg.boolean_value(scope) {
                    sc.new_instance(scope, &[d_arg])
                } else {
                    None
                }
            } else if let Some(sc) = sd_ctor {
                let init = v8::Object::new(scope);
                let tv = v8_str(scope, "offer");
                let sdp = mk_offer_sdp(scope, global, ps);
                let sv = v8_str(scope, &sdp);
                set_prop(scope, init, "type", tv.into());
                set_prop(scope, init, "sdp", sv.into());
                sc.new_instance(scope, &[init.into()])
            } else {
                None
            };
            if let Some(ld_obj) = ld {
                set_prop(scope, rtc, "ld", ld_obj.into());
                set_prop(scope, rtc, "cld", ld_obj.into());
                let is_ans = get_prop(scope, ld_obj, "type")
                    .is_some_and(|v| v.to_rust_string_lossy(scope) == "answer");
                let sig = v8_str(scope, if is_ans { "stable" } else { "have-local-offer" });
                set_prop(scope, rtc, "sig", sig.into());
            }
            set_gather_state(scope, global, this, rtc, "gathering");
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if let Some(p) = promise_resolve(scope, global, undef)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(cb) =
                    make_native_fn(scope, cb_pc_gather_microtask, "", 0, Some(this.into()))
                {
                    if let Some(p2) = call_method(scope, p, "then", &[cb.into()]) {
                        rv.set(p2);
                    }
                }
            }
        }
        3 => {
            // setRemoteDescription(desc)
            if closed {
                let err = make_dom_exc(
                    scope,
                    global,
                    "The RTCPeerConnection's signalingState is 'closed'.",
                    "InvalidStateError",
                );
                if let Some(p) = promise_reject(scope, global, err) {
                    rv.set(p);
                }
                return;
            }
            let d_arg = args.get(0);
            if let Some(sc) = get_prop(scope, global, "RTCSessionDescription")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let rd = if Local::<v8::Object>::try_from(d_arg)
                    .ok()
                    .is_some_and(|o| o.instance_of(scope, sc.into()).unwrap_or(false))
                {
                    Local::<v8::Object>::try_from(d_arg).ok()
                } else {
                    let arg: Local<v8::Value> = if d_arg.boolean_value(scope) {
                        d_arg
                    } else {
                        v8::Object::new(scope).into()
                    };
                    sc.new_instance(scope, &[arg])
                };
                if let Some(rd_obj) = rd {
                    set_prop(scope, rtc, "rd", rd_obj.into());
                    set_prop(scope, rtc, "crd", rd_obj.into());
                }
            }
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if let Some(p) = promise_resolve(scope, global, undef) {
                rv.set(p);
            }
        }
        4 => {
            // addIceCandidate
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if let Some(p) = promise_resolve(scope, global, undef) {
                rv.set(p);
            }
        }
        5 => {
            // createDataChannel(label, opts)
            let label = if args.get(0).is_null_or_undefined() {
                String::new()
            } else {
                args.get(0).to_rust_string_lossy(scope)
            };
            let o = Local::<v8::Object>::try_from(args.get(1)).ok();
            let ordered = o
                .and_then(|x| get_prop(scope, x, "ordered"))
                .map(|v| !v.is_false())
                .unwrap_or(true);
            let mplt: Local<v8::Value> = o
                .and_then(|x| get_prop(scope, x, "maxPacketLifeTime"))
                .filter(|v| !v.is_undefined())
                .and_then(|v| v.number_value(scope))
                .map(|n| v8::Number::new(scope, n).into())
                .unwrap_or_else(|| v8::null(scope).into());
            let mr: Local<v8::Value> = o
                .and_then(|x| get_prop(scope, x, "maxRetransmits"))
                .filter(|v| !v.is_undefined())
                .and_then(|v| v.number_value(scope))
                .map(|n| v8::Number::new(scope, n).into())
                .unwrap_or_else(|| v8::null(scope).into());
            let proto_s = o
                .and_then(|x| get_prop(scope, x, "protocol"))
                .filter(|v| !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let negotiated = o
                .and_then(|x| get_prop(scope, x, "negotiated"))
                .is_some_and(|v| v.boolean_value(scope));
            let id_v: Local<v8::Value> = o
                .and_then(|x| get_prop(scope, x, "id"))
                .filter(|v| !v.is_undefined())
                .and_then(|v| v.number_value(scope))
                .map(|n| v8::Number::new(scope, n).into())
                .unwrap_or_else(|| v8::null(scope).into());

            if let Some(ch) = mint_proto_obj(scope, global, "RTCDataChannel") {
                if let Some(cs) = lift_slot(scope, global, ch) {
                    let d = v8::Object::new(scope);
                    let lv = v8_str(scope, &label);
                    let ordv = v8::Boolean::new(scope, ordered);
                    let prv = v8_str(scope, &proto_s);
                    let negv = v8::Boolean::new(scope, negotiated);
                    let rsv = v8_str(scope, "connecting");
                    let btv = v8_str(scope, "arraybuffer");
                    let z = v8::Integer::new(scope, 0);
                    set_prop(scope, d, "label", lv.into());
                    set_prop(scope, d, "ordered", ordv.into());
                    set_prop(scope, d, "maxPacketLifeTime", mplt);
                    set_prop(scope, d, "maxRetransmits", mr);
                    set_prop(scope, d, "protocol", prv.into());
                    set_prop(scope, d, "negotiated", negv.into());
                    set_prop(scope, d, "id", id_v);
                    set_prop(scope, d, "rs", rsv.into());
                    set_prop(scope, d, "bt", btv.into());
                    set_prop(scope, d, "ba", z.into());
                    set_prop(scope, d, "batlt", z.into());
                    set_prop(scope, cs, "__dc", d.into());
                }
                rv.set(ch.into());
            }
        }
        6 => {
            // close()
            let t = v8::Boolean::new(scope, true);
            set_prop(scope, ps, "__closed", t.into());
            let cl = v8_str(scope, "closed");
            set_prop(scope, rtc, "ics", cl.into());
            set_prop(scope, rtc, "cs", cl.into());
            set_prop(scope, rtc, "sig", cl.into());
        }
        7 => {
            // getStats()
            let m = v8::Map::new(scope);
            if let Some(p) = promise_resolve(scope, global, m.into()) {
                rv.set(p);
            }
        }
        8 => {
            // getConfiguration()
            let Some(c) =
                get_prop(scope, rtc, "cfg").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let out = v8::Object::new(scope);
            for k in [
                "bundlePolicy",
                "encodedInsertableStreams",
                "iceCandidatePoolSize",
            ] {
                if let Some(v) = get_prop(scope, c, k) {
                    set_prop(scope, out, k, v);
                }
            }
            let ice_out = v8::Array::new(scope, 0);
            if let Some(servers) =
                get_prop(scope, c, "iceServers").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                for i in 0..servers.length() {
                    if let Some(s) = servers
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let copy = v8::Object::new(scope);
                        if let Some(cr) = get_prop(scope, s, "credential") {
                            set_prop(scope, copy, "credential", cr);
                        }
                        if let Some(urls) = get_prop(scope, s, "urls") {
                            let ucopy = Local::<v8::Array>::try_from(urls)
                                .ok()
                                .and_then(|ua| call_method(scope, ua.into(), "slice", &[]))
                                .unwrap_or(urls);
                            set_prop(scope, copy, "urls", ucopy);
                        }
                        if let Some(un) = get_prop(scope, s, "username") {
                            set_prop(scope, copy, "username", un);
                        }
                        ice_out.set_index(scope, i, copy.into());
                    }
                }
            }
            set_prop(scope, out, "iceServers", ice_out.into());
            for k in ["iceTransportPolicy", "rtcpMuxPolicy"] {
                if let Some(v) = get_prop(scope, c, k) {
                    set_prop(scope, out, k, v);
                }
            }
            rv.set(out.into());
        }
        9 => {
            // setConfiguration(cfg)
            if closed {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'setConfiguration' on 'RTCPeerConnection': The RTCPeerConnection's signalingState is 'closed'.",
                    "InvalidStateError",
                );
                return;
            }
            let Some(d) = rtc_norm_config(scope, global, args.get(0)) else {
                return;
            };
            if let Some(o) =
                get_prop(scope, rtc, "cfg").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                for k in ["bundlePolicy", "rtcpMuxPolicy", "encodedInsertableStreams"] {
                    let dv = get_prop(scope, d, k);
                    let ov = get_prop(scope, o, k);
                    if let (Some(dv), Some(ov)) = (dv, ov) {
                        if !dv.strict_equals(ov) {
                            throw_dom_exc(
                                scope,
                                global,
                                "Failed to execute 'setConfiguration' on 'RTCPeerConnection': Attempted to modify the PeerConnection's configuration in an unsupported way.",
                                "InvalidModificationError",
                            );
                            return;
                        }
                    }
                }
            }
            set_prop(scope, rtc, "cfg", d.into());
        }
        10..=14 => {
            let key = match op {
                10 => "senders",
                11 => "receivers",
                12 => "transceivers",
                13 => "lstreams",
                _ => "rstreams",
            };
            if let Some(arr) =
                get_prop(scope, rtc, key).and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                if let Some(copy) = call_method(scope, arr.into(), "slice", &[]) {
                    rv.set(copy);
                }
            }
        }
        15 => {
            // addStream
            let st = args.get(0);
            if st.boolean_value(scope) {
                if let Some(arr) = get_prop(scope, rtc, "lstreams")
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    let mut has = false;
                    for i in 0..arr.length() {
                        if arr.get_index(scope, i).is_some_and(|v| v.strict_equals(st)) {
                            has = true;
                            break;
                        }
                    }
                    if !has {
                        let l = arr.length();
                        arr.set_index(scope, l, st);
                    }
                }
            }
        }
        16 => {
            // removeStream
            let st = args.get(0);
            if let Some(arr) =
                get_prop(scope, rtc, "lstreams").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                for i in 0..arr.length() {
                    if arr.get_index(scope, i).is_some_and(|v| v.strict_equals(st)) {
                        let iv = v8::Integer::new(scope, i as i32);
                        let one = v8::Integer::new(scope, 1);
                        let _ = call_method(scope, arr.into(), "splice", &[iv.into(), one.into()]);
                        break;
                    }
                }
            }
        }
        17 => {
            // addTrack(track, ...streams)
            if args.length() < 1 {
                throw_type_err(
                    scope,
                    "Failed to execute 'addTrack' on 'RTCPeerConnection': 1 argument required, but only 0 present.",
                );
                return;
            }
            let is_mst = Local::<v8::Object>::try_from(args.get(0))
                .ok()
                .and_then(|t| {
                    let c = get_prop(scope, global, "MediaStreamTrack")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                    Some((t, t.instance_of(scope, c).unwrap_or(false)))
                });
            let Some((track, true)) = is_mst else {
                throw_type_err(
                    scope,
                    "Failed to execute 'addTrack' on 'RTCPeerConnection': parameter 1 is not of type 'MediaStreamTrack'.",
                );
                return;
            };
            if closed {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'addTrack' on 'RTCPeerConnection': The RTCPeerConnection's signalingState is 'closed'.",
                    "InvalidStateError",
                );
                return;
            }
            let kind_s = get_prop(scope, track, "kind")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let kind = if kind_s == "audio" { "audio" } else { "video" };
            let (Some(sender), Some(rtrack)) = (
                mint_sender_or_recv(scope, global, "RTCRtpSender", Some(track)),
                mint_track(scope, global, kind),
            ) else {
                return;
            };
            let Some(recv) = mint_sender_or_recv(scope, global, "RTCRtpReceiver", Some(rtrack))
            else {
                return;
            };
            let Some(tr) = mint_transceiver(scope, global, sender, recv, kind) else {
                return;
            };
            for (k, v) in [
                ("senders", sender),
                ("receivers", recv),
                ("transceivers", tr),
            ] {
                if let Some(a) =
                    get_prop(scope, rtc, k).and_then(|x| Local::<v8::Array>::try_from(x).ok())
                {
                    let l = a.length();
                    a.set_index(scope, l, v.into());
                }
            }
            if let Some(ls) =
                get_prop(scope, rtc, "lstreams").and_then(|x| Local::<v8::Array>::try_from(x).ok())
            {
                for idx in 1..args.length() {
                    let s = args.get(idx);
                    if !s.boolean_value(scope) {
                        continue;
                    }
                    let mut has = false;
                    for j in 0..ls.length() {
                        if ls.get_index(scope, j).is_some_and(|v| v.strict_equals(s)) {
                            has = true;
                            break;
                        }
                    }
                    if !has {
                        let l = ls.length();
                        ls.set_index(scope, l, s);
                    }
                }
            }
            rv.set(sender.into());
        }
        18 => {
            // addTransceiver(kindOrTrack, init)
            let kot = args.get(0);
            let is_track = Local::<v8::Object>::try_from(kot).ok().and_then(|t| {
                let c = get_prop(scope, global, "MediaStreamTrack")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                t.instance_of(scope, c).unwrap_or(false).then_some(t)
            });
            let kind_str = if let Some(t) = is_track {
                let ks = get_prop(scope, t, "kind")
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if ks == "audio" {
                    "audio"
                } else {
                    "video"
                }
            } else if kot.is_string() {
                let ks = kot.to_rust_string_lossy(scope);
                match ks.as_str() {
                    "audio" => "audio",
                    "video" => "video",
                    _ => {
                        throw_type_err(
                            scope,
                            "Failed to execute 'addTransceiver' on 'RTCPeerConnection': The argument provided as parameter 1 is not a valid MediaStreamTrack kind ('audio' or 'video').",
                        );
                        return;
                    }
                }
            } else {
                throw_type_err(
                    scope,
                    "Failed to execute 'addTransceiver' on 'RTCPeerConnection': The argument provided as parameter 1 is not a valid MediaStreamTrack kind ('audio' or 'video').",
                );
                return;
            };
            if closed {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'addTransceiver' on 'RTCPeerConnection': The RTCPeerConnection's signalingState is 'closed'.",
                    "InvalidStateError",
                );
                return;
            }
            let Some(rtrack) = mint_track(scope, global, kind_str) else {
                return;
            };
            let (Some(recv), Some(sender)) = (
                mint_sender_or_recv(scope, global, "RTCRtpReceiver", Some(rtrack)),
                mint_sender_or_recv(scope, global, "RTCRtpSender", is_track),
            ) else {
                return;
            };
            let Some(tr) = mint_transceiver(scope, global, sender, recv, kind_str) else {
                return;
            };
            for (k, v) in [
                ("senders", sender),
                ("receivers", recv),
                ("transceivers", tr),
            ] {
                if let Some(a) =
                    get_prop(scope, rtc, k).and_then(|x| Local::<v8::Array>::try_from(x).ok())
                {
                    let l = a.length();
                    a.set_index(scope, l, v.into());
                }
            }
            rv.set(tr.into());
        }
        19 => {
            // removeTrack(sender)
            if args.length() < 1 {
                throw_type_err(
                    scope,
                    "Failed to execute 'removeTrack' on 'RTCPeerConnection': 1 argument required, but only 0 present.",
                );
                return;
            }
            let is_rs = Local::<v8::Object>::try_from(args.get(0))
                .ok()
                .and_then(|s| {
                    let c = get_prop(scope, global, "RTCRtpSender")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                    s.instance_of(scope, c).unwrap_or(false).then_some(s)
                });
            let Some(sender) = is_rs else {
                throw_type_err(
                    scope,
                    "Failed to execute 'removeTrack' on 'RTCPeerConnection': parameter 1 is not of type 'RTCRtpSender'.",
                );
                return;
            };
            if closed {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'removeTrack' on 'RTCPeerConnection': The RTCPeerConnection's signalingState is 'closed'.",
                    "InvalidStateError",
                );
                return;
            }
            let Some(senders) =
                get_prop(scope, rtc, "senders").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let mut found = false;
            for i in 0..senders.length() {
                if senders
                    .get_index(scope, i)
                    .is_some_and(|v| v.strict_equals(sender.into()))
                {
                    found = true;
                    break;
                }
            }
            if !found {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'removeTrack' on 'RTCPeerConnection': The RTCRtpSender is not owned by this RTCPeerConnection.",
                    "InvalidAccessError",
                );
                return;
            }
            if let Some(ss) = lift_slot(scope, global, sender) {
                let null_v: Local<v8::Value> = v8::null(scope).into();
                set_prop(scope, ss, "__t", null_v);
            }
        }
        20 => {} // restartIce
        21 => {
            // createDTMFSender(track)
            if args.length() < 1 {
                throw_type_err(
                    scope,
                    "Failed to execute 'createDTMFSender' on 'RTCPeerConnection': 1 argument required, but only 0 present.",
                );
                return;
            }
            let is_mst = Local::<v8::Object>::try_from(args.get(0))
                .ok()
                .and_then(|t| {
                    let c = get_prop(scope, global, "MediaStreamTrack")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                    t.instance_of(scope, c).unwrap_or(false).then_some(t)
                });
            let Some(track) = is_mst else {
                throw_type_err(
                    scope,
                    "Failed to execute 'createDTMFSender' on 'RTCPeerConnection': parameter 1 is not of type 'MediaStreamTrack'.",
                );
                return;
            };
            if closed {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'createDTMFSender' on 'RTCPeerConnection': The RTCPeerConnection's signalingState is 'closed'.",
                    "InvalidStateError",
                );
                return;
            }
            let ks = get_prop(scope, track, "kind")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if ks != "audio" {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'createDTMFSender' on 'RTCPeerConnection': track.kind is not 'audio'.",
                    "SyntaxError",
                );
                return;
            }
            let mut owned = false;
            if let Some(senders) =
                get_prop(scope, rtc, "senders").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                for i in 0..senders.length() {
                    if let Some(s) = senders
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if get_prop(scope, s, "track")
                            .is_some_and(|tv| tv.strict_equals(track.into()))
                        {
                            owned = true;
                            break;
                        }
                    }
                }
            }
            if !owned {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'createDTMFSender' on 'RTCPeerConnection': No RTCRtpSender is available for the track provided.",
                    "SyntaxError",
                );
                return;
            }
            if let Some(d) = mint_proto_obj(scope, global, "RTCDTMFSender") {
                if let Some(ds) = lift_slot(scope, global, d) {
                    set_prop(scope, ds, "__track", track.into());
                }
                rv.set(d.into());
            }
        }
        _ => {}
    }
}

pub(super) fn install_rtc_peer_connection(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let (Some(et_proto), Some(oc)) = (
        get_prop(scope, global, "EventTarget")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype")),
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let Some(p) = call_method(scope, oc, "create", &[et_proto])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(ctor) = v8::Function::builder_raw(cb_pc_ctor).length(0).build(scope) else {
        return;
    };
    let nk = v8_str(scope, "name");
    let nv = v8_str(scope, "RTCPeerConnection");
    let _ = ctor.define_own_property(
        scope,
        nk.into(),
        nv.into(),
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
    );
    set_prop(scope, ctor.into(), "prototype", p.into());

    // State getters (named after themselves, matching `webrtc.js:293-304`)
    for (name, op) in [
        ("localDescription", 0),
        ("currentLocalDescription", 1),
        ("pendingLocalDescription", 2),
        ("remoteDescription", 3),
        ("currentRemoteDescription", 4),
        ("pendingRemoteDescription", 5),
        ("signalingState", 6),
        ("iceGatheringState", 7),
        ("iceConnectionState", 8),
        ("connectionState", 9),
        ("canTrickleIceCandidates", 10),
        ("sctp", 11),
    ] {
        let ov = v8::Integer::new(scope, op);
        if let Some(gf) = make_native_fn(scope, cb_pc_state_get, name, 0, Some(ov.into())) {
            let _ = call_global(scope, global, "_markNative", &[gf.into()]);
            def_acc_on(scope, global, p, name, gf, None);
        }
    }

    // on* handler accessors
    for (idx, name) in [
        "onnegotiationneeded",
        "onicecandidate",
        "onsignalingstatechange",
        "oniceconnectionstatechange",
        "onconnectionstatechange",
        "onicegatheringstatechange",
        "onicecandidateerror",
        "ontrack",
        "ondatachannel",
        "onaddstream",
        "onremovestream",
    ]
    .iter()
    .enumerate()
    {
        let gop = v8::Integer::new(scope, (idx as i32) * 2);
        let sop = v8::Integer::new(scope, (idx as i32) * 2 + 1);
        let gn = format!("get {name}");
        let sn = format!("set {name}");
        if let (Some(gf), Some(sf)) = (
            make_native_fn(scope, cb_pc_on_acc, &gn, 0, Some(gop.into())),
            make_native_fn(scope, cb_pc_on_acc, &sn, 1, Some(sop.into())),
        ) {
            let _ = call_global(scope, global, "_markNative", &[gf.into()]);
            let _ = call_global(scope, global, "_markNative", &[sf.into()]);
            def_acc_on(scope, global, p, name, gf, Some(sf));
        }
    }

    // Methods
    for (name, len, op) in [
        ("createOffer", 0, 0),
        ("createAnswer", 0, 1),
        ("setLocalDescription", 1, 2),
        ("setRemoteDescription", 1, 3),
        ("addIceCandidate", 0, 4),
        ("createDataChannel", 2, 5),
        ("close", 0, 6),
        ("getStats", 0, 7),
        ("getConfiguration", 0, 8),
        ("setConfiguration", 0, 9),
        ("getSenders", 0, 10),
        ("getReceivers", 0, 11),
        ("getTransceivers", 0, 12),
        ("getLocalStreams", 0, 13),
        ("getRemoteStreams", 0, 14),
        ("addStream", 1, 15),
        ("removeStream", 1, 16),
        ("addTrack", 1, 17),
        ("addTransceiver", 1, 18),
        ("removeTrack", 1, 19),
        ("restartIce", 0, 20),
        ("createDTMFSender", 1, 21),
    ] {
        let ov = v8::Integer::new(scope, op);
        if let Some(f) = make_native_fn(scope, cb_pc_method, name, len, Some(ov.into())) {
            let _ = call_global(scope, global, "_markNative", &[f.into()]);
            let k = v8_str(scope, name);
            let _ = p.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        }
    }

    let ck = v8_str(scope, "constructor");
    let _ = p.define_own_property(scope, ck.into(), ctor.into(), PropertyAttribute::DONT_ENUM);

    // Reorder prototype members to exact Chrome 157 order
    for name in PC_ORDER {
        let nk_s = v8_str(scope, name);
        if let Some(desc) = call_method(
            scope,
            oc,
            "getOwnPropertyDescriptor",
            &[p.into(), nk_s.into()],
        )
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if get_prop(scope, desc, "configurable").is_some_and(|v| v.boolean_value(scope)) {
                {
                    v8::tc_scope!(let tc, scope);
                    p.delete(tc, nk_s.into());
                }
                let _ = call_method(
                    scope,
                    oc,
                    "defineProperty",
                    &[p.into(), nk_s.into(), desc.into()],
                );
            }
        }
    }

    install_rtc_pc_statics(scope, global, ctor);

    let _ = call_global(scope, global, "_markNative", &[ctor.into()]);
    set_prop(scope, global, "RTCPeerConnection", ctor.into());
}
