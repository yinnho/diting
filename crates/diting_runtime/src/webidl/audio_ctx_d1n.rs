//! Native WebIDL `BaseAudioContext`, `AudioContext`, and `OfflineAudioContext` (Phase D1n-2).
//! Split partner of `audio_nodes_d1n.rs` and `audio_speech_d1n.rs`.

use super::audio_nodes_d1n::{
    cb_ab_acc, cb_ab_ctor, cb_ab_method, cb_an_connect, cb_audio_noop, ctx_bag, def_acc_on,
    def_non_enum, make_audio_listener, make_audio_node, make_audio_param, ST_AB_BAG, ST_AN_STATE,
    ST_CTX_BAG, ST_OAC_EV_BUF,
};
use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, new_weak_map, read_patch_slot, RawCb,
};
use super::value_families::{
    build_iface, build_sub_iface, call_method, object_create, reflect_construct, seal_iface,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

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

unsafe extern "C" fn cb_ctx_statechange_mt(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let kind = cfg
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if kind == 0 {
        let Some(ctx) = cfg
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        v8::tc_scope!(let tc, scope);
        if let Some(ec) =
            get_prop(tc, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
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
        let Some(ctx) = cfg
            .get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        let Some(buf) = cfg.get_index(scope, 3) else {
            return;
        };
        ctx_set_state(scope, global, slot_v, ctx, "closed");
        if let Some(oace) = get_prop(scope, global, "OfflineAudioCompletionEvent")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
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
}

fn ctx_set_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot_val: Local<'_, v8::Value>,
    ctx: Local<'_, v8::Object>,
    state: &str,
) {
    let Some(b) = ctx_bag(scope, slot_val, ctx.into()) else {
        return;
    };
    let cur = get_prop(scope, b, "state")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if cur == state {
        return;
    }
    let ss = v8_str(scope, state);
    set_prop(scope, b, "state", ss.into());
    let cfg = v8::Array::new(scope, 2);
    let k0 = v8::Integer::new(scope, 0);
    cfg.set_index(scope, 0, k0.into());
    cfg.set_index(scope, 1, ctx.into());
    if let Some(cb) = make_native_fn(scope, cb_ctx_statechange_mt, "", 0, Some(cfg.into())) {
        if let Some(pc) =
            get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(p) = call_method(scope, pc, "resolve", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, p, "then", &[cb.into()]);
            }
        }
    }
}

fn fp_num(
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

fn init_base_audio_ctx(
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

unsafe extern "C" fn cb_bac_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(self_v) = reflect_construct(scope, global, "EventTarget", &[], args.new_target())
    else {
        return;
    };
    let Ok(this) = Local::<v8::Object>::try_from(self_v) else {
        return;
    };
    init_base_audio_ctx(scope, global, args.data(), this);
    rv.set(this.into());
}

// BaseAudioContext accessors: [slot, op]
// 0=destination, 1=sampleRate, 2=currentTime, 3=listener, 4=state, 5=get onstatechange, 6=set onstatechange
unsafe extern "C" fn cb_bac_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(slot_v) = cfg.get_index(scope, 0) else {
        return;
    };
    let op = cfg
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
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
}

// AnalyserNode methods: 0=getByteFrequencyData, 1=getFloatFrequencyData, 2=getByteTimeDomainData, 3=getFloatTimeDomainData
unsafe extern "C" fn cb_analyser_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(arr) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let len = get_prop(scope, arr, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let op = args.data().int32_value(scope).unwrap_or(-1);
    match op {
        0 => {
            for i in 0..len {
                let seed = v8::Integer::new_from_unsigned(scope, 600 + i);
                let r = call_global(scope, global, "_fpRand", &[seed.into()])
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let v = v8::Integer::new(scope, (r * 10.0).floor() as i32);
                arr.set_index(scope, i, v.into());
            }
        }
        1 => {
            for i in 0..len {
                let seed = v8::Integer::new_from_unsigned(scope, 700 + i);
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
                arr.set_index(scope, i, v128.into());
            }
        }
        3 => {
            let v0 = v8::Integer::new(scope, 0);
            for i in 0..len {
                arr.set_index(scope, i, v0.into());
            }
        }
        _ => {}
    }
}

// BaseAudioContext factory methods: [slot, op]
// 0=createAnalyser, 1=createBiquadFilter, 2=createBuffer, 3=createBufferSource,
// 4=createChannelMerger, 5=createChannelSplitter, 6=createConstantSource,
// 7=createConvolver, 8=createDelay, 9=createDynamicsCompressor, 10=createGain,
// 11=createIIRFilter, 12=createOscillator, 13=createPanner, 14=createPeriodicWave,
// 15=createScriptProcessor, 16=createStereoPanner, 17=createWaveShaper, 18=decodeAudioData
unsafe extern "C" fn cb_bac_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(slot_v) = cfg.get_index(scope, 0) else {
        return;
    };
    let op = cfg
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);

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
            if let Some(bc) = get_prop(scope, global, "BiquadFilterNode")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(n) = bc.new_instance(scope, &[this.into()]) {
                    rv.set(n.into());
                }
            }
        }
        2 => {
            if let Some(abc) = get_prop(scope, global, "AudioBuffer")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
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
            if let Some(ic) = get_prop(scope, global, "IIRFilterNode")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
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
            let proto = get_prop(scope, global, "PeriodicWave")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
                if let Some(pc) = get_prop(scope, global, "Promise")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(pr) = call_method(scope, pc, "resolve", &[buf]) {
                        rv.set(pr);
                    }
                }
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_ac_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(self_v) = reflect_construct(scope, global, "EventTarget", &[], args.new_target())
    else {
        return;
    };
    let Ok(this) = Local::<v8::Object>::try_from(self_v) else {
        return;
    };
    init_base_audio_ctx(scope, global, args.data(), this);
    if let Some(b) = ctx_bag(scope, args.data(), this.into()) {
        if let Ok(opt) = Local::<v8::Object>::try_from(args.get(0)) {
            if let Some(sr) = get_prop(scope, opt, "sampleRate") {
                if sr.boolean_value(scope) {
                    set_prop(scope, b, "sampleRate", sr);
                }
            }
        }
        let bl_k = v8_str(scope, "audioBaseLatency");
        let bl = call_global(scope, global, "_fp", &[bl_k.into()])
            .unwrap_or_else(|| v8::Number::new(scope, 0.005).into());
        let z = v8::Integer::new(scope, 0);
        let nl = v8::null(scope);
        set_prop(scope, b, "baseLatency", bl);
        set_prop(scope, b, "outputLatency", z.into());
        set_prop(scope, b, "onerror", nl.into());
    }
    rv.set(this.into());
}

// AudioContext accessors & methods: [slot, op]
// 0=baseLatency, 1=outputLatency, 2=get onerror, 3=set onerror,
// 4=close, 5=createMediaElementSource, 6=createMediaStreamDestination,
// 7=createMediaStreamSource, 8=getOutputTimestamp, 9=resume, 10=suspend
unsafe extern "C" fn cb_ac_acc_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(slot_v) = cfg.get_index(scope, 0) else {
        return;
    };
    let op = cfg
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);

    match op {
        0 => {
            if let Some(b) = ctx_bag(scope, slot_v, this.into()) {
                if let Some(v) = get_prop(scope, b, "baseLatency") {
                    rv.set(v);
                }
            }
        }
        1 => {
            if let Some(b) = ctx_bag(scope, slot_v, this.into()) {
                if let Some(v) = get_prop(scope, b, "outputLatency") {
                    rv.set(v);
                }
            }
        }
        2 => {
            if let Some(b) = ctx_bag(scope, slot_v, this.into()) {
                if let Some(v) = get_prop(scope, b, "onerror") {
                    rv.set(v);
                }
            }
        }
        3 => {
            if let Some(b) = ctx_bag(scope, slot_v, this.into()) {
                set_prop(scope, b, "onerror", args.get(0));
            }
        }
        4 | 9 | 10 => {
            let st = match op {
                4 => "closed",
                9 => "running",
                _ => "suspended",
            };
            ctx_set_state(scope, global, slot_v, this, st);
            if let Some(pc) = get_prop(scope, global, "Promise")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(pr) = call_method(scope, pc, "resolve", &[]) {
                    rv.set(pr);
                }
            }
        }
        5 => {
            let el = if args.get(0).boolean_value(scope) {
                args.get(0)
            } else {
                v8::null(scope).into()
            };
            if let Some(n) = make_audio_node(
                scope,
                global,
                slot_v,
                this.into(),
                Some("MediaElementAudioSourceNode"),
                &[("mediaElement", el)],
            ) {
                rv.set(n.into());
            }
        }
        6 => {
            if let (Some(mst_proto), Some(ms_ctor)) = (
                get_prop(scope, global, "MediaStreamTrack")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|c| get_prop(scope, c, "prototype"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                get_prop(scope, global, "MediaStream")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                if let (Some(track), Some(stream)) = (
                    object_create(scope, mst_proto),
                    ms_ctor.new_instance(scope, &[]),
                ) {
                    let audio_s = v8_str(scope, "audio");
                    def_non_enum(scope, track, "__kind", audio_s.into());
                    let _ = call_method(scope, stream, "addTrack", &[track.into()]);
                    if let Some(n) = make_audio_node(
                        scope,
                        global,
                        slot_v,
                        this.into(),
                        Some("MediaStreamAudioDestinationNode"),
                        &[("stream", stream.into())],
                    ) {
                        rv.set(n.into());
                    }
                }
            }
        }
        7 => {
            let s = if args.get(0).boolean_value(scope) {
                args.get(0)
            } else {
                v8::null(scope).into()
            };
            if let Some(n) = make_audio_node(
                scope,
                global,
                slot_v,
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
}

// OfflineAudioContext ctor + methods: [slot, op]
// 0=ctor, 1=get oncomplete, 2=set oncomplete, 3=get length, 4=resume, 5=startRendering, 6=suspend
unsafe extern "C" fn cb_oac_ctor_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(slot_v) = cfg.get_index(scope, 0) else {
        return;
    };
    let op = cfg
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);

    match op {
        0 => {
            let Some(self_v) =
                reflect_construct(scope, global, "EventTarget", &[], args.new_target())
            else {
                return;
            };
            let Ok(this) = Local::<v8::Object>::try_from(self_v) else {
                return;
            };
            init_base_audio_ctx(scope, global, slot_v, this);
            let pre = "Failed to construct 'OfflineAudioContext': ";
            if args.length() == 0 {
                throw_type_error(
                    scope,
                    &format!("{pre}1 argument required, but only 0 present."),
                );
                return;
            }
            if args.length() == 2 {
                throw_type_error(scope, &format!("{pre}Overload resolution failed."));
                return;
            }
            let Some(p_obj) = get_prop(scope, global, "__diting_P")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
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
                let tr = v8::Boolean::new(scope, true);
                set_prop(scope, o0, "req", tr.into());
                r0.set_index(scope, 0, s_len.into());
                r0.set_index(scope, 1, s_dbl.into());
                r0.set_index(scope, 2, o0.into());
                spec.set_index(scope, 0, r0.into());
                // ['numberOfChannels', 'unsigned long', { def: 1 }]
                let r1 = v8::Array::new(scope, 3);
                let s_nc = v8_str(scope, "numberOfChannels");
                let s_ul = v8_str(scope, "unsigned long");
                let o1 = v8::Object::new(scope);
                let v1 = v8::Integer::new(scope, 1);
                set_prop(scope, o1, "def", v1.into());
                r1.set_index(scope, 0, s_nc.into());
                r1.set_index(scope, 1, s_ul.into());
                r1.set_index(scope, 2, o1.into());
                spec.set_index(scope, 1, r1.into());
                // ['sampleRate', 'double', { req: true }]
                let r2 = v8::Array::new(scope, 3);
                let s_sr = v8_str(scope, "sampleRate");
                let o2 = v8::Object::new(scope);
                set_prop(scope, o2, "req", tr.into());
                r2.set_index(scope, 0, s_sr.into());
                r2.set_index(scope, 1, s_dbl.into());
                r2.set_index(scope, 2, o2.into());
                spec.set_index(scope, 2, r2.into());
                let Some(d) = call_method(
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
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()) else {
                    return;
                };
                (
                    get_prop(scope, d, "numberOfChannels")
                        .unwrap_or_else(|| v8::Integer::new(scope, 1).into()),
                    get_prop(scope, d, "length").unwrap_or_else(|| v8::undefined(scope).into()),
                    get_prop(scope, d, "sampleRate").unwrap_or_else(|| v8::undefined(scope).into()),
                )
            } else {
                (args.get(0), args.get(1), args.get(2))
            };
            let Some(conv) =
                get_prop(scope, p_obj, "conv").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let dpre = v8_str(scope, "Failed to construct 'OfflineAudioContext'");
            let Some(cn) = call_method(scope, conv, "double", &[ch_v, dpre.into(), oac_ctor])
                .and_then(|v| v.number_value(scope))
            else {
                return;
            };
            let Some(ln) = call_method(scope, conv, "double", &[len_v, dpre.into(), oac_ctor])
                .and_then(|v| v.number_value(scope))
            else {
                return;
            };
            let Some(rn) = call_method(scope, conv, "double", &[rate_v, dpre.into(), oac_ctor])
                .and_then(|v| v.number_value(scope))
            else {
                return;
            };
            if !(1.0..=32.0).contains(&cn) {
                throw_dom_exception(
                    scope,
                    &format!(
                        "{pre}The number of channels provided ({cn}) is outside the range [1, 32]."
                    ),
                    "NotSupportedError",
                );
                return;
            }
            if ln < 1.0 {
                throw_dom_exception(
                    scope,
                    &format!("{pre}The number of frames provided ({ln}) is less than the minimum bound (1)."),
                    "NotSupportedError",
                );
                return;
            }
            if !(3000.0..=768000.0).contains(&rn) {
                throw_dom_exception(
                    scope,
                    &format!(
                        "{pre}The sampleRate provided ({rn}) is outside the range [3000, 768000]."
                    ),
                    "NotSupportedError",
                );
                return;
            }
            if let Some(b) = ctx_bag(scope, slot_v, this.into()) {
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
            if let Some(b) = ctx_bag(scope, slot_v, args.this().into()) {
                if let Some(v) = get_prop(scope, b, "oncomplete") {
                    rv.set(v);
                }
            }
        }
        2 => {
            if let Some(b) = ctx_bag(scope, slot_v, args.this().into()) {
                set_prop(scope, b, "oncomplete", args.get(0));
            }
        }
        3 => {
            if let Some(b) = ctx_bag(scope, slot_v, args.this().into()) {
                if let Some(v) = get_prop(scope, b, "length") {
                    rv.set(v);
                }
            }
        }
        4 => {
            ctx_set_state(scope, global, slot_v, args.this(), "running");
            if let Some(pc) = get_prop(scope, global, "Promise")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(pr) = call_method(scope, pc, "resolve", &[]) {
                    rv.set(pr);
                }
            }
        }
        5 => {
            // startRendering()
            let this = args.this();
            let Some(b) = ctx_bag(scope, slot_v, this.into()) else {
                return;
            };
            let nc = get_prop(scope, b, "numberOfChannels")
                .unwrap_or_else(|| v8::Integer::new(scope, 1).into());
            let blen =
                get_prop(scope, b, "length").unwrap_or_else(|| v8::Integer::new(scope, 0).into());
            let bsr = get_prop(scope, b, "sampleRate")
                .unwrap_or_else(|| v8::Number::new(scope, 44100.0).into());
            let Some(buf_v) = call_method(scope, this, "createBuffer", &[nc, blen, bsr]) else {
                return;
            };
            let has_graph = get_prop(scope, b, "__graph")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
                || get_prop(scope, b, "__toDest")
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false);
            if has_graph {
                if let Ok(buf) = Local::<v8::Object>::try_from(buf_v) {
                    v8::tc_scope!(let tc, scope);
                    let z = v8::Integer::new(tc, 0);
                    if let Some(ch0) = call_method(tc, buf, "getChannelData", &[z.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let ch_len = get_prop(tc, ch0, "length")
                            .and_then(|v| v.uint32_value(tc))
                            .unwrap_or(0);
                        let sr = bsr
                            .number_value(tc)
                            .filter(|&x| !x.is_nan() && x != 0.0)
                            .unwrap_or(44100.0);
                        let thr = fp_num(tc, global, "compThreshold", -24.0);
                        let ratio = fp_num(tc, global, "compRatio", 12.0).max(1.0);
                        // Precompute 256-entry persona rand table so loop stays fast in Rust!
                        let mut rands = [0.0_f64; 256];
                        for (j, slot) in rands.iter_mut().enumerate() {
                            let seed = v8::Integer::new(tc, 800 + j as i32);
                            *slot = call_global(tc, global, "_fpRand", &[seed.into()])
                                .and_then(|v| v.number_value(tc))
                                .unwrap_or(0.0);
                        }
                        for i in 0..ch_len {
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
                            let sv = v8::Number::new(tc, s);
                            ch0.set_index(tc, i, sv.into());
                        }
                        let num_ch = get_prop(tc, buf, "numberOfChannels")
                            .and_then(|v| v.uint32_value(tc))
                            .unwrap_or(1);
                        for c in 1..num_ch {
                            let cv = v8::Integer::new_from_unsigned(tc, c);
                            if let Some(chc) = call_method(tc, buf, "getChannelData", &[cv.into()])
                                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            {
                                let _ = call_method(tc, chc, "set", &[ch0.into()]);
                            }
                        }
                    }
                    if tc.has_caught() {
                        tc.reset();
                    }
                }
            }
            let mcfg = v8::Array::new(scope, 4);
            let k1 = v8::Integer::new(scope, 1);
            mcfg.set_index(scope, 0, k1.into());
            mcfg.set_index(scope, 1, slot_v);
            mcfg.set_index(scope, 2, this.into());
            mcfg.set_index(scope, 3, buf_v);
            if let Some(cb) = make_native_fn(scope, cb_ctx_statechange_mt, "", 0, Some(mcfg.into()))
            {
                if let Some(pc) = get_prop(scope, global, "Promise")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(p) = call_method(scope, pc, "resolve", &[])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if let Some(out) = call_method(scope, p, "then", &[cb.into()]) {
                            rv.set(out);
                        }
                    }
                }
            }
        }
        6 => {
            // suspend(time)
            if args.get(0).is_undefined() {
                throw_type_error(
                    scope,
                    "Failed to execute 'suspend' on 'OfflineAudioContext': 1 argument required, but only 0 present.",
                );
                return;
            }
            let t = args.get(0).number_value(scope).unwrap_or(f64::NAN);
            if !t.is_finite() {
                throw_type_error(
                    scope,
                    "Failed to execute 'suspend' on 'OfflineAudioContext': The provided double value is non-finite.",
                );
                return;
            }
            if let Some(pc) = get_prop(scope, global, "Promise")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(pr) = call_method(scope, pc, "resolve", &[]) {
                    rv.set(pr);
                }
            }
        }
        _ => {}
    }
}

fn mk_op_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: Local<'_, v8::Value>,
    op: i32,
) -> Local<'s, v8::Value> {
    let a = v8::Array::new(scope, 2);
    a.set_index(scope, 0, slot);
    let ov = v8::Integer::new(scope, op);
    a.set_index(scope, 1, ov.into());
    alloc_patch_slot(scope, global, a.into())
}

pub(super) fn install_audio_contexts<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let state = v8::Array::new(scope, 4);
    for idx in [ST_AN_STATE, ST_AB_BAG, ST_CTX_BAG, ST_OAC_EV_BUF] {
        let wm = new_weak_map(scope, global)?;
        state.set_index(scope, idx, wm.into());
    }
    let slot = alloc_patch_slot(scope, global, state.into());

    if let Some(an_wm) = state.get_index(scope, ST_AN_STATE) {
        let k = v8_str(scope, "__diting_anState");
        let _ = global.define_own_property(scope, k.into(), an_wm, PropertyAttribute::DONT_ENUM);
    }
    if let Some(cf) = make_native_fn(scope, cb_an_connect, "connect", 1, Some(slot)) {
        let k = v8_str(scope, "__diting_anConnect");
        let _ =
            global.define_own_property(scope, k.into(), cf.into(), PropertyAttribute::DONT_ENUM);
    }

    // AudioBuffer
    if let Some((ctor, proto)) =
        build_iface(scope, global, "AudioBuffer", 1, cb_ab_ctor, Some(slot))
    {
        for (name, op) in [
            ("length", 0),
            ("duration", 1),
            ("sampleRate", 2),
            ("numberOfChannels", 3),
        ] {
            let os = mk_op_slot(scope, global, slot, op);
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
            let os = mk_op_slot(scope, global, slot, op);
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
        Some(slot),
    ) {
        for (name, gop, sop) in [
            ("destination", 0, None),
            ("sampleRate", 1, None),
            ("currentTime", 2, None),
            ("listener", 3, None),
            ("state", 4, None),
            ("onstatechange", 5, Some(6)),
        ] {
            let gos = mk_op_slot(scope, global, slot, gop);
            let gn = format!("get {name}");
            if let Some(gf) = make_native_fn(scope, cb_bac_acc, &gn, 0, Some(gos)) {
                let sf = sop.and_then(|so| {
                    let sos = mk_op_slot(scope, global, slot, so);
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
            let os = mk_op_slot(scope, global, slot, op);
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
        Some(slot),
    ) {
        for (name, gop, sop) in [
            ("baseLatency", 0, None),
            ("outputLatency", 1, None),
            ("onerror", 2, Some(3)),
        ] {
            let gos = mk_op_slot(scope, global, slot, gop);
            let gn = format!("get {name}");
            if let Some(gf) = make_native_fn(scope, cb_ac_acc_method, &gn, 0, Some(gos)) {
                let sf = sop.and_then(|so| {
                    let sos = mk_op_slot(scope, global, slot, so);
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
            let os = mk_op_slot(scope, global, slot, op);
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
    let oac_ctor_slot = mk_op_slot(scope, global, slot, 0);
    if let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "OfflineAudioContext",
        1,
        "BaseAudioContext",
        cb_oac_ctor_method,
        Some(oac_ctor_slot),
    ) {
        let g1 = mk_op_slot(scope, global, slot, 1);
        let s2 = mk_op_slot(scope, global, slot, 2);
        if let (Some(gf), Some(sf)) = (
            make_native_fn(scope, cb_oac_ctor_method, "get oncomplete", 0, Some(g1)),
            make_native_fn(scope, cb_oac_ctor_method, "set oncomplete", 1, Some(s2)),
        ) {
            def_acc_on(scope, global, proto, "oncomplete", gf, Some(sf));
        }
        let g3 = mk_op_slot(scope, global, slot, 3);
        if let Some(gf) = make_native_fn(scope, cb_oac_ctor_method, "get length", 0, Some(g3)) {
            def_acc_on(scope, global, proto, "length", gf, None);
        }
        for (name, len, op) in [
            ("resume", 0, 4),
            ("startRendering", 0, 5),
            ("suspend", 1, 6),
        ] {
            let os = mk_op_slot(scope, global, slot, op);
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

    Some(slot)
}
