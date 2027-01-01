//! Native WebIDL `BaseAudioContext` and `AnalyserNode` factory callbacks.
//! `AudioContext`, `OfflineAudioContext`, and Web Audio context installation live
//! in `audio_ctx_live_d1n.rs`. Split partner of `audio_nodes_d1n.rs` and `audio_speech_d1n.rs`.

pub(crate) use super::audio_ctx_live::install_audio_contexts;
use super::audio_ctx_live::{cb_ac_acc_method, cb_ac_ctor, cb_oac_ctor_method};
use super::audio_nodes::{
    ctx_bag, ctx_dsp_engine, make_audio_listener, make_audio_node, make_audio_param,
};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_i32, idx_obj, prop_fn, prop_obj, prop_str_lossy, prop_u32, set_prop_str,
    webidl_cb,
};
use crate::webidl::core::value_families::{call_method, object_create, reflect_construct};
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use v8::Local;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_ctx_statechange_mt, cb_bac_ctor, cb_bac_acc, cb_bac_method, cb_analyser_method,
    cb_ac_ctor, cb_ac_acc_method, cb_oac_ctor_method,
);

webidl_cb!(pub(crate) fn cb_ctx_statechange_mt(scope, global, args, mut rv) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let kind = idx_i32(scope, cfg, 0).unwrap_or(0);
    if kind == 0 {
        let ctx = idx_obj(scope, cfg, 1)?;
        v8::tc_scope!(let tc, scope);
        if let Some(ec) = prop_fn(tc, global, "Event") {
            let s = v8_str(tc, "statechange");
            if let Some(ev) = ec.new_instance(tc, &[s.into()]) {
                let _ = call_method(tc, ctx, "dispatchEvent", &[ev.into()]);
            }
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    } else {
        let ctx = idx_obj(scope, cfg, 1)?;
        let buf = cfg.get_index(scope, 2)?;
        ctx_set_state(scope, global, ctx, "closed");
        if let Some(oace) = prop_fn(scope, global, "OfflineAudioCompletionEvent") {
            let init = v8::Object::new(scope);
            set_prop(scope, init, "renderedBuffer", buf);
            let cs = v8_str(scope, "complete");
            if let Some(ev) = oace.new_instance(scope, &[cs.into(), init.into()]) {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, ctx, "dispatchEvent", &[ev.into()]);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
        }
        rv.set(buf);
    }
});

pub(crate) fn ctx_set_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Object>,
    state: &str,
) {
    let Some(b) = ctx_bag(scope, ctx.into()) else {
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
    if let Some(cb) = make_native_fn(scope, cb_ctx_statechange_mt, "", 0, Some(cfg.into()))
        && let Some(pc) = prop_obj(scope, global, "Promise")
        && let Some(p) = call_method(scope, pc, "resolve", &[]).and_then(as_obj)
    {
        let _ = call_method(scope, p, "then", &[cb.into()]);
    }
}

pub(crate) fn fp_num(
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

pub(crate) fn init_base_audio_ctx(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) {
    let Some(b) = ctx_bag(scope, this.into()) else {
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

webidl_cb!(pub(crate) fn cb_bac_ctor(scope, global, args, mut rv) -> Option<()> {
    if !args.is_construct_call()
        || get_prop(scope, global, "BaseAudioContext")
            .is_some_and(|bac| args.new_target().strict_equals(bac))
    {
        throw_type_error(
            scope,
            "Failed to construct 'BaseAudioContext': Illegal constructor",
        );
        return None;
    }
    let self_v = reflect_construct(scope, global, "EventTarget", &[], args.new_target())?;
    let this = as_obj(self_v)?;
    init_base_audio_ctx(scope, global, this);
    rv.set(this.into());
});

// BaseAudioContext accessors: op
// 0=destination, 1=sampleRate, 2=currentTime, 3=listener, 4=state, 5=get onstatechange, 6=set onstatechange
webidl_cb!(pub(crate) fn cb_bac_acc(scope, args, mut rv) -> Option<()> {
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let b = ctx_bag(scope, this.into())?;
    if op == 2
        && let Some(eng) = ctx_dsp_engine(scope, this.into())
    {
        rv.set_double(eng.current_time());
        return None;
    }
    if op == 6 {
        set_prop(scope, b, "onstatechange", args.get(0));
        return None;
    }
    let key = match op {
        0 => "destination",
        1 => "sampleRate",
        2 => "currentTime",
        3 => "listener",
        4 => "state",
        5 => "onstatechange",
        _ => return None,
    };
    rv_opt(&mut rv, get_prop(scope, b, key));
});

// AnalyserNode methods: 0=getByteFrequencyData, 1=getFloatFrequencyData, 2=getByteTimeDomainData, 3=getFloatTimeDomainData
webidl_cb!(fn cb_analyser_method(scope, global, args) -> Option<()> {
    let arr = as_obj(args.get(0))?;
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    // Web Audio API §1.13: frequency methods copy min(array.length, frequencyBinCount)
    // (<= 16,384); time-domain methods copy min(array.length, fftSize) (<= 32,768).
    let max_bins = match op {
        0 | 1 => prop_u32(scope, this, "frequencyBinCount")
            .unwrap_or(1024)
            .min(16_384),
        2 | 3 => prop_u32(scope, this, "fftSize").unwrap_or(2048).min(32_768),
        _ => return None,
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

// BaseAudioContext factory methods: op
// 0=createAnalyser, 1=createBiquadFilter, 2=createBuffer, 3=createBufferSource,
// 4=createChannelMerger, 5=createChannelSplitter, 6=createConstantSource,
// 7=createConvolver, 8=createDelay, 9=createDynamicsCompressor, 10=createGain,
// 11=createIIRFilter, 12=createOscillator, 13=createPanner, 14=createPeriodicWave,
// 15=createScriptProcessor, 16=createStereoPanner, 17=createWaveShaper, 18=decodeAudioData
webidl_cb!(pub(crate) fn cb_bac_method(scope, global, args, mut rv) {
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);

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
                rv_opt(&mut rv, bc.new_instance(scope, &[this.into()]));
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
                rv_opt(&mut rv, abc.new_instance(scope, &[opt.into()]));
            }
        }
        3 => {
            let nl = v8::null(scope);
            let pr = make_audio_param(scope, global, 1.0, None, None);
            let dt = make_audio_param(scope, global, 0.0, None, None);
            let fl = v8::Boolean::new(scope, false);
            let z = v8::Integer::new(scope, 0);
            let start = make_native_fn(scope, crate::webidl::core::v8_util::cb_noop, "start", 0, None).unwrap();
            let stop = make_native_fn(scope, crate::webidl::core::v8_util::cb_noop, "stop", 0, None).unwrap();
            if let Some(n) = make_audio_node(
                scope,
                global,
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
            let off = make_audio_param(scope, global, 1.0, None, None);
            let start = make_native_fn(scope, crate::webidl::core::v8_util::cb_noop, "start", 0, None).unwrap();
            let stop = make_native_fn(scope, crate::webidl::core::v8_util::cb_noop, "stop", 0, None).unwrap();
            let nl = v8::null(scope);
            if let Some(n) = make_audio_node(
                scope,
                global,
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
                rv_opt(&mut rv, ic.new_instance(scope, &[this.into(), opt.into()]));
            }
        }
        12 => {
            let sine = v8_str(scope, "sine");
            let freq = make_audio_param(scope, global, 440.0, None, None);
            let det = make_audio_param(scope, global, 0.0, None, None);
            let start = make_native_fn(scope, crate::webidl::core::v8_util::cb_noop, "start", 0, None).unwrap();
            let stop = make_native_fn(scope, crate::webidl::core::v8_util::cb_noop, "stop", 0, None).unwrap();
            let nl = v8::null(scope);
            if let Some(n) = make_audio_node(
                scope,
                global,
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
            let sp = make_native_fn(scope, crate::webidl::core::v8_util::cb_noop, "setPosition", 0, None).unwrap();
            let so = make_native_fn(scope, crate::webidl::core::v8_util::cb_noop, "setOrientation", 0, None).unwrap();
            if let Some(n) = make_audio_node(
                scope,
                global,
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
            )
                && let Some(pc) = prop_obj(scope, global, "Promise") {
                    rv_opt(&mut rv, call_method(scope, pc, "resolve", &[buf]));
                }
        }
        _ => {}
    }
});

// ---------------------------------------------------------------------------
// Pure-Rust Web Audio DSP parameter types and W3C `AudioParam` automation track
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OscillatorType {
    Sine,
    Triangle,
    Square,
    Sawtooth,
}

impl OscillatorType {
    pub(crate) fn from_str(s: &str) -> Option<Self> {
        match s {
            "sine" => Some(Self::Sine),
            "triangle" => Some(Self::Triangle),
            "square" => Some(Self::Square),
            "sawtooth" => Some(Self::Sawtooth),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Sine => "sine",
            Self::Triangle => "triangle",
            Self::Square => "square",
            Self::Sawtooth => "sawtooth",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BiquadFilterType {
    Lowpass,
    Highpass,
    Bandpass,
    Lowshelf,
    Highshelf,
    Peaking,
    Notch,
    Allpass,
}

impl BiquadFilterType {
    pub(crate) fn from_str(s: &str) -> Option<Self> {
        match s {
            "lowpass" => Some(Self::Lowpass),
            "highpass" => Some(Self::Highpass),
            "bandpass" => Some(Self::Bandpass),
            "lowshelf" => Some(Self::Lowshelf),
            "highshelf" => Some(Self::Highshelf),
            "peaking" => Some(Self::Peaking),
            "notch" => Some(Self::Notch),
            "allpass" => Some(Self::Allpass),
            _ => None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Lowpass => "lowpass",
            Self::Highpass => "highpass",
            Self::Bandpass => "bandpass",
            Self::Lowshelf => "lowshelf",
            Self::Highshelf => "highshelf",
            Self::Peaking => "peaking",
            Self::Notch => "notch",
            Self::Allpass => "allpass",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum ParamSlot {
    Gain = 0,
    Frequency = 1,
    Detune = 2,
    Q = 3,
    PlaybackRate = 4,
    Offset = 5,
    Threshold = 6,
    Knee = 7,
    Ratio = 8,
    Attack = 9,
    Release = 10,
    Pan = 11,
}

impl ParamSlot {
    pub(crate) fn from_u8(v: u8) -> Option<Self> {
        const ALL: [ParamSlot; 12] = [
            ParamSlot::Gain,
            ParamSlot::Frequency,
            ParamSlot::Detune,
            ParamSlot::Q,
            ParamSlot::PlaybackRate,
            ParamSlot::Offset,
            ParamSlot::Threshold,
            ParamSlot::Knee,
            ParamSlot::Ratio,
            ParamSlot::Attack,
            ParamSlot::Release,
            ParamSlot::Pan,
        ];
        ALL.get(v as usize).copied()
    }
}

#[derive(Clone, Debug)]
enum ParamEvent {
    SetValue {
        time: f64,
        value: f64,
    },
    LinearRamp {
        time: f64,
        value: f64,
    },
    ExponentialRamp {
        time: f64,
        value: f64,
    },
    SetTarget {
        time: f64,
        target: f64,
        time_constant: f64,
    },
    SetValueCurve {
        time: f64,
        duration: f64,
        values: Vec<f32>,
    },
}

impl ParamEvent {
    #[inline]
    fn time(&self) -> f64 {
        match self {
            Self::SetValue { time, .. }
            | Self::LinearRamp { time, .. }
            | Self::ExponentialRamp { time, .. }
            | Self::SetTarget { time, .. }
            | Self::SetValueCurve { time, .. } => *time,
        }
    }
}

/// W3C Web Audio `AudioParam` automation timeline.
#[derive(Clone, Debug)]
pub(crate) struct AudioParamTrack {
    value: f64,
    min: f64,
    max: f64,
    events: Vec<ParamEvent>,
}

impl AudioParamTrack {
    pub(crate) fn new(default: f64, min: f64, max: f64) -> Self {
        Self {
            value: default.clamp(min, max),
            min,
            max,
            events: Vec::new(),
        }
    }

    #[inline]
    fn clamp(&self, v: f64) -> f64 {
        if v.is_finite() {
            v.clamp(self.min, self.max)
        } else {
            self.value
        }
    }

    pub(crate) fn set_value(&mut self, v: f64) {
        if v.is_finite() {
            self.value = self.clamp(v);
        }
    }

    fn insert_sorted(&mut self, ev: ParamEvent) {
        let t = ev.time();
        let pos = self.events.partition_point(|e| e.time() <= t);
        self.events.insert(pos, ev);
    }

    pub(crate) fn set_value_at_time(&mut self, value: f64, start_time: f64) {
        if value.is_finite() && start_time.is_finite() {
            let v = self.clamp(value);
            self.insert_sorted(ParamEvent::SetValue {
                time: start_time.max(0.0),
                value: v,
            });
        }
    }

    pub(crate) fn linear_ramp_to_value_at_time(&mut self, value: f64, end_time: f64, now: f64) {
        if value.is_finite() && end_time.is_finite() {
            let end_t = end_time.max(0.0);
            if self.events.is_empty() && now > 0.0 && now < end_t {
                self.events.push(ParamEvent::SetValue {
                    time: now,
                    value: self.value,
                });
            }
            let v = self.clamp(value);
            self.insert_sorted(ParamEvent::LinearRamp {
                time: end_t,
                value: v,
            });
        }
    }

    pub(crate) fn exponential_ramp_to_value_at_time(
        &mut self,
        value: f64,
        end_time: f64,
        now: f64,
    ) {
        if value.is_finite() && end_time.is_finite() && value != 0.0 {
            let end_t = end_time.max(0.0);
            if self.events.is_empty() && now > 0.0 && now < end_t {
                self.events.push(ParamEvent::SetValue {
                    time: now,
                    value: self.value,
                });
            }
            let v = self.clamp(value);
            self.insert_sorted(ParamEvent::ExponentialRamp {
                time: end_t,
                value: v,
            });
        }
    }

    pub(crate) fn set_target_at_time(&mut self, target: f64, start_time: f64, time_constant: f64) {
        if target.is_finite() && start_time.is_finite() && time_constant.is_finite() {
            let v = self.clamp(target);
            self.insert_sorted(ParamEvent::SetTarget {
                time: start_time.max(0.0),
                target: v,
                time_constant: time_constant.max(0.0),
            });
        }
    }

    pub(crate) fn set_value_curve_at_time(
        &mut self,
        values: Vec<f32>,
        start_time: f64,
        duration: f64,
    ) {
        if !values.is_empty() && start_time.is_finite() && duration.is_finite() && duration > 0.0 {
            self.insert_sorted(ParamEvent::SetValueCurve {
                time: start_time.max(0.0),
                duration,
                values,
            });
        }
    }

    pub(crate) fn cancel_scheduled_values(&mut self, cancel_time: f64) {
        if cancel_time.is_finite() {
            self.events.retain(|e| e.time() < cancel_time);
        }
    }

    pub(crate) fn cancel_and_hold_at_time(&mut self, cancel_time: f64) {
        if cancel_time.is_finite() {
            let t = cancel_time.max(0.0);
            let held = self.eval_at(t);
            self.events.retain(|e| e.time() < t);
            self.insert_sorted(ParamEvent::SetValue {
                time: t,
                value: held,
            });
        }
    }

    #[inline]
    pub(crate) fn is_constant(&self) -> bool {
        self.events.is_empty()
    }

    #[inline]
    pub(crate) fn eval_at(&self, t: f64) -> f64 {
        if self.events.is_empty() {
            return self.value;
        }
        let mut cur_val = self.value;
        let mut cur_time = 0.0_f64;

        for (i, ev) in self.events.iter().enumerate() {
            if t < ev.time() {
                let raw = match ev {
                    ParamEvent::LinearRamp { time, value } => {
                        let span = time - cur_time;
                        if span <= 1e-12 {
                            *value
                        } else {
                            cur_val + (value - cur_val) * ((t - cur_time) / span).clamp(0.0, 1.0)
                        }
                    }
                    ParamEvent::ExponentialRamp { time, value } => {
                        let span = time - cur_time;
                        if span <= 1e-12 {
                            *value
                        } else if cur_val == 0.0
                            || *value == 0.0
                            || (cur_val > 0.0) != (*value > 0.0)
                        {
                            cur_val
                        } else {
                            cur_val
                                * (value / cur_val).powf(((t - cur_time) / span).clamp(0.0, 1.0))
                        }
                    }
                    _ => cur_val,
                };
                return self.clamp(raw);
            }
            match ev {
                ParamEvent::SetValue { time, value }
                | ParamEvent::LinearRamp { time, value }
                | ParamEvent::ExponentialRamp { time, value } => {
                    cur_val = *value;
                    cur_time = *time;
                }
                ParamEvent::SetTarget {
                    time,
                    target,
                    time_constant,
                } => {
                    let end_t = match self.events.get(i + 1).map(ParamEvent::time) {
                        Some(nt) if nt <= t => nt,
                        _ => {
                            let v = if *time_constant <= 0.0 {
                                *target
                            } else {
                                target
                                    + (cur_val - target)
                                        * (-(t - time).max(0.0) / time_constant).exp()
                            };
                            return self.clamp(v);
                        }
                    };
                    cur_val = if *time_constant <= 0.0 {
                        *target
                    } else {
                        target
                            + (cur_val - target) * (-(end_t - time).max(0.0) / time_constant).exp()
                    };
                    cur_time = end_t;
                }
                ParamEvent::SetValueCurve {
                    time,
                    duration,
                    values,
                } => {
                    let end_t = time + duration;
                    if values.is_empty() {
                        cur_time = end_t;
                        continue;
                    }
                    if t < end_t && *duration > 0.0 {
                        if values.len() == 1 {
                            return self.clamp(values[0] as f64);
                        }
                        let scaled =
                            ((t - time) / duration).clamp(0.0, 1.0) * ((values.len() - 1) as f64);
                        let idx = (scaled.floor() as usize).min(values.len() - 2);
                        let rem = scaled - (idx as f64);
                        return self.clamp(
                            values[idx] as f64
                                + (values[idx + 1] as f64 - values[idx] as f64) * rem,
                        );
                    }
                    cur_val = *values.last().unwrap_or(&0.0) as f64;
                    cur_time = end_t;
                }
            }
        }
        self.clamp(cur_val)
    }

    pub(crate) fn prune_before(&mut self, cutoff: f64) {
        if self.events.len() <= 32 {
            return;
        }
        let mut drop_count = 0usize;
        while drop_count + 1 < self.events.len() {
            let cur = &self.events[drop_count];
            let next_t = self.events[drop_count + 1].time();
            let done = match cur {
                ParamEvent::SetTarget { .. } => next_t <= cutoff,
                ParamEvent::SetValueCurve { time, duration, .. } => {
                    time + duration <= cutoff && next_t <= cutoff
                }
                _ => cur.time() <= cutoff && next_t <= cutoff,
            };
            if done {
                drop_count += 1;
            } else {
                break;
            }
        }
        if drop_count > 0 {
            let anchor_t = self.events[drop_count].time();
            self.value = self.eval_at(anchor_t);
            self.events.drain(..drop_count);
        }
    }
}
