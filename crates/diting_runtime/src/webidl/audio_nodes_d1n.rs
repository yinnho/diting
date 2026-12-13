//! Native WebIDL `AudioParam`, `AudioListener`, `AudioNode`, and `AudioBuffer` (Phase D1n-2).
//! Split partner of `audio_ctx_d1n.rs` and `audio_speech_d1n.rs`.

use super::blob_form_d1e::{get_prop, set_prop, v8_str};
use super::finalize_window::{make_native_fn, read_patch_slot, wm_get, wm_set, RawCb};
use super::value_families::{call_method, object_create, reflect_construct};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

// Shared Audio state array indices (stored in patch slot):
// 0: _anState (WeakMap)
// 1: _abBag (WeakMap)
// 2: _ctxBagMap (WeakMap)
// 3: _oacEvBuf (WeakMap)
pub(super) const ST_AN_STATE: u32 = 0;
pub(super) const ST_AB_BAG: u32 = 1;
pub(super) const ST_CTX_BAG: u32 = 2;
pub(super) const ST_OAC_EV_BUF: u32 = 3;

pub(crate) fn audio_nodes_d1n_external_refs() -> [RawCb; 6] {
    [
        cb_audio_param_fn,
        cb_audio_noop,
        cb_an_connect,
        cb_ab_ctor,
        cb_ab_acc,
        cb_ab_method,
    ]
}

pub(super) fn st_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot_val: Local<'_, v8::Value>,
    idx: u32,
) -> Option<Local<'s, v8::Object>> {
    let arr = Local::<v8::Array>::try_from(read_patch_slot(scope, slot_val)?).ok()?;
    let v = arr.get_index(scope, idx)?;
    Local::<v8::Object>::try_from(v).ok()
}

pub(super) fn def_non_enum(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
) {
    let k = v8_str(scope, name);
    let _ = obj.define_own_property(scope, k.into(), val, PropertyAttribute::DONT_ENUM);
}

pub(super) fn def_acc_on(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    name: &str,
    getter: Local<'_, v8::Function>,
    setter: Option<Local<'_, v8::Function>>,
) {
    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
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

pub(super) unsafe extern "C" fn cb_audio_noop(_info: *const FunctionCallbackInfo) {}

// op: 0=setValueAtTime, 1=return this
pub(super) unsafe extern "C" fn cb_audio_param_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if args.data().int32_value(scope).unwrap_or(1) == 0 {
        set_prop(scope, this, "value", args.get(0));
    }
    rv.set(this.into());
}

pub(super) fn make_audio_param<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    value: f64,
    min: Option<f64>,
    max: Option<f64>,
) -> Local<'s, v8::Object> {
    const FLT_MAX: f64 = 3.4028234663852886e38;
    let proto = get_prop(scope, global, "AudioParam")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let o = proto
        .and_then(|p| object_create(scope, p))
        .unwrap_or_else(|| v8::Object::new(scope));
    let vv = v8::Number::new(scope, value);
    let ar = v8_str(scope, "a-rate");
    let minv = v8::Number::new(scope, min.unwrap_or(-FLT_MAX));
    let maxv = v8::Number::new(scope, max.unwrap_or(FLT_MAX));
    def_non_enum(scope, o, "value", vv.into());
    def_non_enum(scope, o, "automationRate", ar.into());
    def_non_enum(scope, o, "defaultValue", vv.into());
    def_non_enum(scope, o, "minValue", minv.into());
    def_non_enum(scope, o, "maxValue", maxv.into());
    let d0 = v8::Integer::new(scope, 0);
    let d1 = v8::Integer::new(scope, 1);
    if let Some(f) = make_native_fn(
        scope,
        cb_audio_param_fn,
        "setValueAtTime",
        1,
        Some(d0.into()),
    ) {
        def_non_enum(scope, o, "setValueAtTime", f.into());
    }
    for name in [
        "linearRampToValueAtTime",
        "exponentialRampToValueAtTime",
        "setTargetAtTime",
        "setValueCurveAtTime",
        "cancelScheduledValues",
        "cancelAndHoldAtTime",
    ] {
        if let Some(f) = make_native_fn(scope, cb_audio_param_fn, name, 0, Some(d1.into())) {
            def_non_enum(scope, o, name, f.into());
        }
    }
    o
}

pub(super) fn make_audio_listener<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let proto = get_prop(scope, global, "AudioListener")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
        if let Some(f) = make_native_fn(scope, cb_audio_noop, name, 0, None) {
            def_non_enum(scope, o, name, f.into());
        }
    }
    o
}

pub(super) fn ctx_bag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot_val: Local<'_, v8::Value>,
    ctx: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let wm = st_wm(scope, slot_val, ST_CTX_BAG)?;
    if let Some(existing) = wm_get(scope, wm, ctx) {
        if let Ok(obj) = Local::<v8::Object>::try_from(existing) {
            return Some(obj);
        }
    }
    let b = v8::Object::new(scope);
    wm_set(scope, wm, ctx, b.into());
    Some(b)
}

pub(super) fn make_audio_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot_val: Local<'_, v8::Value>,
    ctx: Local<'_, v8::Value>,
    ctor_name: Option<&str>,
    extra: &[(&str, Local<'_, v8::Value>)],
) -> Option<Local<'s, v8::Object>> {
    let an_proto = get_prop(scope, global, "AudioNode")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let et_proto = get_prop(scope, global, "EventTarget")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let ctor_obj = ctor_name
        .and_then(|cn| get_prop(scope, global, cn))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let proto = ctor_obj
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .or(an_proto)
        .or(et_proto);
    let new_target: Local<v8::Value> = ctor_obj
        .map(Into::into)
        .or_else(|| get_prop(scope, global, "Object"))?;
    let inst_v = reflect_construct(scope, global, "EventTarget", &[], new_target)?;
    let o = Local::<v8::Object>::try_from(inst_v).ok()?;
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
        } else if ctor_obj.is_some() {
            def_non_enum(scope, o, k, v);
        } else {
            set_prop(scope, o, k, v);
        }
    }
    if let Some(an_wm) = st_wm(scope, slot_val, ST_AN_STATE) {
        wm_set(scope, an_wm, o.into(), st.into());
    }
    Some(o)
}

pub(super) unsafe extern "C" fn cb_an_connect(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let dest = args.get(0);
    {
        v8::tc_scope!(let tc, scope);
        if let Some(ctx) = get_prop(tc, this, "context") {
            if ctx.boolean_value(tc) {
                if let Some(b) = ctx_bag(tc, args.data(), ctx) {
                    let tr = v8::Boolean::new(tc, true);
                    set_prop(tc, b, "__graph", tr.into());
                    let nodes = match get_prop(tc, b, "__nodes")
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        Some(a) => a,
                        None => {
                            let a = v8::Array::new(tc, 0);
                            set_prop(tc, b, "__nodes", a.into());
                            a
                        }
                    };
                    let idx = nodes.length();
                    nodes.set_index(tc, idx, this.into());
                    let ctx_dest = Local::<v8::Object>::try_from(ctx)
                        .ok()
                        .and_then(|co| get_prop(tc, co, "destination"));
                    let bag_dest = get_prop(tc, b, "destination");
                    let to_dest = ctx_dest.map(|d| d.strict_equals(dest)).unwrap_or(false)
                        || (dest.boolean_value(tc)
                            && bag_dest.map(|d| d.strict_equals(dest)).unwrap_or(false));
                    if to_dest {
                        set_prop(tc, b, "__toDest", tr.into());
                    }
                }
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    if dest.boolean_value(scope) {
        rv.set(dest);
    } else {
        rv.set(this.into());
    }
}

pub(super) unsafe extern "C" fn cb_ab_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let o = Local::<v8::Object>::try_from(args.get(0)).ok();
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
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let f32_ctor = get_prop(scope, global, "Float32Array")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    const MAX_AUDIO_CHANNELS: u32 = 32;
    const MAX_AUDIO_BYTES: usize = 64 * 1024 * 1024;
    if nc > MAX_AUDIO_CHANNELS {
        super::convert::throw_dom_exception(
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
        super::convert::throw_dom_exception(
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
    if let Some(wm) = st_wm(scope, args.data(), ST_AB_BAG) {
        wm_set(scope, wm, this.into(), bag.into());
    }
    rv.set(this.into());
}

// AudioBuffer getters: [slot, op] (0=length, 1=duration, 2=sampleRate, 3=numberOfChannels)
pub(super) unsafe extern "C" fn cb_ab_acc(info: *const FunctionCallbackInfo) {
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
    let Some(wm) = st_wm(scope, slot_v, ST_AB_BAG) else {
        return;
    };
    let Some(b) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    match op {
        0 => {
            if let Some(v) = get_prop(scope, b, "len") {
                rv.set(v);
            }
        }
        1 => {
            let len = get_prop(scope, b, "len")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let sr = get_prop(scope, b, "sr")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(44100.0);
            rv.set(v8::Number::new(scope, len / sr).into());
        }
        2 => {
            if let Some(v) = get_prop(scope, b, "sr") {
                rv.set(v);
            }
        }
        3 => {
            let nc = get_prop(scope, b, "ch")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .map(|a| a.length())
                .unwrap_or(0);
            rv.set(v8::Integer::new_from_unsigned(scope, nc).into());
        }
        _ => {}
    }
}

// AudioBuffer methods: [slot, op] (0=copyFromChannel, 1=copyToChannel, 2=getChannelData)
pub(super) unsafe extern "C" fn cb_ab_method(info: *const FunctionCallbackInfo) {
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
            let Ok(dest) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let Some(src) = call_method(scope, this, "getChannelData", &[args.get(1)])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let off = args.get(2).uint32_value(scope).unwrap_or(0);
            let dlen = get_prop(scope, dest, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let slen = get_prop(scope, src, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            const MAX_AUDIO_COPY: u32 = 16 * 1024 * 1024;
            let n = dlen.min(slen.saturating_sub(off)).min(MAX_AUDIO_COPY);
            if let (Ok(d_arr), Ok(s_arr)) = (
                Local::<v8::Float32Array>::try_from(dest),
                Local::<v8::Float32Array>::try_from(src),
            ) {
                if let (Some(dab), Some(sab)) = (d_arr.buffer(scope), s_arr.buffer(scope)) {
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
                    return;
                }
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
            let Ok(src) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            let Some(dst) = call_method(scope, this, "getChannelData", &[args.get(1)])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let off = args.get(2).uint32_value(scope).unwrap_or(0);
            let slen = get_prop(scope, src, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let dlen = get_prop(scope, dst, "length")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            const MAX_AUDIO_COPY: u32 = 16 * 1024 * 1024;
            let n = slen.min(dlen.saturating_sub(off)).min(MAX_AUDIO_COPY);
            if let (Ok(s_arr), Ok(d_arr)) = (
                Local::<v8::Float32Array>::try_from(src),
                Local::<v8::Float32Array>::try_from(dst),
            ) {
                if let (Some(sab), Some(dab)) = (s_arr.buffer(scope), d_arr.buffer(scope)) {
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
                    return;
                }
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
            let Some(wm) = st_wm(scope, slot_v, ST_AB_BAG) else {
                return;
            };
            let Some(b) =
                wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let Some(chs) =
                get_prop(scope, b, "ch").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let Some(c) = args.get(0).uint32_value(scope) else {
                return;
            };
            if c >= chs.length() {
                super::convert::throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'getChannelData' on 'AudioBuffer': channel index ({c}) exceeds number of channels ({})",
                        chs.length()
                    ),
                    "IndexSizeError",
                );
                return;
            }
            if let Some(existing) = chs.get_index(scope, c) {
                if existing.boolean_value(scope) {
                    rv.set(existing);
                    return;
                }
            }
            if let Some(fc) = get_prop(scope, global, "Float32Array")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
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
}

// Microtask: kind=0 -> dispatchEvent(new Event('statechange')); kind=1 -> OAC complete
