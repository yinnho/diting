//! Native `RTCPeerConnection` (`webrtc.js` part 2).
//!
//! Preserves Chrome 157's exact 46-member prototype order, zero own instance keys
//! (state stored in `__diting_liftSlot(this)`), persona-seeded SDP & host UDP/TCP ICE
//! candidate gathering, `generateCertificate`, and Chrome 157 diagnostic logging statics.

use super::audio_nodes::def_acc_on;
use super::webrtc_media::lift_slot;
use super::webrtc_sats::{
    install_rtc_pc_statics, mint_proto_obj, mint_sender_or_recv, mint_track, mint_transceiver,
};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use v8::{Local, PropertyAttribute};

#[rustfmt::skip]
const PC_ORDER: [&str; 46] = [
    "localDescription", "currentLocalDescription", "pendingLocalDescription",
    "remoteDescription", "currentRemoteDescription", "pendingRemoteDescription",
    "signalingState", "iceGatheringState", "iceConnectionState", "connectionState",
    "canTrickleIceCandidates", "onnegotiationneeded", "onicecandidate",
    "onsignalingstatechange", "oniceconnectionstatechange", "onconnectionstatechange",
    "onicegatheringstatechange", "onicecandidateerror", "ontrack", "sctp", "ondatachannel",
    "onaddstream", "onremovestream", "addIceCandidate", "addStream", "addTrack",
    "addTransceiver", "close", "createAnswer", "createDTMFSender", "createDataChannel",
    "createOffer", "getConfiguration", "getLocalStreams", "getReceivers", "getRemoteStreams",
    "getSenders", "getStats", "getTransceivers", "removeStream", "removeTrack", "restartIce",
    "setConfiguration", "setLocalDescription", "setRemoteDescription", "constructor",
];

crate::webidl::core::v8_util::ext_refs!(=>
    cb_pc_ctor, cb_pc_state_get, cb_pc_on_acc, cb_pc_method, cb_pc_gather_microtask,
    cb_pc_ice_connect_microtask,
);

use crate::webidl::core::convert::throw_type_error as throw_type_err;

fn make_dom_exc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    msg: &str,
    name: &str,
) -> Local<'s, v8::Value> {
    if let Some(ctor) = prop_fn(scope, global, "DOMException") {
        let mv = v8_str(scope, msg);
        let nv = v8_str(scope, name);
        if let Some(e) = ctor.new_instance(scope, &[mv.into(), nv.into()]) {
            return e.into();
        }
    }
    let s = v8_str(scope, msg);
    v8::Exception::error(scope, s)
}

pub(crate) fn throw_dom_exc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    msg: &str,
    name: &str,
) {
    let e = make_dom_exc(scope, global, msg, name);
    scope.throw_exception(e);
}

pub(crate) use crate::webidl::core::v8_util::promise_resolve;

use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, promise_reject, prop_arr, prop_bool, prop_fn, prop_i32, prop_obj,
    prop_str_lossy, set_prop_bool, set_prop_i32, set_prop_str, webidl_cb,
};

use crate::webidl::perf::navigator_subs::fp_rand;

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

    if !cfg_val.is_null_or_undefined()
        && let Some(cfg) = as_obj(cfg_val)
    {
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
            && pv.is_finite()
            && pv.fract() == 0.0
            && pv >= 0.0
        {
            pool = pv as i32;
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
        if let Some(servers) = prop_arr(scope, cfg, "iceServers") {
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
            let url_ctor = prop_fn(scope, global, "URL");
            for i in 0..servers.length() {
                let s_opt = idx_obj(scope, servers, i);
                let urls_arr = v8::Array::new(scope, 0);
                let mut ulen = 0u32;
                if let Some(s_obj) = s_opt
                    && let Some(u_raw) =
                        get_prop(scope, s_obj, "urls").filter(|v| !v.is_null_or_undefined())
                {
                    if let Some(ua) = as_arr(u_raw) {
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
    let ufrag = prop_str_lossy(scope, ps, "__ufrag").unwrap_or_default();
    let pwd = prop_str_lossy(scope, ps, "__pwd").unwrap_or_default();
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
    let cur = prop_str_lossy(scope, rtc, "igs").unwrap_or_default();
    if cur == state {
        return;
    }
    set_prop_str(scope, rtc, "igs", state);
    v8::tc_scope!(let tc, scope);
    if let Some(ev_ctor) = prop_fn(tc, global, "Event") {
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
        if let Some(ic_ctor) = prop_fn(tc, global, "RTCIceCandidate") {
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
    if let Some(ev_ctor) = prop_fn(tc, global, "RTCPeerConnectionIceEvent") {
        let tv = v8_str(tc, "icecandidate");
        let init = v8::Object::new(tc);
        set_prop(tc, init, "candidate", cand_val);
        if let Some(ev) = ev_ctor.new_instance(tc, &[tv.into(), init.into()]) {
            let _ = call_method(tc, pc, "dispatchEvent", &[ev.into()]);
        }
    }
}

fn set_ice_conn_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    pc: Local<'_, v8::Object>,
    rtc: Local<'_, v8::Object>,
    ics: &str,
    cs: &str,
) {
    let cur_ics = prop_str_lossy(scope, rtc, "ics").unwrap_or_default();
    let cur_cs = prop_str_lossy(scope, rtc, "cs").unwrap_or_default();
    if cur_ics == ics && cur_cs == cs {
        return;
    }
    set_prop_str(scope, rtc, "ics", ics);
    set_prop_str(scope, rtc, "cs", cs);
    if cur_ics != ics {
        v8::tc_scope!(let tc, scope);
        if let Some(ev_ctor) = prop_fn(tc, global, "Event") {
            let tv = v8_str(tc, "iceconnectionstatechange");
            if let Some(ev) = ev_ctor.new_instance(tc, &[tv.into()]) {
                let _ = call_method(tc, pc, "dispatchEvent", &[ev.into()]);
            }
        }
    }
    if cur_cs != cs {
        v8::tc_scope!(let tc, scope);
        if let Some(ev_ctor) = prop_fn(tc, global, "Event") {
            let tv = v8_str(tc, "connectionstatechange");
            if let Some(ev) = ev_ctor.new_instance(tc, &[tv.into()]) {
                let _ = call_method(tc, pc, "dispatchEvent", &[ev.into()]);
            }
        }
    }
}

fn check_webrtc_csp_allowed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    let entered_global = scope.get_entered_or_microtask_context().global(scope);
    let entered_win =
        crate::webidl::iframe::iframe_context::win_for_child_global(scope, entered_global);
    let caller_win = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
        .or(entered_win)
        .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global))
        .filter(|w| !w.strict_equals(global.into()));
    if let Some(cw) = caller_win
        && let Some(cdoc) = get_prop(scope, cw, "document")
            .or_else(|| get_prop(scope, cw, "_iframeDoc"))
            .and_then(as_obj)
    {
        return crate::webidl::security::csp_report::check_iframe_webrtc_csp(
            scope, global, cdoc, cw,
        );
    }
    crate::webidl::security::csp_report::check_element_csp(scope, global, "webrtc", "", "")
}

fn maybe_start_ice_connection<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    pc: Local<'s, v8::Object>,
    ps: Local<'_, v8::Object>,
    rtc: Local<'_, v8::Object>,
) {
    if prop_bool(scope, ps, "__closed") || prop_bool(scope, ps, "__iceScheduled") {
        return;
    }
    if prop_str_lossy(scope, rtc, "ics").as_deref() != Some("new") {
        return;
    }
    let has_ld = get_prop(scope, rtc, "ld").is_some_and(|v| v.is_object() && !v.is_null());
    let has_rd = get_prop(scope, rtc, "rd").is_some_and(|v| v.is_object() && !v.is_null());
    if !has_ld || !has_rd {
        return;
    }
    set_prop_bool(scope, ps, "__iceScheduled", true);
    let allowed = check_webrtc_csp_allowed(scope, global);
    set_prop_bool(scope, ps, "__webrtcBlocked", !allowed);
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    if let Some(p) = promise_resolve(scope, global, undef).and_then(as_obj)
        && let Some(cb) = make_native_fn(scope, cb_pc_ice_connect_microtask, "", 0, Some(pc.into()))
    {
        let _ = call_method(scope, p, "then", &[cb.into()]);
    }
}

webidl_cb!(fn cb_pc_ice_connect_microtask(scope, args) -> Option<()> {
    let pc = as_obj(args.data())?;
    let global = scope.get_current_context().global(scope);
    let ps = lift_slot(scope, global, pc)?;
    if prop_bool(scope, ps, "__closed") {
        return None;
    }
    let rtc = prop_obj(scope, ps, "__rtc")?;
    if prop_bool(scope, ps, "__webrtcBlocked") {
        set_ice_conn_state(scope, global, pc, rtc, "failed", "failed");
    } else {
        set_ice_conn_state(scope, global, pc, rtc, "checking", "connecting");
        if !prop_bool(scope, ps, "__closed") {
            set_ice_conn_state(scope, global, pc, rtc, "connected", "connected");
        }
    }
});

webidl_cb!(fn cb_pc_gather_microtask(scope, args) -> Option<()> {
    let pc = as_obj(args.data())?;
    let global = scope.get_current_context().global(scope);
    let ps = lift_slot(scope, global, pc)?;
    if prop_bool(scope, ps, "__closed") {
        return None;
    }
    let rtc = prop_obj(scope, ps, "__rtc")?;
    if prop_bool(scope, ps, "__webrtcBlocked") {
        emit_cand(scope, global, pc, None);
        set_gather_state(scope, global, pc, rtc, "complete");
        return None;
    }
    let found = (1e8 + fp_rand(scope, global, 730) * 9e8).floor() as u64;
    let pri: u32 = 2122260223;
    let host = prop_str_lossy(scope, ps, "__host").unwrap_or_else(|| "192.168.1.2".to_string());
    let port = prop_i32(scope, ps, "__port").unwrap_or(45000);
    let ufrag = prop_str_lossy(scope, ps, "__ufrag").unwrap_or_default();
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
});

webidl_cb!(fn cb_pc_ctor(scope, args, mut rv) -> Option<()> {
    if args.new_target().is_undefined() {
        throw_type_err(
            scope,
            "Failed to construct 'RTCPeerConnection': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let cfg = rtc_norm_config(scope, global, args.get(0))?;
    let (Some(refl), Some(et)) = (
        prop_obj(scope, global, "Reflect"),
        get_prop(scope, global, "EventTarget"),
    ) else {
        return None;
    };
    let empty_args = v8::Array::new(scope, 0);
    let self_obj = call_method(
        scope,
        refl,
        "construct",
        &[et, empty_args.into(), args.new_target()],
    )
    .and_then(as_obj)?;
    let ps = lift_slot(scope, global, self_obj)?;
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
    set_prop_bool(scope, ps, "__closed", false);
    let ufrag = rtc_token(scope, global, 4);
    let pwd = rtc_token(scope, global, 24);
    let ufv = v8_str(scope, &ufrag);
    let pwv = v8_str(scope, &pwd);
    set_prop(scope, ps, "__ufrag", ufv.into());
    set_prop(scope, ps, "__pwd", pwv.into());
    let a = 1 + (fp_rand(scope, global, 710) * 254.0).floor() as i32;
    let b = 1 + (fp_rand(scope, global, 711) * 254.0).floor() as i32;
    let host = format!("192.168.{a}.{b}");
    set_prop_str(scope, ps, "__host", &host);
    let port = 40000 + (fp_rand(scope, global, 712) * 20000.0).floor() as i32;
    set_prop_i32(scope, ps, "__port", port);
    rv.set(self_obj.into());
});

webidl_cb!(fn cb_pc_state_get(scope, global, args, mut rv) {
    let Some(rtc) = lift_slot(scope, global, args.this())
        .and_then(|ps| get_prop(scope, ps, "__rtc"))
        .and_then(as_obj)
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
    rv_opt(&mut rv, get_prop(scope, rtc, key));
});

webidl_cb!(fn cb_pc_on_acc(scope, global, args, mut rv) -> Option<()> {
    let ps = lift_slot(scope, global, args.this())?;
    let on_obj = prop_obj(scope, ps, "__on").unwrap_or_else(|| {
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
    let &name = names.get((code >> 1) as usize)?;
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
});

webidl_cb!(fn cb_pc_method(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let min_name = match op {
        5 => Some("createDataChannel"),
        15 => Some("addStream"),
        16 => Some("removeStream"),
        18 => Some("addTransceiver"),
        _ => None,
    };
    if let Some(mname) = min_name
        && !crate::webidl::finalize::finalize_ladders::check_min_args(
            scope,
            args.length(),
            1,
            "RTCPeerConnection",
            mname,
        ) {
            return None;
        }
    let ps = lift_slot(scope, global, this)?;
    let closed = prop_bool(scope, ps, "__closed");
    let rtc = match prop_obj(scope, ps, "__rtc") {
        Some(r) => r,
        None if op == 5 => v8::Object::new(scope),
        None => {
            throw_type_err(scope, "Illegal invocation");
            return None;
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
                rv_opt(&mut rv, promise_reject(scope, global, err));
                return None;
            }
            let sdp = mk_offer_sdp(scope, global, ps);
            if let Some(sd_ctor) = prop_fn(scope, global, "RTCSessionDescription") {
                let init = v8::Object::new(scope);
                let tv = v8_str(scope, if op == 0 { "offer" } else { "answer" });
                let sv = v8_str(scope, &sdp);
                set_prop(scope, init, "type", tv.into());
                set_prop(scope, init, "sdp", sv.into());
                if let Some(sd) = sd_ctor.new_instance(scope, &[init.into()]) {
                    rv_opt(&mut rv, promise_resolve(scope, global, sd.into()));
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
                rv_opt(&mut rv, promise_reject(scope, global, err));
                return None;
            }
            let d_arg = args.get(0);
            let sd_ctor = prop_fn(scope, global, "RTCSessionDescription");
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
                set_prop_str(scope, rtc, "sig", if is_ans { "stable" } else { "have-local-offer" });
            }
            set_gather_state(scope, global, this, rtc, "gathering");
            maybe_start_ice_connection(scope, global, this, ps, rtc);
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if let Some(p) = promise_resolve(scope, global, undef).and_then(as_obj)
                && let Some(cb) =
                    make_native_fn(scope, cb_pc_gather_microtask, "", 0, Some(this.into()))
                {
                    rv_opt(&mut rv, call_method(scope, p, "then", &[cb.into()]));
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
                rv_opt(&mut rv, promise_reject(scope, global, err));
                return None;
            }
            let d_arg = args.get(0);
            if let Some(sc) = prop_fn(scope, global, "RTCSessionDescription") {
                let rd = if as_obj(d_arg)
                    .is_some_and(|o| o.instance_of(scope, sc.into()).unwrap_or(false))
                {
                    as_obj(d_arg)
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
            maybe_start_ice_connection(scope, global, this, ps, rtc);
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            rv_opt(&mut rv, promise_resolve(scope, global, undef));
        }
        4 => {
            // addIceCandidate
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            rv_opt(&mut rv, promise_resolve(scope, global, undef));
        }
        5 => {
            // createDataChannel(label, opts)
            let label = if args.get(0).is_null_or_undefined() {
                String::new()
            } else {
                args.get(0).to_rust_string_lossy(scope)
            };
            let o = as_obj(args.get(1));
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
            set_prop_bool(scope, ps, "__closed", true);
            let cl = v8_str(scope, "closed");
            set_prop(scope, rtc, "ics", cl.into());
            set_prop(scope, rtc, "cs", cl.into());
            set_prop(scope, rtc, "sig", cl.into());
        }
        7 => {
            // getStats()
            let m = v8::Map::new(scope);
            rv_opt(&mut rv, promise_resolve(scope, global, m.into()));
        }
        8 => {
            // getConfiguration()
            let c = prop_obj(scope, rtc, "cfg")?;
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
            if let Some(servers) = prop_arr(scope, c, "iceServers") {
                for i in 0..servers.length() {
                    if let Some(s) = idx_obj(scope, servers, i) {
                        let copy = v8::Object::new(scope);
                        if let Some(cr) = get_prop(scope, s, "credential") {
                            set_prop(scope, copy, "credential", cr);
                        }
                        if let Some(urls) = get_prop(scope, s, "urls") {
                            let ucopy = as_arr(urls)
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
                return None;
            }
            let d = rtc_norm_config(scope, global, args.get(0))?;
            if let Some(o) = prop_obj(scope, rtc, "cfg") {
                for k in ["bundlePolicy", "rtcpMuxPolicy", "encodedInsertableStreams"] {
                    let dv = get_prop(scope, d, k);
                    let ov = get_prop(scope, o, k);
                    if let (Some(dv), Some(ov)) = (dv, ov)
                        && !dv.strict_equals(ov) {
                            throw_dom_exc(
                                scope,
                                global,
                                "Failed to execute 'setConfiguration' on 'RTCPeerConnection': Attempted to modify the PeerConnection's configuration in an unsupported way.",
                                "InvalidModificationError",
                            );
                            return None;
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
            if let Some(arr) = prop_arr(scope, rtc, key) {
                rv_opt(&mut rv, call_method(scope, arr.into(), "slice", &[]));
            }
        }
        15 => {
            // addStream
            let st = args.get(0);
            if st.boolean_value(scope)
                && let Some(arr) = prop_arr(scope, rtc, "lstreams") {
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
        16 => {
            // removeStream
            let st = args.get(0);
            if let Some(arr) = prop_arr(scope, rtc, "lstreams") {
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
                return None;
            }
            let is_mst = as_obj(args.get(0)).and_then(|t| {
                let c = prop_obj(scope, global, "MediaStreamTrack")?;
                Some((t, t.instance_of(scope, c).unwrap_or(false)))
            });
            let Some((track, true)) = is_mst else {
                throw_type_err(
                    scope,
                    "Failed to execute 'addTrack' on 'RTCPeerConnection': parameter 1 is not of type 'MediaStreamTrack'.",
                );
                return None;
            };
            if closed {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'addTrack' on 'RTCPeerConnection': The RTCPeerConnection's signalingState is 'closed'.",
                    "InvalidStateError",
                );
                return None;
            }
            let kind_s = prop_str_lossy(scope, track, "kind").unwrap_or_default();
            let kind = if kind_s == "audio" { "audio" } else { "video" };
            let (Some(sender), Some(rtrack)) = (
                mint_sender_or_recv(scope, global, "RTCRtpSender", Some(track)),
                mint_track(scope, global, kind),
            ) else {
                return None;
            };
            let recv = mint_sender_or_recv(scope, global, "RTCRtpReceiver", Some(rtrack))?;
            let tr = mint_transceiver(scope, global, sender, recv, kind)?;
            for (k, v) in [
                ("senders", sender),
                ("receivers", recv),
                ("transceivers", tr),
            ] {
                if let Some(a) = prop_arr(scope, rtc, k) {
                    let l = a.length();
                    a.set_index(scope, l, v.into());
                }
            }
            if let Some(ls) = prop_arr(scope, rtc, "lstreams") {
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
            let is_track = as_obj(kot).and_then(|t| {
                let c = prop_obj(scope, global, "MediaStreamTrack")?;
                t.instance_of(scope, c).unwrap_or(false).then_some(t)
            });
            let kind_str = if let Some(t) = is_track {
                let ks = prop_str_lossy(scope, t, "kind").unwrap_or_default();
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
                        return None;
                    }
                }
            } else {
                throw_type_err(
                    scope,
                    "Failed to execute 'addTransceiver' on 'RTCPeerConnection': The argument provided as parameter 1 is not a valid MediaStreamTrack kind ('audio' or 'video').",
                );
                return None;
            };
            if closed {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'addTransceiver' on 'RTCPeerConnection': The RTCPeerConnection's signalingState is 'closed'.",
                    "InvalidStateError",
                );
                return None;
            }
            let rtrack = mint_track(scope, global, kind_str)?;
            let (Some(recv), Some(sender)) = (
                mint_sender_or_recv(scope, global, "RTCRtpReceiver", Some(rtrack)),
                mint_sender_or_recv(scope, global, "RTCRtpSender", is_track),
            ) else {
                return None;
            };
            let tr = mint_transceiver(scope, global, sender, recv, kind_str)?;
            for (k, v) in [
                ("senders", sender),
                ("receivers", recv),
                ("transceivers", tr),
            ] {
                if let Some(a) = prop_arr(scope, rtc, k) {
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
                return None;
            }
            let is_rs = as_obj(args.get(0)).and_then(|s| {
                let c = prop_obj(scope, global, "RTCRtpSender")?;
                s.instance_of(scope, c).unwrap_or(false).then_some(s)
            });
            let Some(sender) = is_rs else {
                throw_type_err(
                    scope,
                    "Failed to execute 'removeTrack' on 'RTCPeerConnection': parameter 1 is not of type 'RTCRtpSender'.",
                );
                return None;
            };
            if closed {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'removeTrack' on 'RTCPeerConnection': The RTCPeerConnection's signalingState is 'closed'.",
                    "InvalidStateError",
                );
                return None;
            }
            let senders = prop_arr(scope, rtc, "senders")?;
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
                return None;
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
                return None;
            }
            let is_mst = as_obj(args.get(0)).and_then(|t| {
                let c = prop_obj(scope, global, "MediaStreamTrack")?;
                t.instance_of(scope, c).unwrap_or(false).then_some(t)
            });
            let Some(track) = is_mst else {
                throw_type_err(
                    scope,
                    "Failed to execute 'createDTMFSender' on 'RTCPeerConnection': parameter 1 is not of type 'MediaStreamTrack'.",
                );
                return None;
            };
            if closed {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'createDTMFSender' on 'RTCPeerConnection': The RTCPeerConnection's signalingState is 'closed'.",
                    "InvalidStateError",
                );
                return None;
            }
            let ks = prop_str_lossy(scope, track, "kind").unwrap_or_default();
            if ks != "audio" {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'createDTMFSender' on 'RTCPeerConnection': track.kind is not 'audio'.",
                    "SyntaxError",
                );
                return None;
            }
            let mut owned = false;
            if let Some(senders) = prop_arr(scope, rtc, "senders") {
                for i in 0..senders.length() {
                    if let Some(s) = idx_obj(scope, senders, i)
                        && get_prop(scope, s, "track")
                            .is_some_and(|tv| tv.strict_equals(track.into()))
                        {
                            owned = true;
                            break;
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
                return None;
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
});

pub(crate) fn install_rtc_peer_connection(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let (Some(et_proto), Some(oc)) = (
        prop_obj(scope, global, "EventTarget").and_then(|c| get_prop(scope, c, "prototype")),
        prop_obj(scope, global, "Object"),
    ) else {
        return;
    };
    let Some(p) = call_method(scope, oc, "create", &[et_proto]).and_then(as_obj) else {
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
        .and_then(as_obj)
            && prop_bool(scope, desc, "configurable")
        {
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

    install_rtc_pc_statics(scope, global, ctor);

    let _ = call_global(scope, global, "_markNative", &[ctor.into()]);
    set_prop(scope, global, "RTCPeerConnection", ctor.into());
}
