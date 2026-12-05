//! Phase D1n-3a: Native CSS animation lifecycle engine (`animation_lifecycle.js` part 1).
//!
//! Owns the timer-armed CSS animation lifecycle (`animationstart`/`animationiteration`/
//! `animationend`/`animationcancel`), per-epoch budget, stylesheet candidate selector
//! pre-filter, sliced sweep with beheading recovery (`_animHealAfterBehead`), and
//! `__diting_cssomBump`.

use super::anim_transition_d1n::{
    anim_cannot_animate, animation_css_gate, cancel_transitions_in_subtree, cb_cancel_transitions,
    cb_schedule_transition, css_seconds, js_parse_float, transition_check_one,
};
use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, new_weak_map, read_patch_slot, wm_get, wm_set, RawCb,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute};

pub(super) const ST_ANIM_TRACKED: u32 = 0;
pub(super) const ST_ANIM_SCAN_DEPTH: u32 = 1;
pub(super) const ST_ANIM_WALK: u32 = 2;
pub(super) const ST_ANIM_WALK_IDX: u32 = 3;
pub(super) const ST_ANIM_DEFERRED: u32 = 4;
pub(super) const ST_ANIM_EPOCH_SPENT: u32 = 5;
pub(super) const ST_ANIM_EPOCH_BUDGET: u32 = 6;
pub(super) const ST_ANIM_OVERFLOW_QUEUED: u32 = 7;
pub(super) const ST_ANIM_INSERT_GEN: u32 = 8;
pub(super) const ST_ANIM_INSERT_STAMP: u32 = 9;
pub(super) const ST_ANIM_LAST_INSERT: u32 = 10;
pub(super) const ST_ANIM_STARTED: u32 = 11;
pub(super) const ST_ANIM_CAPPED_TAIL: u32 = 12;
pub(super) const ST_ANIM_CSS_PROBE_EPOCH: u32 = 13;
pub(super) const ST_ANIM_CSS_POSSIBLE: u32 = 14;
pub(super) const ST_ANIM_CSS_TRANSITION: u32 = 15;
pub(super) const ST_ANIM_SEL_EPOCH: u32 = 16;
pub(super) const ST_ANIM_SEL_SIG: u32 = 17;
pub(super) const ST_ANIM_SEL: u32 = 18;
pub(super) const ST_TRANS_SEL: u32 = 19;
pub(super) const ST_ANIM_CSSOM_GEN: u32 = 20;
pub(super) const ST_ANIM_PENDING: u32 = 21;
pub(super) const ST_ANIM_SWEEP_WORK: u32 = 22;
pub(super) const ST_ANIM_CHECK_QUEUED: u32 = 23;
pub(super) const ST_ANIM_SWEEP_CONT_ARMED: u32 = 24;
pub(super) const ST_ANIM_SWEEP_IDX: u32 = 25;
pub(super) const ST_ANIM_DRAINING_DEFERRED: u32 = 26;
pub(super) const ST_TRANS_LAST: u32 = 27;
pub(super) const ST_TRANS_PENDING: u32 = 28;
pub(super) const ST_TRANS_TRACKED: u32 = 29;
pub(super) const ST_DRAIN_SWEEP_FN: u32 = 30;
pub(super) const ST_OVERFLOW_FN: u32 = 31;
pub(super) const ST_MICROTASK_DRAIN_FN: u32 = 32;
const ST_LEN: i32 = 33;

const ANIM_EPOCH_CAP: i32 = 512;
const ANIM_SWEEP_SLICE_MS: f64 = 40.0;

pub(crate) fn anim_lifecycle_external_refs() -> [RawCb; 10] {
    [
        cb_cssom_bump,
        cb_dispatch_anim_event,
        cb_anim_heal,
        cb_schedule_anim,
        cb_cancel_anims,
        cb_drain_sweep_slice,
        cb_anim_overflow,
        cb_anim_microtask_drain,
        cb_anim_iter_timer,
        cb_anim_end_timer,
    ]
}

pub(super) fn read_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    slot_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    let v = read_patch_slot(scope, slot_val)?;
    Local::<v8::Array>::try_from(v).ok()
}

pub(super) fn st_i32(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>, idx: u32) -> i32 {
    st.get_index(scope, idx)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
}

pub(super) fn st_f64(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>, idx: u32) -> f64 {
    st.get_index(scope, idx)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

pub(super) fn st_bool(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
) -> bool {
    st.get_index(scope, idx)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
}

pub(super) fn st_set_i32(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
    v: i32,
) {
    let iv = v8::Integer::new(scope, v);
    st.set_index(scope, idx, iv.into());
}

pub(super) fn st_set_f64(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
    v: f64,
) {
    let nv = v8::Number::new(scope, v);
    st.set_index(scope, idx, nv.into());
}

pub(super) fn st_set_bool(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
    v: bool,
) {
    let bv = v8::Boolean::new(scope, v);
    st.set_index(scope, idx, bv.into());
}

pub(super) fn st_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Map>> {
    st.get_index(scope, idx)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
}

pub(super) fn st_set<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Set>> {
    st.get_index(scope, idx)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
}

pub(super) fn st_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Object>> {
    st.get_index(scope, idx)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn st_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Array>> {
    st.get_index(scope, idx)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

pub(super) fn mutation_epoch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> f64 {
    get_prop(scope, global, "_ditingMutationEpoch")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

pub(super) fn date_now(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    get_prop(scope, global, "Date")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| call_method(scope, d, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

pub(super) fn node_in_document(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
) -> bool {
    call_global(scope, global, "_nodeInDocument", &[el])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
}

pub(super) fn anim_node_in_subtree(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Value>,
    root: Local<'_, v8::Value>,
) -> bool {
    let mut cur = el;
    while let Ok(obj) = Local::<v8::Object>::try_from(cur) {
        if cur.strict_equals(root) {
            return true;
        }
        match get_prop(scope, obj, "parentNode") {
            Some(p) if !p.is_null_or_undefined() => cur = p,
            _ => return false,
        }
    }
    false
}

pub(super) fn dispatch_animation_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    ev_type: &str,
    name: &str,
    elapsed: f64,
) {
    v8::tc_scope!(let tc, scope);
    let Some(ctor) = get_prop(tc, global, "AnimationEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let init = v8::Object::new(tc);
    let t = v8::Boolean::new(tc, true);
    set_prop(tc, init, "bubbles", t.into());
    set_prop(tc, init, "composed", t.into());
    let nv = v8_str(tc, name);
    set_prop(tc, init, "animationName", nv.into());
    let ev_num = v8::Number::new(tc, elapsed);
    set_prop(tc, init, "elapsedTime", ev_num.into());
    let empty = v8_str(tc, "");
    set_prop(tc, init, "pseudoElement", empty.into());
    let tv = v8_str(tc, ev_type);
    if let Some(ev) = ctor.new_instance(tc, &[tv.into(), init.into()]) {
        let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
    }
}

struct AnimFacts {
    name: Option<String>,
    duration: f64,
    delay: f64,
    infinite: bool,
    iterations: f64,
}

fn anim_facts_of(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> AnimFacts {
    let mut facts = AnimFacts {
        name: None,
        duration: 0.0,
        delay: 0.0,
        infinite: false,
        iterations: 1.0,
    };
    v8::tc_scope!(let tc, scope);
    let Some(cs) = call_global(tc, global, "getComputedStyle", &[el.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return facts;
    };
    let read_prop = |s: &mut v8::PinScope<'_, '_>, prop: &str| -> String {
        let pv = v8_str(s, prop);
        call_method(s, cs, "getPropertyValue", &[pv.into()])
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(s))
            .unwrap_or_default()
    };
    let raw = read_prop(tc, "animation-name");
    let raw_t = raw.trim();
    if !raw_t.is_empty() && raw_t != "none" {
        let first = raw_t.split(',').next().unwrap_or("").trim();
        if !first.is_empty() && first != "none" {
            facts.name = Some(first.to_string());
        }
    }
    let dur_s = read_prop(tc, "animation-duration");
    facts.duration = css_seconds(&dur_s).max(0.0);
    let del_s = read_prop(tc, "animation-delay");
    facts.delay = css_seconds(&del_s);
    let iter_raw = read_prop(tc, "animation-iteration-count");
    let iter_t = if iter_raw.trim().is_empty() {
        "1"
    } else {
        iter_raw.trim()
    };
    facts.infinite = iter_t == "infinite";
    if facts.infinite {
        facts.iterations = 1.0;
    } else {
        let n = js_parse_float(iter_t);
        facts.iterations = if n.is_nan() { 0.0 } else { n };
    }
    facts
}

fn cancel_animation(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    nid: Local<'_, v8::Value>,
    entry: Local<'_, v8::Object>,
) {
    if let Some(et) = get_prop(scope, entry, "endTimer").filter(|v| !v.is_null_or_undefined()) {
        let _ = call_global(scope, global, "clearTimeout", &[et]);
    }
    if let Some(it) = get_prop(scope, entry, "iterTimer").filter(|v| !v.is_null_or_undefined()) {
        let _ = call_global(scope, global, "clearTimeout", &[it]);
    }
    if let Some(tracked) = st_map(scope, state, ST_ANIM_TRACKED) {
        let _ = tracked.delete(scope, nid);
    }
    let Some(el) = get_prop(scope, entry, "el").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let name = get_prop(scope, entry, "name")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let elapsed = get_prop(scope, entry, "startElapsed")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    dispatch_animation_event(scope, global, el, "animationcancel", &name, elapsed);
}

struct IterSpec<'a> {
    name: &'a str,
    delay: f64,
    duration: f64,
    infinite: bool,
    iterations: f64,
    k: f64,
    wait_ms: f64,
}

fn arm_iteration_timer(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
    entry: Local<'_, v8::Object>,
    spec: &IterSpec<'_>,
) {
    let cfg = v8::Array::new(scope, 9);
    cfg.set_index(scope, 0, state.into());
    cfg.set_index(scope, 1, el.into());
    cfg.set_index(scope, 2, entry.into());
    let nv = v8_str(scope, spec.name);
    cfg.set_index(scope, 3, nv.into());
    let dv = v8::Number::new(scope, spec.delay);
    cfg.set_index(scope, 4, dv.into());
    let durv = v8::Number::new(scope, spec.duration);
    cfg.set_index(scope, 5, durv.into());
    let infv = v8::Boolean::new(scope, spec.infinite);
    cfg.set_index(scope, 6, infv.into());
    let itv = v8::Number::new(scope, spec.iterations);
    cfg.set_index(scope, 7, itv.into());
    let kv = v8::Number::new(scope, spec.k);
    cfg.set_index(scope, 8, kv.into());
    if let Some(cb) = make_native_fn(scope, cb_anim_iter_timer, "", 0, Some(cfg.into())) {
        let wv = v8::Number::new(scope, spec.wait_ms);
        if let Some(tid) = call_global(scope, global, "setTimeout", &[cb.into(), wv.into()]) {
            set_prop(scope, entry, "iterTimer", tid);
        }
    }
}

unsafe extern "C" fn cb_anim_iter_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let (Some(state), Some(el), Some(entry)) = (
        cfg.get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        cfg.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        cfg.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let Some(tracked) = st_map(scope, state, ST_ANIM_TRACKED) else {
        return;
    };
    let Some(nid) = get_prop(scope, el, "_nid") else {
        return;
    };
    let cur = tracked.get(scope, nid);
    if !cur.is_some_and(|v| v.strict_equals(entry.into())) {
        return;
    }
    let null_v: Local<v8::Value> = v8::null(scope).into();
    set_prop(scope, entry, "iterTimer", null_v);
    let name = cfg
        .get_index(scope, 3)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let delay = cfg
        .get_index(scope, 4)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let duration = cfg
        .get_index(scope, 5)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let infinite = cfg
        .get_index(scope, 6)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let iterations = cfg
        .get_index(scope, 7)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(1.0);
    let k = cfg
        .get_index(scope, 8)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(1.0);
    dispatch_animation_event(
        scope,
        global,
        el,
        "animationiteration",
        &name,
        delay.max(0.0) + duration * k,
    );
    if infinite || k < iterations - 1.0 {
        arm_iteration_timer(
            scope,
            global,
            state,
            el,
            entry,
            &IterSpec {
                name: &name,
                delay,
                duration,
                infinite,
                iterations,
                k: k + 1.0,
                wait_ms: duration * 1000.0,
            },
        );
    }
}

unsafe extern "C" fn cb_anim_end_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let (Some(state), Some(el), Some(entry)) = (
        cfg.get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        cfg.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        cfg.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let Some(tracked) = st_map(scope, state, ST_ANIM_TRACKED) else {
        return;
    };
    let Some(nid) = get_prop(scope, el, "_nid") else {
        return;
    };
    let cur = tracked.get(scope, nid);
    if !cur.is_some_and(|v| v.strict_equals(entry.into())) {
        return;
    }
    if let Some(it) = get_prop(scope, entry, "iterTimer").filter(|v| !v.is_null_or_undefined()) {
        let _ = call_global(scope, global, "clearTimeout", &[it]);
        let null_v: Local<v8::Value> = v8::null(scope).into();
        set_prop(scope, entry, "iterTimer", null_v);
    }
    let _ = tracked.delete(scope, nid);
    let name = cfg
        .get_index(scope, 3)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let start_elapsed = cfg
        .get_index(scope, 4)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let end_elapsed = cfg
        .get_index(scope, 5)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if !node_in_document(scope, global, el.into()) {
        dispatch_animation_event(scope, global, el, "animationcancel", &name, start_elapsed);
        return;
    }
    dispatch_animation_event(scope, global, el, "animationend", &name, end_elapsed);
}

fn start_animation(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
    name: &str,
    facts: &AnimFacts,
) {
    let start_elapsed = if facts.delay < 0.0 { -facts.delay } else { 0.0 };
    let entry = v8::Object::new(scope);
    set_prop(scope, entry, "el", el.into());
    let nv = v8_str(scope, name);
    set_prop(scope, entry, "name", nv.into());
    let sev = v8::Number::new(scope, start_elapsed);
    set_prop(scope, entry, "startElapsed", sev.into());
    let null_v: Local<v8::Value> = v8::null(scope).into();
    set_prop(scope, entry, "endTimer", null_v);
    set_prop(scope, entry, "iterTimer", null_v);
    if let (Some(tracked), Some(nid)) = (
        st_map(scope, state, ST_ANIM_TRACKED),
        get_prop(scope, el, "_nid"),
    ) {
        let _ = tracked.set(scope, nid, entry.into());
    }
    dispatch_animation_event(scope, global, el, "animationstart", name, start_elapsed);
    if (facts.infinite || facts.iterations > 1.0) && facts.duration > 0.0 {
        arm_iteration_timer(
            scope,
            global,
            state,
            el,
            entry,
            &IterSpec {
                name,
                delay: facts.delay,
                duration: facts.duration,
                infinite: facts.infinite,
                iterations: facts.iterations,
                k: 1.0,
                wait_ms: (facts.delay.max(0.0) + facts.duration) * 1000.0,
            },
        );
    }
    if !facts.infinite {
        let end_elapsed = facts.delay.max(0.0) + facts.duration * facts.iterations;
        let active_ms = end_elapsed * 1000.0;
        let cfg = v8::Array::new(scope, 6);
        cfg.set_index(scope, 0, state.into());
        cfg.set_index(scope, 1, el.into());
        cfg.set_index(scope, 2, entry.into());
        let nv2 = v8_str(scope, name);
        cfg.set_index(scope, 3, nv2.into());
        let sev2 = v8::Number::new(scope, start_elapsed);
        cfg.set_index(scope, 4, sev2.into());
        let eev = v8::Number::new(scope, end_elapsed);
        cfg.set_index(scope, 5, eev.into());
        if let Some(cb) = make_native_fn(scope, cb_anim_end_timer, "", 0, Some(cfg.into())) {
            let av = v8::Number::new(scope, active_ms);
            if let Some(tid) = call_global(scope, global, "setTimeout", &[cb.into(), av.into()]) {
                set_prop(scope, entry, "endTimer", tid);
            }
        }
    }
}

fn animation_check_one(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
) {
    if !node_in_document(scope, global, el.into()) {
        return;
    }
    let Some(tracked) = st_map(scope, state, ST_ANIM_TRACKED) else {
        return;
    };
    let Some(nid) = get_prop(scope, el, "_nid") else {
        return;
    };
    let existing = tracked
        .get(scope, nid)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if existing.is_none() && anim_cannot_animate(scope, global, state, el, false) {
        if let Some(started) = st_obj(scope, state, ST_ANIM_STARTED) {
            let _ = call_method(scope, started, "delete", &[el.into()]);
        }
        return;
    }
    let epoch = mutation_epoch(scope, global);
    if st_f64(scope, state, ST_ANIM_EPOCH_SPENT) != epoch {
        st_set_f64(scope, state, ST_ANIM_EPOCH_SPENT, epoch);
        st_set_i32(scope, state, ST_ANIM_EPOCH_BUDGET, 0);
    }
    let budget = st_i32(scope, state, ST_ANIM_EPOCH_BUDGET);
    if existing.is_none() && budget >= ANIM_EPOCH_CAP {
        if let Some(tail) = st_set(scope, state, ST_ANIM_CAPPED_TAIL) {
            let _ = tail.add(scope, el.into());
        }
        if !st_bool(scope, state, ST_ANIM_OVERFLOW_QUEUED) {
            st_set_bool(scope, state, ST_ANIM_OVERFLOW_QUEUED, true);
            if let Some(ofn) = state.get_index(scope, ST_OVERFLOW_FN) {
                let d50 = v8::Integer::new(scope, 50);
                let _ = call_global(scope, global, "setTimeout", &[ofn, d50.into()]);
            }
        }
        return;
    }
    st_set_i32(scope, state, ST_ANIM_EPOCH_BUDGET, budget + 1);
    let facts = anim_facts_of(scope, global, el);
    let started = st_obj(scope, state, ST_ANIM_STARTED);
    let prev = started
        .and_then(|wm| wm_get(scope, wm, el.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(p) = prev {
        let pname = get_prop(scope, p, "name").map(|v| v.to_rust_string_lossy(scope));
        if pname.as_deref() != facts.name.as_deref() {
            if let Some(wm) = started {
                let _ = call_method(scope, wm, "delete", &[el.into()]);
            }
        }
    }
    let existing_name = existing
        .and_then(|ex| get_prop(scope, ex, "name"))
        .map(|v| v.to_rust_string_lossy(scope));
    if let Some(ex) = existing {
        if existing_name.as_deref() != facts.name.as_deref() {
            cancel_animation(scope, global, state, nid, ex);
        }
    }
    if let Some(ref name) = facts.name {
        if existing.is_none() || existing_name.as_deref() != Some(name.as_str()) {
            if existing.is_none() {
                if let Some(p) = prev {
                    let pname = get_prop(scope, p, "name").map(|v| v.to_rust_string_lossy(scope));
                    if pname.as_deref() == Some(name.as_str()) {
                        let last_ins = st_obj(scope, state, ST_ANIM_LAST_INSERT)
                            .and_then(|wm| wm_get(scope, wm, el.into()))
                            .and_then(|v| v.int32_value(scope))
                            .unwrap_or(0);
                        let pgen = get_prop(scope, p, "gen")
                            .and_then(|v| v.int32_value(scope))
                            .unwrap_or(0);
                        if last_ins <= pgen {
                            return;
                        }
                    }
                }
            }
            if let Some(wm) = started {
                let rec = v8::Object::new(scope);
                let nv = v8_str(scope, name);
                set_prop(scope, rec, "name", nv.into());
                let cur_gen = st_i32(scope, state, ST_ANIM_INSERT_GEN);
                let gv = v8::Integer::new(scope, cur_gen);
                set_prop(scope, rec, "gen", gv.into());
                wm_set(scope, wm, el.into(), rec.into());
            }
            start_animation(scope, global, state, el, name, &facts);
        }
    }
}

fn drain_deferred_animation_checks(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
) {
    if st_bool(scope, state, ST_ANIM_DRAINING_DEFERRED) {
        return;
    }
    let Some(def) = st_set(scope, state, ST_ANIM_DEFERRED) else {
        return;
    };
    if def.size() == 0 {
        return;
    }
    st_set_bool(scope, state, ST_ANIM_DRAINING_DEFERRED, true);
    loop {
        let arr = def.as_array(scope);
        if arr.length() == 0 {
            break;
        }
        let Some(first) = arr.get_index(scope, 0) else {
            break;
        };
        let _ = def.delete(scope, first);
        if let Ok(el) = Local::<v8::Object>::try_from(first) {
            animation_check_in(scope, global, state, el, false);
        }
    }
    st_set_bool(scope, state, ST_ANIM_DRAINING_DEFERRED, false);
}

fn cancel_animations_in_subtree(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    root: Local<'_, v8::Object>,
    scan_set: Option<Local<'_, v8::Object>>,
) {
    let Some(tracked) = st_map(scope, state, ST_ANIM_TRACKED) else {
        return;
    };
    if tracked.size() == 0 {
        return;
    }
    if get_prop(scope, root, "nodeType").and_then(|v| v.int32_value(scope)) != Some(1) {
        return;
    }
    let flat = tracked.as_array(scope);
    let len = flat.length();
    let mut i = 0u32;
    while i + 1 < len {
        let nid = flat.get_index(scope, i);
        let st_v = flat.get_index(scope, i + 1);
        i += 2;
        let (Some(nid), Some(entry)) = (
            nid,
            st_v.and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) else {
            continue;
        };
        let hit = if let Some(ss) = scan_set {
            call_method(scope, ss, "has", &[nid])
                .map(|v| v.boolean_value(scope))
                .unwrap_or(false)
        } else {
            get_prop(scope, entry, "el")
                .map(|el| anim_node_in_subtree(scope, el, root.into()))
                .unwrap_or(false)
        };
        if hit {
            cancel_animation(scope, global, state, nid, entry);
        }
    }
}

fn animation_check_in(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    root: Local<'_, v8::Object>,
    solo: bool,
) {
    if get_prop(scope, root, "nodeType").and_then(|v| v.int32_value(scope)) != Some(1) {
        return;
    }
    if !get_prop(scope, root, "isConnected").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    if st_i32(scope, state, ST_ANIM_SCAN_DEPTH) > 0 {
        if let Some(def) = st_set(scope, state, ST_ANIM_DEFERRED) {
            let _ = def.add(scope, root.into());
        }
        return;
    }
    if !animation_css_gate(scope, global, state) {
        if let Some(tracked) = st_map(scope, state, ST_ANIM_TRACKED) {
            if tracked.size() > 0 {
                if let Some(de) = get_prop(scope, global, "document")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|d| get_prop(scope, d, "documentElement"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    cancel_animations_in_subtree(scope, global, state, de, None);
                }
            }
        }
        if let Some(fresh_wm) = new_weak_map(scope, global) {
            state.set_index(scope, ST_ANIM_STARTED, fresh_wm.into());
        }
        return;
    }
    if st_i32(scope, state, ST_ANIM_CSS_TRANSITION) > 0 {
        st_set_i32(scope, state, ST_ANIM_CSS_TRANSITION, 0);
        if let Some(de) = get_prop(scope, global, "document")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|d| get_prop(scope, d, "documentElement"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if !root.strict_equals(de.into()) {
                st_set_i32(scope, state, ST_ANIM_SCAN_DEPTH, 1);
                {
                    v8::tc_scope!(let tc, scope);
                    animation_check_in(tc, global, state, de, false);
                }
                st_set_i32(scope, state, ST_ANIM_SCAN_DEPTH, 0);
                drain_deferred_animation_checks(scope, global, state);
                return;
            }
        }
    }
    st_set_i32(scope, state, ST_ANIM_SCAN_DEPTH, 1);
    {
        v8::tc_scope!(let tc, scope);
        let walk = v8::Array::new(tc, 1);
        walk.set_index(tc, 0, root.into());
        let mut wlen: u32 = 1;
        let stamp = if solo {
            0
        } else if !root.is_proxy() {
            let pk =
                v8::String::new_from_one_byte(tc, b"diting:ains", v8::NewStringType::Internalized)
                    .unwrap();
            let priv_k = v8::Private::for_api(tc, Some(pk));
            root.get_private(tc, priv_k)
                .and_then(|v| v.int32_value(tc))
                .unwrap_or(0)
        } else {
            st_obj(tc, state, ST_ANIM_INSERT_STAMP)
                .and_then(|wm| wm_get(tc, wm, root.into()))
                .and_then(|v| v.int32_value(tc))
                .unwrap_or(0)
        };
        if !solo {
            if let (Some(ops), Some(rnid)) = (
                get_prop(tc, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                get_prop(tc, root, "_nid"),
            ) {
                for sel in ["[class]", "[style]"] {
                    let sv = v8_str(tc, sel);
                    if let Some(ids) =
                        call_method(tc, ops, "op_query_selector_all", &[rnid, sv.into()])
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        let ilen = ids.length();
                        for i in 0..ilen {
                            if wlen >= 128 {
                                break;
                            }
                            if let Some(idv) = ids.get_index(tc, i) {
                                let num = idv.number_value(tc).unwrap_or(0.0);
                                let nv = v8::Number::new(tc, num);
                                if let Some(el) = call_global(tc, global, "_wrapEl", &[nv.into()]) {
                                    if !el.is_null_or_undefined() {
                                        walk.set_index(tc, wlen, el);
                                        wlen += 1;
                                    }
                                }
                            }
                        }
                    }
                    if wlen >= 128 {
                        break;
                    }
                }
            }
        }
        if stamp > 0 {
            if let Some(last_wm) = st_obj(tc, state, ST_ANIM_LAST_INSERT) {
                let sv = v8::Integer::new(tc, stamp);
                for i in 0..wlen {
                    if let Some(el) = walk.get_index(tc, i) {
                        let cur = wm_get(tc, last_wm, el)
                            .and_then(|v| v.int32_value(tc))
                            .unwrap_or(0);
                        if cur < stamp {
                            wm_set(tc, last_wm, el, sv.into());
                        }
                    }
                }
            }
        }
        state.set_index(tc, ST_ANIM_WALK, walk.into());
        st_set_i32(tc, state, ST_ANIM_WALK_IDX, 0);
        loop {
            let idx = st_i32(tc, state, ST_ANIM_WALK_IDX);
            if idx < 0 || (idx as u32) >= wlen {
                break;
            }
            if let Some(el) = walk
                .get_index(tc, idx as u32)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                animation_check_one(tc, global, state, el);
            }
            if tc.has_caught() {
                break;
            }
            st_set_i32(tc, state, ST_ANIM_WALK_IDX, idx + 1);
        }
    }
    let null_v: Local<v8::Value> = v8::null(scope).into();
    state.set_index(scope, ST_ANIM_WALK, null_v);
    st_set_i32(scope, state, ST_ANIM_SCAN_DEPTH, 0);
    drain_deferred_animation_checks(scope, global, state);
}

fn maybe_arm_sweep_cont(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
) {
    if st_bool(scope, state, ST_ANIM_SWEEP_CONT_ARMED) {
        return;
    }
    let idx = st_i32(scope, state, ST_ANIM_SWEEP_IDX).max(0) as u32;
    let wlen = st_arr(scope, state, ST_ANIM_SWEEP_WORK)
        .map(|a| a.length())
        .unwrap_or(0);
    if idx >= wlen {
        return;
    }
    st_set_bool(scope, state, ST_ANIM_SWEEP_CONT_ARMED, true);
    if let Some(dfn) = state.get_index(scope, ST_DRAIN_SWEEP_FN) {
        let d4 = v8::Integer::new(scope, 4);
        let _ = call_global(scope, global, "setTimeout", &[dfn, d4.into()]);
    }
}

fn drain_sweep_slice(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
) {
    st_set_bool(scope, state, ST_ANIM_SWEEP_CONT_ARMED, false);
    maybe_arm_sweep_cont(scope, global, state);
    let t0 = date_now(scope, global);
    let Some(work) = st_arr(scope, state, ST_ANIM_SWEEP_WORK) else {
        return;
    };
    loop {
        let idx = st_i32(scope, state, ST_ANIM_SWEEP_IDX).max(0) as u32;
        if idx >= work.length() {
            break;
        }
        st_set_i32(scope, state, ST_ANIM_SWEEP_IDX, (idx + 1) as i32);
        if let Some(w) = work
            .get_index(scope, idx)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(solo) =
                get_prop(scope, w, "_animSolo").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                animation_check_in(scope, global, state, solo, true);
            } else {
                animation_check_in(scope, global, state, w, false);
            }
        }
        let next_idx = st_i32(scope, state, ST_ANIM_SWEEP_IDX).max(0) as u32;
        if next_idx < work.length() && date_now(scope, global) - t0 > ANIM_SWEEP_SLICE_MS {
            break;
        }
    }
    let cur_idx = st_i32(scope, state, ST_ANIM_SWEEP_IDX).max(0) as u32;
    if cur_idx >= work.length() {
        let zero = v8::Integer::new(scope, 0);
        set_prop(scope, work.into(), "length", zero.into());
        st_set_i32(scope, state, ST_ANIM_SWEEP_IDX, 0);
    }
}

unsafe extern "C" fn cb_cssom_bump(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_state(scope, global, args.data()) else {
        return;
    };
    let g = st_i32(scope, state, ST_ANIM_CSSOM_GEN);
    st_set_i32(scope, state, ST_ANIM_CSSOM_GEN, g + 1);
}

unsafe extern "C" fn cb_dispatch_anim_event(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let ev_type = args.get(1).to_rust_string_lossy(scope);
    let name = args.get(2).to_rust_string_lossy(scope);
    let elapsed = args.get(3).number_value(scope).unwrap_or(0.0);
    let global = scope.get_current_context().global(scope);
    dispatch_animation_event(scope, global, el, &ev_type, &name, elapsed);
}

unsafe extern "C" fn cb_anim_heal(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_state(scope, global, args.data()) else {
        return;
    };
    st_set_i32(scope, state, ST_ANIM_SCAN_DEPTH, 0);
    st_set_bool(scope, state, ST_ANIM_DRAINING_DEFERRED, false);
    if let Some(work) = st_arr(scope, state, ST_ANIM_SWEEP_WORK) {
        let mut wlen = work.length();
        if let Some(walk) = st_arr(scope, state, ST_ANIM_WALK) {
            let start = st_i32(scope, state, ST_ANIM_WALK_IDX).max(0) as u32;
            for i in start..walk.length() {
                if let Some(el) = walk.get_index(scope, i) {
                    let box_obj = v8::Object::new(scope);
                    set_prop(scope, box_obj, "_animSolo", el);
                    work.set_index(scope, wlen, box_obj.into());
                    wlen += 1;
                }
            }
            let null_v: Local<v8::Value> = v8::null(scope).into();
            state.set_index(scope, ST_ANIM_WALK, null_v);
        }
        if let Some(def) = st_set(scope, state, ST_ANIM_DEFERRED) {
            if def.size() > 0 {
                let arr = def.as_array(scope);
                for i in 0..arr.length() {
                    if let Some(e) = arr.get_index(scope, i) {
                        work.set_index(scope, wlen, e);
                        wlen += 1;
                    }
                }
                def.clear();
            }
        }
    }
    st_set_bool(scope, state, ST_ANIM_SWEEP_CONT_ARMED, false);
    maybe_arm_sweep_cont(scope, global, state);
}

unsafe extern "C" fn cb_drain_sweep_slice(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_state(scope, global, args.data()) else {
        return;
    };
    drain_sweep_slice(scope, global, state);
}

unsafe extern "C" fn cb_anim_overflow(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_state(scope, global, args.data()) else {
        return;
    };
    st_set_bool(scope, state, ST_ANIM_OVERFLOW_QUEUED, false);
    st_set_i32(scope, state, ST_ANIM_EPOCH_BUDGET, 0);
    if let (Some(tail), Some(work)) = (
        st_set(scope, state, ST_ANIM_CAPPED_TAIL),
        st_arr(scope, state, ST_ANIM_SWEEP_WORK),
    ) {
        let arr = tail.as_array(scope);
        let mut wlen = work.length();
        for i in 0..arr.length() {
            if let Some(e) = arr.get_index(scope, i) {
                work.set_index(scope, wlen, e);
                wlen += 1;
            }
        }
        tail.clear();
    }
    drain_sweep_slice(scope, global, state);
}

unsafe extern "C" fn cb_anim_microtask_drain(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_state(scope, global, args.data()) else {
        return;
    };
    st_set_bool(scope, state, ST_ANIM_CHECK_QUEUED, false);
    if let (Some(pending), Some(work)) = (
        st_set(scope, state, ST_ANIM_PENDING),
        st_arr(scope, state, ST_ANIM_SWEEP_WORK),
    ) {
        if pending.size() > 0 {
            let arr = pending.as_array(scope);
            let mut wlen = work.length();
            for i in 0..arr.length() {
                if let Some(r) = arr.get_index(scope, i) {
                    work.set_index(scope, wlen, r);
                    wlen += 1;
                }
            }
            pending.clear();
        }
    }
    drain_sweep_slice(scope, global, state);
    if let Some(tp) = st_set(scope, state, ST_TRANS_PENDING) {
        if tp.size() > 0 {
            let tb = tp.as_array(scope);
            tp.clear();
            for i in 0..tb.length() {
                if let Some(el) = tb
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    v8::tc_scope!(let tc, scope);
                    transition_check_one(tc, global, state, el);
                }
            }
        }
    }
}

fn schedule_anim_with_state(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    root: Local<'_, v8::Object>,
    inserted: bool,
    is_elem_known: bool,
) {
    if !is_elem_known
        && !super::domcore_node_d2::is_element_proto_fast(scope, global, root)
        && get_prop(scope, root, "nodeType").and_then(|v| v.int32_value(scope)) != Some(1)
    {
        return;
    }
    if inserted {
        let g = st_i32(scope, state, ST_ANIM_INSERT_GEN) + 1;
        st_set_i32(scope, state, ST_ANIM_INSERT_GEN, g);
        let gv = v8::Integer::new(scope, g);
        if !root.is_proxy() {
            let pk = v8::String::new_from_one_byte(
                scope,
                b"diting:ains",
                v8::NewStringType::Internalized,
            )
            .unwrap();
            let priv_k = v8::Private::for_api(scope, Some(pk));
            let _ = root.set_private(scope, priv_k, gv.into());
        } else if let Some(wm) = st_obj(scope, state, ST_ANIM_INSERT_STAMP) {
            wm_set(scope, wm, root.into(), gv.into());
        }
    }
    if let Some(pending) = st_set(scope, state, ST_ANIM_PENDING) {
        let _ = pending.add(scope, root.into());
    }
    if st_bool(scope, state, ST_ANIM_CHECK_QUEUED) {
        return;
    }
    st_set_bool(scope, state, ST_ANIM_CHECK_QUEUED, true);
    if let (Some(p_ctor), Some(mfn)) = (
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        state.get_index(scope, ST_MICROTASK_DRAIN_FN),
    ) {
        if let Some(p) = call_method(scope, p_ctor, "resolve", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, p, "then", &[mfn]);
        }
    }
}

pub(crate) fn schedule_anim_insert_direct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state_opt: Option<Local<'_, v8::Array>>,
    root_v: Local<'_, v8::Value>,
    is_elem_known: bool,
) {
    let Ok(root) = Local::<v8::Object>::try_from(root_v) else {
        return;
    };
    if let Some(state) = state_opt {
        schedule_anim_with_state(scope, global, state, root, true, is_elem_known);
    } else {
        let tv = v8::Boolean::new(scope, true);
        let _ = call_global(
            scope,
            global,
            "_scheduleAnimationCheck",
            &[root_v, tv.into()],
        );
    }
}

pub(crate) fn cancel_anims_and_transitions_direct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state_opt: Option<Local<'_, v8::Array>>,
    root_v: Local<'_, v8::Value>,
    scan: Option<Local<'_, v8::Object>>,
    bits: i32,
    is_elem_known: bool,
) {
    let Some(state) = state_opt else {
        let nv: Local<v8::Value> = v8::null(scope).into();
        let _ = call_global(scope, global, "_cancelAnimationsInSubtree", &[root_v, nv]);
        let _ = call_global(scope, global, "_cancelTransitionsInSubtree", &[root_v, nv]);
        return;
    };
    let anim_active = st_map(scope, state, ST_ANIM_TRACKED).is_some_and(|m| m.size() > 0);
    let trans_active = st_map(scope, state, ST_TRANS_TRACKED).is_some_and(|m| m.size() > 0);
    if !anim_active && !trans_active {
        return;
    }
    let Ok(root) = Local::<v8::Object>::try_from(root_v) else {
        return;
    };
    let scan_set = if (bits & 0x400) != 0 {
        scan.and_then(|sc| {
            let ek = v8::String::new_from_one_byte(scope, b"e", v8::NewStringType::Internalized)
                .unwrap();
            let e_arr = sc
                .get(scope, ek.into())
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
            if e_arr.length() <= 1 {
                return None;
            }
            let set = v8::Set::new(scope);
            for i in 0..e_arr.length() {
                if let Some(ev) = e_arr.get_index(scope, i) {
                    let _ = set.add(scope, ev);
                }
            }
            Local::<v8::Object>::try_from(Local::<v8::Value>::from(set)).ok()
        })
    } else {
        None
    };
    if anim_active {
        cancel_animations_in_subtree(scope, global, state, root, scan_set);
    }
    if trans_active {
        cancel_transitions_in_subtree(scope, global, state, root, scan_set, is_elem_known);
    }
}

unsafe extern "C" fn cb_schedule_anim(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(root) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_state(scope, global, args.data()) else {
        return;
    };
    let inserted = args.get(1).boolean_value(scope);
    schedule_anim_with_state(scope, global, state, root, inserted, false);
}

unsafe extern "C" fn cb_cancel_anims(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(root) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let scan_set = Local::<v8::Object>::try_from(args.get(1)).ok();
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_state(scope, global, args.data()) else {
        return;
    };
    cancel_animations_in_subtree(scope, global, state, root, scan_set);
}

fn push_hide(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, name: &str) {
    let hl = get_prop(scope, global, "__diting_hide_list")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .unwrap_or_else(|| {
            let a = v8::Array::new(scope, 0);
            let k = v8_str(scope, "__diting_hide_list");
            let _ =
                global.define_own_property(scope, k.into(), a.into(), PropertyAttribute::DONT_ENUM);
            a
        });
    let len = hl.length();
    let nv = v8_str(scope, name);
    hl.set_index(scope, len, nv.into());
}

fn def_hidden_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    cb: RawCb,
    len: i32,
    data: Option<Local<'s, v8::Value>>,
    add_hide: bool,
) {
    let k = v8_str(scope, name);
    if global.has_own_property(scope, k.into()).unwrap_or(false) {
        return;
    }
    if let Some(f) = make_native_fn(scope, cb, name, len, data) {
        let _ = global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        if add_hide {
            push_hide(scope, global, name);
        }
    }
}

pub fn install_animation_lifecycle(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let state = v8::Array::new(scope, ST_LEN);
    let m1 = v8::Map::new(scope);
    let m2 = v8::Map::new(scope);
    let s1 = v8::Set::new(scope);
    let s2 = v8::Set::new(scope);
    let s3 = v8::Set::new(scope);
    let s4 = v8::Set::new(scope);
    let sw = v8::Array::new(scope, 0);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let z = v8::Integer::new(scope, 0);
    let neg1 = v8::Number::new(scope, -1.0);
    let f = v8::Boolean::new(scope, false);

    state.set_index(scope, ST_ANIM_TRACKED, m1.into());
    state.set_index(scope, ST_ANIM_SCAN_DEPTH, z.into());
    state.set_index(scope, ST_ANIM_WALK, null_v);
    state.set_index(scope, ST_ANIM_WALK_IDX, z.into());
    state.set_index(scope, ST_ANIM_DEFERRED, s1.into());
    state.set_index(scope, ST_ANIM_EPOCH_SPENT, neg1.into());
    state.set_index(scope, ST_ANIM_EPOCH_BUDGET, z.into());
    state.set_index(scope, ST_ANIM_OVERFLOW_QUEUED, f.into());
    state.set_index(scope, ST_ANIM_INSERT_GEN, z.into());
    for idx in [
        ST_ANIM_INSERT_STAMP,
        ST_ANIM_LAST_INSERT,
        ST_ANIM_STARTED,
        ST_TRANS_LAST,
    ] {
        if let Some(wm) = new_weak_map(scope, global) {
            state.set_index(scope, idx, wm.into());
        }
    }
    state.set_index(scope, ST_ANIM_CAPPED_TAIL, s2.into());
    state.set_index(scope, ST_ANIM_CSS_PROBE_EPOCH, neg1.into());
    state.set_index(scope, ST_ANIM_CSS_POSSIBLE, f.into());
    state.set_index(scope, ST_ANIM_CSS_TRANSITION, z.into());
    state.set_index(scope, ST_ANIM_SEL_EPOCH, neg1.into());
    state.set_index(scope, ST_ANIM_SEL_SIG, null_v);
    state.set_index(scope, ST_ANIM_SEL, null_v);
    state.set_index(scope, ST_TRANS_SEL, null_v);
    state.set_index(scope, ST_ANIM_CSSOM_GEN, z.into());
    state.set_index(scope, ST_ANIM_PENDING, s3.into());
    state.set_index(scope, ST_ANIM_SWEEP_WORK, sw.into());
    state.set_index(scope, ST_ANIM_CHECK_QUEUED, f.into());
    state.set_index(scope, ST_ANIM_SWEEP_CONT_ARMED, f.into());
    state.set_index(scope, ST_ANIM_SWEEP_IDX, z.into());
    state.set_index(scope, ST_ANIM_DRAINING_DEFERRED, f.into());
    state.set_index(scope, ST_TRANS_PENDING, s4.into());
    state.set_index(scope, ST_TRANS_TRACKED, m2.into());
    super::domcore_node_d2::cache_anim_state(scope, global, state);

    let slot = alloc_patch_slot(scope, global, state.into());
    if let Some(dfn) = make_native_fn(scope, cb_drain_sweep_slice, "", 0, Some(slot)) {
        state.set_index(scope, ST_DRAIN_SWEEP_FN, dfn.into());
    }
    if let Some(ofn) = make_native_fn(scope, cb_anim_overflow, "", 0, Some(slot)) {
        state.set_index(scope, ST_OVERFLOW_FN, ofn.into());
    }
    if let Some(mfn) = make_native_fn(scope, cb_anim_microtask_drain, "", 0, Some(slot)) {
        state.set_index(scope, ST_MICROTASK_DRAIN_FN, mfn.into());
    }

    def_hidden_fn(
        scope,
        global,
        "__diting_cssomBump",
        cb_cssom_bump,
        0,
        Some(slot),
        false,
    );
    def_hidden_fn(
        scope,
        global,
        "_animHealAfterBehead",
        cb_anim_heal,
        0,
        Some(slot),
        true,
    );
    def_hidden_fn(
        scope,
        global,
        "_cancelAnimationsInSubtree",
        cb_cancel_anims,
        2,
        Some(slot),
        true,
    );
    def_hidden_fn(
        scope,
        global,
        "_cancelTransitionsInSubtree",
        cb_cancel_transitions,
        2,
        Some(slot),
        true,
    );
    def_hidden_fn(
        scope,
        global,
        "_dispatchAnimationEvent",
        cb_dispatch_anim_event,
        4,
        Some(slot),
        true,
    );
    def_hidden_fn(
        scope,
        global,
        "_scheduleAnimationCheck",
        cb_schedule_anim,
        2,
        Some(slot),
        true,
    );
    def_hidden_fn(
        scope,
        global,
        "_scheduleTransitionCheck",
        cb_schedule_transition,
        1,
        Some(slot),
        true,
    );
}
