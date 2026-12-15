//! Native WebIDL `Animation` bindings, `__diting_animate`, and
//! `__diting_getAnimations` (Phase C3c-3).
//! Replaces `platform/animation.impl.js` (paired with `anim_math.rs`, `anim_effect.rs`, `anim_state.rs`).

use super::anim_effect::{actx_obj, document_timeline, install_anim_support, new_effect};
use super::anim_math::{
    compute_timing_progress, dbl, interpolate_prop, parse_keyframes, parse_timing, Timing,
};
use super::anim_state::{
    anim_changed, anim_current_time, anim_props, cancel_task, do_cancel, do_pause, do_play,
    eff_end, eff_rate, eff_slot_of, get_f, get_str_opt, is_relevant, make_animation, play_state_of,
    seek_anim, set_null, set_opt_f, set_str, settle_deferred, tl_now, update_rate,
};
use super::convert::{dom_string, fail, illegal_invocation, new_dom_exception};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get, RawCb,
};
use super::value_families::{
    build_sub_iface, call_method, define_method_on, push_hide_list, require_args, require_new,
    seal_iface,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn anim_api_external_refs() -> [RawCb; 7] {
    [
        cb_anim_ctor,
        cb_anim_getter,
        cb_anim_setter,
        cb_anim_method,
        cb_anim_update_rate,
        cb_diting_animate,
        cb_diting_get_animations,
    ]
}

fn get_anim_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    actx: Local<'_, v8::Array>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if this.is_object() {
        if let Some(o) = actx_obj(scope, actx, 2)
            .and_then(|wm| wm_get(scope, wm, this))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return Some(o);
        }
    }
    illegal_invocation(scope);
    None
}

fn read_prop<'s>(
    sc: &mut v8::PinScope<'s, '_>,
    o: Local<'_, v8::Object>,
    k: &str,
) -> Option<Local<'s, v8::Value>> {
    let ks = v8::String::new(sc, k).unwrap();
    o.get(sc, ks.into())
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_anim_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let pre = "Failed to construct 'Animation'";
    if !require_new(scope, &args, pre) {
        return;
    }
    let Some(actx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let eff_arg = args.get(0);
    let effect: Local<v8::Value> = if eff_arg.is_null_or_undefined() {
        v8::null(scope).into()
    } else {
        let ok = eff_arg.is_object()
            && actx_obj(scope, actx, 0)
                .and_then(|wm| wm_get(scope, wm, eff_arg))
                .map(|v| !v.is_undefined())
                .unwrap_or(false);
        if !ok {
            fail(
                scope,
                "parameter 1 is not of type 'AnimationEffect'.",
                Some(pre),
            );
            return;
        }
        eff_arg
    };
    let tl_arg = args.get(1);
    let timeline: Local<v8::Value> = if tl_arg.is_undefined() {
        let Some(dt) = document_timeline(scope, actx) else {
            return;
        };
        dt
    } else if tl_arg.is_null() {
        v8::null(scope).into()
    } else {
        let ok = tl_arg.is_object()
            && actx_obj(scope, actx, 1)
                .and_then(|wm| wm_get(scope, wm, tl_arg))
                .map(|v| !v.is_undefined())
                .unwrap_or(false);
        if !ok {
            fail(
                scope,
                "parameter 2 is not of type 'AnimationTimeline'.",
                Some(pre),
            );
            return;
        }
        tl_arg
    };
    if let Some(anim) = make_animation(scope, actx, args.new_target(), effect, timeline) {
        ReturnValue::from_function_callback_info(info).set(anim);
    }
}

unsafe extern "C" fn cb_anim_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(actx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(a) = get_anim_slot(scope, actx, args.this().into()) else {
        return;
    };
    match tag {
        0 => {
            if let Some(v) = read_prop(scope, a, "effect") {
                rv.set(v);
            }
        }
        1 => {
            if let Some(v) = read_prop(scope, a, "timeline") {
                rv.set(v);
            }
        }
        2 => {
            if let Some(v) = read_prop(scope, a, "startTime") {
                rv.set(v);
            }
        }
        3 => {
            let v: Local<v8::Value> = anim_current_time(scope, actx, a)
                .map(|n| v8::Number::new(scope, n).into())
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(v);
        }
        4 => {
            if let Some(v) = read_prop(scope, a, "rate") {
                rv.set(v);
            }
        }
        5 => {
            if let Some(v) = read_prop(scope, a, "rangeStart") {
                rv.set(v);
            }
        }
        6 => {
            if let Some(v) = read_prop(scope, a, "rangeEnd") {
                rv.set(v);
            }
        }
        7 => {
            let ps = play_state_of(scope, actx, a);
            rv.set(v8::String::new(scope, ps).unwrap().into());
        }
        8 => {
            if let Some(v) = read_prop(scope, a, "replace") {
                rv.set(v);
            }
        }
        9 => {
            let p = get_str_opt(scope, a, "task").is_some();
            rv.set(v8::Boolean::new(scope, p).into());
        }
        10 => {
            if let Some(v) = read_prop(scope, a, "id") {
                rv.set(v);
            }
        }
        11..=13 => {
            let htype = match tag {
                11 => "finish",
                12 => "cancel",
                _ => "remove",
            };
            let out = read_prop(scope, a, "handlers")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|h| read_prop(scope, h, htype))
                .filter(|v| v.is_function())
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(out);
        }
        14 | 15 => {
            let k = if tag == 14 { "finished" } else { "ready" };
            if let Some(d) =
                read_prop(scope, a, k).and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(p) = read_prop(scope, d, "promise") {
                    rv.set(p);
                }
            }
        }
        16 => {
            let Some(cur) = anim_current_time(scope, actx, a) else {
                rv.set(v8::null(scope).into());
                return;
            };
            let end = eff_end(scope, actx, a);
            let prog = if end == 0.0 {
                if cur >= 0.0 {
                    1.0
                } else {
                    0.0
                }
            } else {
                (cur / end).clamp(0.0, 1.0)
            };
            rv.set(v8::Number::new(scope, prog).into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_anim_setter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(actx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(a) = get_anim_slot(scope, actx, args.this().into()) else {
        return;
    };
    let v = args.get(0);
    match tag {
        0 => {
            if !v.is_null_or_undefined() {
                let ok = v.is_object()
                    && actx_obj(scope, actx, 0)
                        .and_then(|wm| wm_get(scope, wm, v))
                        .map(|x| !x.is_undefined())
                        .unwrap_or(false);
                if !ok {
                    fail(
                        scope,
                        "Failed to convert value to 'AnimationEffect'.",
                        Some("Failed to set the 'effect' property on 'Animation'"),
                    );
                    return;
                }
            }
            let next: Local<v8::Value> = if v.is_undefined() {
                v8::null(scope).into()
            } else {
                v
            };
            let ek = v8::String::new(scope, "effect").unwrap();
            let prev = a
                .get(scope, ek.into())
                .unwrap_or_else(|| v8::null(scope).into());
            if prev.strict_equals(next) {
                return;
            }
            if let Some(old_es) = eff_slot_of(scope, actx, a) {
                set_null(scope, old_es, "animation");
            }
            if !next.is_null() {
                if let Some(ns) = actx_obj(scope, actx, 0)
                    .and_then(|wm| wm_get(scope, wm, next))
                    .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                {
                    let ak = v8::String::new(scope, "animation").unwrap();
                    if let Some(prev_a) = ns
                        .get(scope, ak.into())
                        .and_then(|x| Local::<v8::Object>::try_from(x).ok())
                    {
                        set_null(scope, prev_a, "effect");
                        anim_changed(scope, actx, prev_a);
                    }
                    ns.set(scope, ak.into(), a.into());
                }
            }
            a.set(scope, ek.into(), next);
            anim_changed(scope, actx, a);
        }
        1 => {
            if !v.is_null_or_undefined() {
                let ok = v.is_object()
                    && actx_obj(scope, actx, 1)
                        .and_then(|wm| wm_get(scope, wm, v))
                        .map(|x| !x.is_undefined())
                        .unwrap_or(false);
                if !ok {
                    fail(
                        scope,
                        "Failed to convert value to 'AnimationTimeline'.",
                        Some("Failed to set the 'timeline' property on 'Animation'"),
                    );
                    return;
                }
            }
            let tk = v8::String::new(scope, "timeline").unwrap();
            let next: Local<v8::Value> = if v.is_undefined() {
                v8::null(scope).into()
            } else {
                v
            };
            a.set(scope, tk.into(), next);
            anim_changed(scope, actx, a);
        }
        2 => {
            let pre = "Failed to set the 'startTime' property on 'Animation'";
            let nv = if v.is_null_or_undefined() {
                None
            } else {
                let Some(n) = dbl(scope, v, pre) else {
                    return;
                };
                Some(n)
            };
            let prev = anim_current_time(scope, actx, a);
            set_opt_f(scope, a, "startTime", nv);
            let rate = get_f(scope, a, "rate").unwrap_or(1.0);
            if nv.is_some() {
                if rate != 0.0 {
                    set_null(scope, a, "hold");
                } else if get_f(scope, a, "hold").is_none() {
                    set_opt_f(scope, a, "hold", prev);
                }
            } else if prev.is_some() {
                set_opt_f(scope, a, "hold", prev);
            }
            if get_str_opt(scope, a, "task").is_some() {
                cancel_task(scope, a);
                if let Some(pr) = get_f(scope, a, "pendingRate") {
                    set_opt_f(scope, a, "rate", Some(pr));
                    set_null(scope, a, "pendingRate");
                }
                if let (Some(rd), Some(self_v)) = (
                    read_prop(scope, a, "ready")
                        .and_then(|x| Local::<v8::Object>::try_from(x).ok()),
                    read_prop(scope, a, "self"),
                ) {
                    settle_deferred(scope, rd, self_v);
                }
            }
            anim_changed(scope, actx, a);
        }
        3 => {
            let pre = "Failed to set the 'currentTime' property on 'Animation'";
            if v.is_null_or_undefined() {
                if anim_current_time(scope, actx, a).is_some() {
                    fail(
                        scope,
                        "currentTime may not be changed from resolved to unresolved",
                        Some(pre),
                    );
                }
                return;
            }
            let Some(n) = dbl(scope, v, pre) else {
                return;
            };
            seek_anim(scope, actx, a, n);
            anim_changed(scope, actx, a);
        }
        4 => {
            let Some(n) = dbl(
                scope,
                v,
                "Failed to set the 'playbackRate' property on 'Animation'",
            ) else {
                return;
            };
            let prev = anim_current_time(scope, actx, a);
            set_null(scope, a, "pendingRate");
            set_opt_f(scope, a, "rate", Some(n));
            if let Some(p) = prev {
                seek_anim(scope, actx, a, p);
            }
            anim_changed(scope, actx, a);
        }
        5 | 6 => {
            let key = if tag == 5 { "rangeStart" } else { "rangeEnd" };
            let s = if v.is_null_or_undefined() {
                "normal".to_string()
            } else {
                let pre = format!("Failed to set the '{key}' property on 'Animation'");
                let Some(ds) = dom_string(scope, v, &pre) else {
                    return;
                };
                ds
            };
            set_str(scope, a, key, &s);
        }
        10 => {
            let Some(s) = dom_string(scope, v, "Failed to set the 'id' property on 'Animation'")
            else {
                return;
            };
            set_str(scope, a, "id", &s);
        }
        11..=13 => {
            let htype = match tag {
                11 => "finish",
                12 => "cancel",
                _ => "remove",
            };
            if let Some(h) =
                read_prop(scope, a, "handlers").and_then(|x| Local::<v8::Object>::try_from(x).ok())
            {
                let tk = v8::String::new(scope, htype).unwrap();
                let val: Local<v8::Value> = if v.is_function() {
                    v
                } else {
                    v8::null(scope).into()
                };
                h.set(scope, tk.into(), val);
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_anim_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(actx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(a) = get_anim_slot(scope, actx, args.this().into()) else {
        return;
    };
    match tag {
        0 => do_cancel(scope, actx, a),
        1 => {
            let Some(es) = eff_slot_of(scope, actx, a) else {
                return;
            };
            let Some(tg) =
                read_prop(scope, es, "target").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            if !read_prop(scope, tg, "isConnected")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
            {
                let exc = new_dom_exception(
                    scope,
                    "Failed to execute 'commitStyles' on 'Animation': Target element is not rendered.",
                    "InvalidStateError",
                );
                scope.throw_exception(exc);
                return;
            }
            let mut timing = read_prop(scope, es, "timing")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .map(|o| Timing::from_js(scope, o))
                .unwrap_or_else(Timing::default_timing);
            timing.fill = "both".to_string();
            let cur = anim_current_time(scope, actx, a);
            let rate = get_f(scope, a, "rate").unwrap_or(1.0);
            let Some(prog) = compute_timing_progress(&timing, cur, rate).1 else {
                return;
            };
            let Some(kfs) = read_prop(scope, es, "keyframes")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let Some(style) =
                read_prop(scope, tg, "style").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            for p in anim_props(scope, es) {
                if let Some(val) = interpolate_prop(scope, kfs, &p, prog) {
                    let css_prop = if p == "cssFloat" {
                        "float".to_string()
                    } else {
                        let mut k = String::with_capacity(p.len() + 4);
                        for ch in p.chars() {
                            if ch.is_ascii_uppercase() {
                                k.push('-');
                                k.push(ch.to_ascii_lowercase());
                            } else {
                                k.push(ch);
                            }
                        }
                        k
                    };
                    let pk: Local<v8::Value> = v8::String::new(scope, &css_prop).unwrap().into();
                    let pv: Local<v8::Value> = v8::String::new(scope, &val).unwrap().into();
                    call_method(scope, style, "setProperty", &[pk, pv]);
                }
            }
        }
        2 => {
            let er = eff_rate(scope, a);
            let end = eff_end(scope, actx, a);
            if er == 0.0 {
                let exc = new_dom_exception(
                    scope,
                    "Failed to execute 'finish' on 'Animation': Cannot finish Animation with a playbackRate of 0.",
                    "InvalidStateError",
                );
                scope.throw_exception(exc);
                return;
            }
            if er > 0.0 && end.is_infinite() {
                let exc = new_dom_exception(
                    scope,
                    "Failed to execute 'finish' on 'Animation': Cannot finish Animation with an infinite target effect end.",
                    "InvalidStateError",
                );
                scope.throw_exception(exc);
                return;
            }
            set_opt_f(scope, a, "rate", Some(er));
            set_null(scope, a, "pendingRate");
            let limit = if er > 0.0 { end } else { 0.0 };
            seek_anim(scope, actx, a, limit);
            if get_f(scope, a, "startTime").is_none() {
                if let Some(t) = tl_now(scope, actx, a) {
                    set_opt_f(scope, a, "startTime", Some(t - limit / er));
                    set_null(scope, a, "hold");
                }
            }
            if get_str_opt(scope, a, "task").is_some() {
                cancel_task(scope, a);
                if let (Some(rd), Some(self_v)) = (
                    read_prop(scope, a, "ready")
                        .and_then(|x| Local::<v8::Object>::try_from(x).ok()),
                    read_prop(scope, a, "self"),
                ) {
                    settle_deferred(scope, rd, self_v);
                }
            }
            anim_changed(scope, actx, a);
        }
        3 => do_pause(scope, actx, a),
        4 => set_str(scope, a, "replace", "persisted"),
        5 => {
            let _ = do_play(scope, actx, a, true);
        }
        6 => {
            if read_prop(scope, a, "timeline")
                .map(|v| v.is_null_or_undefined())
                .unwrap_or(true)
            {
                let exc = new_dom_exception(
                    scope,
                    "Failed to execute 'reverse' on 'Animation': Cannot reverse an animation with no active timeline",
                    "InvalidStateError",
                );
                scope.throw_exception(exc);
                return;
            }
            let orig = get_f(scope, a, "pendingRate");
            let er = eff_rate(scope, a);
            update_rate(scope, actx, a, -er);
            if !do_play(scope, actx, a, true) {
                set_opt_f(scope, a, "pendingRate", orig);
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_anim_update_rate(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(actx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(a) = get_anim_slot(scope, actx, args.this().into()) else {
        return;
    };
    let pre = "Failed to execute 'updatePlaybackRate' on 'Animation'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(n) = dbl(scope, args.get(0), pre) else {
        return;
    };
    update_rate(scope, actx, a, n);
}

unsafe extern "C" fn cb_diting_animate(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(actx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let pre = "Failed to execute 'animate' on 'Element'";
    let el = args.get(0);
    let Some(kfs) = parse_keyframes(scope, args.get(1), pre, 1) else {
        return;
    };
    let opts = args.get(2);
    let base = Timing::default_timing();
    let Some(timing) = parse_timing(scope, opts, &base, pre, "EffectTiming") else {
        return;
    };
    let mut composite = "replace".to_string();
    let mut iter_composite = "replace".to_string();
    let mut pseudo: Option<String> = None;
    let mut id = String::new();
    if let Ok(oo) = Local::<v8::Object>::try_from(opts) {
        if let Some(cv) = read_prop(scope, oo, "composite").filter(|v| !v.is_undefined()) {
            let c = cv.to_rust_string_lossy(scope);
            if !matches!(c.as_str(), "replace" | "add" | "accumulate") {
                fail(
                    scope,
                    &format!("The provided value '{c}' is not a valid enum value of type CompositeOperation."),
                    Some(&format!("{pre}: Failed to read the 'composite' property from 'KeyframeAnimationOptions'")),
                );
                return;
            }
            composite = c;
        }
        if let Some(icv) = read_prop(scope, oo, "iterationComposite").filter(|v| !v.is_undefined())
        {
            let ic = icv.to_rust_string_lossy(scope);
            if !matches!(ic.as_str(), "replace" | "accumulate") {
                fail(
                    scope,
                    &format!("The provided value '{ic}' is not a valid enum value of type IterationCompositeOperation."),
                    Some(&format!("{pre}: Failed to read the 'iterationComposite' property from 'KeyframeAnimationOptions'")),
                );
                return;
            }
            iter_composite = ic;
        }
        if let Some(pv) =
            read_prop(scope, oo, "pseudoElement").filter(|v| !v.is_null_or_undefined())
        {
            pseudo = Some(pv.to_rust_string_lossy(scope));
        }
        if let Some(iv) = read_prop(scope, oo, "id").filter(|v| !v.is_undefined()) {
            let Some(s) = dom_string(scope, iv, pre) else {
                return;
            };
            id = s;
        }
    }
    let Some(ke_ctor) = actx.get_index(scope, 7) else {
        return;
    };
    let Some(anim_ctor) = actx.get_index(scope, 8) else {
        return;
    };
    let Some(eff) = new_effect(
        scope,
        actx,
        ke_ctor,
        el,
        kfs,
        &timing,
        &composite,
        pseudo.as_deref(),
    ) else {
        return;
    };
    if let Some(es) = actx_obj(scope, actx, 0)
        .and_then(|wm| wm_get(scope, wm, eff))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        set_str(scope, es, "iterationComposite", &iter_composite);
    }
    let Some(dt) = document_timeline(scope, actx) else {
        return;
    };
    let Some(anim) = make_animation(scope, actx, anim_ctor, eff, dt) else {
        return;
    };
    if let Some(a) = actx_obj(scope, actx, 2)
        .and_then(|wm| wm_get(scope, wm, anim))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        set_str(scope, a, "id", &id);
        if !do_play(scope, actx, a, true) {
            return;
        }
    }
    ReturnValue::from_function_callback_info(info).set(anim);
}

unsafe extern "C" fn cb_diting_get_animations(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(actx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let root = args.get(0);
    let subtree = args.get(1).boolean_value(scope);
    let conn_only = args.get(2).is_string() && args.get(2).to_rust_string_lossy(scope) == "doc";
    let global = scope.get_current_context().global(scope);
    let target_hint = if conn_only || subtree {
        None
    } else {
        Local::<v8::Object>::try_from(root).ok()
    };
    super::anim_interp_d2::flush_pending_transitions(scope, global, target_hint);
    let Some(live) = actx
        .get_index(scope, 5)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let mut hits: Vec<(i32, Local<v8::Value>)> = Vec::new();
    for i in 0..live.length() {
        let Some(a) = live
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if !is_relevant(scope, actx, a) {
            continue;
        }
        let Some(es) = eff_slot_of(scope, actx, a) else {
            continue;
        };
        let Some(tg) =
            read_prop(scope, es, "target").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let keep = if conn_only {
            read_prop(scope, tg, "isConnected")
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
        } else if tg.strict_equals(root) {
            true
        } else if subtree {
            Local::<v8::Object>::try_from(root)
                .ok()
                .and_then(|ro| call_method(scope, ro, "contains", &[tg.into()]))
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
        } else {
            false
        };
        if keep {
            let seq = read_prop(scope, a, "seq")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if let Some(self_v) = read_prop(scope, a, "self") {
                hits.push((seq, self_v));
            }
        }
    }
    hits.sort_by_key(|(s, _)| *s);
    let out = v8::Array::new(scope, hits.len() as i32);
    for (i, (_, v)) in hits.into_iter().enumerate() {
        out.set_index(scope, i as u32, v);
    }
    ReturnValue::from_function_callback_info(info).set(out.into());
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

pub fn install_animation_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let (Some(eff_wm), Some(tl_wm), Some(anim_wm), Some(ev_wm)) = (
        new_weak_map(scope, global),
        new_weak_map(scope, global),
        new_weak_map(scope, global),
        new_weak_map(scope, global),
    ) else {
        return;
    };

    let state = v8::Object::new(scope);
    let seqk = v8::String::new(scope, "seq").unwrap();
    let dtk = v8::String::new(scope, "docTimeline").unwrap();
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let nv: Local<v8::Value> = v8::null(scope).into();
    state.set(scope, seqk.into(), zero);
    state.set(scope, dtk.into(), nv);

    let actx = v8::Array::new(scope, 11);
    actx.set_index(scope, 0, eff_wm.into());
    actx.set_index(scope, 1, tl_wm.into());
    actx.set_index(scope, 2, anim_wm.into());
    actx.set_index(scope, 3, ev_wm.into());
    actx.set_index(scope, 4, state.into());
    actx.set_index(scope, 5, v8::Array::new(scope, 0).into());
    let actx_slot = alloc_patch_slot(scope, global, actx.into());
    let ac_k = v8::String::new(scope, "diting:anim_ctx").unwrap();
    let ac_priv = v8::Private::for_api(scope, Some(ac_k));
    let _ = global.set_private(scope, ac_priv, actx.into());

    install_anim_support(scope, global, actx, actx_slot);

    let Some((anim_ctor, ap)) = build_sub_iface(
        scope,
        global,
        "Animation",
        0,
        "EventTarget",
        cb_anim_ctor,
        Some(actx_slot),
    ) else {
        return;
    };
    actx.set_index(scope, 8, anim_ctor.into());

    let def_acc = |sc: &mut v8::PinScope<'_, '_>, name: &str, tag: i32, has_set: bool| {
        let p = v8::Array::new(sc, 2);
        p.set_index(sc, 0, v8::Integer::new(sc, tag).into());
        p.set_index(sc, 1, actx.into());
        let sl = alloc_patch_slot(sc, global, p.into());
        let g = make_native_fn(sc, cb_anim_getter, &format!("get {name}"), 0, Some(sl));
        let s = if has_set {
            make_native_fn(sc, cb_anim_setter, &format!("set {name}"), 1, Some(sl))
        } else {
            None
        };
        let k: Local<Name> = v8::String::new(sc, name).unwrap().into();
        define_accessor(sc, &h, ap, k, g, s, true, true);
    };
    def_acc(scope, "effect", 0, true);
    def_acc(scope, "timeline", 1, true);
    def_acc(scope, "startTime", 2, true);
    def_acc(scope, "currentTime", 3, true);
    def_acc(scope, "playbackRate", 4, true);
    def_acc(scope, "rangeStart", 5, true);
    def_acc(scope, "rangeEnd", 6, true);
    def_acc(scope, "playState", 7, false);
    def_acc(scope, "replaceState", 8, false);
    def_acc(scope, "pending", 9, false);
    def_acc(scope, "id", 10, true);
    def_acc(scope, "onfinish", 11, true);
    def_acc(scope, "oncancel", 12, true);
    def_acc(scope, "onremove", 13, true);
    def_acc(scope, "finished", 14, false);
    def_acc(scope, "ready", 15, false);

    for &(name, tag) in &[
        ("cancel", 0),
        ("commitStyles", 1),
        ("finish", 2),
        ("pause", 3),
        ("persist", 4),
        ("play", 5),
        ("reverse", 6),
    ] {
        let p = v8::Array::new(scope, 2);
        p.set_index(scope, 0, v8::Integer::new(scope, tag).into());
        p.set_index(scope, 1, actx.into());
        let sl = alloc_patch_slot(scope, global, p.into());
        define_method_on(scope, ap, name, 0, cb_anim_method, Some(sl));
    }
    define_method_on(
        scope,
        ap,
        "updatePlaybackRate",
        1,
        cb_anim_update_rate,
        Some(actx_slot),
    );
    def_acc(scope, "overallProgress", 16, false);
    seal_iface(scope, anim_ctor, ap);

    for (name, len, cb) in [
        ("__diting_animate", 4, cb_diting_animate as RawCb),
        (
            "__diting_getAnimations",
            3,
            cb_diting_get_animations as RawCb,
        ),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, len, Some(actx_slot)) {
            let k = v8::String::new(scope, name).unwrap();
            let _ =
                global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
            push_hide_list(scope, global, name);
        }
    }
}
