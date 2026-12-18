//! Native WebIDL `AnimationTimeline`, `DocumentTimeline`, `AnimationEffect`,
//! `KeyframeEffect`, and `AnimationPlaybackEvent` (Phase C3c-3).

use super::anim_math::{compute_timing_js, dbl, kf_out, parse_keyframes, parse_timing, Timing};
use super::anim_state::{anim_changed, anim_current_time};
use super::convert::{dom_string, fail, illegal_invocation, new_dom_exception};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::v8_util::{as_arr, as_obj, idx_arr, idx_i32, idx_obj, istr, webidl_cb};
use super::value_families::{
    build_iface, build_sub_iface, call_method, define_method_on, is_instance_of_global,
    reflect_construct, require_args, require_new, seal_iface,
};
use v8::{Local, Name};

pub(crate) fn anim_effect_external_refs() -> [RawCb; 12] {
    [
        cb_anim_illegal_ctor,
        cb_tl_getter,
        cb_doc_tl_ctor,
        cb_eff_method,
        cb_ke_ctor,
        cb_ke_accessor_get,
        cb_ke_accessor_set,
        cb_ke_keyframes_method,
        cb_ape_ctor,
        cb_ape_getter,
        cb_doc_timeline_get,
        cb_anim_noop,
    ]
}

// actx layout (11 slots):
// 0: effSlots WeakMap
// 1: tlSlots WeakMap
// 2: animSlots WeakMap
// 3: evSlots WeakMap
// 4: state obj { seq: 0, docTimeline: null }
// 5: live Array of active animation slot objects
// 6: DocumentTimeline ctor
// 7: KeyframeEffect ctor
// 8: Animation ctor
// 9: AnimationPlaybackEvent ctor
// 10: noop fn (for silent Promise .catch)

pub(super) fn actx_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    actx: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Object>> {
    as_obj(actx.get_index(scope, idx)?)
}

pub(super) fn pnow(scope: &mut v8::PinScope<'_, '_>) -> f64 {
    let global = scope.get_current_context().global(scope);
    let pk = istr(scope, b"performance");
    let Some(perf) = global.get(scope, pk.into()).and_then(as_obj) else {
        return 0.0;
    };
    let n = call_method(scope, perf, "now", &[])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if n > 0.0 {
        n
    } else {
        0.0
    }
}

pub(super) fn document_timeline<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    actx: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    let st = actx_obj(scope, actx, 4)?;
    let dk = istr(scope, b"docTimeline");
    if let Some(existing) = st
        .get(scope, dk.into())
        .filter(|v| !v.is_null_or_undefined())
    {
        return Some(existing);
    }
    let dt_ctor = actx.get_index(scope, 6)?;
    let global = scope.get_current_context().global(scope);
    let dt = reflect_construct(scope, global, "DocumentTimeline", &[], dt_ctor)?;
    st.set(scope, dk.into(), dt);
    Some(dt)
}

#[allow(clippy::too_many_arguments)] // internal KeyframeEffect builder taking V8 scope + 6 slot fields
pub(super) fn new_effect<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    actx: Local<'_, v8::Array>,
    new_target: Local<'_, v8::Value>,
    target: Local<'_, v8::Value>,
    keyframes: Local<'_, v8::Array>,
    timing: &Timing,
    composite: &str,
    pseudo: Option<&str>,
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let self_v = reflect_construct(scope, global, "Object", &[], new_target)?;
    let slot = v8::Object::new(scope);
    let set_p = |sc: &mut v8::PinScope<'_, '_>, k: &str, v: Local<v8::Value>| {
        let ks = v8::String::new(sc, k).unwrap();
        slot.set(sc, ks.into(), v);
    };
    set_p(scope, "target", target);
    let pv: Local<v8::Value> = match pseudo {
        Some(s) => v8::String::new(scope, s).unwrap().into(),
        None => v8::null(scope).into(),
    };
    set_p(scope, "pseudo", pv);
    let cv: Local<v8::Value> = v8::String::new(scope, composite).unwrap().into();
    set_p(scope, "composite", cv);
    let tv: Local<v8::Value> = timing.to_js(scope).into();
    set_p(scope, "timing", tv);
    set_p(scope, "keyframes", keyframes.into());
    let nv: Local<v8::Value> = v8::null(scope).into();
    set_p(scope, "animation", nv);
    let eff_wm = actx_obj(scope, actx, 0)?;
    wm_set(scope, eff_wm, self_v, slot.into());
    Some(self_v)
}

fn clone_keyframes_js<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    src: Local<'_, v8::Array>,
) -> Local<'s, v8::Array> {
    let out = v8::Array::new(scope, src.length() as i32);
    let pk = istr(scope, b"props");
    for i in 0..src.length() {
        let Some(item) = idx_obj(scope, src, i) else {
            continue;
        };
        let copy = v8::Object::new(scope);
        for k in ["offset", "easing", "composite", "computed"] {
            let ks = v8::String::new(scope, k).unwrap();
            if let Some(v) = item.get(scope, ks.into()) {
                copy.set(scope, ks.into(), v);
            }
        }
        let pcopy = v8::Object::new(scope);
        if let Some(props) = item.get(scope, pk.into()).and_then(as_obj) {
            if let Some(keys) =
                props.get_own_property_names(scope, v8::GetPropertyNamesArgs::default())
            {
                for j in 0..keys.length() {
                    if let Some(kv) = keys.get_index(scope, j) {
                        if let Some(vv) = props.get(scope, kv) {
                            pcopy.set(scope, kv, vv);
                        }
                    }
                }
            }
        }
        copy.set(scope, pk.into(), pcopy.into());
        out.set_index(scope, i, copy.into());
    }
    out
}

fn valid_pseudo_el(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("::") else {
        return false;
    };
    let (name, paren) = match rest.find('(') {
        Some(i) => (&rest[..i], Some(&rest[i..])),
        None => (rest, None),
    };
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') {
        return false;
    }
    match paren {
        None => true,
        Some(p) => p.ends_with(')'),
    }
}

fn get_eff_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    actx: Local<'_, v8::Array>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if this.is_object() {
        if let Some(o) = actx_obj(scope, actx, 0)
            .and_then(|wm| wm_get(scope, wm, this))
            .and_then(as_obj)
        {
            return Some(o);
        }
    }
    illegal_invocation(scope);
    None
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_anim_noop(_info: *const v8::FunctionCallbackInfo) {}

webidl_cb!(
    /// Tag 0 = AnimationTimeline, 1 = AnimationEffect.
    fn cb_anim_illegal_ctor(scope, args) {
        let cls = if args.data().int32_value(scope).unwrap_or(0) == 0 {
            "AnimationTimeline"
        } else {
            "AnimationEffect"
        };
        fail(
            scope,
            "Illegal constructor",
            Some(&format!("Failed to construct '{cls}'")),
        );
    }
);

webidl_cb!(
    /// AnimationTimeline getters: tag 0=currentTime, 1=duration.
    fn cb_tl_getter(scope, args, mut rv) {
        let Some(pair) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
            return;
        };
        let tag = idx_i32(scope, pair, 0).unwrap_or(0);
        let Some(actx) = idx_arr(scope, pair, 1) else {
            return;
        };
        let this_v: Local<v8::Value> = args.this().into();
        let Some(s) = this_v
            .is_object()
            .then(|| actx_obj(scope, actx, 1))
            .flatten()
            .and_then(|wm| wm_get(scope, wm, this_v))
            .and_then(as_obj)
        else {
            illegal_invocation(scope);
            return;
        };
        if tag == 0 {
            let ok = istr(scope, b"origin");
            let origin = s
                .get(scope, ok.into())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let global = scope.get_current_context().global(scope);
            let raf_k = istr(scope, b"diting:raf_ts");
            let raf_sym = v8::Private::for_api(scope, Some(raf_k));
            let now_ms = global
                .get_private(scope, raf_sym)
                .filter(|v| v.is_number())
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite())
                .unwrap_or_else(|| pnow(scope));
            let cur = now_ms - origin;
            rv.set(v8::Number::new(scope, cur).into());
        } else {
            rv.set(v8::null(scope).into());
        }
    }
);

webidl_cb!(fn cb_doc_tl_ctor(scope, args, mut rv) {
    let dpre = "Failed to construct 'DocumentTimeline'";
    if !require_new(scope, &args, dpre) {
        return;
    }
    let Some(actx) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let opt = args.get(0);
    let mut origin = 0.0;
    if !opt.is_null_or_undefined() {
        if !opt.is_object() && !opt.is_function() {
            fail(
                scope,
                "The provided value is not of type 'DocumentTimelineOptions'.",
                Some(dpre),
            );
            return;
        }
        if let Some(o) = as_obj(opt) {
            let ok = istr(scope, b"originTime");
            let Some(ov) = o.get(scope, ok.into()) else {
                return;
            };
            if !ov.is_undefined() {
                let Some(n) = dbl(
                    scope,
                    ov,
                    &format!("{dpre}: Failed to read the 'originTime' property from 'DocumentTimelineOptions'"),
                ) else {
                    return;
                };
                origin = n;
            }
        }
    }
    let global = scope.get_current_context().global(scope);
    let Some(self_v) = reflect_construct(scope, global, "Object", &[], args.new_target()) else {
        return;
    };
    let slot = v8::Object::new(scope);
    let ok = istr(scope, b"origin");
    let ov: Local<v8::Value> = v8::Number::new(scope, origin).into();
    slot.set(scope, ok.into(), ov);
    if let Some(wm) = actx_obj(scope, actx, 1) {
        wm_set(scope, wm, self_v, slot.into());
    }
    rv.set(self_v);
});

webidl_cb!(
    /// AnimationEffect methods: tag 0=getComputedTiming, 1=getTiming, 2=updateTiming.
    fn cb_eff_method(scope, args, mut rv) {
        let Some(pair) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
            return;
        };
        let tag = idx_i32(scope, pair, 0).unwrap_or(0);
        let Some(actx) = idx_arr(scope, pair, 1) else {
            return;
        };
        let Some(s) = get_eff_slot(scope, actx, args.this().into()) else {
            return;
        };
        let tk = istr(scope, b"timing");
        let timing = s
            .get(scope, tk.into())
            .and_then(as_obj)
            .map(|o| Timing::from_js(scope, o))
            .unwrap_or_else(Timing::default_timing);
        let ak = istr(scope, b"animation");
        let anim = s.get(scope, ak.into()).and_then(as_obj);
        match tag {
            0 => {
                let cur = anim.and_then(|a| anim_current_time(scope, actx, a));
                let rate = anim
                    .and_then(|a| {
                        let rk = istr(scope, b"rate");
                        a.get(scope, rk.into())?.number_value(scope)
                    })
                    .unwrap_or(1.0);
                let out = compute_timing_js(scope, &timing, cur, rate);
                rv.set(out.into());
            }
            1 => {
                let out = timing.to_js(scope);
                rv.set(out.into());
            }
            2 => {
                let Some(next) = parse_timing(
                    scope,
                    args.get(0),
                    &timing,
                    "Failed to execute 'updateTiming' on 'AnimationEffect'",
                    "OptionalEffectTiming",
                ) else {
                    return;
                };
                let nv: Local<v8::Value> = next.to_js(scope).into();
                s.set(scope, tk.into(), nv);
                if let Some(a) = anim {
                    anim_changed(scope, actx, a);
                }
            }
            _ => {}
        }
    }
);

webidl_cb!(fn cb_ke_ctor(scope, args, mut rv) {
    let kpre = "Failed to construct 'KeyframeEffect'";
    if !require_new(scope, &args, kpre) {
        return;
    }
    if !require_args(scope, args.length(), 1, kpre) {
        return;
    }
    let Some(actx) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let target = args.get(0);
    // Copy constructor: new KeyframeEffect(existingEffect)
    if args.length() == 1 && target.is_object() {
        if let Some(src) = actx_obj(scope, actx, 0)
            .and_then(|wm| wm_get(scope, wm, target))
            .and_then(as_obj)
        {
            let tgk = istr(scope, b"target");
            let kfk = istr(scope, b"keyframes");
            let tmk = istr(scope, b"timing");
            let cmk = istr(scope, b"composite");
            let psk = istr(scope, b"pseudo");
            let src_tg = src
                .get(scope, tgk.into())
                .unwrap_or_else(|| v8::null(scope).into());
            let src_kf = src
                .get(scope, kfk.into())
                .and_then(as_arr)
                .map(|a| clone_keyframes_js(scope, a))
                .unwrap_or_else(|| v8::Array::new(scope, 0));
            let src_tm = src
                .get(scope, tmk.into())
                .and_then(as_obj)
                .map(|o| Timing::from_js(scope, o))
                .unwrap_or_else(Timing::default_timing);
            let src_cm = src
                .get(scope, cmk.into())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "replace".to_string());
            let src_ps = src
                .get(scope, psk.into())
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope));
            let ick = istr(scope, b"iterationComposite");
            let src_ic = src
                .get(scope, ick.into())
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "replace".to_string());
            if let Some(eff) = new_effect(
                scope,
                actx,
                args.new_target(),
                src_tg,
                src_kf,
                &src_tm,
                &src_cm,
                src_ps.as_deref(),
            ) {
                if let Some(es) = actx_obj(scope, actx, 0)
                    .and_then(|wm| wm_get(scope, wm, eff))
                    .and_then(as_obj)
                {
                    let sv: Local<v8::Value> = v8::String::new(scope, &src_ic).unwrap().into();
                    es.set(scope, ick.into(), sv);
                }
                rv.set(eff);
            }
            return;
        }
    }

    let global = scope.get_current_context().global(scope);
    if !target.is_null() && !is_instance_of_global(scope, global, target, "Element") {
        fail(scope, "parameter 1 is not of type 'Element'.", Some(kpre));
        return;
    }
    let Some(kfs) = parse_keyframes(scope, args.get(1), kpre, 2) else {
        return;
    };
    let opts = args.get(2);
    let base = Timing::default_timing();
    let Some(timing) = parse_timing(scope, opts, &base, kpre, "EffectTiming") else {
        return;
    };
    let mut composite = "replace".to_string();
    let mut iter_composite = "replace".to_string();
    let mut pseudo: Option<String> = None;
    if let Some(oo) = as_obj(opts) {
        let ck = istr(scope, b"composite");
        let Some(cv) = oo.get(scope, ck.into()) else {
            return;
        };
        if !cv.is_undefined() {
            let Some(c) = dom_string(scope, cv, kpre) else {
                return;
            };
            if !matches!(c.as_str(), "replace" | "add" | "accumulate") {
                fail(
                    scope,
                    &format!("The provided value '{c}' is not a valid enum value of type CompositeOperation."),
                    Some(&format!("{kpre}: Failed to read the 'composite' property from 'KeyframeEffectOptions'")),
                );
                return;
            }
            composite = c;
        }
        let ick = istr(scope, b"iterationComposite");
        let Some(icv) = oo.get(scope, ick.into()) else {
            return;
        };
        if !icv.is_undefined() {
            let Some(ic) = dom_string(scope, icv, kpre) else {
                return;
            };
            if !matches!(ic.as_str(), "replace" | "accumulate") {
                fail(
                    scope,
                    &format!("The provided value '{ic}' is not a valid enum value of type IterationCompositeOperation."),
                    Some(&format!("{kpre}: Failed to read the 'iterationComposite' property from 'KeyframeEffectOptions'")),
                );
                return;
            }
            iter_composite = ic;
        }
        let pk = istr(scope, b"pseudoElement");
        let Some(pv) = oo.get(scope, pk.into()) else {
            return;
        };
        if !pv.is_null_or_undefined() {
            let Some(ps) = dom_string(scope, pv, kpre) else {
                return;
            };
            pseudo = Some(ps);
        }
    }
    if let Some(eff) = new_effect(
        scope,
        actx,
        args.new_target(),
        target,
        kfs,
        &timing,
        &composite,
        pseudo.as_deref(),
    ) {
        if let Some(es) = actx_obj(scope, actx, 0)
            .and_then(|wm| wm_get(scope, wm, eff))
            .and_then(as_obj)
        {
            let ick = istr(scope, b"iterationComposite");
            let sv: Local<v8::Value> = v8::String::new(scope, &iter_composite).unwrap().into();
            es.set(scope, ick.into(), sv);
        }
        rv.set(eff);
    }
});

webidl_cb!(
    /// KeyframeEffect getters: tag 0=target, 1=pseudo, 2=composite.
    fn cb_ke_accessor_get(scope, args, mut rv) {
        let Some(pair) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
            return;
        };
        let tag = idx_i32(scope, pair, 0).unwrap_or(0);
        let Some(actx) = idx_arr(scope, pair, 1) else {
            return;
        };
        let Some(s) = get_eff_slot(scope, actx, args.this().into()) else {
            return;
        };
        let key = match tag {
            0 => "target",
            1 => "pseudo",
            _ => "composite",
        };
        let k = v8::String::new(scope, key).unwrap();
        if let Some(v) = s.get(scope, k.into()) {
            rv.set(v);
        }
    }
);

webidl_cb!(
    /// KeyframeEffect setters: tag 0=target, 1=pseudoElement, 2=composite.
    fn cb_ke_accessor_set(scope, args) {
        let Some(pair) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
            return;
        };
        let tag = idx_i32(scope, pair, 0).unwrap_or(0);
        let Some(actx) = idx_arr(scope, pair, 1) else {
            return;
        };
        let Some(s) = get_eff_slot(scope, actx, args.this().into()) else {
            return;
        };
        let v = args.get(0);
        match tag {
            0 => {
                let global = scope.get_current_context().global(scope);
                if !v.is_null() && !is_instance_of_global(scope, global, v, "Element") {
                    fail(
                        scope,
                        "Failed to convert value to 'Element'.",
                        Some("Failed to set the 'target' property on 'KeyframeEffect'"),
                    );
                    return;
                }
                let k = istr(scope, b"target");
                s.set(scope, k.into(), v);
                let ak = istr(scope, b"animation");
                if let Some(anim) = s.get(scope, ak.into()).and_then(as_obj) {
                    anim_changed(scope, actx, anim);
                }
            }
            1 => {
                let k = istr(scope, b"pseudo");
                if v.is_null_or_undefined() {
                    let nv: Local<v8::Value> = v8::null(scope).into();
                    s.set(scope, k.into(), nv);
                    return;
                }
                let pre = "Failed to set the 'pseudoElement' property on 'KeyframeEffect'";
                let Some(str_v) = dom_string(scope, v, pre) else {
                    return;
                };
                if !valid_pseudo_el(&str_v) {
                    let exc = new_dom_exception(
                        scope,
                        &format!("{pre}: {str_v} is a syntactically invalid pseudo-element"),
                        "SyntaxError",
                    );
                    scope.throw_exception(exc);
                    return;
                }
                let sv: Local<v8::Value> = v8::String::new(scope, &str_v).unwrap().into();
                s.set(scope, k.into(), sv);
            }
            _ => {
                let pre = "Failed to set the 'composite' property on 'KeyframeEffect'";
                let Some(c) = dom_string(scope, v, pre) else {
                    return;
                };
                if !matches!(c.as_str(), "replace" | "add" | "accumulate") {
                    fail(
                        scope,
                        &format!(
                            "The provided value '{c}' is not a valid enum value of type CompositeOperation."
                        ),
                        Some(pre),
                    );
                    return;
                }
                let k = istr(scope, b"composite");
                let sv: Local<v8::Value> = v8::String::new(scope, &c).unwrap().into();
                s.set(scope, k.into(), sv);
                let ak = istr(scope, b"animation");
                if let Some(anim) = s.get(scope, ak.into()).and_then(as_obj) {
                    anim_changed(scope, actx, anim);
                }
            }
        }
    }
);

webidl_cb!(
    /// Tag 0=getKeyframes, 1=setKeyframes.
    fn cb_ke_keyframes_method(scope, args, mut rv) {
        let Some(pair) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
            return;
        };
        let tag = idx_i32(scope, pair, 0).unwrap_or(0);
        let Some(actx) = idx_arr(scope, pair, 1) else {
            return;
        };
        let Some(s) = get_eff_slot(scope, actx, args.this().into()) else {
            return;
        };
        let kfk = istr(scope, b"keyframes");
        if tag == 0 {
            if let Some(arr) = s.get(scope, kfk.into()).and_then(as_arr) {
                let out = kf_out(scope, arr);
                rv.set(out.into());
            }
        } else {
            let pre = "Failed to execute 'setKeyframes' on 'KeyframeEffect'";
            if !require_args(scope, args.length(), 1, pre) {
                return;
            }
            let Some(kfs) = parse_keyframes(scope, args.get(0), pre, 1) else {
                return;
            };
            s.set(scope, kfk.into(), kfs.into());
            let ak = istr(scope, b"animation");
            if let Some(anim) = s.get(scope, ak.into()).and_then(as_obj) {
                anim_changed(scope, actx, anim);
            }
        }
    }
);

webidl_cb!(fn cb_ape_ctor(scope, args, mut rv) {
    let epre = "Failed to construct 'AnimationPlaybackEvent'";
    if !require_new(scope, &args, epre) {
        return;
    }
    if !require_args(scope, args.length(), 1, epre) {
        return;
    }
    let Some(actx) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let init = args.get(1);
    let global = scope.get_current_context().global(scope);
    let Some(ev) = reflect_construct(
        scope,
        global,
        "Event",
        &[args.get(0), init],
        args.new_target(),
    ) else {
        return;
    };
    let read_num = |sc: &mut v8::PinScope<'_, '_>, k: &str| -> Result<Option<f64>, ()> {
        if init.is_null_or_undefined() {
            return Ok(None);
        }
        let Some(io) = as_obj(init) else {
            return Ok(None);
        };
        let ks = v8::String::new(sc, k).unwrap();
        let Some(v) = io.get(sc, ks.into()) else {
            return Err(());
        };
        if v.is_null_or_undefined() {
            return Ok(None);
        }
        let rd =
            format!("{epre}: Failed to read the '{k}' property from 'AnimationPlaybackEventInit'");
        match dbl(sc, v, &rd) {
            Some(n) => Ok(Some(n)),
            None => Err(()),
        }
    };
    let Ok(ct) = read_num(scope, "currentTime") else {
        return;
    };
    let Ok(tt) = read_num(scope, "timelineTime") else {
        return;
    };
    let slot = v8::Object::new(scope);
    let ck = istr(scope, b"currentTime");
    let tk = istr(scope, b"timelineTime");
    let cv: Local<v8::Value> = ct
        .map(|n| v8::Number::new(scope, n).into())
        .unwrap_or_else(|| v8::null(scope).into());
    let tv: Local<v8::Value> = tt
        .map(|n| v8::Number::new(scope, n).into())
        .unwrap_or_else(|| v8::null(scope).into());
    slot.set(scope, ck.into(), cv);
    slot.set(scope, tk.into(), tv);
    if let Some(wm) = actx_obj(scope, actx, 3) {
        wm_set(scope, wm, ev, slot.into());
    }
    rv.set(ev);
});

webidl_cb!(fn cb_ape_getter(scope, args, mut rv) {
    let Some(pair) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    let tag = idx_i32(scope, pair, 0).unwrap_or(0);
    let Some(actx) = idx_arr(scope, pair, 1) else {
        return;
    };
    let this_v: Local<v8::Value> = args.this().into();
    let Some(s) = this_v
        .is_object()
        .then(|| actx_obj(scope, actx, 3))
        .flatten()
        .and_then(|wm| wm_get(scope, wm, this_v))
        .and_then(as_obj)
    else {
        illegal_invocation(scope);
        return;
    };
    let k = v8::String::new(
        scope,
        if tag == 0 {
            "currentTime"
        } else {
            "timelineTime"
        },
    )
    .unwrap();
    if let Some(v) = s.get(scope, k.into()) {
        rv.set(v);
    }
});

webidl_cb!(fn cb_doc_timeline_get(scope, args, mut rv) {
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let is_doc =
        super::value_families::is_instance_of_global(scope, global, this.into(), "Document")
            && super::finalize::get_proto(scope, global, "Document")
                .is_none_or(|(_, dp)| !this.strict_equals(dp.into()));
    if !is_doc {
        super::convert::throw_type_error(scope, "Illegal invocation");
        return;
    }
    let Some(actx) = read_patch_slot(scope, args.data()).and_then(as_arr) else {
        return;
    };
    if let Some(dt) = document_timeline(scope, actx) {
        rv.set(dt);
    }
});

// ---------------------------------------------------------------------------
// Installer (called by anim_api::install_animation_api)
// ---------------------------------------------------------------------------

pub(super) fn install_anim_support<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    actx: Local<'_, v8::Array>,
    actx_slot: Local<'s, v8::Value>,
) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };

    let Some(noop) = make_native_fn(scope, cb_anim_noop, "", 0, None) else {
        return;
    };
    actx.set_index(scope, 10, noop.into());

    // AnimationTimeline
    let t0: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let Some((at_ctor, atp)) = build_iface(
        scope,
        global,
        "AnimationTimeline",
        0,
        cb_anim_illegal_ctor,
        Some(t0),
    ) else {
        return;
    };
    for &(name, tag) in &[("currentTime", 0), ("duration", 1)] {
        let p = v8::Array::new(scope, 2);
        p.set_index(scope, 0, v8::Integer::new(scope, tag).into());
        p.set_index(scope, 1, actx.into());
        let sl = alloc_patch_slot(scope, global, p.into());
        if let Some(g) = make_native_fn(scope, cb_tl_getter, &format!("get {name}"), 0, Some(sl)) {
            let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
            define_accessor(scope, &h, atp, k, Some(g), None, true, true);
        }
    }
    seal_iface(scope, at_ctor, atp);

    // DocumentTimeline
    let Some((dt_ctor, dtp)) = build_sub_iface(
        scope,
        global,
        "DocumentTimeline",
        0,
        "AnimationTimeline",
        cb_doc_tl_ctor,
        Some(actx_slot),
    ) else {
        return;
    };
    seal_iface(scope, dt_ctor, dtp);
    actx.set_index(scope, 6, dt_ctor.into());

    // AnimationEffect
    let t1: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    let Some((ae_ctor, aep)) = build_iface(
        scope,
        global,
        "AnimationEffect",
        0,
        cb_anim_illegal_ctor,
        Some(t1),
    ) else {
        return;
    };
    for &(name, tag) in &[
        ("getComputedTiming", 0),
        ("getTiming", 1),
        ("updateTiming", 2),
    ] {
        let p = v8::Array::new(scope, 2);
        p.set_index(scope, 0, v8::Integer::new(scope, tag).into());
        p.set_index(scope, 1, actx.into());
        let sl = alloc_patch_slot(scope, global, p.into());
        define_method_on(scope, aep, name, 0, cb_eff_method, Some(sl));
    }
    seal_iface(scope, ae_ctor, aep);

    // KeyframeEffect
    let Some((ke_ctor, kep)) = build_sub_iface(
        scope,
        global,
        "KeyframeEffect",
        1,
        "AnimationEffect",
        cb_ke_ctor,
        Some(actx_slot),
    ) else {
        return;
    };
    for &(name, tag) in &[("target", 0), ("pseudoElement", 1), ("composite", 2)] {
        let p = v8::Array::new(scope, 2);
        p.set_index(scope, 0, v8::Integer::new(scope, tag).into());
        p.set_index(scope, 1, actx.into());
        let sl = alloc_patch_slot(scope, global, p.into());
        let g = make_native_fn(
            scope,
            cb_ke_accessor_get,
            &format!("get {name}"),
            0,
            Some(sl),
        );
        let s = make_native_fn(
            scope,
            cb_ke_accessor_set,
            &format!("set {name}"),
            1,
            Some(sl),
        );
        let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
        define_accessor(scope, &h, kep, k, g, s, true, true);
    }
    for &(name, len, tag) in &[("getKeyframes", 0, 0), ("setKeyframes", 1, 1)] {
        let p = v8::Array::new(scope, 2);
        p.set_index(scope, 0, v8::Integer::new(scope, tag).into());
        p.set_index(scope, 1, actx.into());
        let sl = alloc_patch_slot(scope, global, p.into());
        define_method_on(scope, kep, name, len, cb_ke_keyframes_method, Some(sl));
    }
    seal_iface(scope, ke_ctor, kep);
    actx.set_index(scope, 7, ke_ctor.into());

    // AnimationPlaybackEvent
    let Some((ape_ctor, apep)) = build_sub_iface(
        scope,
        global,
        "AnimationPlaybackEvent",
        1,
        "Event",
        cb_ape_ctor,
        Some(actx_slot),
    ) else {
        return;
    };
    for &(name, tag) in &[("currentTime", 0), ("timelineTime", 1)] {
        let p = v8::Array::new(scope, 2);
        p.set_index(scope, 0, v8::Integer::new(scope, tag).into());
        p.set_index(scope, 1, actx.into());
        let sl = alloc_patch_slot(scope, global, p.into());
        if let Some(g) = make_native_fn(scope, cb_ape_getter, &format!("get {name}"), 0, Some(sl)) {
            let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
            define_accessor(scope, &h, apep, k, Some(g), None, true, true);
        }
    }
    seal_iface(scope, ape_ctor, apep);
    actx.set_index(scope, 9, ape_ctor.into());

    // Document.prototype.timeline
    let dk = istr(scope, b"Document");
    let pk = istr(scope, b"prototype");
    if let Some(dp) = global
        .get(scope, dk.into())
        .and_then(as_obj)
        .and_then(|c| c.get(scope, pk.into()))
        .and_then(as_obj)
    {
        if let Some(g) = make_native_fn(
            scope,
            cb_doc_timeline_get,
            "get timeline",
            0,
            Some(actx_slot),
        ) {
            let tk: Local<Name> = istr(scope, b"timeline").into();
            define_accessor(scope, &h, dp, tk, Some(g), None, true, true);
        }
    }
}
