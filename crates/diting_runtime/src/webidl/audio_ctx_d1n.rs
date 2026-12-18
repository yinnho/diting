//! Native WebIDL `BaseAudioContext` and `AnalyserNode` factory callbacks (Phase D1n-2).
//! `AudioContext`, `OfflineAudioContext`, and Web Audio context installation live
//! in `audio_ctx_live_d1n.rs`. Split partner of `audio_nodes_d1n.rs` and `audio_speech_d1n.rs`.

pub(crate) use super::audio_ctx_live_d1n::install_audio_contexts;
use super::audio_ctx_live_d1n::{cb_ac_acc_method, cb_ac_ctor, cb_oac_ctor_method};
use super::audio_nodes_d1n::{
    cb_audio_noop, ctx_bag, make_audio_listener, make_audio_node, make_audio_param,
};
use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::finalize_window::{make_native_fn, read_patch_slot, RawCb};
use super::v8_util::{
    as_arr, as_obj, idx_i32, idx_obj, prop_fn, prop_obj, prop_str_lossy, prop_u32, set_prop_str,
    webidl_cb,
};
use super::value_families::{call_method, object_create, reflect_construct};
use v8::Local;

pub(crate) fn audio_ctx_d1n_external_refs() -> [RawCb; 8] {
    [
        cb_ctx_statechange_mt,
        cb_bac_ctor,
        cb_bac_acc,
        cb_bac_method,
        cb_analyser_method,
        cb_ac_ctor,
        cb_ac_acc_method,
        cb_oac_ctor_method,
    ]
}

webidl_cb!(pub(super) fn cb_ctx_statechange_mt(scope, global, args, mut rv) {
    let Some(cfg) = as_arr(args.data()) else {
        return;
    };
    let kind = idx_i32(scope, cfg, 0).unwrap_or(0);
    if kind == 0 {
        let Some(ctx) = idx_obj(scope, cfg, 1) else {
            return;
        };
        v8::tc_scope!(let tc, scope);
        if let Some(ec) = prop_fn(tc, global, "Event") {
            let s = v8_str(tc, "statechange");
            if let Some(ev) = ec.new_instance(tc, &[s.into()]) {
                let _ = call_method(tc, ctx, "dispatchEvent", &[ev.into()]);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    } else {
        let Some(slot_v) = cfg.get_index(scope, 1) else {
            return;
        };
        let Some(ctx) = idx_obj(scope, cfg, 2) else {
            return;
        };
        let Some(buf) = cfg.get_index(scope, 3) else {
            return;
        };
        ctx_set_state(scope, global, slot_v, ctx, "closed");
        if let Some(oace) = prop_fn(scope, global, "OfflineAudioCompletionEvent") {
            let init = v8::Object::new(scope);
            set_prop(scope, init, "renderedBuffer", buf);
            let cs = v8_str(scope, "complete");
            if let Some(ev) = oace.new_instance(scope, &[cs.into(), init.into()]) {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, ctx, "dispatchEvent", &[ev.into()]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
        }
        rv.set(buf);
    }
});

pub(super) fn ctx_set_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot_val: Local<'_, v8::Value>,
    ctx: Local<'_, v8::Object>,
    state: &str,
) {
    let Some(b) = ctx_bag(scope, slot_val, ctx.into()) else {
        return;
    };
    let cur = prop_str_lossy(scope, b, "state").unwrap_or_default();
    if cur == state {
        return;
    }
    set_prop_str(scope, b, "state", state);
    let cfg = v8::Array::new(scope, 2);
    let k0 = v8::Integer::new(scope, 0);
    cfg.set_index(scope, 0, k0.into());
    cfg.set_index(scope, 1, ctx.into());
    if let Some(cb) = make_native_fn(scope, cb_ctx_statechange_mt, "", 0, Some(cfg.into())) {
        if let Some(pc) = prop_obj(scope, global, "Promise") {
            if let Some(p) = call_method(scope, pc, "resolve", &[]).and_then(as_obj) {
                let _ = call_method(scope, p, "then", &[cb.into()]);
            }
        }
    }
}

pub(super) fn fp_num(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    key: &str,
    def: f64,
) -> f64 {
    let ks = v8_str(scope, key);
    call_global(scope, global, "_fp", &[ks.into()])
        .and_then(|v| v.number_value(scope))
        .filter(|x| !x.is_nan())
        .unwrap_or(def)
}

pub(super) fn init_base_audio_ctx(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot_val: Local<'_, v8::Value>,
    this: Local<'_, v8::Object>,
) {
    let Some(b) = ctx_bag(scope, slot_val, this.into()) else {
        return;
    };
    let sr_k = v8_str(scope, "audioSampleRate");
    let sr = call_global(scope, global, "_fp", &[sr_k.into()])
        .unwrap_or_else(|| v8::Number::new(scope, 44100.0).into());
    let z = v8::Integer::new(scope, 0);
    let susp = v8_str(scope, "suspended");
    let nl = v8::null(scope);
    set_prop(scope, b, "sampleRate", sr);
    set_prop(scope, b, "currentTime", z.into());
    set_prop(scope, b, "state", susp.into());
    set_prop(scope, b, "onstatechange", nl.into());
    let v2 = v8::Integer::new(scope, 2);
    let v1 = v8::Integer::new(scope, 1);
    let v0 = v8::Integer::new(scope, 0);
    if let Some(dest) = make_audio_node(
        scope,
        global,
        slot_val,
        this.into(),
        Some("AudioDestinationNode"),
        &[
            ("maxChannelCount", v2.into()),
            ("numberOfInputs", v1.into()),
            ("numberOfOutputs", v0.into()),
            ("channelCount", v2.into()),
        ],
    ) {
        set_prop(scope, b, "destination", dest.into());
    }
    let listener = make_audio_listener(scope, global);
    set_prop(scope, b, "listener", listener.into());
}

webidl_cb!(pub(super) fn cb_bac_ctor(scope, global, args, mut rv) {
    if !args.is_construct_call()
        || get_prop(scope, global, "BaseAudioContext")
            .is_some_and(|bac| args.new_target().strict_equals(bac))
    {
        throw_type_error(
            scope,
            "Failed to construct 'BaseAudioContext': Illegal constructor",
        );
        return;
    }
    let Some(self_v) = reflect_construct(scope, global, "EventTarget", &[], args.new_target())
    else {
        return;
    };
    let Some(this) = as_obj(self_v) else {
        return;
    };
    init_base_audio_ctx(scope, global, args.data(), this);
    rv.set(this.into());
});

// BaseAudioContext accessors: [slot, op]
// 0=destination, 1=sampleRate, 2=currentTime, 3=listener, 4=state, 5=get onstatechange, 6=set onstatechange
webidl_cb!(pub(super) fn cb_bac_acc(scope, args, mut rv) {
    let Some(cfg) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let Some(slot_v) = cfg.get_index(scope, 0) else {
        return;
    };
    let op = idx_i32(scope, cfg, 1).unwrap_or(-1);
    let Some(b) = ctx_bag(scope, slot_v, args.this().into()) else {
        return;
    };
    if op == 6 {
        set_prop(scope, b, "onstatechange", args.get(0));
        return;
    }
    let key = match op {
        0 => "destination",
        1 => "sampleRate",
        2 => "currentTime",
        3 => "listener",
        4 => "state",
        5 => "onstatechange",
        _ => return,
    };
    if let Some(v) = get_prop(scope, b, key) {
        rv.set(v);
    }
});

// AnalyserNode methods: 0=getByteFrequencyData, 1=getFloatFrequencyData, 2=getByteTimeDomainData, 3=getFloatTimeDomainData
webidl_cb!(fn cb_analyser_method(scope, global, args) {
    let Some(arr) = as_obj(args.get(0)) else {
        return;
    };
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    // Web Audio API §1.13: frequency methods copy min(array.length, frequencyBinCount)
    // (<= 16,384); time-domain methods copy min(array.length, fftSize) (<= 32,768).
    let max_bins = match op {
        0 | 1 => prop_u32(scope, this, "frequencyBinCount")
            .unwrap_or(1024)
            .min(16_384),
        2 | 3 => prop_u32(scope, this, "fftSize").unwrap_or(2048).min(32_768),
        _ => return,
    };
    let len = prop_u32(scope, arr, "length").unwrap_or(0).min(max_bins);
    match op {
        0 => {
            for i in 0..len {
                if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                    break;
                }
                let seed = v8::Integer::new_from_unsigned(scope, 600u32.wrapping_add(i));
                let r = call_global(scope, global, "_fpRand", &[seed.into()])
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let v = v8::Integer::new(scope, (r * 10.0).floor() as i32);
                arr.set_index(scope, i, v.into());
            }
        }
        1 => {
            for i in 0..len {
                if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                    break;
                }
                let seed = v8::Integer::new_from_unsigned(scope, 700u32.wrapping_add(i));
                let r = call_global(scope, global, "_fpRand", &[seed.into()])
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let v = v8::Number::new(scope, -100.0 + r * 5.0);
                arr.set_index(scope, i, v.into());
            }
        }
        2 => {
            let v128 = v8::Integer::new(scope, 128);
            for i in 0..len {
                if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                    break;
                }
                arr.set_index(scope, i, v128.into());
            }
        }
        3 => {
            let v0 = v8::Integer::new(scope, 0);
            for i in 0..len {
                if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                    break;
                }
                arr.set_index(scope, i, v0.into());
            }
        }
        _ => {}
    }
});

// BaseAudioContext factory methods: [slot, op]
// 0=createAnalyser, 1=createBiquadFilter, 2=createBuffer, 3=createBufferSource,
// 4=createChannelMerger, 5=createChannelSplitter, 6=createConstantSource,
// 7=createConvolver, 8=createDelay, 9=createDynamicsCompressor, 10=createGain,
// 11=createIIRFilter, 12=createOscillator, 13=createPanner, 14=createPeriodicWave,
// 15=createScriptProcessor, 16=createStereoPanner, 17=createWaveShaper, 18=decodeAudioData
webidl_cb!(pub(super) fn cb_bac_method(scope, global, args, mut rv) {
    let this = args.this();
    let Some(cfg) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let Some(slot_v) = cfg.get_index(scope, 0) else {
        return;
    };
    let op = idx_i32(scope, cfg, 1).unwrap_or(-1);

    match op {
        0 => {
            let fft = v8::Integer::new(scope, 2048);
            let fbc = v8::Integer::new(scope, 1024);
            let mind = v8::Integer::new(scope, -100);
            let maxd = v8::Integer::new(scope, -30);
            let stc = v8::Number::new(scope, 0.8);
            let d0 = v8::Integer::new(scope, 0);
            let d1 = v8::Integer::new(scope, 1);
            let d2 = v8::Integer::new(scope, 2);
            let d3 = v8::Integer::new(scope, 3);
            let f0 = make_native_fn(
                scope,
                cb_analyser_method,
                "getByteFrequencyData",
                1,
                Some(d0.into()),
            )
            .unwrap();
            let f1 = make_native_fn(
                scope,
                cb_analyser_method,
                "getFloatFrequencyData",
                1,
                Some(d1.into()),
            )
            .unwrap();
            let f2 = make_native_fn(
                scope,
                cb_analyser_method,
                "getByteTimeDomainData",
                1,
                Some(d2.into()),
            )
            .unwrap();
            let f3 = make_native_fn(
                scope,
                cb_analyser_method,
                "getFloatTimeDomainData",
                1,
                Some(d3.into()),
            )
            .unwrap();
            if let Some(n) = make_audio_node(
                scope,
                global,
                slot_v,
                this.into(),
                Some("AnalyserNode"),
                &[
                    ("fftSize", fft.into()),
                    ("frequencyBinCount", fbc.into()),
                    ("minDecibels", mind.into()),
                    ("maxDecibels", maxd.into()),
                    ("smoothingTimeConstant", stc.into()),
                    ("getByteFrequencyData", f0.into()),
                    ("getFloatFrequencyData", f1.into()),
                    ("getByteTimeDomainData", f2.into()),
                    ("getFloatTimeDomainData", f3.into()),
                ],
            ) {
                rv.set(n.into());
            }
        }
        1 => {
            if let Some(bc) = prop_fn(scope, global, "BiquadFilterNode") {
                if let Some(n) = bc.new_instance(scope, &[this.into()]) {
                    rv.set(n.into());
                }
            }
        }
        2 => {
            if let Some(abc) = prop_fn(scope, global, "AudioBuffer") {
                let opt = v8::Object::new(scope);
                let rate = if args.get(2).boolean_value(scope) {
                    args.get(2)
                } else {
                    get_prop(scope, this, "sampleRate")
                        .unwrap_or_else(|| v8::Number::new(scope, 44100.0).into())
                };
                set_prop(scope, opt, "numberOfChannels", args.get(0));
                set_prop(scope, opt, "length", args.get(1));
                set_prop(scope, opt, "sampleRate", rate);
                if let Some(buf) = abc.new_instance(scope, &[opt.into()]) {
                    rv.set(buf.into());
                }
            }
        }
        3 => {
            let nl = v8::null(scope);
            let pr = make_audio_param(scope, global, 1.0, None, None);
            let dt = make_audio_param(scope, global, 0.0, None, None);
            let fl = v8::Boolean::new(scope, false);
            let z = v8::Integer::new(scope, 0);
            let start = make_native_fn(scope, cb_audio_noop, "start", 0, None).unwrap();
            let stop = make_native_fn(scope, cb_audio_noop, "stop", 0, None).unwrap();
            if let Some(n) = make_audio_node(
                scope,
                global,
                slot_v,
                this.into(),
                Some("AudioBufferSourceNode"),
                &[
                    ("buffer", nl.into()),
                    ("playbackRate", pr.into()),
                    ("detune", dt.into()),
                    ("loop", fl.into()),
                    ("loopStart", z.into()),
                    ("loopEnd", z.into()),
                    ("start", start.into()),
                    ("stop", stop.into()),
                    ("onended", nl.into()),
                ],
            ) {
                rv.set(n.into());
            }
        }
        4 => {
            let cnt = args
                .get(0)
                .int32_value(scope)
                .filter(|&x| x != 0)
                .unwrap_or(6);
            let ni = v8::Integer::new(scope, cnt);
            let no = v8::Integer::new(scope, 1);
            if let Some(n) = make_audio_node(
                scope,
                global,
                slot_v,
                this.into(),
                Some("ChannelMergerNode"),
                &[
                    ("numberOfInputs", ni.into()),
                    ("numberOfOutputs", no.into()),
                ],
            ) {
                rv.set(n.into());
            }
        }
        5 => {
            let cnt = args
                .get(0)
                .int32_value(scope)
                .filter(|&x| x != 0)
                .unwrap_or(6);
            let ni = v8::Integer::new(scope, 1);
            let no = v8::Integer::new(scope, cnt);
            if let Some(n) = make_audio_node(
                scope,
                global,
                slot_v,
                this.into(),
                Some("ChannelSplitterNode"),
                &[
                    ("numberOfInputs", ni.into()),
                    ("numberOfOutputs", no.into()),
                ],
            ) {
                rv.set(n.into());
            }
        }
        6 => {
            let off = make_audio_param(scope, global, 0.0, None, None);
            let start = make_native_fn(scope, cb_audio_noop, "start", 0, None).unwrap();
            let stop = make_native_fn(scope, cb_audio_noop, "stop", 0, None).unwrap();
            let nl = v8::null(scope);
            if let Some(n) = make_audio_node(
                scope,
                global,
                slot_v,
                this.into(),
                Some("ConstantSourceNode"),
                &[
                    ("offset", off.into()),
                    ("start", start.into()),
                    ("stop", stop.into()),
                    ("onended", nl.into()),
                ],
            ) {
                rv.set(n.into());
            }
        }
        7 => {
            let nl = v8::null(scope);
            let tr = v8::Boolean::new(scope, true);
            if let Some(n) = make_audio_node(
                scope,
                global,
                slot_v,
                this.into(),
                Some("ConvolverNode"),
                &[("buffer", nl.into()), ("normalize", tr.into())],
            ) {
                rv.set(n.into());
            }
        }
        8 => {
            let dt = make_audio_param(scope, global, 0.0, Some(0.0), Some(1.0));
            if let Some(n) = make_audio_node(
                scope,
                global,
                slot_v,
                this.into(),
                Some("DelayNode"),
                &[("delayTime", dt.into())],
            ) {
                rv.set(n.into());
            }
        }
        9 => {
            let thr_v = fp_num(scope, global, "compThreshold", -24.0);
            let knee_v = fp_num(scope, global, "compKnee", 30.0);
            let ratio_v = fp_num(scope, global, "compRatio", 12.0);
            let thr = make_audio_param(scope, global, thr_v, Some(-100.0), Some(0.0));
            let knee = make_audio_param(scope, global, knee_v, Some(0.0), Some(40.0));
            let ratio = make_audio_param(scope, global, ratio_v, Some(1.0), Some(20.0));
            let attack = make_audio_param(scope, global, 0.003, Some(0.0), Some(1.0));
            let release = make_audio_param(scope, global, 0.25, Some(0.0), Some(1.0));
            let red = v8::Integer::new(scope, 0);
            if let Some(n) = make_audio_node(
                scope,
                global,
                slot_v,
                this.into(),
                Some("DynamicsCompressorNode"),
                &[
                    ("threshold", thr.into()),
                    ("knee", knee.into()),
                    ("ratio", ratio.into()),
                    ("attack", attack.into()),
                    ("release", release.into()),
                    ("reduction", red.into()),
                ],
            ) {
                rv.set(n.into());
            }
        }
        10 => {
            let g = make_audio_param(scope, global, 1.0, None, None);
            if let Some(n) = make_audio_node(
                scope,
                global,
                slot_v,
                this.into(),
                Some("GainNode"),
                &[("gain", g.into())],
            ) {
                rv.set(n.into());
            }
        }
        11 => {
            if let Some(ic) = prop_fn(scope, global, "IIRFilterNode") {
                let opt = v8::Object::new(scope);
                set_prop(scope, opt, "feedforward", args.get(0));
                set_prop(scope, opt, "feedback", args.get(1));
                if let Some(n) = ic.new_instance(scope, &[this.into(), opt.into()]) {
                    rv.set(n.into());
                }
            }
        }
        12 => {
            let sine = v8_str(scope, "sine");
            let freq = make_audio_param(scope, global, 440.0, None, None);
            let det = make_audio_param(scope, global, 0.0, None, None);
            let start = make_native_fn(scope, cb_audio_noop, "start", 0, None).unwrap();
            let stop = make_native_fn(scope, cb_audio_noop, "stop", 0, None).unwrap();
            let nl = v8::null(scope);
            if let Some(n) = make_audio_node(
                scope,
                global,
                slot_v,
                this.into(),
                Some("OscillatorNode"),
                &[
                    ("type", sine.into()),
                    ("frequency", freq.into()),
                    ("detune", det.into()),
                    ("start", start.into()),
                    ("stop", stop.into()),
                    ("onended", nl.into()),
                ],
            ) {
                rv.set(n.into());
            }
        }
        13 => {
            let pm = v8_str(scope, "equalpower");
            let dm = v8_str(scope, "inverse");
            let v1 = v8::Integer::new(scope, 1);
            let v10k = v8::Integer::new(scope, 10000);
            let v360 = v8::Integer::new(scope, 360);
            let v0 = v8::Integer::new(scope, 0);
            let px = make_audio_param(scope, global, 0.0, None, None);
            let py = make_audio_param(scope, global, 0.0, None, None);
            let pz = make_audio_param(scope, global, 0.0, None, None);
            let ox = make_audio_param(scope, global, 1.0, None, None);
            let oy = make_audio_param(scope, global, 0.0, None, None);
            let oz = make_audio_param(scope, global, 0.0, None, None);
            let sp = make_native_fn(scope, cb_audio_noop, "setPosition", 0, None).unwrap();
            let so = make_native_fn(scope, cb_audio_noop, "setOrientation", 0, None).unwrap();
            if let Some(n) = make_audio_node(
                scope,
                global,
                slot_v,
                this.into(),
                Some("PannerNode"),
                &[
                    ("panningModel", pm.into()),
                    ("distanceModel", dm.into()),
                    ("refDistance", v1.into()),
                    ("maxDistance", v10k.into()),
                    ("rolloffFactor", v1.into()),
                    ("coneInnerAngle", v360.into()),
                    ("coneOuterAngle", v360.into()),
                    ("coneOuterGain", v0.into()),
                    ("positionX", px.into()),
                    ("positionY", py.into()),
                    ("positionZ", pz.into()),
                    ("orientationX", ox.into()),
                    ("orientationY", oy.into()),
                    ("orientationZ", oz.into()),
                    ("setPosition", sp.into()),
                    ("setOrientation", so.into()),
                ],
            ) {
                rv.set(n.into());
            }
        }
        14 => {
            let proto = prop_obj(scope, global, "PeriodicWave")
                .and_then(|c| get_prop(scope, c, "prototype"))
                .and_then(as_obj);
            let o = proto
                .and_then(|p| object_create(scope, p))
                .unwrap_or_else(|| v8::Object::new(scope));
            rv.set(o.into());
        }
        15 => {
            let nl = v8::null(scope);
            let bs = v8::Integer::new(scope, 4096);
            if let Some(n) = make_audio_node(
                scope,
                global,
                slot_v,
                this.into(),
                Some("ScriptProcessorNode"),
                &[("onaudioprocess", nl.into()), ("bufferSize", bs.into())],
            ) {
                rv.set(n.into());
            }
        }
        16 => {
            let p = make_audio_param(scope, global, 0.0, Some(-1.0), Some(1.0));
            if let Some(n) = make_audio_node(
                scope,
                global,
                slot_v,
                this.into(),
                Some("StereoPannerNode"),
                &[("pan", p.into())],
            ) {
                rv.set(n.into());
            }
        }
        17 => {
            let nl = v8::null(scope);
            let os = v8_str(scope, "none");
            if let Some(n) = make_audio_node(
                scope,
                global,
                slot_v,
                this.into(),
                Some("WaveShaperNode"),
                &[("curve", nl.into()), ("oversample", os.into())],
            ) {
                rv.set(n.into());
            }
        }
        18 => {
            let v2 = v8::Integer::new(scope, 2);
            let v44 = v8::Integer::new(scope, 44100);
            if let Some(buf) = call_method(
                scope,
                this,
                "createBuffer",
                &[v2.into(), v44.into(), v44.into()],
            ) {
                if let Some(pc) = prop_obj(scope, global, "Promise") {
                    if let Some(pr) = call_method(scope, pc, "resolve", &[buf]) {
                        rv.set(pr);
                    }
                }
            }
        }
        _ => {}
    }
});
