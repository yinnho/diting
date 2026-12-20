//! Phase D1n-3b: Native RTC satellite interfaces and `Symbol.toStringTag` branding
//! (`webrtc.js` part 3), plus top-level `install_webrtc`.

use super::audio_nodes::def_acc_on;
use super::webrtc_media::{install_webrtc_media, install_webrtc_tail, lift_slot};
use super::webrtc_pc::{install_rtc_peer_connection, promise_resolve, throw_dom_exc};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::value_families::{build_iface, build_sub_iface, seal_iface};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{
    alloc_patch_slot, make_native_fn, read_patch_slot, RawCb,
};
use v8::{Local, PropertyAttribute};

#[rustfmt::skip]
const RTC_TAG_IFACES: [&str; 13] = [
    "RTCPeerConnection", "RTCSessionDescription", "RTCIceCandidate", "RTCDataChannel",
    "RTCDtlsTransport", "RTCSctpTransport", "RTCStatsReport", "RTCEncodedAudioFrame",
    "RTCError", "RTCPeerConnectionIceEvent", "RTCPeerConnectionIceErrorEvent", "RTCTrackEvent",
    "RTCRtpTransceiver",
];

crate::webidl::core::v8_util::ext_refs!(=>
    cb_sat_illegal_ctor, cb_sat_member, cb_sdp_ice_ctor, cb_eaf_ctor, cb_eaf_acc,
    cb_rtcerr_ctor, cb_ice_ev_ctor, cb_sat_lazy_get, cb_pc_gen_cert, cb_pc_diag_log,
);

use crate::webidl::core::convert::throw_type_error as throw_type_err;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_bool, idx_i32, prop_obj, set_prop_bool, set_prop_f64,
    set_prop_str, webidl_cb,
};

webidl_cb!(fn cb_sat_illegal_ctor(scope, args) {
    let nt = args.new_target();
    let name = as_obj(nt)
        .and_then(|o| get_prop(scope, o, "name"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "?".to_string());
    throw_type_err(
        scope,
        &format!("Failed to construct '{name}': Illegal constructor"),
    );
});

webidl_cb!(fn cb_sat_member(scope, args, mut rv) {
    match args.data().int32_value(scope).unwrap_or(-1) {
        0 => rv.set(v8_str(scope, "").into()),
        1 => rv.set(v8_str(scope, "connecting").into()),
        2 => throw_type_err(scope, "Failed to execute 'send' on 'RTCDataChannel'"),
        3 => rv.set(v8_str(scope, "new").into()),
        4 => rv.set_int32(65536),
        5 => rv.set_bool(false),
        6 => rv.set_int32(0),
        7 => rv.set_null(),
        8 => rv.set(v8_str(scope, "sendrecv").into()),
        _ => {}
    }
});

webidl_cb!(fn cb_sdp_ice_ctor(scope, args) {
    let this = args.this();
    let d = as_obj(args.get(0));
    if args.data().int32_value(scope).unwrap_or(0) == 0 {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let tv = d.and_then(|o| get_prop(scope, o, "type")).unwrap_or(undef);
        let sv = d.and_then(|o| get_prop(scope, o, "sdp")).unwrap_or(undef);
        set_prop(scope, this, "type", tv);
        set_prop(scope, this, "sdp", sv);
    } else {
        let cv = d
            .and_then(|o| get_prop(scope, o, "candidate"))
            .filter(|v| v.boolean_value(scope))
            .unwrap_or_else(|| v8_str(scope, "").into());
        set_prop(scope, this, "candidate", cv);
    }
});

webidl_cb!(fn cb_eaf_ctor(scope, args) {
    if args.length() < 1 {
        throw_type_err(
            scope,
            "Failed to construct 'RTCEncodedAudioFrame': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let is_eaf = as_obj(args.get(0)).and_then(|o| {
        let ctor = prop_obj(scope, global, "RTCEncodedAudioFrame")?;
        Some((o, o.instance_of(scope, ctor).unwrap_or(false)))
    });
    let Some((init_obj, true)) = is_eaf else {
        throw_type_err(
            scope,
            "Failed to construct 'RTCEncodedAudioFrame': parameter 1 is not of type 'RTCEncodedAudioFrame'.",
        );
        return;
    };
    if let (Some(src), Some(dst)) = (
        lift_slot(scope, global, init_obj),
        lift_slot(scope, global, args.this()),
    ) {
        if let Some(ts) = get_prop(scope, src, "timestamp") {
            set_prop(scope, dst, "timestamp", ts);
        }
        if let Some(dt) = get_prop(scope, src, "data") {
            set_prop(scope, dst, "data", dt);
        }
    }
});

webidl_cb!(fn cb_eaf_acc(scope, global, args, mut rv) -> Option<()> {
    let slot = lift_slot(scope, global, args.this())?;
    match args.data().int32_value(scope).unwrap_or(-1) {
        0 => {
            let ts = get_prop(scope, slot, "timestamp")
                .filter(|v| v.boolean_value(scope))
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            rv.set(ts);
        }
        1 => {
            if let Some(d) = get_prop(scope, slot, "data").filter(|v| v.boolean_value(scope)) {
                rv.set(d);
                return None;
            }
            let ab = v8::ArrayBuffer::new(scope, 0);
            set_prop(scope, slot, "data", ab.into());
            rv.set(ab.into());
        }
        2 => {
            set_prop(scope, slot, "data", args.get(0));
        }
        _ => {}
    }
});

webidl_cb!(fn cb_rtcerr_ctor(scope, global, args, mut rv) -> Option<()> {
    let msg_s = if !args.get(1).is_undefined() {
        args.get(1).to_rust_string_lossy(scope)
    } else {
        "RTCError".to_string()
    };
    let (Some(refl), Some(de_ctor)) = (
        prop_obj(scope, global, "Reflect"),
        get_prop(scope, global, "DOMException"),
    ) else {
        return None;
    };
    let sargs = v8::Array::new(scope, 2);
    let mv = v8_str(scope, &msg_s);
    let op_err = v8_str(scope, "OperationError");
    sargs.set_index(scope, 0, mv.into());
    sargs.set_index(scope, 1, op_err.into());
    let self_obj = crate::webidl::fetch::blob_form::call_method(
        scope,
        refl,
        "construct",
        &[de_ctor, sargs.into(), args.new_target()],
    )
    .and_then(as_obj)?;
    let init = as_obj(args.get(0));
    if let Some(rs) = lift_slot(scope, global, self_obj) {
        let null_v: Local<v8::Value> = v8::null(scope).into();
        for k in [
            "errorDetail",
            "sdpLineNumber",
            "httpRequestStatusCode",
            "sctpCauseCode",
            "receivedAlert",
            "sentAlert",
        ] {
            let v = init
                .and_then(|o| get_prop(scope, o, k))
                .filter(|v| !v.is_null_or_undefined())
                .unwrap_or(null_v);
            set_prop(scope, rs, k, v);
        }
    }
    rv.set(self_obj.into());
});

webidl_cb!(fn cb_ice_ev_ctor(scope, global, args, mut rv) -> Option<()> {
    let op = args.data().int32_value(scope).unwrap_or(0);
    let def_type = match op {
        0 => "icecandidate",
        1 => "icecandidateerror",
        _ => "track",
    };
    let t_arg = args.get(0);
    let ev_type: Local<v8::Value> = if t_arg.boolean_value(scope) {
        t_arg
    } else {
        v8_str(scope, def_type).into()
    };
    let (Some(refl), Some(ev_ctor)) = (
        prop_obj(scope, global, "Reflect"),
        get_prop(scope, global, "Event"),
    ) else {
        return None;
    };
    let sargs = v8::Array::new(scope, 2);
    sargs.set_index(scope, 0, ev_type);
    sargs.set_index(scope, 1, args.get(1));
    let self_obj = crate::webidl::fetch::blob_form::call_method(
        scope,
        refl,
        "construct",
        &[ev_ctor, sargs.into(), args.new_target()],
    )
    .and_then(as_obj)?;
    let init = as_obj(args.get(1));
    let null_v: Local<v8::Value> = v8::null(scope).into();
    match op {
        0 => {
            let cand = init
                .and_then(|o| {
                    let ck = v8_str(scope, "candidate");
                    if o.has(scope, ck.into()).unwrap_or(false) {
                        get_prop(scope, o, "candidate")
                    } else {
                        None
                    }
                })
                .unwrap_or(null_v);
            set_prop(scope, self_obj, "candidate", cand);
        }
        1 => {
            let ec = init
                .and_then(|o| get_prop(scope, o, "errorCode"))
                .filter(|v| !v.is_null_or_undefined())
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            let et = init
                .and_then(|o| get_prop(scope, o, "errorText"))
                .filter(|v| !v.is_null_or_undefined())
                .unwrap_or_else(|| v8_str(scope, "").into());
            set_prop(scope, self_obj, "errorCode", ec);
            set_prop(scope, self_obj, "errorText", et);
        }
        _ => {
            for k in ["receiver", "track", "transceiver"] {
                let v = init
                    .and_then(|o| get_prop(scope, o, k))
                    .filter(|v| !v.is_null_or_undefined())
                    .unwrap_or(null_v);
                set_prop(scope, self_obj, k, v);
            }
            let st = init
                .and_then(|o| get_prop(scope, o, "streams"))
                .filter(|v| !v.is_null_or_undefined())
                .unwrap_or_else(|| v8::Array::new(scope, 0).into());
            set_prop(scope, self_obj, "streams", st);
        }
    }
    rv.set(self_obj.into());
});

fn install_rtc_satellites(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let z = v8::Integer::new(scope, 0);
    if let Some((c, p)) = build_iface(
        scope,
        global,
        "RTCSessionDescription",
        1,
        cb_sdp_ice_ctor,
        Some(z.into()),
    ) {
        seal_iface(scope, c, p);
        let _ = call_global(scope, global, "_markNative", &[c.into()]);
    }
    let one = v8::Integer::new(scope, 1);
    if let Some((c, p)) = build_iface(
        scope,
        global,
        "RTCIceCandidate",
        1,
        cb_sdp_ice_ctor,
        Some(one.into()),
    ) {
        seal_iface(scope, c, p);
        let _ = call_global(scope, global, "_markNative", &[c.into()]);
    }
    if let Some((c, p)) = build_iface(
        scope,
        global,
        "RTCDataChannel",
        0,
        cb_sat_illegal_ctor,
        None,
    ) {
        for (n, op) in [("label", 0), ("readyState", 1)] {
            let ov = v8::Integer::new(scope, op);
            let gn = format!("get {n}");
            if let Some(gf) = make_native_fn(scope, cb_sat_member, &gn, 0, Some(ov.into())) {
                def_acc_on(scope, global, p, n, gf, None);
            }
        }
        if let Some(cf) = make_native_fn(
            scope,
            crate::webidl::core::v8_util::cb_noop,
            "close",
            0,
            None,
        ) {
            set_prop(scope, p, "close", cf.into());
        }
        let ov2 = v8::Integer::new(scope, 2);
        if let Some(sf) = make_native_fn(scope, cb_sat_member, "send", 0, Some(ov2.into())) {
            set_prop(scope, p, "send", sf.into());
        }
        seal_iface(scope, c, p);
    }
    if let Some((c, p)) = build_iface(
        scope,
        global,
        "RTCDtlsTransport",
        0,
        cb_sat_illegal_ctor,
        None,
    ) {
        let ov = v8::Integer::new(scope, 3);
        if let Some(gf) = make_native_fn(scope, cb_sat_member, "get state", 0, Some(ov.into())) {
            def_acc_on(scope, global, p, "state", gf, None);
        }
        seal_iface(scope, c, p);
    }
    if let Some((c, p)) = build_iface(
        scope,
        global,
        "RTCSctpTransport",
        0,
        cb_sat_illegal_ctor,
        None,
    ) {
        for (n, op) in [("state", 1), ("maxMessageSize", 4)] {
            let ov = v8::Integer::new(scope, op);
            let gn = format!("get {n}");
            if let Some(gf) = make_native_fn(scope, cb_sat_member, &gn, 0, Some(ov.into())) {
                def_acc_on(scope, global, p, n, gf, None);
            }
        }
        seal_iface(scope, c, p);
    }
    if let Some((c, p)) = build_iface(
        scope,
        global,
        "RTCStatsReport",
        0,
        cb_sat_illegal_ctor,
        None,
    ) {
        for (n, cb, op) in [
            (
                "forEach",
                crate::webidl::core::v8_util::cb_noop as RawCb,
                -1,
            ),
            ("get", crate::webidl::core::v8_util::cb_noop as RawCb, -1),
            ("has", cb_sat_member as RawCb, 5),
        ] {
            let d = (op >= 0).then(|| v8::Integer::new(scope, op).into());
            if let Some(f) = make_native_fn(scope, cb, n, 0, d) {
                set_prop(scope, p, n, f.into());
            }
        }
        let ov6 = v8::Integer::new(scope, 6);
        if let Some(gf) = make_native_fn(scope, cb_sat_member, "get size", 0, Some(ov6.into())) {
            def_acc_on(scope, global, p, "size", gf, None);
        }
        seal_iface(scope, c, p);
    }
    if let Some((c, p)) = build_iface(scope, global, "RTCEncodedAudioFrame", 1, cb_eaf_ctor, None) {
        let ov0 = v8::Integer::new(scope, 0);
        if let Some(gf) = make_native_fn(scope, cb_eaf_acc, "get timestamp", 0, Some(ov0.into())) {
            def_acc_on(scope, global, p, "timestamp", gf, None);
        }
        let ov1 = v8::Integer::new(scope, 1);
        let ov2 = v8::Integer::new(scope, 2);
        if let (Some(gf), Some(sf)) = (
            make_native_fn(scope, cb_eaf_acc, "get data", 0, Some(ov1.into())),
            make_native_fn(scope, cb_eaf_acc, "set data", 1, Some(ov2.into())),
        ) {
            def_acc_on(scope, global, p, "data", gf, Some(sf));
        }
        seal_iface(scope, c, p);
    }
    if let Some((c, p)) = build_sub_iface(
        scope,
        global,
        "RTCError",
        1,
        "DOMException",
        cb_rtcerr_ctor,
        None,
    ) {
        seal_iface(scope, c, p);
    }
    let ev0 = v8::Integer::new(scope, 0);
    if let Some((c, p)) = build_sub_iface(
        scope,
        global,
        "RTCPeerConnectionIceEvent",
        1,
        "Event",
        cb_ice_ev_ctor,
        Some(ev0.into()),
    ) {
        seal_iface(scope, c, p);
    }
    let ev1 = v8::Integer::new(scope, 1);
    if let Some((c, p)) = build_sub_iface(
        scope,
        global,
        "RTCPeerConnectionIceErrorEvent",
        2,
        "Event",
        cb_ice_ev_ctor,
        Some(ev1.into()),
    ) {
        for (n, op) in [("address", 7), ("port", 7), ("url", 0)] {
            let ov = v8::Integer::new(scope, op);
            let gn = format!("get {n}");
            if let Some(gf) = make_native_fn(scope, cb_sat_member, &gn, 0, Some(ov.into())) {
                def_acc_on(scope, global, p, n, gf, None);
            }
        }
        seal_iface(scope, c, p);
    }
    let ev2 = v8::Integer::new(scope, 2);
    if let Some((c, p)) = build_sub_iface(
        scope,
        global,
        "RTCTrackEvent",
        2,
        "Event",
        cb_ice_ev_ctor,
        Some(ev2.into()),
    ) {
        seal_iface(scope, c, p);
    }
    if let Some((c, p)) = build_iface(
        scope,
        global,
        "RTCRtpTransceiver",
        0,
        cb_sat_illegal_ctor,
        None,
    ) {
        for (n, op) in [("mid", 7), ("direction", 8)] {
            let ov = v8::Integer::new(scope, op);
            let gn = format!("get {n}");
            if let Some(gf) = make_native_fn(scope, cb_sat_member, &gn, 0, Some(ov.into())) {
                def_acc_on(scope, global, p, n, gf, None);
            }
        }
        if let Some(sf) = make_native_fn(
            scope,
            crate::webidl::core::v8_util::cb_noop,
            "stop",
            0,
            None,
        ) {
            set_prop(scope, p, "stop", sf.into());
        }
        seal_iface(scope, c, p);
    }
    if let Some(pc) = get_prop(scope, global, "RTCPeerConnection") {
        set_prop(scope, global, "webkitRTCPeerConnection", pc);
    }

    let tag_sym = v8::Symbol::get_to_string_tag(scope);
    for name in RTC_TAG_IFACES {
        if let Some(p) = prop_obj(scope, global, name)
            .and_then(|c| get_prop(scope, c, "prototype"))
            .and_then(as_obj)
        {
            if !p.has_own_property(scope, tag_sym.into()).unwrap_or(false) {
                let nv = v8_str(scope, name);
                let _ = p.define_own_property(
                    scope,
                    tag_sym.into(),
                    nv.into(),
                    PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                );
            }
        }
    }
}

webidl_cb!(pub(crate) fn cb_sat_lazy_get(scope, global, args, mut rv) {
    let slot = lift_slot(scope, global, args.this());
    match args.data().int32_value(scope).unwrap_or(-1) {
        0 => {
            if let Some(t) = slot
                .and_then(|s| get_prop(scope, s, "__t"))
                .filter(|v| !v.is_undefined())
            {
                let out: Local<v8::Value> = if t.boolean_value(scope) {
                    t
                } else {
                    v8::null(scope).into()
                };
                rv.set(out);
            }
        }
        1 => rv.set_null(),
        2 => rv.set(v8_str(scope, "").into()),
        3 => {
            let v = slot
                .and_then(|s| get_prop(scope, s, "__expires"))
                .filter(|v| !v.is_null_or_undefined())
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            rv.set(v);
        }
        _ => {}
    }
});

pub(crate) fn ensure_rtc_sats_filled(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let flag_k = v8_str(scope, "__diting_rtcSatsFilled");
    if global
        .get(scope, flag_k.into())
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let t = v8::Boolean::new(scope, true);
    let _ =
        global.define_own_property(scope, flag_k.into(), t.into(), PropertyAttribute::DONT_ENUM);

    let force = |sc: &mut v8::PinScope<'_, '_>, iface: &str, name: &str, op: i32| {
        if let Some(p) = prop_obj(sc, global, iface)
            .and_then(|c| get_prop(sc, c, "prototype"))
            .and_then(as_obj)
        {
            let k = v8_str(sc, name);
            {
                v8::tc_scope!(let tc, sc);
                p.delete(tc, k.into());
            }
            let ov = v8::Integer::new(sc, op);
            if let Some(gf) = make_native_fn(sc, cb_sat_lazy_get, name, 0, Some(ov.into())) {
                let _ = call_global(sc, global, "_markNative", &[gf.into()]);
                def_acc_on(sc, global, p, name, gf, None);
            }
        }
    };
    force(scope, "RTCRtpSender", "track", 0);
    force(scope, "RTCRtpSender", "transport", 1);
    force(scope, "RTCRtpReceiver", "track", 0);
    force(scope, "RTCDTMFSender", "canInsertLetter", 1);
    force(scope, "RTCDTMFSender", "duration", 1);
    force(scope, "RTCDTMFSender", "interToneGap", 1);
    force(scope, "RTCDTMFSender", "toneBuffer", 2);
    force(scope, "RTCCertificate", "expires", 3);
}

pub(crate) fn mint_proto_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    iface: &str,
) -> Option<Local<'s, v8::Object>> {
    ensure_rtc_sats_filled(scope, global);
    let p = prop_obj(scope, global, iface).and_then(|c| get_prop(scope, c, "prototype"))?;
    let oc = prop_obj(scope, global, "Object")?;
    call_method(scope, oc, "create", &[p]).and_then(as_obj)
}

pub(crate) fn mint_track<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    kind: &str,
) -> Option<Local<'s, v8::Object>> {
    let t = mint_proto_obj(scope, global, "MediaStreamTrack")?;
    if let Some(s) = lift_slot(scope, global, t) {
        set_prop_str(scope, s, "__kind", kind);
    }
    Some(t)
}

pub(crate) fn mint_sender_or_recv<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    iface: &str,
    track: Option<Local<'_, v8::Object>>,
) -> Option<Local<'s, v8::Object>> {
    let o = mint_proto_obj(scope, global, iface)?;
    if let Some(s) = lift_slot(scope, global, o) {
        let tv: Local<v8::Value> = track
            .map(Into::into)
            .unwrap_or_else(|| v8::null(scope).into());
        set_prop(scope, s, "__t", tv);
    }
    Some(o)
}

pub(crate) fn mint_transceiver<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    sender: Local<'_, v8::Object>,
    receiver: Local<'_, v8::Object>,
    kind: &str,
) -> Option<Local<'s, v8::Object>> {
    let t = mint_proto_obj(scope, global, "RTCRtpTransceiver")?;
    if let Some(s) = lift_slot(scope, global, t) {
        set_prop(scope, s, "__sender", sender.into());
        set_prop(scope, s, "__receiver", receiver.into());
        set_prop_bool(scope, s, "__stopped", false);
        let xk = if kind == "audio" { "audio" } else { "video" };
        set_prop_str(scope, s, "__xkind", xk);
    }
    Some(t)
}

webidl_cb!(fn cb_pc_gen_cert(scope, global, _, mut rv) {
    if let Some(c) = mint_proto_obj(scope, global, "RTCCertificate") {
        let now = prop_obj(scope, global, "Date")
            .and_then(|d| call_method(scope, d, "now", &[]))
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let exp = (now / 1000.0).floor() + 2592000.0;
        if let Some(cs) = lift_slot(scope, global, c) {
            set_prop_f64(scope, cs, "__expires", exp);
        }
        rv_opt(&mut rv, promise_resolve(scope, global, c.into()));
    }
});

webidl_cb!(fn cb_pc_diag_log(scope, args, mut rv) -> Option<()> {
    let pair = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let box_arr = idx_arr(scope, pair, 0)?;
    let op = idx_i32(scope, pair, 1).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let active = idx_bool(scope, box_arr, 0);
    match op {
        0 | 2 => {
            let mname = if op == 0 {
                "cancelDiagnosticLogging"
            } else {
                "stopDiagnosticLogging"
            };
            if !active {
                throw_dom_exc(
                    scope,
                    global,
                    &format!("Failed to execute '{mname}' on 'RTCPeerConnection': No active diagnostic logging session."),
                    "InvalidStateError",
                );
                return None;
            }
            let null_v: Local<v8::Value> = v8::null(scope).into();
            box_arr.set_index(scope, 0, null_v);
        }
        1 => {
            if args.length() > 0 {
                let opt = args.get(0);
                if !opt.is_null_or_undefined() && !opt.is_object() {
                    throw_type_err(
                        scope,
                        "Failed to execute 'startDiagnosticLogging' on 'RTCPeerConnection': The provided value is not of type 'RTCDiagnosticLoggingOptions'.",
                    );
                    return None;
                }
            }
            if active {
                throw_dom_exc(
                    scope,
                    global,
                    "Failed to execute 'startDiagnosticLogging' on 'RTCPeerConnection': A diagnostic logging session is already active.",
                    "InvalidStateError",
                );
                return None;
            }
            let uuid = prop_obj(scope, global, "crypto")
                .and_then(|c| call_method(scope, c, "randomUUID", &[]))
                .unwrap_or_else(|| v8_str(scope, "00000000-0000-4000-8000-000000000000").into());
            box_arr.set_index(scope, 0, uuid);
            rv.set(uuid);
        }
        _ => {}
    }
});

pub(crate) fn install_rtc_pc_statics(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctor: Local<'_, v8::Function>,
) {
    if let Some(gc) = make_native_fn(scope, cb_pc_gen_cert, "generateCertificate", 1, None) {
        let _ = call_global(scope, global, "_markNative", &[gc.into()]);
        let k = v8_str(scope, "generateCertificate");
        let _ = ctor.define_own_property(scope, k.into(), gc.into(), PropertyAttribute::NONE);
    }
    let log_box = v8::Array::new(scope, 1);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    log_box.set_index(scope, 0, null_v);
    for (name, op) in [
        ("cancelDiagnosticLogging", 0),
        ("startDiagnosticLogging", 1),
        ("stopDiagnosticLogging", 2),
    ] {
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, log_box.into());
        let ov = v8::Integer::new(scope, op);
        pair.set_index(scope, 1, ov.into());
        let slot = alloc_patch_slot(scope, global, pair.into());
        if let Some(f) = make_native_fn(scope, cb_pc_diag_log, name, 0, Some(slot)) {
            let _ = call_global(scope, global, "_markNative", &[f.into()]);
            let k = v8_str(scope, name);
            let _ = ctor.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        }
    }
}

pub fn install_webrtc(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    install_webrtc_media(scope, global);
    install_rtc_peer_connection(scope, global);
    install_rtc_satellites(scope, global);
    install_webrtc_tail(scope, global);
}
