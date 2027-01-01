//! Native WebIDL `AudioParam`, `AudioListener`, `AudioNode`, and `AudioBuffer`.
//! Split partner of `audio_ctx_d1n.rs` and `audio_speech_d1n.rs`.

use super::audio_ctx::{BiquadFilterType, OscillatorType, ParamSlot};
use super::audio_ctx_live::{
    close_and_remove_context, lookup_context, register_context, track_node_wrapper,
};
use super::audio_engine::{AudioBufferPcm, AudioContextEngine, NodeId};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_f64, idx_u32, priv_get, priv_get_obj, priv_get_val_obj, priv_set,
    priv_set_val, prop_arr, prop_bool, prop_f64, prop_fn, prop_obj, prop_u32, set_prop_bool,
    set_prop_str, webidl_cb,
};
use crate::webidl::core::value_families::{call_method, object_create, reflect_construct};
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use std::sync::Arc;
use v8::{Local, PropertyAttribute};

pub(crate) const PRIV_AN_STATE: &[u8] = b"diting#an_state";
const PRIV_AB_BAG: &[u8] = b"diting#ab_bag";
const PRIV_AUDIO_CTX_BAG: &[u8] = b"diting#audio_ctx_bag";
pub(crate) const PRIV_OAC_EV_BUF: &[u8] = b"diting#oac_ev_buf";
const PRIV_AN_DSP: &[u8] = b"diting#an_dsp";
const PRIV_AN_PROP_BAG: &[u8] = b"diting#an_prop_bag";
const PRIV_AP_VAL: &[u8] = b"diting#ap_val";
const PRIV_AP_BIND: &[u8] = b"diting#ap_bind";
const PRIV_AN_DISC_WIRED: &[u8] = b"diting#an_disc_wired";

crate::webidl::core::v8_util::ext_refs!(=>
    cb_audio_param_fn, cb_an_connect, cb_ab_ctor, cb_ab_acc, cb_ab_method,
    cb_an_disconnect, cb_node_prop, cb_src_ctrl,
);

pub(crate) fn def_non_enum(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let k = v8_str(scope, name);
    let _ = obj.define_own_property(scope, k.into(), val, PropertyAttribute::DONT_ENUM);
}

pub(crate) fn def_acc_on(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    name: &str,
    getter: Local<'_, v8::Function>,
    setter: Option<Local<'_, v8::Function>>,
) {
    let Some(oc) = prop_obj(scope, global, "Object") else {
        return;
    };
    let desc = v8::Object::new(scope);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "get", getter.into());
    if let Some(sf) = setter {
        set_prop(scope, desc, "set", sf.into());
    }
    set_prop(scope, desc, "enumerable", tr.into());
    set_prop(scope, desc, "configurable", tr.into());
    let k = v8_str(scope, name);
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[proto.into(), k.into(), desc.into()],
    );
}

fn def_non_enum_acc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
    name: &str,
    getter: Local<'_, v8::Function>,
    setter: Option<Local<'_, v8::Function>>,
) {
    let Some(oc) = prop_obj(scope, global, "Object") else {
        return;
    };
    let desc = v8::Object::new(scope);
    let fl = v8::Boolean::new(scope, false);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "get", getter.into());
    if let Some(sf) = setter {
        set_prop(scope, desc, "set", sf.into());
    }
    set_prop(scope, desc, "enumerable", fl.into());
    set_prop(scope, desc, "configurable", tr.into());
    let k = v8_str(scope, name);
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[obj.into(), k.into(), desc.into()],
    );
}

/// Bind a live [`AudioContextEngine`] to a constructed `AudioContext` and its destination node.
pub(crate) fn init_live_audio_context_dsp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Object>,
) {
    let Some(b) = ctx_bag(scope, ctx.into()) else {
        return;
    };
    let ctx_id = register_context(scope);
    let id_v = v8::Number::new(scope, ctx_id as f64);
    set_prop(scope, b, "__dspCtxId", id_v.into());
    if let Some(dest) = prop_obj(scope, b, "destination") {
        set_node_dsp(
            scope,
            dest,
            ctx_id,
            NodeId::DESTINATION,
            "AudioDestinationNode",
        );
    }
    ensure_audio_node_disconnect(scope, global);
}

/// Ensure `AudioNode.prototype.disconnect` invokes our DSP graph disconnect handler
/// while preserving exact prototype property order and attributes.
pub(crate) fn ensure_audio_node_disconnect(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let Some(anp) = prop_obj(scope, global, "AudioNode")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
    else {
        return;
    };
    if priv_get(scope, anp, PRIV_AN_DISC_WIRED).is_some() {
        return;
    }
    if let Some(f) = make_native_fn(scope, cb_an_disconnect, "disconnect", 0, None) {
        let k = v8_str(scope, "disconnect");
        let _ = anp.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        let tr = v8::Boolean::new(scope, true);
        priv_set(scope, anp, PRIV_AN_DISC_WIRED, tr.into());
    }
}

pub(crate) fn ctx_dsp_id(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<'_, v8::Value>,
) -> Option<u64> {
    let b = priv_get_val_obj(scope, ctx, PRIV_AUDIO_CTX_BAG)?;
    let n = prop_f64(scope, b, "__dspCtxId")?;
    (n.is_finite() && n >= 1.0).then_some(n as u64)
}

pub(crate) fn ctx_dsp_engine(
    scope: &mut v8::PinScope<'_, '_>,
    ctx: Local<'_, v8::Value>,
) -> Option<Arc<AudioContextEngine>> {
    let cid = ctx_dsp_id(scope, ctx)?;
    lookup_context(scope, cid)
}

pub(crate) fn close_ctx_dsp(scope: &mut v8::PinScope<'_, '_>, ctx: Local<'_, v8::Value>) {
    if let Some(cid) = ctx_dsp_id(scope, ctx) {
        close_and_remove_context(scope, cid);
    }
}

fn set_node_dsp(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Object>,
    ctx_id: u64,
    node_id: NodeId,
    ctor_name: &str,
) {
    let arr = v8::Array::new(scope, 3);
    let cv = v8::Number::new(scope, ctx_id as f64);
    let nv = v8::Integer::new_from_unsigned(scope, node_id.0);
    let tv = v8_str(scope, ctor_name);
    arr.set_index(scope, 0, cv.into());
    arr.set_index(scope, 1, nv.into());
    arr.set_index(scope, 2, tv.into());
    priv_set(scope, node, PRIV_AN_DSP, arr.into());
}

fn get_node_dsp(
    scope: &mut v8::PinScope<'_, '_>,
    node: Local<'_, v8::Value>,
) -> Option<(u64, NodeId, String)> {
    let obj = as_obj(node)?;
    let arr = priv_get(scope, obj, PRIV_AN_DSP).and_then(as_arr)?;
    let cid = idx_f64(scope, arr, 0)? as u64;
    let nid = NodeId(idx_u32(scope, arr, 1)?);
    let kind = arr
        .get_index(scope, 2)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    Some((cid, nid, kind))
}

fn bind_param_dsp(
    scope: &mut v8::PinScope<'_, '_>,
    param_val: Local<'_, v8::Value>,
    ctx_id: u64,
    node_id: NodeId,
    slot: ParamSlot,
    eng: &AudioContextEngine,
) {
    let Some(po) = as_obj(param_val) else {
        return;
    };
    let arr = v8::Array::new(scope, 3);
    let cv = v8::Number::new(scope, ctx_id as f64);
    let nv = v8::Integer::new_from_unsigned(scope, node_id.0);
    let sv = v8::Integer::new_from_unsigned(scope, slot as u32);
    arr.set_index(scope, 0, cv.into());
    arr.set_index(scope, 1, nv.into());
    arr.set_index(scope, 2, sv.into());
    priv_set(scope, po, PRIV_AP_BIND, arr.into());
    if let Some(v) = priv_get(scope, po, PRIV_AP_VAL).and_then(|x| x.number_value(scope)) {
        eng.with_param_mut(node_id, slot, |p, _| p.set_value(v));
    }
}

fn get_param_dsp(
    scope: &mut v8::PinScope<'_, '_>,
    param: Local<'_, v8::Object>,
) -> Option<(u64, NodeId, ParamSlot)> {
    let arr = priv_get(scope, param, PRIV_AP_BIND).and_then(as_arr)?;
    let cid = idx_f64(scope, arr, 0)? as u64;
    let nid = NodeId(idx_u32(scope, arr, 1)?);
    let slot = ParamSlot::from_u8(idx_u32(scope, arr, 2)? as u8)?;
    Some((cid, nid, slot))
}

fn extract_audio_buffer_pcm(
    scope: &mut v8::PinScope<'_, '_>,
    buf_val: Local<'_, v8::Value>,
) -> Option<Arc<AudioBufferPcm>> {
    let buf_obj = as_obj(buf_val)?;
    let bag = priv_get_obj(scope, buf_obj, PRIV_AB_BAG)?;
    let chs = prop_arr(scope, bag, "ch")?;
    let len = prop_u32(scope, bag, "len").unwrap_or(0) as usize;
    let sr = prop_f64(scope, bag, "sr").unwrap_or(48_000.0);
    let num_ch = chs.length().min(2);
    if len == 0 || num_ch == 0 {
        return None;
    }
    let mut channels = Vec::with_capacity(num_ch as usize);
    for c in 0..num_ch {
        let Some(ch_v) = chs.get_index(scope, c).and_then(as_obj) else {
            continue;
        };
        let mut samples = vec![0.0f32; len];
        if let Ok(f32_arr) = Local::<v8::Float32Array>::try_from(ch_v)
            && let Some(ab) = f32_arr.buffer(scope)
        {
            let store = ab.get_backing_store();
            let base = f32_arr.byte_offset();
            let count = (f32_arr.byte_length() / 4).min(len);
            for (i, dst) in samples.iter_mut().enumerate().take(count) {
                let off = base + i * 4;
                if off + 3 < store.len() {
                    let b = [
                        store[off].get(),
                        store[off + 1].get(),
                        store[off + 2].get(),
                        store[off + 3].get(),
                    ];
                    *dst = f32::from_ne_bytes(b);
                }
            }
        } else {
            for (i, dst) in samples.iter_mut().enumerate() {
                *dst = ch_v
                    .get_index(scope, i as u32)
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0) as f32;
            }
        }
        channels.push(samples);
    }
    if channels.is_empty() {
        return None;
    }
    Some(Arc::new(AudioBufferPcm {
        sample_rate: sr,
        channels,
        length: len,
    }))
}

fn read_curve_values(scope: &mut v8::PinScope<'_, '_>, val: Local<'_, v8::Value>) -> Vec<f32> {
    let Some(obj) = as_obj(val) else {
        return Vec::new();
    };
    let len = prop_u32(scope, obj, "length").unwrap_or(0).min(65_536) as usize;
    let mut out = Vec::with_capacity(len);
    for i in 0..len {
        let s = obj
            .get_index(scope, i as u32)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0) as f32;
        out.push(if s.is_finite() { s } else { 0.0 });
    }
    out
}

// AudioParam methods & value accessor:
// 0=setValueAtTime, 1=linearRampToValueAtTime, 2=exponentialRampToValueAtTime,
// 3=setTargetAtTime, 4=setValueCurveAtTime, 5=cancelScheduledValues,
// 6=cancelAndHoldAtTime, 7=get value, 8=set value
webidl_cb!(pub(crate) fn cb_audio_param_fn(scope, args, mut rv) {
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);
    match op {
        7 => {
            // get value
            if let Some((cid, nid, slot)) = get_param_dsp(scope, this)
                && let Some(eng) = lookup_context(scope, cid)
                && let Some(v) = eng.get_param_value(nid, slot)
            {
                rv.set_double(v);
                return;
            }
            if let Some(v) = priv_get(scope, this, PRIV_AP_VAL) {
                rv.set(v);
            } else {
                rv.set_double(0.0);
            }
            return;
        }
        8 => {
            // set value
            if let Some(num) = args.get(0).number_value(scope)
                && num.is_finite()
            {
                let nv = v8::Number::new(scope, num);
                priv_set(scope, this, PRIV_AP_VAL, nv.into());
                if let Some((cid, nid, slot)) = get_param_dsp(scope, this)
                    && let Some(eng) = lookup_context(scope, cid)
                {
                    eng.with_param_mut(nid, slot, |p, _| p.set_value(num));
                }
            }
            return;
        }
        0 => {
            // setValueAtTime(value, startTime)
            if let Some(v) = args.get(0).number_value(scope)
                && v.is_finite()
            {
                let nv = v8::Number::new(scope, v);
                priv_set(scope, this, PRIV_AP_VAL, nv.into());
                let t = args.get(1).number_value(scope).unwrap_or(0.0);
                if let Some((cid, nid, slot)) = get_param_dsp(scope, this)
                    && let Some(eng) = lookup_context(scope, cid)
                {
                    eng.with_param_mut(nid, slot, |p, _| p.set_value_at_time(v, t));
                }
            }
        }
        1 => {
            // linearRampToValueAtTime(value, endTime)
            if let (Some(v), Some(t)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
            ) && let Some((cid, nid, slot)) = get_param_dsp(scope, this)
                && let Some(eng) = lookup_context(scope, cid)
            {
                eng.with_param_mut(nid, slot, |p, now| p.linear_ramp_to_value_at_time(v, t, now));
            }
        }
        2 => {
            // exponentialRampToValueAtTime(value, endTime)
            if let (Some(v), Some(t)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
            ) && let Some((cid, nid, slot)) = get_param_dsp(scope, this)
                && let Some(eng) = lookup_context(scope, cid)
            {
                eng.with_param_mut(nid, slot, |p, now| {
                    p.exponential_ramp_to_value_at_time(v, t, now);
                });
            }
        }
        3 => {
            // setTargetAtTime(target, startTime, timeConstant)
            if let (Some(target), Some(t), Some(tau)) = (
                args.get(0).number_value(scope),
                args.get(1).number_value(scope),
                args.get(2).number_value(scope),
            ) && let Some((cid, nid, slot)) = get_param_dsp(scope, this)
                && let Some(eng) = lookup_context(scope, cid)
            {
                eng.with_param_mut(nid, slot, |p, _| p.set_target_at_time(target, t, tau));
            }
        }
        4 => {
            // setValueCurveAtTime(values, startTime, duration)
            let vals = read_curve_values(scope, args.get(0));
            if !vals.is_empty()
                && let (Some(t), Some(dur)) = (
                    args.get(1).number_value(scope),
                    args.get(2).number_value(scope),
                )
                && let Some((cid, nid, slot)) = get_param_dsp(scope, this)
                && let Some(eng) = lookup_context(scope, cid)
            {
                eng.with_param_mut(nid, slot, |p, _| p.set_value_curve_at_time(vals, t, dur));
            }
        }
        5 => {
            // cancelScheduledValues(cancelTime)
            if let Some(t) = args.get(0).number_value(scope)
                && let Some((cid, nid, slot)) = get_param_dsp(scope, this)
                && let Some(eng) = lookup_context(scope, cid)
            {
                eng.with_param_mut(nid, slot, |p, _| p.cancel_scheduled_values(t));
            }
        }
        6 => {
            // cancelAndHoldAtTime(cancelTime)
            if let Some(t) = args.get(0).number_value(scope)
                && let Some((cid, nid, slot)) = get_param_dsp(scope, this)
                && let Some(eng) = lookup_context(scope, cid)
            {
                eng.with_param_mut(nid, slot, |p, _| p.cancel_and_hold_at_time(t));
            }
        }
        _ => {}
    }
    rv.set(this.into());
});

// Node synced property accessors:
// 0=get type, 1=set type, 2=get buffer, 3=set buffer,
// 4=get loop, 5=set loop, 6=get loopStart, 7=set loopStart,
// 8=get loopEnd, 9=set loopEnd
webidl_cb!(pub(crate) fn cb_node_prop(scope, args, mut rv) {
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let bag = match priv_get_obj(scope, this, PRIV_AN_PROP_BAG) {
        Some(b) => b,
        None => {
            let b = v8::Object::new(scope);
            priv_set(scope, this, PRIV_AN_PROP_BAG, b.into());
            b
        }
    };
    match op {
        0 => rv_opt(&mut rv, get_prop(scope, bag, "type")),
        1 => {
            let s = args.get(0).to_rust_string_lossy(scope);
            if let Some((cid, nid, kind)) = get_node_dsp(scope, this.into()) {
                match kind.as_str() {
                    "OscillatorNode" => {
                        if let Some(ot) = OscillatorType::from_str(&s) {
                            set_prop_str(scope, bag, "type", ot.as_str());
                            if let Some(eng) = lookup_context(scope, cid) {
                                eng.set_oscillator_type(nid, ot);
                            }
                        }
                    }
                    "BiquadFilterNode" => {
                        if let Some(bt) = BiquadFilterType::from_str(&s) {
                            set_prop_str(scope, bag, "type", bt.as_str());
                            if let Some(eng) = lookup_context(scope, cid) {
                                eng.set_biquad_type(nid, bt);
                            }
                        }
                    }
                    _ => set_prop_str(scope, bag, "type", &s),
                }
            } else {
                set_prop_str(scope, bag, "type", &s);
            }
        }
        2 => rv_opt(&mut rv, get_prop(scope, bag, "buffer")),
        3 => {
            let val = args.get(0);
            if val.is_null_or_undefined() {
                let nl = v8::null(scope);
                set_prop(scope, bag, "buffer", nl.into());
                if let Some((cid, nid, _)) = get_node_dsp(scope, this.into())
                    && let Some(eng) = lookup_context(scope, cid)
                {
                    eng.set_buffer_source_buffer(nid, None);
                }
            } else {
                set_prop(scope, bag, "buffer", val);
                if let Some((cid, nid, _)) = get_node_dsp(scope, this.into())
                    && let Some(eng) = lookup_context(scope, cid)
                {
                    let pcm = extract_audio_buffer_pcm(scope, val);
                    eng.set_buffer_source_buffer(nid, pcm);
                }
            }
        }
        4 => rv_opt(&mut rv, get_prop(scope, bag, "loop")),
        5 => {
            let b = args.get(0).boolean_value(scope);
            set_prop_bool(scope, bag, "loop", b);
            if let Some((cid, nid, _)) = get_node_dsp(scope, this.into())
                && let Some(eng) = lookup_context(scope, cid)
            {
                eng.set_buffer_source_loop(nid, Some(b), None, None);
            }
        }
        6 => rv_opt(&mut rv, get_prop(scope, bag, "loopStart")),
        7 => {
            if let Some(v) = args.get(0).number_value(scope)
                && v.is_finite()
            {
                let nv = v8::Number::new(scope, v);
                set_prop(scope, bag, "loopStart", nv.into());
                if let Some((cid, nid, _)) = get_node_dsp(scope, this.into())
                    && let Some(eng) = lookup_context(scope, cid)
                {
                    eng.set_buffer_source_loop(nid, None, Some(v), None);
                }
            }
        }
        8 => rv_opt(&mut rv, get_prop(scope, bag, "loopEnd")),
        9 => {
            if let Some(v) = args.get(0).number_value(scope)
                && v.is_finite()
            {
                let nv = v8::Number::new(scope, v);
                set_prop(scope, bag, "loopEnd", nv.into());
                if let Some((cid, nid, _)) = get_node_dsp(scope, this.into())
                    && let Some(eng) = lookup_context(scope, cid)
                {
                    eng.set_buffer_source_loop(nid, None, None, Some(v));
                }
            }
        }
        _ => {}
    }
});

// Scheduled source node controls: 0=start(when, offset?, duration?), 1=stop(when?)
webidl_cb!(pub(crate) fn cb_src_ctrl(scope, args) {
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let Some((cid, nid, kind)) = get_node_dsp(scope, this.into()) else {
        return;
    };
    let Some(eng) = lookup_context(scope, cid) else {
        return;
    };
    let when = if args.length() >= 1 && !args.get(0).is_undefined() {
        args.get(0).number_value(scope).unwrap_or(0.0)
    } else {
        0.0
    };
    match op {
        0 => {
            if kind == "AudioBufferSourceNode" {
                if let Some(bag) = priv_get_obj(scope, this, PRIV_AN_PROP_BAG) {
                    if let Some(buf_v) = get_prop(scope, bag, "buffer")
                        && !buf_v.is_null_or_undefined()
                    {
                        let pcm = extract_audio_buffer_pcm(scope, buf_v);
                        eng.set_buffer_source_buffer(nid, pcm);
                    }
                    let looping = prop_bool(scope, bag, "loop");
                    let ls = prop_f64(scope, bag, "loopStart").unwrap_or(0.0);
                    let le = prop_f64(scope, bag, "loopEnd").unwrap_or(0.0);
                    eng.set_buffer_source_loop(nid, Some(looping), Some(ls), Some(le));
                }
                let offset = if args.length() >= 2 && !args.get(1).is_undefined() {
                    args.get(1).number_value(scope)
                } else {
                    None
                };
                let duration = if args.length() >= 3 && !args.get(2).is_undefined() {
                    args.get(2).number_value(scope)
                } else {
                    None
                };
                eng.start_source(nid, when, offset, duration);
            } else {
                eng.start_source(nid, when, None, None);
            }
        }
        1 => {
            eng.stop_source(nid, when);
        }
        _ => {}
    }
});

webidl_cb!(pub(crate) fn cb_an_disconnect(scope, args) {
    let this = args.this();
    let Some((cid, src_nid, _)) = get_node_dsp(scope, this.into()) else {
        return;
    };
    let Some(eng) = lookup_context(scope, cid) else {
        return;
    };
    let dst = if args.length() >= 1 && !args.get(0).is_undefined() {
        get_node_dsp(scope, args.get(0))
            .filter(|(dcid, _, _)| *dcid == cid)
            .map(|(_, dnid, _)| dnid)
    } else {
        None
    };
    eng.disconnect(src_nid, dst);
});

pub(crate) fn make_audio_param<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: f64,
    min: Option<f64>,
    max: Option<f64>,
) -> Local<'s, v8::Object> {
    const FLT_MAX: f64 = 3.4028234663852886e38;
    let proto = prop_obj(scope, global, "AudioParam")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj);
    let o = proto
        .and_then(|p| object_create(scope, p))
        .unwrap_or_else(|| v8::Object::new(scope));
    let vv = v8::Number::new(scope, value);
    let ar = v8_str(scope, "a-rate");
    let minv = v8::Number::new(scope, min.unwrap_or(-FLT_MAX));
    let maxv = v8::Number::new(scope, max.unwrap_or(FLT_MAX));
    priv_set(scope, o, PRIV_AP_VAL, vv.into());
    let d7 = v8::Integer::new(scope, 7);
    let d8 = v8::Integer::new(scope, 8);
    if let (Some(gf), Some(sf)) = (
        make_native_fn(scope, cb_audio_param_fn, "get value", 0, Some(d7.into())),
        make_native_fn(scope, cb_audio_param_fn, "set value", 1, Some(d8.into())),
    ) {
        def_non_enum_acc(scope, global, o, "value", gf, Some(sf));
    } else {
        def_non_enum(scope, o, "value", vv.into());
    }
    def_non_enum(scope, o, "automationRate", ar.into());
    def_non_enum(scope, o, "defaultValue", vv.into());
    def_non_enum(scope, o, "minValue", minv.into());
    def_non_enum(scope, o, "maxValue", maxv.into());
    for (name, arity, op) in [
        ("setValueAtTime", 2, 0),
        ("linearRampToValueAtTime", 2, 1),
        ("exponentialRampToValueAtTime", 2, 2),
        ("setTargetAtTime", 3, 3),
        ("setValueCurveAtTime", 3, 4),
        ("cancelScheduledValues", 1, 5),
        ("cancelAndHoldAtTime", 1, 6),
    ] {
        let dv = v8::Integer::new(scope, op);
        if let Some(f) = make_native_fn(scope, cb_audio_param_fn, name, arity, Some(dv.into())) {
            def_non_enum(scope, o, name, f.into());
        }
    }
    o
}

pub(crate) fn make_audio_listener<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let proto = prop_obj(scope, global, "AudioListener")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj);
    let o = proto
        .and_then(|p| object_create(scope, p))
        .unwrap_or_else(|| v8::Object::new(scope));
    for (name, val) in [
        ("positionX", 0.0),
        ("positionY", 0.0),
        ("positionZ", 0.0),
        ("forwardX", 0.0),
        ("forwardY", 0.0),
        ("forwardZ", -1.0),
        ("upX", 0.0),
        ("upY", 1.0),
        ("upZ", 0.0),
    ] {
        let p = make_audio_param(scope, global, val, None, None);
        def_non_enum(scope, o, name, p.into());
    }
    for name in ["setPosition", "setOrientation"] {
        if let Some(f) = make_native_fn(scope, crate::webidl::core::v8_util::cb_noop, name, 0, None)
        {
            def_non_enum(scope, o, name, f.into());
        }
    }
    o
}

pub(crate) fn ctx_bag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(existing) = priv_get_val_obj(scope, ctx, PRIV_AUDIO_CTX_BAG) {
        return Some(existing);
    }
    let b = v8::Object::new(scope);
    priv_set_val(scope, ctx, PRIV_AUDIO_CTX_BAG, b.into());
    Some(b)
}

pub(crate) fn make_audio_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Value>,
    ctor_name: Option<&str>,
    extra: &[(&str, Local<'_, v8::Value>)],
) -> Option<Local<'s, v8::Object>> {
    let an_proto = prop_obj(scope, global, "AudioNode")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj);
    let et_proto = prop_obj(scope, global, "EventTarget")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj);
    let ctor_obj = ctor_name
        .and_then(|cn| get_prop(scope, global, cn))
        .and_then(as_obj);
    let proto = ctor_obj
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
        .or(an_proto)
        .or(et_proto);
    let new_target: Local<v8::Value> = ctor_obj
        .map(Into::into)
        .or_else(|| get_prop(scope, global, "Object"))?;
    let inst_v = reflect_construct(scope, global, "EventTarget", &[], new_target)?;
    let o = as_obj(inst_v)?;
    if let Some(p) = proto {
        let _ = o.set_prototype(scope, p.into());
    }
    let st = v8::Object::new(scope);
    let v2 = v8::Integer::new(scope, 2);
    let v1 = v8::Integer::new(scope, 1);
    let max_s = v8_str(scope, "max");
    let spk_s = v8_str(scope, "speakers");
    set_prop(scope, st, "context", ctx);
    set_prop(scope, st, "channelCount", v2.into());
    set_prop(scope, st, "channelCountMode", max_s.into());
    set_prop(scope, st, "channelInterpretation", spk_s.into());
    set_prop(scope, st, "numberOfInputs", v1.into());
    set_prop(scope, st, "numberOfOutputs", v1.into());
    let mut prop_bag: Option<Local<v8::Object>> = None;
    let cname = ctor_name.unwrap_or("");
    let is_synced_type = matches!(cname, "OscillatorNode" | "BiquadFilterNode");
    let is_buf_src = cname == "AudioBufferSourceNode";
    let is_sched_src = matches!(
        cname,
        "OscillatorNode" | "AudioBufferSourceNode" | "ConstantSourceNode"
    );

    for &(k, v) in extra {
        if matches!(
            k,
            "context"
                | "channelCount"
                | "channelCountMode"
                | "channelInterpretation"
                | "numberOfInputs"
                | "numberOfOutputs"
        ) {
            set_prop(scope, st, k, v);
        } else if is_synced_type && k == "type" {
            let pb = *prop_bag.get_or_insert_with(|| v8::Object::new(scope));
            set_prop(scope, pb, "type", v);
            let d0 = v8::Integer::new(scope, 0);
            let d1 = v8::Integer::new(scope, 1);
            if let (Some(gf), Some(sf)) = (
                make_native_fn(scope, cb_node_prop, "get type", 0, Some(d0.into())),
                make_native_fn(scope, cb_node_prop, "set type", 1, Some(d1.into())),
            ) {
                def_non_enum_acc(scope, global, o, "type", gf, Some(sf));
            } else {
                def_non_enum(scope, o, k, v);
            }
        } else if is_buf_src && matches!(k, "buffer" | "loop" | "loopStart" | "loopEnd") {
            let pb = *prop_bag.get_or_insert_with(|| v8::Object::new(scope));
            set_prop(scope, pb, k, v);
            let (gop, sop) = match k {
                "buffer" => (2, 3),
                "loop" => (4, 5),
                "loopStart" => (6, 7),
                _ => (8, 9),
            };
            let gd = v8::Integer::new(scope, gop);
            let sd = v8::Integer::new(scope, sop);
            let gn = format!("get {k}");
            let sn = format!("set {k}");
            if let (Some(gf), Some(sf)) = (
                make_native_fn(scope, cb_node_prop, &gn, 0, Some(gd.into())),
                make_native_fn(scope, cb_node_prop, &sn, 1, Some(sd.into())),
            ) {
                def_non_enum_acc(scope, global, o, k, gf, Some(sf));
            } else {
                def_non_enum(scope, o, k, v);
            }
        } else if is_sched_src && (k == "start" || k == "stop") {
            let op = if k == "start" { 0 } else { 1 };
            let dv = v8::Integer::new(scope, op);
            if let Some(f) = make_native_fn(scope, cb_src_ctrl, k, 0, Some(dv.into())) {
                def_non_enum(scope, o, k, f.into());
            } else {
                def_non_enum(scope, o, k, v);
            }
        } else if ctor_obj.is_some() {
            def_non_enum(scope, o, k, v);
        } else {
            set_prop(scope, o, k, v);
        }
    }
    if let Some(pb) = prop_bag {
        priv_set(scope, o, PRIV_AN_PROP_BAG, pb.into());
    }
    priv_set(scope, o, PRIV_AN_STATE, st.into());

    // Wire live DSP node & AudioParam bindings if this node belongs to a live AudioContext.
    if let Some(ctx_id) = ctx_dsp_id(scope, ctx)
        && let Some(eng) = lookup_context(scope, ctx_id)
    {
        let nid = eng.create_node_for_ctor(cname);
        set_node_dsp(scope, o, ctx_id, nid, cname);
        if nid != NodeId::DESTINATION {
            track_node_wrapper(scope, ctx_id, nid, o);
        }
        for &(k, v) in extra {
            let slot = match (cname, k) {
                ("GainNode", "gain") => Some(ParamSlot::Gain),
                ("OscillatorNode", "frequency") => Some(ParamSlot::Frequency),
                ("OscillatorNode", "detune") => Some(ParamSlot::Detune),
                ("AudioBufferSourceNode", "playbackRate") => Some(ParamSlot::PlaybackRate),
                ("AudioBufferSourceNode", "detune") => Some(ParamSlot::Detune),
                ("ConstantSourceNode", "offset") => Some(ParamSlot::Offset),
                ("BiquadFilterNode", "frequency") => Some(ParamSlot::Frequency),
                ("BiquadFilterNode", "Q") => Some(ParamSlot::Q),
                ("BiquadFilterNode", "detune") => Some(ParamSlot::Detune),
                ("BiquadFilterNode", "gain") => Some(ParamSlot::Gain),
                ("DynamicsCompressorNode", "threshold") => Some(ParamSlot::Threshold),
                ("DynamicsCompressorNode", "knee") => Some(ParamSlot::Knee),
                ("DynamicsCompressorNode", "ratio") => Some(ParamSlot::Ratio),
                ("DynamicsCompressorNode", "attack") => Some(ParamSlot::Attack),
                ("DynamicsCompressorNode", "release") => Some(ParamSlot::Release),
                ("StereoPannerNode", "pan") => Some(ParamSlot::Pan),
                _ => None,
            };
            if let Some(ps) = slot {
                bind_param_dsp(scope, v, ctx_id, nid, ps, &eng);
            }
        }
    }
    Some(o)
}

webidl_cb!(pub(crate) fn cb_an_connect(scope, args, mut rv) {
    let this = args.this();
    let dest = args.get(0);
    {
        v8::tc_scope!(let tc, scope);
        if let Some((cid, src_nid, _)) = get_node_dsp(tc, this.into())
            && let Some((dcid, dst_nid, _)) = get_node_dsp(tc, dest)
            && cid == dcid
            && let Some(eng) = lookup_context(tc, cid)
        {
            eng.connect(src_nid, dst_nid);
        }
        if let Some(ctx) = get_prop(tc, this, "context")
            && ctx.boolean_value(tc)
                && let Some(b) = ctx_bag(tc, ctx) {
                    set_prop_bool(tc, b, "__graph", true);
                    let nodes = match prop_arr(tc, b, "__nodes") {
                        Some(a) => a,
                        None => {
                            let a = v8::Array::new(tc, 0);
                            set_prop(tc, b, "__nodes", a.into());
                            a
                        }
                    };
                    let idx = nodes.length();
                    nodes.set_index(tc, idx, this.into());
                    let ctx_dest = as_obj(ctx).and_then(|co| get_prop(tc, co, "destination"));
                    let bag_dest = get_prop(tc, b, "destination");
                    let to_dest = ctx_dest.map(|d| d.strict_equals(dest)).unwrap_or(false)
                        || (dest.boolean_value(tc)
                            && bag_dest.map(|d| d.strict_equals(dest)).unwrap_or(false));
                    if to_dest {
                        set_prop_bool(tc, b, "__toDest", true);
                    }
                }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    if dest.boolean_value(scope) {
        rv.set(dest);
    } else {
        rv.set(this.into());
    }
});

webidl_cb!(pub(crate) fn cb_ab_ctor(scope, global, args, mut rv) {
    let this = args.this();
    let o = as_obj(args.get(0));
    let nc = o
        .and_then(|x| get_prop(scope, x, "numberOfChannels"))
        .and_then(|v| v.int32_value(scope))
        .filter(|&n| n > 0)
        .unwrap_or(1)
        .max(1) as u32;
    let len = o
        .and_then(|x| get_prop(scope, x, "length"))
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        .max(0) as u32;
    let sr = o
        .and_then(|x| get_prop(scope, x, "sampleRate"))
        .and_then(|v| v.number_value(scope))
        .filter(|&x| !x.is_nan() && x != 0.0)
        .unwrap_or(44100.0);
    let ch_data = o
        .and_then(|x| get_prop(scope, x, "channelData"))
        .and_then(as_obj);
    let f32_ctor = prop_fn(scope, global, "Float32Array");
    const MAX_AUDIO_CHANNELS: u32 = 32;
    const MAX_AUDIO_BYTES: usize = 64 * 1024 * 1024;
    if nc > MAX_AUDIO_CHANNELS {
        crate::webidl::core::convert::throw_dom_exception(
            scope,
            &format!(
                "Failed to construct 'AudioBuffer': The number of channels provided ({nc}) is outside the range [1, {MAX_AUDIO_CHANNELS}]."
            ),
            "NotSupportedError",
        );
        return;
    }
    let total_bytes = (nc as usize)
        .checked_mul(len as usize)
        .and_then(|n| n.checked_mul(4));
    if total_bytes.is_none_or(|b| b > MAX_AUDIO_BYTES) {
        crate::webidl::core::convert::throw_dom_exception(
            scope,
            "Failed to construct 'AudioBuffer': Requested AudioBuffer size exceeds maximum.",
            "NotSupportedError",
        );
        return;
    }
    let chs = v8::Array::new(scope, nc as i32);
    if let Some(fc) = f32_ctor {
        let lv = v8::Integer::new_from_unsigned(scope, len);
        for i in 0..nc {
            let existing = ch_data
                .and_then(|cd| cd.get_index(scope, i))
                .filter(|v| v.boolean_value(scope));
            let arr = if let Some(src) = existing {
                call_method(scope, fc.into(), "from", &[src])
            } else {
                fc.new_instance(scope, &[lv.into()]).map(Into::into)
            };
            if let Some(a) = arr {
                chs.set_index(scope, i, a);
            }
        }
    }
    let bag = v8::Object::new(scope);
    let lv = v8::Integer::new_from_unsigned(scope, len);
    let srv = v8::Number::new(scope, sr);
    set_prop(scope, bag, "ch", chs.into());
    set_prop(scope, bag, "len", lv.into());
    set_prop(scope, bag, "sr", srv.into());
    priv_set(scope, this, PRIV_AB_BAG, bag.into());
    rv.set(this.into());
});

// AudioBuffer getters: op (0=length, 1=duration, 2=sampleRate, 3=numberOfChannels)
webidl_cb!(pub(crate) fn cb_ab_acc(scope, args, mut rv) -> Option<()> {
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let b = priv_get_obj(scope, args.this(), PRIV_AB_BAG)?;
    match op {
        0 => {
            rv_opt(&mut rv, get_prop(scope, b, "len"));
        }
        1 => {
            let len = prop_f64(scope, b, "len").unwrap_or(0.0);
            let sr = prop_f64(scope, b, "sr").unwrap_or(44100.0);
            rv.set_double(len / sr);
        }
        2 => {
            rv_opt(&mut rv, get_prop(scope, b, "sr"));
        }
        3 => {
            let nc = prop_arr(scope, b, "ch").map(|a| a.length()).unwrap_or(0);
            rv.set_uint32(nc);
        }
        _ => {}
    }
});

// AudioBuffer methods: op (0=copyFromChannel, 1=copyToChannel, 2=getChannelData)
webidl_cb!(pub(crate) fn cb_ab_method(scope, global, args, mut rv) -> Option<()> {
    let this = args.this();
    let op = args.data().int32_value(scope).unwrap_or(-1);
    match op {
        0 => {
            let dest = as_obj(args.get(0))?;
            let src = call_method(scope, this, "getChannelData", &[args.get(1)]).and_then(as_obj)?;
            let off = args.get(2).uint32_value(scope).unwrap_or(0);
            let dlen = prop_u32(scope, dest, "length").unwrap_or(0);
            let slen = prop_u32(scope, src, "length").unwrap_or(0);
            const MAX_AUDIO_COPY: u32 = 16 * 1024 * 1024;
            let n = dlen.min(slen.saturating_sub(off)).min(MAX_AUDIO_COPY);
            if let (Ok(d_arr), Ok(s_arr)) = (
                Local::<v8::Float32Array>::try_from(dest),
                Local::<v8::Float32Array>::try_from(src),
            )
                && let (Some(dab), Some(sab)) = (d_arr.buffer(scope), s_arr.buffer(scope)) {
                    let dstore = dab.get_backing_store();
                    let sstore = sab.get_backing_store();
                    let db = d_arr.byte_offset();
                    let sb = s_arr.byte_offset().saturating_add((off as usize) * 4);
                    let copy_bytes = (n as usize)
                        .saturating_mul(4)
                        .min(dstore.len().saturating_sub(db))
                        .min(sstore.len().saturating_sub(sb));
                    let tmp: Vec<u8> = (0..copy_bytes).map(|k| sstore[sb + k].get()).collect();
                    for (k, b) in tmp.into_iter().enumerate() {
                        dstore[db + k].set(b);
                    }
                    return None;
                }
            for i in 0..n {
                if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                    break;
                }
                let Some(si) = off.checked_add(i) else {
                    break;
                };
                if let Some(v) = src.get_index(scope, si) {
                    dest.set_index(scope, i, v);
                }
            }
        }
        1 => {
            let src = as_obj(args.get(0))?;
            let dst = call_method(scope, this, "getChannelData", &[args.get(1)]).and_then(as_obj)?;
            let off = args.get(2).uint32_value(scope).unwrap_or(0);
            let slen = prop_u32(scope, src, "length").unwrap_or(0);
            let dlen = prop_u32(scope, dst, "length").unwrap_or(0);
            const MAX_AUDIO_COPY: u32 = 16 * 1024 * 1024;
            let n = slen.min(dlen.saturating_sub(off)).min(MAX_AUDIO_COPY);
            if let (Ok(s_arr), Ok(d_arr)) = (
                Local::<v8::Float32Array>::try_from(src),
                Local::<v8::Float32Array>::try_from(dst),
            )
                && let (Some(sab), Some(dab)) = (s_arr.buffer(scope), d_arr.buffer(scope)) {
                    let sstore = sab.get_backing_store();
                    let dstore = dab.get_backing_store();
                    let sb = s_arr.byte_offset();
                    let db = d_arr.byte_offset().saturating_add((off as usize) * 4);
                    let copy_bytes = (n as usize)
                        .saturating_mul(4)
                        .min(sstore.len().saturating_sub(sb))
                        .min(dstore.len().saturating_sub(db));
                    let tmp: Vec<u8> = (0..copy_bytes).map(|k| sstore[sb + k].get()).collect();
                    for (k, b) in tmp.into_iter().enumerate() {
                        dstore[db + k].set(b);
                    }
                    return None;
                }
            for i in 0..n {
                if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                    break;
                }
                let Some(di) = off.checked_add(i) else {
                    break;
                };
                if let Some(v) = src.get_index(scope, i) {
                    dst.set_index(scope, di, v);
                }
            }
        }
        2 => {
            let b = priv_get_obj(scope, this, PRIV_AB_BAG)?;
            let chs = prop_arr(scope, b, "ch")?;
            let c = args.get(0).uint32_value(scope)?;
            if c >= chs.length() {
                crate::webidl::core::convert::throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'getChannelData' on 'AudioBuffer': channel index ({c}) exceeds number of channels ({})",
                        chs.length()
                    ),
                    "IndexSizeError",
                );
                return None;
            }
            if let Some(existing) = chs.get_index(scope, c)
                && existing.boolean_value(scope) {
                    rv.set(existing);
                    return None;
                }
            if let Some(fc) = prop_fn(scope, global, "Float32Array") {
                let len =
                    get_prop(scope, b, "len").unwrap_or_else(|| v8::Integer::new(scope, 0).into());
                if let Some(fresh) = fc.new_instance(scope, &[len]) {
                    chs.set_index(scope, c, fresh.into());
                    rv.set(fresh.into());
                }
            }
        }
        _ => {}
    }
});

// Microtask: kind=0 -> dispatchEvent(new Event('statechange')); kind=1 -> OAC complete
