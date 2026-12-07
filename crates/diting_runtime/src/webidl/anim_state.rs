//! Web Animations `Animation` state machine, timers, replace-state sweep,
//! and deferred-promise helpers (Phase C3c-3).

use super::anim_effect::{actx_obj, pnow};
use super::anim_math::{compute_timing_progress, ends_of, Timing};
use super::convert::new_dom_exception;
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::notification_api::call_event_state_trusted;
use super::value_families::{call_method, reflect_construct};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local};

const FRAME_MS: i32 = 16;

pub(crate) fn anim_state_external_refs() -> [RawCb; 4] {
    [
        cb_anim_fire_timer,
        cb_anim_task_timer,
        cb_anim_arm_timer,
        cb_anim_finish_microtask,
    ]
}

// ---------------------------------------------------------------------------
// Slot / promise / timer helpers
// ---------------------------------------------------------------------------

pub(super) fn get_f(
    scope: &mut v8::PinScope<'_, '_>,
    o: Local<v8::Object>,
    k: &str,
) -> Option<f64> {
    let ks = v8::String::new(scope, k).unwrap();
    let v = o.get(scope, ks.into())?;
    if v.is_null_or_undefined() {
        None
    } else {
        v.number_value(scope)
    }
}

pub(super) fn set_opt_f(
    scope: &mut v8::PinScope<'_, '_>,
    o: Local<v8::Object>,
    k: &str,
    val: Option<f64>,
) {
    let ks = v8::String::new(scope, k).unwrap();
    let v: Local<v8::Value> = match val {
        Some(n) => v8::Number::new(scope, n).into(),
        None => v8::null(scope).into(),
    };
    o.set(scope, ks.into(), v);
}

pub(super) fn get_str_opt(
    scope: &mut v8::PinScope<'_, '_>,
    o: Local<v8::Object>,
    k: &str,
) -> Option<String> {
    let ks = v8::String::new(scope, k).unwrap();
    let v = o.get(scope, ks.into())?;
    v.is_string().then(|| v.to_rust_string_lossy(scope))
}

pub(super) fn set_str(scope: &mut v8::PinScope<'_, '_>, o: Local<v8::Object>, k: &str, val: &str) {
    let ks = v8::String::new(scope, k).unwrap();
    let sv: Local<v8::Value> = v8::String::new(scope, val).unwrap().into();
    o.set(scope, ks.into(), sv);
}

pub(super) fn set_null(scope: &mut v8::PinScope<'_, '_>, o: Local<v8::Object>, k: &str) {
    let ks = v8::String::new(scope, k).unwrap();
    let nv: Local<v8::Value> = v8::null(scope).into();
    o.set(scope, ks.into(), nv);
}

pub(super) fn make_deferred<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    actx: Local<'_, v8::Array>,
    resolved: bool,
) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let pk = v8::String::new(scope, "Promise").unwrap();
    let p_ctor = Local::<v8::Object>::try_from(global.get(scope, pk.into())?).ok()?;
    let wr =
        Local::<v8::Object>::try_from(call_method(scope, p_ctor, "withResolvers", &[])?).ok()?;
    let prk = v8::String::new(scope, "promise").unwrap();
    let rsk = v8::String::new(scope, "resolve").unwrap();
    let rjk = v8::String::new(scope, "reject").unwrap();
    let promise = wr.get(scope, prk.into())?;
    if let (Ok(po), Some(noop)) = (
        Local::<v8::Object>::try_from(promise),
        actx.get_index(scope, 10),
    ) {
        call_method(scope, po, "catch", &[noop]);
    }
    let d = v8::Object::new(scope);
    let sk = v8::String::new(scope, "settled").unwrap();
    let bv: Local<v8::Value> = v8::Boolean::new(scope, resolved).into();
    d.set(scope, sk.into(), bv);
    d.set(scope, prk.into(), promise);
    if let Some(r) = wr.get(scope, rsk.into()) {
        d.set(scope, rsk.into(), r);
    }
    if let Some(r) = wr.get(scope, rjk.into()) {
        d.set(scope, rjk.into(), r);
    }
    Some(d)
}

pub(super) fn settle_deferred(
    scope: &mut v8::PinScope<'_, '_>,
    d: Local<v8::Object>,
    val: Local<v8::Value>,
) {
    let sk = v8::String::new(scope, "settled").unwrap();
    if d.get(scope, sk.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return;
    }
    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    d.set(scope, sk.into(), tv);
    let rsk = v8::String::new(scope, "resolve").unwrap();
    if let Some(rf) = d
        .get(scope, rsk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let u: Local<v8::Value> = v8::undefined(scope).into();
        rf.call(scope, u, &[val]);
    }
}

fn reject_deferred(scope: &mut v8::PinScope<'_, '_>, d: Local<v8::Object>, err: Local<v8::Value>) {
    let sk = v8::String::new(scope, "settled").unwrap();
    if d.get(scope, sk.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return;
    }
    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    d.set(scope, sk.into(), tv);
    let rjk = v8::String::new(scope, "reject").unwrap();
    if let Some(rf) = d
        .get(scope, rjk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let u: Local<v8::Value> = v8::undefined(scope).into();
        rf.call(scope, u, &[err]);
    }
}

fn ensure_pending_ready(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<v8::Array>,
    a: Local<v8::Object>,
) {
    let rk = v8::String::new(scope, "ready").unwrap();
    let sk = v8::String::new(scope, "settled").unwrap();
    let settled = a
        .get(scope, rk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| d.get(scope, sk.into()))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(true);
    if settled {
        if let Some(nd) = make_deferred(scope, actx, false) {
            a.set(scope, rk.into(), nd.into());
        }
    }
}

fn call_global_timer<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    name: &str,
    argv: &[Local<'_, v8::Value>],
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let k = v8::String::new(scope, name).unwrap();
    let f = Local::<v8::Function>::try_from(global.get(scope, k.into())?).ok()?;
    f.call(scope, global.into(), argv)
}

// ---------------------------------------------------------------------------
// Core state machine
// ---------------------------------------------------------------------------

pub(super) fn tl_now(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<v8::Array>,
    a: Local<v8::Object>,
) -> Option<f64> {
    let tlk = v8::String::new(scope, "timeline").unwrap();
    let tl = a
        .get(scope, tlk.into())
        .filter(|v| !v.is_null_or_undefined())?;
    let tl_wm = actx_obj(scope, actx, 1)?;
    let s = Local::<v8::Object>::try_from(wm_get(scope, tl_wm, tl)?).ok()?;
    let ok = v8::String::new(scope, "origin").unwrap();
    let origin = s
        .get(scope, ok.into())
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    Some(pnow(scope) - origin)
}

pub(super) fn eff_slot_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    actx: Local<'_, v8::Array>,
    a: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let ek = v8::String::new(scope, "effect").unwrap();
    let eff = a
        .get(scope, ek.into())
        .filter(|v| !v.is_null_or_undefined())?;
    let wm = actx_obj(scope, actx, 0)?;
    Local::<v8::Object>::try_from(wm_get(scope, wm, eff)?).ok()
}

pub(super) fn eff_end(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<v8::Array>,
    a: Local<v8::Object>,
) -> f64 {
    let Some(es) = eff_slot_of(scope, actx, a) else {
        return 0.0;
    };
    let tk = v8::String::new(scope, "timing").unwrap();
    let t = es
        .get(scope, tk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| Timing::from_js(scope, o))
        .unwrap_or_else(Timing::default_timing);
    ends_of(&t).1
}

pub(super) fn eff_rate(scope: &mut v8::PinScope<'_, '_>, a: Local<v8::Object>) -> f64 {
    get_f(scope, a, "pendingRate").unwrap_or_else(|| get_f(scope, a, "rate").unwrap_or(1.0))
}

pub(super) fn anim_current_time(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<v8::Array>,
    a: Local<v8::Object>,
) -> Option<f64> {
    if let Some(h) = get_f(scope, a, "hold") {
        return Some(h);
    }
    let t = tl_now(scope, actx, a)?;
    let st = get_f(scope, a, "startTime")?;
    let rate = get_f(scope, a, "rate").unwrap_or(1.0);
    Some((t - st) * rate)
}

pub(super) fn play_state_of(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<v8::Array>,
    a: Local<v8::Object>,
) -> &'static str {
    let cur = anim_current_time(scope, actx, a);
    let task = get_str_opt(scope, a, "task");
    if cur.is_none() && task.is_none() {
        return "idle";
    }
    let st = get_f(scope, a, "startTime");
    if task.as_deref() == Some("pause")
        || (st.is_none() && task.as_deref() != Some("play") && task.as_deref() != Some("rate"))
    {
        return "paused";
    }
    let end = eff_end(scope, actx, a);
    let er = eff_rate(scope, a);
    if let Some(c) = cur {
        if (er > 0.0 && c >= end) || (er < 0.0 && c <= 0.0) {
            return "finished";
        }
    }
    "running"
}

fn fire_event(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<v8::Array>,
    a: Local<v8::Object>,
    kind: &str,
) {
    let data = v8::Array::new(scope, 3);
    data.set_index(scope, 0, actx.into());
    data.set_index(scope, 1, a.into());
    data.set_index(scope, 2, v8::String::new(scope, kind).unwrap().into());
    if let Some(cb) = v8::Function::builder_raw(cb_anim_fire_timer)
        .length(0)
        .data(data.into())
        .build(scope)
    {
        let ms: Local<v8::Value> = v8::Integer::new(scope, FRAME_MS).into();
        call_global_timer(scope, "setTimeout", &[cb.into(), ms]);
    }
}

fn schedule_task(scope: &mut v8::PinScope<'_, '_>, actx: Local<v8::Array>, a: Local<v8::Object>) {
    let fk = v8::String::new(scope, "frame").unwrap();
    if a.get(scope, fk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        != 0
    {
        return;
    }
    let data = v8::Array::new(scope, 2);
    data.set_index(scope, 0, actx.into());
    data.set_index(scope, 1, a.into());
    if let Some(cb) = v8::Function::builder_raw(cb_anim_task_timer)
        .length(0)
        .data(data.into())
        .build(scope)
    {
        let ms: Local<v8::Value> = v8::Integer::new(scope, FRAME_MS).into();
        if let Some(tid) = call_global_timer(scope, "setTimeout", &[cb.into(), ms]) {
            a.set(scope, fk.into(), tid);
        }
    }
}

pub(super) fn cancel_task(scope: &mut v8::PinScope<'_, '_>, a: Local<v8::Object>) {
    let fk = v8::String::new(scope, "frame").unwrap();
    let tid = a
        .get(scope, fk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if tid != 0 {
        let tid_v: Local<v8::Value> = v8::Integer::new(scope, tid).into();
        call_global_timer(scope, "clearTimeout", &[tid_v]);
        let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        a.set(scope, fk.into(), zero);
    }
    set_null(scope, a, "task");
}

fn run_task(scope: &mut v8::PinScope<'_, '_>, actx: Local<v8::Array>, a: Local<v8::Object>) {
    let Some(task) = get_str_opt(scope, a, "task") else {
        return;
    };
    let Some(t) = tl_now(scope, actx, a) else {
        let fk = v8::String::new(scope, "frame").unwrap();
        let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        a.set(scope, fk.into(), zero);
        schedule_task(scope, actx, a);
        return;
    };
    if task == "play" {
        if let Some(pr) = get_f(scope, a, "pendingRate") {
            set_opt_f(scope, a, "rate", Some(pr));
            set_null(scope, a, "pendingRate");
        }
        if let Some(h) = get_f(scope, a, "hold") {
            let rate = get_f(scope, a, "rate").unwrap_or(1.0);
            set_opt_f(
                scope,
                a,
                "startTime",
                Some(if rate != 0.0 { t - h / rate } else { t }),
            );
            if rate != 0.0 {
                set_null(scope, a, "hold");
            }
        }
    } else if task == "pause" {
        let cur = anim_current_time(scope, actx, a);
        if let Some(pr) = get_f(scope, a, "pendingRate") {
            set_opt_f(scope, a, "rate", Some(pr));
            set_null(scope, a, "pendingRate");
        }
        if let Some(c) = cur {
            set_opt_f(scope, a, "hold", Some(c));
        }
        set_null(scope, a, "startTime");
    } else if task == "rate" {
        let cur = anim_current_time(scope, actx, a);
        if let Some(pr) = get_f(scope, a, "pendingRate") {
            set_opt_f(scope, a, "rate", Some(pr));
            set_null(scope, a, "pendingRate");
            if let Some(c) = cur {
                if get_f(scope, a, "hold").is_none() && pr != 0.0 {
                    set_opt_f(scope, a, "startTime", Some(t - c / pr));
                }
            }
        }
    }
    set_null(scope, a, "task");
    let rk = v8::String::new(scope, "ready").unwrap();
    let sk = v8::String::new(scope, "self").unwrap();
    if let (Some(rd), Some(self_v)) = (
        a.get(scope, rk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        a.get(scope, sk.into()),
    ) {
        settle_deferred(scope, rd, self_v);
    }
    anim_changed(scope, actx, a);
}

fn arm_finish_timer(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<v8::Array>,
    a: Local<v8::Object>,
) {
    let tk = v8::String::new(scope, "timer").unwrap();
    let tid = a
        .get(scope, tk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if tid != 0 {
        let tid_v: Local<v8::Value> = v8::Integer::new(scope, tid).into();
        call_global_timer(scope, "clearTimeout", &[tid_v]);
        let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        a.set(scope, tk.into(), zero);
    }
    let rate = get_f(scope, a, "rate").unwrap_or(1.0);
    if play_state_of(scope, actx, a) != "running"
        || get_f(scope, a, "startTime").is_none()
        || rate == 0.0
        || get_f(scope, a, "hold").is_some()
    {
        return;
    }
    let Some(cur) = anim_current_time(scope, actx, a) else {
        return;
    };
    let end = eff_end(scope, actx, a);
    let remain = if rate > 0.0 {
        (end - cur) / rate
    } else {
        cur / -rate
    };
    if !remain.is_finite() || remain < 0.0 {
        return;
    }
    let data = v8::Array::new(scope, 2);
    data.set_index(scope, 0, actx.into());
    data.set_index(scope, 1, a.into());
    if let Some(cb) = v8::Function::builder_raw(cb_anim_arm_timer)
        .length(0)
        .data(data.into())
        .build(scope)
    {
        let ms: Local<v8::Value> = v8::Number::new(scope, remain.ceil() + 1.0).into();
        if let Some(new_tid) = call_global_timer(scope, "setTimeout", &[cb.into(), ms]) {
            a.set(scope, tk.into(), new_tid);
        }
    }
}

fn in_effect(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<v8::Array>,
    a: Local<v8::Object>,
) -> bool {
    let Some(es) = eff_slot_of(scope, actx, a) else {
        return false;
    };
    let tk = v8::String::new(scope, "timing").unwrap();
    let t = es
        .get(scope, tk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|o| Timing::from_js(scope, o))
        .unwrap_or_else(Timing::default_timing);
    let cur = anim_current_time(scope, actx, a);
    let rate = get_f(scope, a, "rate").unwrap_or(1.0);
    compute_timing_progress(&t, cur, rate).1.is_some()
}

pub(super) fn is_relevant(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<v8::Array>,
    a: Local<v8::Object>,
) -> bool {
    if get_str_opt(scope, a, "replace").as_deref() == Some("removed") {
        return false;
    }
    let ek = v8::String::new(scope, "effect").unwrap();
    if a.get(scope, ek.into())
        .map(|v| v.is_null_or_undefined())
        .unwrap_or(true)
    {
        return false;
    }
    let ps = play_state_of(scope, actx, a);
    ps != "idle" && (ps != "finished" || in_effect(scope, actx, a))
}

fn live_add(scope: &mut v8::PinScope<'_, '_>, actx: Local<v8::Array>, a: Local<v8::Object>) {
    let Some(live) = actx
        .get_index(scope, 5)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let len = live.length();
    for i in 0..len {
        if live
            .get_index(scope, i)
            .map(|v| v.strict_equals(a.into()))
            .unwrap_or(false)
        {
            return;
        }
    }
    live.set_index(scope, len, a.into());
}

fn live_delete(scope: &mut v8::PinScope<'_, '_>, actx: Local<v8::Array>, a: Local<v8::Object>) {
    let Some(live) = actx
        .get_index(scope, 5)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let len = live.length();
    let mut kept: Vec<Local<v8::Value>> = Vec::with_capacity(len as usize);
    let mut found = false;
    for i in 0..len {
        if let Some(v) = live.get_index(scope, i) {
            if v.strict_equals(a.into()) {
                found = true;
            } else {
                kept.push(v);
            }
        }
    }
    if found {
        let lk = v8::String::new(scope, "length").unwrap();
        let nl: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, kept.len() as u32).into();
        live.set(scope, lk.into(), nl);
        for (i, v) in kept.into_iter().enumerate() {
            live.set_index(scope, i as u32, v);
        }
    }
}

pub(super) fn anim_props(scope: &mut v8::PinScope<'_, '_>, es: Local<v8::Object>) -> Vec<String> {
    let kfk = v8::String::new(scope, "keyframes").unwrap();
    let pk = v8::String::new(scope, "props").unwrap();
    let mut out = Vec::new();
    let Some(arr) = es
        .get(scope, kfk.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return out;
    };
    for i in 0..arr.length() {
        let Some(po) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|o| o.get(scope, pk.into()))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if let Some(keys) = po.get_own_property_names(scope, v8::GetPropertyNamesArgs::default()) {
            for j in 0..keys.length() {
                if let Some(kv) = keys.get_index(scope, j) {
                    let s = kv.to_rust_string_lossy(scope);
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
            }
        }
    }
    out
}

fn sweep_replaced(scope: &mut v8::PinScope<'_, '_>, actx: Local<v8::Array>) {
    let Some(live) = actx
        .get_index(scope, 5)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let mut fin: Vec<(i32, Local<v8::Object>)> = Vec::new();
    let tgk = v8::String::new(scope, "target").unwrap();
    let seqk = v8::String::new(scope, "seq").unwrap();
    for i in 0..live.length() {
        let Some(a) = live
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if get_str_opt(scope, a, "replace").as_deref() != Some("active")
            || play_state_of(scope, actx, a) != "finished"
        {
            continue;
        }
        let Some(es) = eff_slot_of(scope, actx, a) else {
            continue;
        };
        if es
            .get(scope, tgk.into())
            .map(|v| v.is_null_or_undefined())
            .unwrap_or(true)
        {
            continue;
        }
        let seq = a
            .get(scope, seqk.into())
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        fin.push((seq, a));
    }
    fin.sort_by_key(|(s, _)| *s);
    let cmk = v8::String::new(scope, "composite").unwrap();
    let kfk = v8::String::new(scope, "keyframes").unwrap();

    for i in 0..fin.len() {
        let x = fin[i].1;
        let Some(xs) = eff_slot_of(scope, actx, x) else {
            continue;
        };
        let Some(xtg) = xs.get(scope, tgk.into()) else {
            continue;
        };
        let x_props = anim_props(scope, xs);
        for j in (i + 1..fin.len()).rev() {
            let y = fin[j].1;
            let Some(ys) = eff_slot_of(scope, actx, y) else {
                continue;
            };
            if !ys
                .get(scope, tgk.into())
                .map(|v| v.strict_equals(xtg))
                .unwrap_or(false)
                || ys
                    .get(scope, cmk.into())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .as_deref()
                    != Some("replace")
                || !in_effect(scope, actx, y)
            {
                continue;
            }
            let non_replace_kf = ys
                .get(scope, kfk.into())
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .map(|arr| {
                    (0..arr.length()).any(|idx| {
                        arr.get_index(scope, idx)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|k| k.get(scope, cmk.into()))
                            .map(|c| {
                                !matches!(
                                    c.to_rust_string_lossy(scope).as_str(),
                                    "auto" | "replace"
                                )
                            })
                            .unwrap_or(false)
                    })
                })
                .unwrap_or(false);
            if non_replace_kf {
                continue;
            }
            let y_props = anim_props(scope, ys);
            if !x_props.iter().all(|p| y_props.contains(p)) {
                continue;
            }
            set_str(scope, x, "replace", "removed");
            live_delete(scope, actx, x);
            fire_event(scope, actx, x, "remove");
            break;
        }
    }
}

pub(super) fn anim_changed(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<v8::Array>,
    a: Local<v8::Object>,
) {
    let rate = get_f(scope, a, "rate").unwrap_or(1.0);
    if get_str_opt(scope, a, "task").is_none()
        && get_f(scope, a, "hold").is_some()
        && get_f(scope, a, "startTime").is_some()
        && rate != 0.0
        && play_state_of(scope, actx, a) != "finished"
    {
        if let (Some(t), Some(h)) = (tl_now(scope, actx, a), get_f(scope, a, "hold")) {
            set_opt_f(scope, a, "startTime", Some(t - h / rate));
            set_null(scope, a, "hold");
        }
    }
    let ps = play_state_of(scope, actx, a);
    let fnk = v8::String::new(scope, "finishNotified").unwrap();
    if ps == "finished" && get_str_opt(scope, a, "task").is_none() {
        let end = eff_end(scope, actx, a);
        if get_f(scope, a, "hold").is_none() {
            set_opt_f(scope, a, "hold", Some(if rate > 0.0 { end } else { 0.0 }));
        }
        if !a
            .get(scope, fnk.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
            a.set(scope, fnk.into(), tv);
            let data = v8::Array::new(scope, 2);
            data.set_index(scope, 0, actx.into());
            data.set_index(scope, 1, a.into());
            if let Some(cb) = v8::Function::builder_raw(cb_anim_finish_microtask)
                .length(0)
                .data(data.into())
                .build(scope)
            {
                call_global_timer(scope, "queueMicrotask", &[cb.into()]);
            }
            fire_event(scope, actx, a, "finish");
            sweep_replaced(scope, actx);
        }
    } else if ps != "finished" {
        let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
        a.set(scope, fnk.into(), fv);
    }
    let ek = v8::String::new(scope, "effect").unwrap();
    let has_eff = a
        .get(scope, ek.into())
        .map(|v| !v.is_null_or_undefined())
        .unwrap_or(false);
    if has_eff && ps != "idle" {
        live_add(scope, actx, a);
    } else {
        live_delete(scope, actx, a);
    }
    if ps == "finished" && !in_effect(scope, actx, a) {
        live_delete(scope, actx, a);
    }
    arm_finish_timer(scope, actx, a);
}

pub(super) fn seek_anim(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<v8::Array>,
    a: Local<v8::Object>,
    v: f64,
) {
    if get_str_opt(scope, a, "task").as_deref() == Some("pause") {
        cancel_task(scope, a);
        set_null(scope, a, "startTime");
        if let Some(pr) = get_f(scope, a, "pendingRate") {
            set_opt_f(scope, a, "rate", Some(pr));
            set_null(scope, a, "pendingRate");
        }
        let rk = v8::String::new(scope, "ready").unwrap();
        let sk = v8::String::new(scope, "self").unwrap();
        if let (Some(rd), Some(self_v)) = (
            a.get(scope, rk.into())
                .and_then(|x| Local::<v8::Object>::try_from(x).ok()),
            a.get(scope, sk.into()),
        ) {
            settle_deferred(scope, rd, self_v);
        }
    }
    let t = tl_now(scope, actx, a);
    let rate = get_f(scope, a, "rate").unwrap_or(1.0);
    match t {
        Some(now) if get_f(scope, a, "startTime").is_some() && rate != 0.0 => {
            set_opt_f(scope, a, "startTime", Some(now - v / rate));
            set_null(scope, a, "hold");
        }
        _ => {
            set_opt_f(scope, a, "hold", Some(v));
        }
    }
}

pub(super) fn do_play(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<v8::Array>,
    a: Local<v8::Object>,
    rewind: bool,
) -> bool {
    let er = eff_rate(scope, a);
    let cur = anim_current_time(scope, actx, a);
    let end = eff_end(scope, actx, a);
    let mut seeked = false;
    if rewind {
        if er > 0.0 && (cur.is_none() || cur.unwrap() < 0.0 || cur.unwrap() >= end) {
            set_opt_f(scope, a, "hold", Some(0.0));
            seeked = true;
        } else if er < 0.0 && (cur.is_none() || cur.unwrap() <= 0.0 || cur.unwrap() > end) {
            if end.is_infinite() {
                let exc = new_dom_exception(
                    scope,
                    "Failed to execute 'play' on 'Animation': Cannot play reversed Animation with infinite target effect end.",
                    "InvalidStateError",
                );
                scope.throw_exception(exc);
                return false;
            }
            set_opt_f(scope, a, "hold", Some(end));
            seeked = true;
        } else if er == 0.0 && cur.is_none() {
            set_opt_f(scope, a, "hold", Some(0.0));
            seeked = true;
        }
    }
    let had_task = get_str_opt(scope, a, "task").is_some();
    if get_f(scope, a, "hold").is_some() {
        set_null(scope, a, "startTime");
    }
    if get_f(scope, a, "hold").is_none()
        && !had_task
        && get_f(scope, a, "pendingRate").is_none()
        && !seeked
    {
        anim_changed(scope, actx, a);
        return true;
    }
    let fk = v8::String::new(scope, "finished").unwrap();
    let sk = v8::String::new(scope, "settled").unwrap();
    let fin_settled = a
        .get(scope, fk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| d.get(scope, sk.into()))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if fin_settled {
        if let Some(nd) = make_deferred(scope, actx, false) {
            a.set(scope, fk.into(), nd.into());
        }
    }
    let fnk = v8::String::new(scope, "finishNotified").unwrap();
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    a.set(scope, fnk.into(), fv);
    set_str(scope, a, "task", "play");
    ensure_pending_ready(scope, actx, a);
    schedule_task(scope, actx, a);
    anim_changed(scope, actx, a);
    true
}

pub(super) fn do_pause(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<v8::Array>,
    a: Local<v8::Object>,
) {
    let cur_task = get_str_opt(scope, a, "task");
    if cur_task.as_deref() == Some("pause") {
        return;
    }
    if play_state_of(scope, actx, a) == "paused" && cur_task.is_none() {
        return;
    }
    let er = eff_rate(scope, a);
    if anim_current_time(scope, actx, a).is_none() {
        if er >= 0.0 {
            set_opt_f(scope, a, "hold", Some(0.0));
        } else {
            let end = eff_end(scope, actx, a);
            if end.is_infinite() {
                let exc = new_dom_exception(
                    scope,
                    "Failed to execute 'pause' on 'Animation': Cannot pause reversed Animation with infinite target effect end.",
                    "InvalidStateError",
                );
                scope.throw_exception(exc);
                return;
            }
            set_opt_f(scope, a, "hold", Some(end));
        }
    }
    let had_play = cur_task.as_deref() == Some("play");
    set_str(scope, a, "task", "pause");
    if !had_play {
        ensure_pending_ready(scope, actx, a);
    }
    schedule_task(scope, actx, a);
    anim_changed(scope, actx, a);
}

pub(super) fn do_cancel(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<v8::Array>,
    a: Local<v8::Object>,
) {
    if play_state_of(scope, actx, a) != "idle" {
        let fk = v8::String::new(scope, "finished").unwrap();
        let rk = v8::String::new(scope, "ready").unwrap();
        let sk = v8::String::new(scope, "self").unwrap();
        let err1 = new_dom_exception(scope, "The user aborted a request.", "AbortError");
        if let Some(fd) = a
            .get(scope, fk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            reject_deferred(scope, fd, err1);
        }
        let err2 = new_dom_exception(scope, "The user aborted a request.", "AbortError");
        if let Some(rd) = a
            .get(scope, rk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            reject_deferred(scope, rd, err2);
        }
        fire_event(scope, actx, a, "cancel");
        if let Some(nf) = make_deferred(scope, actx, false) {
            a.set(scope, fk.into(), nf.into());
        }
        if let Some(nr) = make_deferred(scope, actx, true) {
            let rsk = v8::String::new(scope, "resolve").unwrap();
            if let (Some(rf), Some(self_v)) = (
                nr.get(scope, rsk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
                a.get(scope, sk.into()),
            ) {
                let u: Local<v8::Value> = v8::undefined(scope).into();
                rf.call(scope, u, &[self_v]);
            }
            a.set(scope, rk.into(), nr.into());
        }
    }
    cancel_task(scope, a);
    if let Some(pr) = get_f(scope, a, "pendingRate") {
        set_opt_f(scope, a, "rate", Some(pr));
        set_null(scope, a, "pendingRate");
    }
    set_null(scope, a, "hold");
    set_null(scope, a, "startTime");
    let fnk = v8::String::new(scope, "finishNotified").unwrap();
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    a.set(scope, fnk.into(), fv);
    anim_changed(scope, actx, a);
}

pub(super) fn update_rate(
    scope: &mut v8::PinScope<'_, '_>,
    actx: Local<v8::Array>,
    a: Local<v8::Object>,
    v: f64,
) {
    let ps = play_state_of(scope, actx, a);
    if ps == "idle" || ps == "paused" {
        let prev = anim_current_time(scope, actx, a);
        set_null(scope, a, "pendingRate");
        set_opt_f(scope, a, "rate", Some(v));
        if let Some(p) = prev {
            seek_anim(scope, actx, a, p);
        }
        anim_changed(scope, actx, a);
        return;
    }
    set_opt_f(scope, a, "pendingRate", Some(v));
    if get_str_opt(scope, a, "task").is_none() {
        set_str(scope, a, "task", "rate");
        ensure_pending_ready(scope, actx, a);
        schedule_task(scope, actx, a);
    }
    anim_changed(scope, actx, a);
}

pub(super) fn make_animation<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    actx: Local<'_, v8::Array>,
    new_target: Local<'_, v8::Value>,
    effect: Local<'_, v8::Value>,
    timeline: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let global = scope.get_current_context().global(scope);
    let self_v = reflect_construct(scope, global, "EventTarget", &[], new_target)?;
    let ready = make_deferred(scope, actx, true)?;
    let rsk = v8::String::new(scope, "resolve").unwrap();
    if let Some(rf) = ready
        .get(scope, rsk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let u: Local<v8::Value> = v8::undefined(scope).into();
        rf.call(scope, u, &[self_v]);
    }
    let finished = make_deferred(scope, actx, false)?;
    let st = actx_obj(scope, actx, 4)?;
    let seqk = v8::String::new(scope, "seq").unwrap();
    let seq = st
        .get(scope, seqk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        + 1;
    let seq_v: Local<v8::Value> = v8::Integer::new(scope, seq).into();
    st.set(scope, seqk.into(), seq_v);

    let a = v8::Object::new(scope);
    let set_p = |sc: &mut v8::PinScope<'_, '_>, k: &str, v: Local<v8::Value>| {
        let ks = v8::String::new(sc, k).unwrap();
        a.set(sc, ks.into(), v);
    };
    set_p(scope, "self", self_v);
    set_p(scope, "effect", effect);
    set_p(scope, "timeline", timeline);
    let nv: Local<v8::Value> = v8::null(scope).into();
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let one: Local<v8::Value> = v8::Number::new(scope, 1.0).into();
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    set_p(scope, "startTime", nv);
    set_p(scope, "hold", nv);
    set_p(scope, "rate", one);
    set_p(scope, "pendingRate", nv);
    set_p(scope, "task", nv);
    set_p(scope, "frame", zero);
    set_p(scope, "timer", zero);
    set_p(scope, "ready", ready.into());
    set_p(scope, "finished", finished.into());
    set_str(scope, a, "id", "");
    set_str(scope, a, "replace", "active");
    set_p(scope, "finishNotified", fv);
    set_p(scope, "seq", seq_v);
    let handlers = v8::Object::new(scope);
    set_p(scope, "handlers", handlers.into());
    set_str(scope, a, "rangeStart", "normal");
    set_str(scope, a, "rangeEnd", "normal");

    let anim_wm = actx_obj(scope, actx, 2)?;
    wm_set(scope, anim_wm, self_v, a.into());

    if !effect.is_null_or_undefined() {
        if let Some(es) = actx_obj(scope, actx, 0)
            .and_then(|wm| wm_get(scope, wm, effect))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let ak = v8::String::new(scope, "animation").unwrap();
            if let Some(old_a) = es
                .get(scope, ak.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                set_null(scope, old_a, "effect");
                anim_changed(scope, actx, old_a);
            }
            es.set(scope, ak.into(), a.into());
        }
    }
    Some(self_v)
}

// ---------------------------------------------------------------------------
// Timer & microtask callbacks
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_anim_fire_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(data) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(actx), Some(a), Some(kind_v)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 2),
    ) else {
        return;
    };
    let kind = kind_v.to_rust_string_lossy(scope);
    let t = tl_now(scope, actx, a);
    let cur = if kind == "cancel" {
        None
    } else {
        anim_current_time(scope, actx, a)
    };
    let Some(ape_ctor) = actx
        .get_index(scope, 9)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let init = v8::Object::new(scope);
    let ck = v8::String::new(scope, "currentTime").unwrap();
    let tk = v8::String::new(scope, "timelineTime").unwrap();
    let cv: Local<v8::Value> = cur
        .map(|n| v8::Number::new(scope, n).into())
        .unwrap_or_else(|| v8::null(scope).into());
    let tv: Local<v8::Value> = t
        .map(|n| v8::Number::new(scope, n).into())
        .unwrap_or_else(|| v8::null(scope).into());
    init.set(scope, ck.into(), cv);
    init.set(scope, tk.into(), tv);
    let Some(ev) = ape_ctor.new_instance(scope, &[kind_v, init.into()]) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    call_event_state_trusted(scope, global, ev.into());
    let sk = v8::String::new(scope, "self").unwrap();
    if let Some(self_o) = a
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, self_o, "dispatchEvent", &[ev.into()]);
    }
}

unsafe extern "C" fn cb_anim_task_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(data) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(actx), Some(a)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let fk = v8::String::new(scope, "frame").unwrap();
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    a.set(scope, fk.into(), zero);
    run_task(scope, actx, a);
}

unsafe extern "C" fn cb_anim_arm_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(data) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(actx), Some(a)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let tk = v8::String::new(scope, "timer").unwrap();
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    a.set(scope, tk.into(), zero);
    anim_changed(scope, actx, a);
}

unsafe extern "C" fn cb_anim_finish_microtask(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(data) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(actx), Some(a)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    if play_state_of(scope, actx, a) == "finished" {
        let fk = v8::String::new(scope, "finished").unwrap();
        let sk = v8::String::new(scope, "self").unwrap();
        if let (Some(fd), Some(self_v)) = (
            a.get(scope, fk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            a.get(scope, sk.into()),
        ) {
            settle_deferred(scope, fd, self_v);
        }
    }
}
