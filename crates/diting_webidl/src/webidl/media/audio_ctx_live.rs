//! Native WebIDL `AudioContext`, `OfflineAudioContext`, and Web Audio context installer.
//! Split partner of `audio_ctx_d1n.rs`.

use super::audio_ctx::{
    cb_bac_acc, cb_bac_ctor, cb_bac_method, cb_ctx_statechange_mt, ctx_set_state, fp_num,
    init_base_audio_ctx,
};
use super::audio_nodes::{
    cb_ab_acc, cb_ab_ctor, cb_ab_method, cb_an_connect, close_ctx_dsp, ctx_bag, ctx_dsp_engine,
    def_acc_on, def_non_enum, init_live_audio_context_dsp, make_audio_node,
};
use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::core::v8_helpers::{priv_set_fn, rv_opt};
use crate::webidl::core::v8_util::{
    as_obj, priv_get_obj, prop_bool, prop_fn, prop_obj, prop_str_lossy, prop_u32, set_prop_bool,
    set_prop_i32, webidl_cb,
};
use crate::webidl::core::value_families::{
    build_iface, build_sub_iface, call_method, object_create, reflect_construct, seal_iface,
};
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use v8::{Local, PropertyAttribute};

webidl_cb!(pub(crate) fn cb_ac_ctor(scope, global, args, mut rv) -> Option<()> {
    let self_v = reflect_construct(scope, global, "EventTarget", &[], args.new_target())?;
    let this = as_obj(self_v)?;
    init_base_audio_ctx(scope, global, this);
    let mut sample_rate = 48_000.0_f64;
    if let Some(b) = ctx_bag(scope, this.into()) {
        if let Some(opt) = as_obj(args.get(0))
            && let Some(sr) = get_prop(scope, opt, "sampleRate")
            && sr.boolean_value(scope)
            && let Some(sr_num) = sr.number_value(scope)
            && sr_num.is_finite()
            && (3_000.0..=768_000.0).contains(&sr_num)
        {
            sample_rate = sr_num;
        }
        let srv = v8::Number::new(scope, sample_rate);
        set_prop(scope, b, "sampleRate", srv.into());
        let bl_k = v8_str(scope, "audioBaseLatency");
        let bl = call_global(scope, global, "_fp", &[bl_k.into()])
            .unwrap_or_else(|| v8::Number::new(scope, 0.005).into());
        let z = v8::Integer::new(scope, 0);
        let nl = v8::null(scope);
        set_prop(scope, b, "baseLatency", bl);
        set_prop(scope, b, "outputLatency", z.into());
        set_prop(scope, b, "onerror", nl.into());
    }
    init_live_audio_context_dsp(scope, global, this);
    rv.set(this.into());
});

// AudioContext accessors & methods: op
// 0=baseLatency, 1=outputLatency, 2=get onerror, 3=set onerror,
// 4=close, 5=createMediaElementSource, 6=createMediaStreamDestination,
// 7=createMediaStreamSource, 8=getOutputTimestamp, 9=resume, 10=suspend
webidl_cb!(pub(crate) fn cb_ac_acc_method(scope, global, args, mut rv) {
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);

    match op {
        0 => {
            if let Some(b) = ctx_bag(scope, this.into()) {
                rv_opt(&mut rv, get_prop(scope, b, "baseLatency"));
            }
        }
        1 => {
            if let Some(b) = ctx_bag(scope, this.into()) {
                rv_opt(&mut rv, get_prop(scope, b, "outputLatency"));
            }
        }
        2 => {
            if let Some(b) = ctx_bag(scope, this.into()) {
                rv_opt(&mut rv, get_prop(scope, b, "onerror"));
            }
        }
        3 => {
            if let Some(b) = ctx_bag(scope, this.into()) {
                set_prop(scope, b, "onerror", args.get(0));
            }
        }
        4 | 9 | 10 => {
            let cur_closed = ctx_bag(scope, this.into())
                .and_then(|b| prop_str_lossy(scope, b, "state"))
                .is_some_and(|s| s == "closed");
            match op {
                4 => {
                    ctx_set_state(scope, global, this, "closed");
                    close_ctx_dsp(scope, this.into());
                    crate::webidl::worker::worklet::dispose_audio_worklet_for_ctx(scope, this);
                }
                9 => {
                    if !cur_closed {
                        ctx_set_state(scope, global, this, "running");
                        if let Some(eng) = ctx_dsp_engine(scope, this.into()) {
                            eng.resume();
                        }
                    }
                }
                _ => {
                    if !cur_closed {
                        ctx_set_state(scope, global, this, "suspended");
                        if let Some(eng) = ctx_dsp_engine(scope, this.into()) {
                            eng.suspend();
                        }
                    }
                }
            }
            if let Some(pc) = prop_obj(scope, global, "Promise") {
                rv_opt(&mut rv, call_method(scope, pc, "resolve", &[]));
            }
        }
        5 => {
            if !crate::webidl::finalize::finalize_ladders::check_min_args(
                scope,
                args.length(),
                1,
                "AudioContext",
                "createMediaElementSource",
            ) {
                return;
            }
            let el = if args.get(0).boolean_value(scope) {
                args.get(0)
            } else {
                v8::null(scope).into()
            };
            if let Some(n) = make_audio_node(
                scope,
                global,
                this.into(),
                Some("MediaElementAudioSourceNode"),
                &[("mediaElement", el)],
            ) {
                rv.set(n.into());
            }
        }
        6 => {
            if let (Some(mst_proto), Some(ms_ctor)) = (
                prop_obj(scope, global, "MediaStreamTrack")
                    .and_then(|c| get_prop(scope, c, "prototype"))
                    .and_then(as_obj),
                prop_fn(scope, global, "MediaStream"),
            )
                && let (Some(track), Some(stream)) = (
                    object_create(scope, mst_proto),
                    ms_ctor.new_instance(scope, &[]),
                ) {
                    let audio_s = v8_str(scope, "audio");
                    def_non_enum(scope, track, "__kind", audio_s.into());
                    let _ = call_method(scope, stream, "addTrack", &[track.into()]);
                    if let Some(n) = make_audio_node(
                        scope,
                        global,
                        this.into(),
                        Some("MediaStreamAudioDestinationNode"),
                        &[("stream", stream.into())],
                    ) {
                        rv.set(n.into());
                    }
                }
        }
        7 => {
            if !crate::webidl::finalize::finalize_ladders::check_min_args(
                scope,
                args.length(),
                1,
                "AudioContext",
                "createMediaStreamSource",
            ) {
                return;
            }
            let s = if args.get(0).boolean_value(scope) {
                args.get(0)
            } else {
                v8::null(scope).into()
            };
            if let Some(n) = make_audio_node(
                scope,
                global,
                this.into(),
                Some("MediaStreamAudioSourceNode"),
                &[("mediaStream", s)],
            ) {
                rv.set(n.into());
            }
        }
        8 => {
            let o = v8::Object::new(scope);
            let ct = get_prop(scope, this, "currentTime")
                .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            let z = v8::Integer::new(scope, 0);
            set_prop(scope, o, "contextTime", ct);
            set_prop(scope, o, "performanceTime", z.into());
            rv.set(o.into());
        }
        _ => {}
    }
});

// OfflineAudioContext ctor + methods: op
// 0=ctor, 1=get oncomplete, 2=set oncomplete, 3=get length, 4=resume, 5=startRendering, 6=suspend
webidl_cb!(pub(crate) fn cb_oac_ctor_method(scope, global, args, mut rv) -> Option<()> {
    let op = args.data().int32_value(scope).unwrap_or(-1);

    match op {
        0 => {
            let self_v = reflect_construct(scope, global, "EventTarget", &[], args.new_target())?;
            let this = as_obj(self_v)?;
            init_base_audio_ctx(scope, global, this);
            let pre = "Failed to construct 'OfflineAudioContext': ";
            if args.length() == 0 {
                throw_type_error(
                    scope,
                    &format!("{pre}1 argument required, but only 0 present."),
                );
                return None;
            }
            if args.length() == 2 {
                throw_type_error(scope, &format!("{pre}Overload resolution failed."));
                return None;
            }
            let p_obj = priv_get_obj(scope, global, b"diting#g:P")?;
            let oac_ctor = get_prop(scope, global, "OfflineAudioContext")
                .unwrap_or_else(|| v8::undefined(scope).into());
            let (ch_v, len_v, rate_v) = if args.length() == 1 {
                let dpre = v8_str(scope, "Failed to construct 'OfflineAudioContext'");
                let tname = v8_str(scope, "OfflineAudioContextOptions");
                let spec = v8::Array::new(scope, 3);
                // ['length', 'double', { req: true }]
                let r0 = v8::Array::new(scope, 3);
                let s_len = v8_str(scope, "length");
                let s_dbl = v8_str(scope, "double");
                let o0 = v8::Object::new(scope);
                set_prop_bool(scope, o0, "req", true);
                r0.set_index(scope, 0, s_len.into());
                r0.set_index(scope, 1, s_dbl.into());
                r0.set_index(scope, 2, o0.into());
                spec.set_index(scope, 0, r0.into());
                // ['numberOfChannels', 'unsigned long', { def: 1 }]
                let r1 = v8::Array::new(scope, 3);
                let s_nc = v8_str(scope, "numberOfChannels");
                let s_ul = v8_str(scope, "unsigned long");
                let o1 = v8::Object::new(scope);
                set_prop_i32(scope, o1, "def", 1);
                r1.set_index(scope, 0, s_nc.into());
                r1.set_index(scope, 1, s_ul.into());
                r1.set_index(scope, 2, o1.into());
                spec.set_index(scope, 1, r1.into());
                // ['sampleRate', 'double', { req: true }]
                let r2 = v8::Array::new(scope, 3);
                let s_sr = v8_str(scope, "sampleRate");
                let o2 = v8::Object::new(scope);
                set_prop_bool(scope, o2, "req", true);
                r2.set_index(scope, 0, s_sr.into());
                r2.set_index(scope, 1, s_dbl.into());
                r2.set_index(scope, 2, o2.into());
                spec.set_index(scope, 2, r2.into());
                let d = call_method(
                    scope,
                    p_obj,
                    "dict",
                    &[
                        dpre.into(),
                        args.get(0),
                        tname.into(),
                        spec.into(),
                        oac_ctor,
                    ],
                )
                .and_then(as_obj)?;
                (
                    get_prop(scope, d, "numberOfChannels")
                        .unwrap_or_else(|| v8::Integer::new(scope, 1).into()),
                    get_prop(scope, d, "length").unwrap_or_else(|| v8::undefined(scope).into()),
                    get_prop(scope, d, "sampleRate").unwrap_or_else(|| v8::undefined(scope).into()),
                )
            } else {
                (args.get(0), args.get(1), args.get(2))
            };
            let conv = prop_obj(scope, p_obj, "conv")?;
            let dpre = v8_str(scope, "Failed to construct 'OfflineAudioContext'");
            let cn = call_method(scope, conv, "double", &[ch_v, dpre.into(), oac_ctor])
                .and_then(|v| v.number_value(scope))?;
            let ln = call_method(scope, conv, "double", &[len_v, dpre.into(), oac_ctor])
                .and_then(|v| v.number_value(scope))?;
            let rn = call_method(scope, conv, "double", &[rate_v, dpre.into(), oac_ctor])
                .and_then(|v| v.number_value(scope))?;
            if !(1.0..=32.0).contains(&cn) {
                throw_dom_exception(
                    scope,
                    &format!(
                        "{pre}The number of channels provided ({cn}) is outside the range [1, 32]."
                    ),
                    "NotSupportedError",
                );
                return None;
            }
            if ln < 1.0 {
                throw_dom_exception(
                    scope,
                    &format!("{pre}The number of frames provided ({ln}) is less than the minimum bound (1)."),
                    "NotSupportedError",
                );
                return None;
            }
            if !(3000.0..=768000.0).contains(&rn) {
                throw_dom_exception(
                    scope,
                    &format!(
                        "{pre}The sampleRate provided ({rn}) is outside the range [3000, 768000]."
                    ),
                    "NotSupportedError",
                );
                return None;
            }
            if let Some(b) = ctx_bag(scope, this.into()) {
                let cnv = v8::Number::new(scope, cn);
                let lnv = v8::Number::new(scope, ln);
                let rnv = v8::Number::new(scope, rn);
                let nl = v8::null(scope);
                set_prop(scope, b, "numberOfChannels", cnv.into());
                set_prop(scope, b, "length", lnv.into());
                set_prop(scope, b, "sampleRate", rnv.into());
                set_prop(scope, b, "oncomplete", nl.into());
            }
            rv.set(this.into());
        }
        1 => {
            if let Some(b) = ctx_bag(scope, args.this().into()) {
                rv_opt(&mut rv, get_prop(scope, b, "oncomplete"));
            }
        }
        2 => {
            if let Some(b) = ctx_bag(scope, args.this().into()) {
                set_prop(scope, b, "oncomplete", args.get(0));
            }
        }
        3 => {
            if let Some(b) = ctx_bag(scope, args.this().into()) {
                rv_opt(&mut rv, get_prop(scope, b, "length"));
            }
        }
        4 => {
            ctx_set_state(scope, global, args.this(), "running");
            if let Some(pc) = prop_obj(scope, global, "Promise") {
                rv_opt(&mut rv, call_method(scope, pc, "resolve", &[]));
            }
        }
        5 => {
            // startRendering()
            let this = args.this();
            let b = ctx_bag(scope, this.into())?;
            let nc = get_prop(scope, b, "numberOfChannels")
                .unwrap_or_else(|| v8::Integer::new(scope, 1).into());
            let blen =
                get_prop(scope, b, "length").unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            let bsr = get_prop(scope, b, "sampleRate")
                .unwrap_or_else(|| v8::Number::new(scope, 44100.0).into());
            let buf_v = call_method(scope, this, "createBuffer", &[nc, blen, bsr])?;
            let has_graph = prop_bool(scope, b, "__graph") || prop_bool(scope, b, "__toDest");
            if has_graph
                && let Some(buf) = as_obj(buf_v) {
                    v8::tc_scope!(let tc, scope);
                    let z = v8::Integer::new(tc, 0);
                    if let Some(ch0) =
                        call_method(tc, buf, "getChannelData", &[z.into()]).and_then(as_obj)
                    {
                        let ch_len = prop_u32(tc, ch0, "length").unwrap_or(0);
                        let sr = bsr
                            .number_value(tc)
                            .filter(|&x| !x.is_nan() && x != 0.0)
                            .unwrap_or(44100.0);
                        let thr = fp_num(tc, global, "compThreshold", -24.0);
                        let ratio = fp_num(tc, global, "compRatio", 12.0).max(1.0);
                        let mut rands = [0.0_f64; 256];
                        for (j, slot) in rands.iter_mut().enumerate() {
                            let seed = v8::Integer::new(tc, 800 + j as i32);
                            *slot = call_global(tc, global, "_fpRand", &[seed.into()])
                                .and_then(|v| v.number_value(tc))
                                .unwrap_or(0.0);
                        }
                        let sample_at = |i: u32| -> f64 {
                            let t = (i as f64) / sr;
                            let mut s = 2.0 * (2.0 * ((t * 10000.0) % 1.0) - 1.0).abs() - 1.0;
                            s *= 0.25 + 0.15 * rands[(i & 255) as usize];
                            let a = s.abs();
                            let db = if a > 1e-8 {
                                20.0 * a.ln() / std::f64::consts::LN_10
                            } else {
                                -100.0
                            };
                            if db > thr {
                                let over = db - thr;
                                let out_db = thr + over / ratio;
                                let out_a = 10.0_f64.powf(out_db / 20.0);
                                let sign = if s > 0.0 {
                                    1.0
                                } else if s < 0.0 {
                                    -1.0
                                } else {
                                    0.0
                                };
                                s = sign * out_a;
                            }
                            s
                        };
                        const MAX_RENDER_SAMPLES: u32 = 16 * 1024 * 1024;
                        let render_len = ch_len.min(MAX_RENDER_SAMPLES);
                        if let Ok(f32_arr) = Local::<v8::Float32Array>::try_from(ch0) {
                            if let Some(ab) = f32_arr.buffer(tc) {
                                let store = ab.get_backing_store();
                                let base = f32_arr.byte_offset();
                                let max_samples =
                                    (f32_arr.byte_length() / 4).min(render_len as usize);
                                for i in 0..max_samples {
                                    if (i & 0xfff) == 0 && !tc.can_continue() {
                                        break;
                                    }
                                    let bytes = (sample_at(i as u32) as f32).to_ne_bytes();
                                    let off = base + i * 4;
                                    if off + 3 < store.len() {
                                        store[off].set(bytes[0]);
                                        store[off + 1].set(bytes[1]);
                                        store[off + 2].set(bytes[2]);
                                        store[off + 3].set(bytes[3]);
                                    }
                                }
                            }
                        } else {
                            for i in 0..render_len {
                                if (i & 0x3ff) == 0 && !tc.can_continue() {
                                    break;
                                }
                                let sv = v8::Number::new(tc, sample_at(i));
                                ch0.set_index(tc, i, sv.into());
                            }
                        }
                        let num_ch = prop_u32(tc, buf, "numberOfChannels").unwrap_or(1);
                        for c in 1..num_ch {
                            let cv = v8::Integer::new_from_unsigned(tc, c);
                            if let Some(chc) = call_method(tc, buf, "getChannelData", &[cv.into()])
                                .and_then(as_obj)
                            {
                                let _ = call_method(tc, chc, "set", &[ch0.into()]);
                            }
                        }
                    }
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                    }
                }
            let len_frames = blen.uint32_value(scope).unwrap_or(128);
            let sr_val = bsr.number_value(scope).unwrap_or(44100.0);
            let num_quanta = len_frames.div_ceil(128).max(1);
            crate::webidl::worker::worklet::run_audio_worklet_processors(
                scope, this, num_quanta, sr_val,
            );
            let mcfg = v8::Array::new(scope, 3);
            let k1 = v8::Integer::new(scope, 1);
            mcfg.set_index(scope, 0, k1.into());
            mcfg.set_index(scope, 1, this.into());
            mcfg.set_index(scope, 2, buf_v);
            if let Some(cb) = make_native_fn(scope, cb_ctx_statechange_mt, "", 0, Some(mcfg.into()))
                && let Some(pc) = prop_obj(scope, global, "Promise")
                    && let Some(p) = call_method(scope, pc, "resolve", &[]).and_then(as_obj) {
                        rv_opt(&mut rv, call_method(scope, p, "then", &[cb.into()]));
                    }
        }
        6 => {
            // suspend(time)
            if args.get(0).is_undefined() {
                throw_type_error(
                    scope,
                    "Failed to execute 'suspend' on 'OfflineAudioContext': 1 argument required, but only 0 present.",
                );
                return None;
            }
            let t = args.get(0).number_value(scope).unwrap_or(f64::NAN);
            if !t.is_finite() {
                throw_type_error(
                    scope,
                    "Failed to execute 'suspend' on 'OfflineAudioContext': The provided double value is non-finite.",
                );
                return None;
            }
            if let Some(pc) = prop_obj(scope, global, "Promise") {
                rv_opt(&mut rv, call_method(scope, pc, "resolve", &[]));
            }
        }
        _ => {}
    }
});

pub(crate) fn install_audio_contexts(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    priv_set_fn(
        scope,
        global,
        b"diting#g:anConnect",
        "connect",
        1,
        cb_an_connect,
    );

    // AudioBuffer
    if let Some((ctor, proto)) = build_iface(scope, global, "AudioBuffer", 1, cb_ab_ctor, None) {
        for (name, op) in [
            ("length", 0),
            ("duration", 1),
            ("sampleRate", 2),
            ("numberOfChannels", 3),
        ] {
            let os: Local<v8::Value> = v8::Integer::new(scope, op).into();
            let gn = format!("get {name}");
            if let Some(gf) = make_native_fn(scope, cb_ab_acc, &gn, 0, Some(os)) {
                def_acc_on(scope, global, proto, name, gf, None);
            }
        }
        for (name, len, op) in [
            ("copyFromChannel", 2, 0),
            ("copyToChannel", 2, 1),
            ("getChannelData", 1, 2),
        ] {
            let os: Local<v8::Value> = v8::Integer::new(scope, op).into();
            if let Some(f) = make_native_fn(scope, cb_ab_method, name, len, Some(os)) {
                let k = v8_str(scope, name);
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            }
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNative", &[ctor.into()]);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    // BaseAudioContext extends EventTarget
    if let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "BaseAudioContext",
        0,
        "EventTarget",
        cb_bac_ctor,
        None,
    ) {
        for (name, gop, sop) in [
            ("destination", 0, None),
            ("sampleRate", 1, None),
            ("currentTime", 2, None),
            ("listener", 3, None),
            ("state", 4, None),
            ("onstatechange", 5, Some(6)),
        ] {
            let gos: Local<v8::Value> = v8::Integer::new(scope, gop).into();
            let gn = format!("get {name}");
            if let Some(gf) = make_native_fn(scope, cb_bac_acc, &gn, 0, Some(gos)) {
                let sf = sop.and_then(|so| {
                    let sos: Local<v8::Value> = v8::Integer::new(scope, so).into();
                    let sn = format!("set {name}");
                    make_native_fn(scope, cb_bac_acc, &sn, 1, Some(sos))
                });
                def_acc_on(scope, global, proto, name, gf, sf);
            }
        }
        let methods: [(&str, i32, i32); 19] = [
            ("createAnalyser", 0, 0),
            ("createBiquadFilter", 0, 1),
            ("createBuffer", 3, 2),
            ("createBufferSource", 0, 3),
            ("createChannelMerger", 0, 4),
            ("createChannelSplitter", 0, 5),
            ("createConstantSource", 0, 6),
            ("createConvolver", 0, 7),
            ("createDelay", 0, 8),
            ("createDynamicsCompressor", 0, 9),
            ("createGain", 0, 10),
            ("createIIRFilter", 2, 11),
            ("createOscillator", 0, 12),
            ("createPanner", 0, 13),
            ("createPeriodicWave", 2, 14),
            ("createScriptProcessor", 0, 15),
            ("createStereoPanner", 0, 16),
            ("createWaveShaper", 0, 17),
            ("decodeAudioData", 1, 18),
        ];
        for (name, len, op) in methods {
            let os: Local<v8::Value> = v8::Integer::new(scope, op).into();
            if let Some(f) = make_native_fn(scope, cb_bac_method, name, len, Some(os)) {
                let k = v8_str(scope, name);
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            }
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNative", &[ctor.into()]);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    // AudioContext extends BaseAudioContext
    if let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "AudioContext",
        0,
        "BaseAudioContext",
        cb_ac_ctor,
        None,
    ) {
        for (name, gop, sop) in [
            ("baseLatency", 0, None),
            ("outputLatency", 1, None),
            ("onerror", 2, Some(3)),
        ] {
            let gos: Local<v8::Value> = v8::Integer::new(scope, gop).into();
            let gn = format!("get {name}");
            if let Some(gf) = make_native_fn(scope, cb_ac_acc_method, &gn, 0, Some(gos)) {
                let sf = sop.and_then(|so| {
                    let sos: Local<v8::Value> = v8::Integer::new(scope, so).into();
                    let sn = format!("set {name}");
                    make_native_fn(scope, cb_ac_acc_method, &sn, 1, Some(sos))
                });
                def_acc_on(scope, global, proto, name, gf, sf);
            }
        }
        for (name, len, op) in [
            ("close", 0, 4),
            ("createMediaElementSource", 1, 5),
            ("createMediaStreamDestination", 0, 6),
            ("createMediaStreamSource", 1, 7),
            ("getOutputTimestamp", 0, 8),
            ("resume", 0, 9),
            ("suspend", 0, 10),
        ] {
            let os: Local<v8::Value> = v8::Integer::new(scope, op).into();
            if let Some(f) = make_native_fn(scope, cb_ac_acc_method, name, len, Some(os)) {
                let k = v8_str(scope, name);
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            }
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNative", &[ctor.into()]);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    // OfflineAudioContext extends BaseAudioContext
    let oac_ctor_op: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    if let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "OfflineAudioContext",
        1,
        "BaseAudioContext",
        cb_oac_ctor_method,
        Some(oac_ctor_op),
    ) {
        let g1: Local<v8::Value> = v8::Integer::new(scope, 1).into();
        let s2: Local<v8::Value> = v8::Integer::new(scope, 2).into();
        if let (Some(gf), Some(sf)) = (
            make_native_fn(scope, cb_oac_ctor_method, "get oncomplete", 0, Some(g1)),
            make_native_fn(scope, cb_oac_ctor_method, "set oncomplete", 1, Some(s2)),
        ) {
            def_acc_on(scope, global, proto, "oncomplete", gf, Some(sf));
        }
        let g3: Local<v8::Value> = v8::Integer::new(scope, 3).into();
        if let Some(gf) = make_native_fn(scope, cb_oac_ctor_method, "get length", 0, Some(g3)) {
            def_acc_on(scope, global, proto, "length", gf, None);
        }
        for (name, len, op) in [
            ("resume", 0, 4),
            ("startRendering", 0, 5),
            ("suspend", 1, 6),
        ] {
            let os: Local<v8::Value> = v8::Integer::new(scope, op).into();
            if let Some(f) = make_native_fn(scope, cb_oac_ctor_method, name, len, Some(os)) {
                let k = v8_str(scope, name);
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            }
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNative", &[ctor.into()]);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }
}

// ---------------------------------------------------------------------------
// Per-realm `AudioContextRegistry` stored in `OpState` (auto-closes on drop)
// ---------------------------------------------------------------------------

use super::audio_engine::{AudioContextEngine, NodeId};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_CTX_ID: AtomicU64 = AtomicU64::new(1);

struct AudioContextRegistry {
    contexts: HashMap<u64, Arc<AudioContextEngine>>,
    weak_nodes: Vec<(u64, NodeId, v8::Weak<v8::Object>)>,
    allocs_since_sweep: u32,
}

impl AudioContextRegistry {
    fn new() -> Self {
        Self {
            contexts: HashMap::new(),
            weak_nodes: Vec::new(),
            allocs_since_sweep: 0,
        }
    }

    fn sweep_dead_nodes(&mut self) {
        let mut i = 0;
        while i < self.weak_nodes.len() {
            if self.weak_nodes[i].2.is_empty() {
                let (cid, nid, _) = self.weak_nodes.swap_remove(i);
                if let Some(eng) = self.contexts.get(&cid) {
                    eng.prune_dead_node(nid);
                }
            } else {
                i += 1;
            }
        }
    }
}

impl Drop for AudioContextRegistry {
    fn drop(&mut self) {
        self.weak_nodes.clear();
        for (_, eng) in self.contexts.drain() {
            eng.close();
        }
    }
}

thread_local! {
    static FALLBACK_AUDIO_REGISTRY: std::cell::RefCell<AudioContextRegistry> =
        std::cell::RefCell::new(AudioContextRegistry::new());
}

fn with_registry<R>(
    scope: &mut v8::PinScope<'_, '_>,
    f: impl FnOnce(&mut AudioContextRegistry) -> R,
) -> R {
    let mut f_opt = Some(f);
    if let Some(res) = crate::webidl::with_op_state_from_scope(scope, |cell| {
        let mut op = cell.borrow_mut();
        if !op.has::<AudioContextRegistry>() {
            op.put(AudioContextRegistry::new());
        }
        let reg = op.borrow_mut::<AudioContextRegistry>();
        (f_opt.take().unwrap())(reg)
    }) {
        return res;
    }
    FALLBACK_AUDIO_REGISTRY.with(|cell| {
        let mut reg = cell.borrow_mut();
        (f_opt.take().unwrap())(&mut reg)
    })
}

pub(crate) fn register_context(scope: &mut v8::PinScope<'_, '_>) -> u64 {
    let id = NEXT_CTX_ID.fetch_add(1, Ordering::Relaxed);
    let eng = AudioContextEngine::new();
    with_registry(scope, |reg| {
        reg.contexts.insert(id, eng);
    });
    id
}

pub(crate) fn lookup_context(
    scope: &mut v8::PinScope<'_, '_>,
    ctx_id: u64,
) -> Option<Arc<AudioContextEngine>> {
    with_registry(scope, |reg| reg.contexts.get(&ctx_id).cloned())
}

pub(crate) fn close_and_remove_context(scope: &mut v8::PinScope<'_, '_>, ctx_id: u64) {
    let removed = with_registry(scope, |reg| {
        reg.weak_nodes.retain(|(cid, _, _)| *cid != ctx_id);
        reg.contexts.remove(&ctx_id)
    });
    if let Some(eng) = removed {
        eng.close();
    }
}

pub(crate) fn track_node_wrapper(
    scope: &mut v8::PinScope<'_, '_>,
    ctx_id: u64,
    node_id: NodeId,
    obj: v8::Local<'_, v8::Object>,
) {
    let weak = v8::Weak::new(scope, obj);
    with_registry(scope, |reg| {
        reg.weak_nodes.push((ctx_id, node_id, weak));
        reg.allocs_since_sweep = reg.allocs_since_sweep.saturating_add(1);
        if reg.allocs_since_sweep >= 64 {
            reg.allocs_since_sweep = 0;
            reg.sweep_dead_nodes();
        }
    });
}

#[cfg(test)]
mod js_audio_e2e_tests {
    use super::*;
    use diting_runtime::audio_ring::{
        ThreadAudioHostGuard, WEB_AUDIO_BLOCK_SAMPLES, WebAudioOutputHost, WebAudioStreamSink,
    };
    use diting_runtime::vm::Vm;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    struct TestSink {
        blocks: Arc<Mutex<Vec<Vec<f32>>>>,
        closed: Arc<AtomicU64>,
    }

    impl WebAudioStreamSink for TestSink {
        fn push_block(&mut self, interleaved_f32: &[f32]) -> bool {
            self.blocks.lock().unwrap().push(interleaved_f32.to_vec());
            true
        }

        fn close(&mut self) {
            self.closed.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct TestHost {
        opened: Arc<Mutex<Vec<(u32, u16, u32)>>>,
        blocks: Arc<Mutex<Vec<Vec<f32>>>>,
        closed: Arc<AtomicU64>,
    }

    impl TestHost {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                opened: Arc::new(Mutex::new(Vec::new())),
                blocks: Arc::new(Mutex::new(Vec::new())),
                closed: Arc::new(AtomicU64::new(0)),
            })
        }
    }

    impl WebAudioOutputHost for TestHost {
        fn open(
            &self,
            sample_rate: u32,
            channels: u16,
            block_frames: u32,
        ) -> Option<Box<dyn WebAudioStreamSink>> {
            self.opened
                .lock()
                .unwrap()
                .push((sample_rate, channels, block_frames));
            Some(Box::new(TestSink {
                blocks: Arc::clone(&self.blocks),
                closed: Arc::clone(&self.closed),
            }))
        }
    }

    fn setup_audio_vm() -> Vm {
        crate::init_runtime();
        let mut vm = Vm::new();
        let _ = vm.install_ops(Vec::new());
        // Minimal JS globals expected by `install_audio_and_speech` (EventTarget, AudioNode, AudioParam)
        vm.eval_string(
            r#"
            globalThis._markNative = function() {};
            globalThis._markNativeProto = function() {};
            globalThis._fp = function(k) { return k === 'audioBaseLatency' ? 0.005 : 48000; };
            globalThis.Event = class Event { constructor(t) { this.type = t; } };
            globalThis.EventTarget = class EventTarget {
                dispatchEvent() { return true; }
            };
            globalThis.AudioNode = class AudioNode extends EventTarget {};
            globalThis.AudioParam = class AudioParam {};
            globalThis.AudioListener = class AudioListener {};
            globalThis.AudioDestinationNode = class AudioDestinationNode extends AudioNode {};
            globalThis.AudioScheduledSourceNode = class AudioScheduledSourceNode extends AudioNode {};
            globalThis.OscillatorNode = class OscillatorNode extends AudioScheduledSourceNode {};
            globalThis.AudioBufferSourceNode = class AudioBufferSourceNode extends AudioScheduledSourceNode {};
            globalThis.ConstantSourceNode = class ConstantSourceNode extends AudioScheduledSourceNode {};
            globalThis.GainNode = class GainNode extends AudioNode {};
            globalThis.DynamicsCompressorNode = class DynamicsCompressorNode extends AudioNode {};
            globalThis.AnalyserNode = class AnalyserNode extends AudioNode {};
            "ok"
            "#,
        )
        .expect("bootstrap audio shims");
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            super::super::audio_speech::install_audio_and_speech(scope, global);
            // Wire `AudioNode.prototype.connect` like `tail_dom_canvas` does.
            if let Some(anp) = prop_obj(scope, global, "AudioNode")
                .and_then(|c| get_prop(scope, c, "prototype"))
                .and_then(as_obj)
                && let Some(cf) = make_native_fn(scope, cb_an_connect, "connect", 1, None)
            {
                let k = v8_str(scope, "connect");
                let _ =
                    anp.define_own_property(scope, k.into(), cf.into(), PropertyAttribute::NONE);
            }
        });
        vm
    }

    #[test]
    fn js_webaudio_moba_sfx_and_vm_drop_teardown_end_to_end() {
        let host = TestHost::new();
        let _guard = ThreadAudioHostGuard::enter(Arc::clone(&host) as Arc<dyn WebAudioOutputHost>);

        {
            let mut vm = setup_audio_vm();
            let info = vm
                .eval_string(
                    r#"
                    const ctx = new AudioContext({ sampleRate: 48000 });
                    const comp = ctx.createDynamicsCompressor();
                    comp.threshold.value = -14;
                    comp.knee.value = 12;
                    comp.ratio.value = 6;
                    const master = ctx.createGain();
                    master.gain.value = 0.8;
                    master.connect(comp);
                    comp.connect(ctx.destination);
                    ctx.resume();

                    const t0 = ctx.currentTime;
                    const osc = ctx.createOscillator();
                    const env = ctx.createGain();
                    osc.type = "triangle";
                    osc.frequency.setValueAtTime(420, t0);
                    osc.frequency.exponentialRampToValueAtTime(145, t0 + 0.08);
                    env.gain.setValueAtTime(0.0001, t0);
                    env.gain.linearRampToValueAtTime(0.20, t0 + 0.008);
                    env.gain.exponentialRampToValueAtTime(0.0001, t0 + 0.08);
                    osc.connect(env);
                    env.connect(master);
                    osc.start(t0);
                    osc.stop(t0 + 0.09);
                    globalThis.__ctx = ctx;
                    JSON.stringify({ sr: ctx.sampleRate, st: ctx.state, wave: osc.type });
                    "#,
                )
                .expect("run moba sfx js");
            let v: serde_json::Value = serde_json::from_str(&info).unwrap();
            assert_eq!(v["sr"], 48_000);
            assert_eq!(v["st"], "running");
            assert_eq!(v["wave"], "triangle");

            let t0 = Instant::now();
            while host.blocks.lock().unwrap().len() < 3 && t0.elapsed() < Duration::from_millis(400)
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            let ct: f64 = vm
                .eval_string("String(globalThis.__ctx.currentTime)")
                .unwrap()
                .parse()
                .unwrap();
            assert!(ct > 0.02, "expected advancing currentTime, got {ct}");

            let closed_st = vm
                .eval_string("globalThis.__ctx.close(); globalThis.__ctx.state")
                .unwrap();
            assert_eq!(closed_st, "closed");
            assert_eq!(host.closed.load(Ordering::SeqCst), 1);

            // Second context: BufferSource + BiquadFilter, then drop Vm WITHOUT calling close()!
            vm.eval_string(
                r#"
                const c2 = new AudioContext();
                c2.resume();
                const buf = c2.createBuffer(1, 9600, 48000);
                const ch = buf.getChannelData(0);
                for (let i = 0; i < ch.length; i++) {
                    ch[i] = Math.sin(2 * Math.PI * 440 * i / 48000) * 0.5;
                }
                const src = c2.createBufferSource();
                src.buffer = buf;
                src.loop = true;
                const flt = c2.createBiquadFilter();
                flt.type = "lowpass";
                flt.frequency.value = 1200;
                src.connect(flt);
                flt.connect(c2.destination);
                src.start(0);
                "ok"
                "#,
            )
            .expect("run buffer+biquad js");

            let before_c2 = host.blocks.lock().unwrap().len();
            let t1 = Instant::now();
            while host.blocks.lock().unwrap().len() < before_c2 + 2
                && t1.elapsed() < Duration::from_millis(400)
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(host.blocks.lock().unwrap().len() >= before_c2 + 2);
            // `vm` drops here without calling `c2.close()`!
        }

        assert_eq!(
            host.opened.lock().unwrap().as_slice(),
            &[(48_000, 2, 960), (48_000, 2, 960)]
        );
        assert_eq!(
            host.closed.load(Ordering::SeqCst),
            2,
            "dropping Vm/OpState must immediately close unclosed AudioContext sinks"
        );
        let blocks = host.blocks.lock().unwrap();
        let mut peak = 0.0f32;
        for blk in blocks.iter() {
            assert_eq!(blk.len(), WEB_AUDIO_BLOCK_SAMPLES);
            for &s in blk {
                assert!(s.is_finite() && s.abs() <= 1.0);
                peak = peak.max(s.abs());
            }
        }
        assert!(
            peak > 0.05,
            "expected real non-zero synthesized PCM, got peak={peak}"
        );
    }
}
