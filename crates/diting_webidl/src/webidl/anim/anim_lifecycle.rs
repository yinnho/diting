//! Native CSS animation lifecycle engine (`animation_lifecycle.js` part 1).
//!
//! Owns the timer-armed CSS animation lifecycle (`animationstart`/`animationiteration`/
//! `animationend`/`animationcancel`), per-epoch budget, stylesheet candidate selector
//! pre-filter, sliced sweep with beheading recovery (`_animHealAfterBehead`), and
//! `__diting_cssomBump`.

pub(crate) use super::anim_sweep::{
    cancel_anims_and_transitions_direct, schedule_anim_insert_direct,
};
use super::anim_sweep::{
    cb_anim_heal, cb_anim_microtask_drain, cb_anim_overflow, cb_cancel_anims, cb_cssom_bump,
    cb_dispatch_anim_event, cb_drain_sweep_slice, cb_schedule_anim,
};
use super::anim_transition::{
    anim_cannot_animate, animation_css_gate, cb_cancel_transitions, cb_schedule_transition,
    css_seconds, js_parse_float,
};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_bool, idx_f64, idx_i32, idx_map, idx_obj, idx_set, idx_str_lossy,
    priv_get, priv_get_arr, priv_get_obj, priv_get_val, priv_install_fn, priv_set, priv_set_val,
    prop_bool, prop_f64, prop_fn, prop_i32, prop_map, prop_obj, prop_str_lossy, set_prop_bool,
    set_prop_f64, set_prop_i32, set_prop_str, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{
    RawCb, alloc_patch_slot, make_native_fn, read_patch_slot,
};
use v8::{Local, PropertyAttribute};

pub(crate) const PRIV_ANIM_INS_STAMP: &[u8] = b"diting:ains";
pub(crate) const PRIV_ANIM_LAST_INS: &[u8] = b"diting#anim_last_ins";
pub(crate) const PRIV_ANIM_STARTED: &[u8] = b"diting#anim_started";
pub(crate) const PRIV_TRANS_LAST: &[u8] = b"diting#trans_last";

pub(crate) const ST_ANIM_TRACKED: u32 = 0;
pub(crate) const ST_ANIM_SCAN_DEPTH: u32 = 1;
pub(crate) const ST_ANIM_WALK: u32 = 2;
pub(crate) const ST_ANIM_WALK_IDX: u32 = 3;
pub(crate) const ST_ANIM_DEFERRED: u32 = 4;
pub(crate) const ST_ANIM_EPOCH_SPENT: u32 = 5;
pub(crate) const ST_ANIM_EPOCH_BUDGET: u32 = 6;
pub(crate) const ST_ANIM_OVERFLOW_QUEUED: u32 = 7;
pub(crate) const ST_ANIM_INSERT_GEN: u32 = 8;
pub(crate) const ST_ANIM_STARTED_EPOCH: u32 = 11;
pub(crate) const ST_ANIM_CAPPED_TAIL: u32 = 12;
pub(crate) const ST_ANIM_CSS_PROBE_EPOCH: u32 = 13;
pub(crate) const ST_ANIM_CSS_POSSIBLE: u32 = 14;
pub(crate) const ST_ANIM_CSS_TRANSITION: u32 = 15;
pub(crate) const ST_ANIM_SEL_EPOCH: u32 = 16;
pub(crate) const ST_ANIM_SEL_SIG: u32 = 17;
pub(crate) const ST_ANIM_SEL: u32 = 18;
pub(crate) const ST_TRANS_SEL: u32 = 19;
pub(crate) const ST_ANIM_CSSOM_GEN: u32 = 20;
pub(crate) const ST_ANIM_PENDING: u32 = 21;
pub(crate) const ST_ANIM_SWEEP_WORK: u32 = 22;
pub(crate) const ST_ANIM_CHECK_QUEUED: u32 = 23;
pub(crate) const ST_ANIM_SWEEP_CONT_ARMED: u32 = 24;
pub(crate) const ST_ANIM_SWEEP_IDX: u32 = 25;
pub(crate) const ST_ANIM_DRAINING_DEFERRED: u32 = 26;
pub(crate) const ST_TRANS_PENDING: u32 = 28;
pub(crate) const ST_TRANS_TRACKED: u32 = 29;
pub(crate) const ST_DRAIN_SWEEP_FN: u32 = 30;
pub(crate) const ST_OVERFLOW_FN: u32 = 31;
pub(crate) const ST_MICROTASK_DRAIN_FN: u32 = 32;
pub(crate) const ST_ANIM_SEL_SHEET_EPOCH: u32 = 33;
pub(crate) const ST_ANIM_SEL_CSSOM_GEN: u32 = 34;
pub(crate) const ST_ANIM_SEL_ADOPTED_SIG: u32 = 35;
pub(crate) const ST_ANIM_CSS_SHEET_EPOCH: u32 = 36;
pub(crate) const ST_ANIM_CSS_HAS_SHEET: u32 = 37;
const ST_LEN: i32 = 38;

const ANIM_EPOCH_CAP: i32 = 512;
pub(crate) const ANIM_SWEEP_SLICE_MS: f64 = 40.0;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_cssom_bump, cb_dispatch_anim_event, cb_anim_heal, cb_schedule_anim, cb_cancel_anims,
    cb_drain_sweep_slice, cb_anim_overflow, cb_anim_microtask_drain, cb_anim_iter_timer,
    cb_anim_end_timer,
);

pub(crate) fn read_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    slot_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    let v = read_patch_slot(scope, slot_val)?;
    as_arr(v)
}

pub(crate) fn st_i32(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>, idx: u32) -> i32 {
    idx_i32(scope, st, idx).unwrap_or(0)
}

pub(crate) fn st_f64(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>, idx: u32) -> f64 {
    idx_f64(scope, st, idx).unwrap_or(0.0)
}

pub(crate) fn st_bool(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
) -> bool {
    idx_bool(scope, st, idx)
}

pub(crate) fn st_set_i32(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
    v: i32,
) {
    let iv = v8::Integer::new(scope, v);
    st.set_index(scope, idx, iv.into());
}

pub(crate) fn st_set_f64(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
    v: f64,
) {
    let nv = v8::Number::new(scope, v);
    st.set_index(scope, idx, nv.into());
}

pub(crate) fn st_set_bool(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
    v: bool,
) {
    let bv = v8::Boolean::new(scope, v);
    st.set_index(scope, idx, bv.into());
}

pub(crate) fn st_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Map>> {
    idx_map(scope, st, idx)
}

pub(crate) fn st_set<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Set>> {
    idx_set(scope, st, idx)
}

pub(crate) fn st_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Array>> {
    idx_arr(scope, st, idx)
}

pub(crate) fn mutation_epoch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> f64 {
    crate::webidl::core::bootstrap::current_mutation_epoch(scope, global)
}

pub(crate) use crate::webidl::core::v8_util::date_now;

pub(crate) fn node_in_document(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Value>,
) -> bool {
    call_global(scope, global, "_nodeInDocument", &[el])
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
}

pub(crate) fn anim_node_in_subtree(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Value>,
    root: Local<'_, v8::Value>,
) -> bool {
    let mut cur = el;
    let mut steps = 0usize;
    while let Some(obj) = as_obj(cur) {
        if cur.strict_equals(root) {
            return true;
        }
        if steps >= 16_384 || ((steps & 0x3ff) == 0 && scope.is_execution_terminating()) {
            return false;
        }
        steps += 1;
        match get_prop(scope, obj, "parentNode") {
            Some(p) if !p.is_null_or_undefined() => cur = p,
            _ => return false,
        }
    }
    false
}

pub(crate) fn dispatch_animation_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    ev_type: &str,
    name: &str,
    elapsed: f64,
) {
    v8::tc_scope!(let tc, scope);
    let Some(ctor) = prop_fn(tc, global, "AnimationEvent") else {
        return;
    };
    let init = v8::Object::new(tc);
    let t = v8::Boolean::new(tc, true);
    set_prop(tc, init, "bubbles", t.into());
    set_prop(tc, init, "composed", t.into());
    set_prop_str(tc, init, "animationName", name);
    set_prop_f64(tc, init, "elapsedTime", elapsed);
    set_prop_str(tc, init, "pseudoElement", "");
    let tv = v8_str(tc, ev_type);
    if let Some(ev) = ctor.new_instance(tc, &[tv.into(), init.into()]) {
        if let Some(st) = crate::native::event::state_of(tc, ev) {
            st.set_index(tc, crate::native::event::S_TRUSTED, t.into());
        }
        let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
    }
}

struct AnimFacts {
    name: Option<String>,
    duration: f64,
    delay: f64,
    infinite: bool,
    iterations: f64,
    display_none: bool,
    paused: bool,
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
        display_none: false,
        paused: false,
    };
    v8::tc_scope!(let tc, scope);
    let Some(cs) = call_global(tc, global, "getComputedStyle", &[el.into()]).and_then(as_obj)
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
    if read_prop(tc, "display").trim() == "none" {
        facts.display_none = true;
        return facts;
    }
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
    let ps_raw = read_prop(tc, "animation-play-state");
    facts.paused = ps_raw
        .split(',')
        .next()
        .is_some_and(|p| p.trim().eq_ignore_ascii_case("paused"));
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
    sync_active_css_anim_count(scope, state);
    let Some(el) = prop_obj(scope, entry, "el") else {
        return;
    };
    let name = prop_str_lossy(scope, entry, "name").unwrap_or_default();
    let elapsed = prop_f64(scope, entry, "startElapsed").unwrap_or(0.0);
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

webidl_cb!(fn cb_anim_iter_timer(scope, args) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let global = scope.get_current_context().global(scope);
    let (Some(state), Some(el), Some(entry)) = (
        idx_arr(scope, cfg, 0),
        idx_obj(scope, cfg, 1),
        idx_obj(scope, cfg, 2),
    ) else {
        return None;
    };
    let tracked = st_map(scope, state, ST_ANIM_TRACKED)?;
    let nid = crate::dom_wrapper::dom_node_nid_opt(scope, el)?;
    let cur = tracked.get(scope, nid);
    if !cur.is_some_and(|v| v.strict_equals(entry.into())) {
        return None;
    }
    let null_v: Local<v8::Value> = v8::null(scope).into();
    set_prop(scope, entry, "iterTimer", null_v);
    let name = idx_str_lossy(scope, cfg, 3).unwrap_or_default();
    let delay = idx_f64(scope, cfg, 4).unwrap_or(0.0);
    let duration = idx_f64(scope, cfg, 5).unwrap_or(0.0);
    let infinite = idx_bool(scope, cfg, 6);
    let iterations = idx_f64(scope, cfg, 7).unwrap_or(1.0);
    let k = idx_f64(scope, cfg, 8).unwrap_or(1.0);
    set_prop_f64(scope, entry, "nextIter", k + 1.0);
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
});

webidl_cb!(fn cb_anim_end_timer(scope, args) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let global = scope.get_current_context().global(scope);
    let (Some(state), Some(el), Some(entry)) = (
        idx_arr(scope, cfg, 0),
        idx_obj(scope, cfg, 1),
        idx_obj(scope, cfg, 2),
    ) else {
        return None;
    };
    let tracked = st_map(scope, state, ST_ANIM_TRACKED)?;
    let nid = crate::dom_wrapper::dom_node_nid_opt(scope, el)?;
    let cur = tracked.get(scope, nid);
    if !cur.is_some_and(|v| v.strict_equals(entry.into())) {
        return None;
    }
    if let Some(it) = get_prop(scope, entry, "iterTimer").filter(|v| !v.is_null_or_undefined()) {
        let _ = call_global(scope, global, "clearTimeout", &[it]);
        let null_v: Local<v8::Value> = v8::null(scope).into();
        set_prop(scope, entry, "iterTimer", null_v);
    }
    let _ = tracked.delete(scope, nid);
    sync_active_css_anim_count(scope, state);
    let name = idx_str_lossy(scope, cfg, 3).unwrap_or_default();
    let start_elapsed = idx_f64(scope, cfg, 4).unwrap_or(0.0);
    let end_elapsed = idx_f64(scope, cfg, 5).unwrap_or(0.0);
    if !node_in_document(scope, global, el.into()) {
        dispatch_animation_event(scope, global, el, "animationcancel", &name, start_elapsed);
        return None;
    }
    // Advance live_css_time past the animation's end so `getComputedStyle`
    // inside `animationend` listeners observes the exact post-animation state
    // (`fill-mode: forwards`/`both` holds `100%`, `none`/`backwards` reverts).
    set_live_css_time_and_bump(scope, global, Some(end_elapsed + 0.001));
    dispatch_animation_event(scope, global, el, "animationend", &name, end_elapsed);
});

#[allow(clippy::too_many_arguments)] // Animation timer arming forwards V8 scope, animation handle, and timing fields
fn arm_anim_timers(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    el: Local<'_, v8::Object>,
    entry: Local<'_, v8::Object>,
    name: &str,
    facts: &AnimFacts,
    start_elapsed: f64,
    elapsed_already: f64,
) {
    let k = prop_f64(scope, entry, "nextIter").unwrap_or(1.0);
    if (facts.infinite || k < facts.iterations) && facts.duration > 0.0 {
        let wait_ms =
            ((facts.delay.max(0.0) + facts.duration * k - elapsed_already).max(0.0)) * 1000.0;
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
                k,
                wait_ms,
            },
        );
    }
    if !facts.infinite {
        let end_elapsed = facts.delay.max(0.0) + facts.duration * facts.iterations;
        let rem_ms = ((end_elapsed - elapsed_already).max(0.0)) * 1000.0;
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
            let av = v8::Number::new(scope, rem_ms);
            if let Some(tid) = call_global(scope, global, "setTimeout", &[cb.into(), av.into()]) {
                set_prop(scope, entry, "endTimer", tid);
            }
        }
    }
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
    set_prop_str(scope, entry, "name", name);
    set_prop_f64(scope, entry, "startElapsed", start_elapsed);
    let start_wall = date_now(scope, global);
    set_prop_f64(scope, entry, "startWall", start_wall);
    set_prop_f64(scope, entry, "delay", facts.delay);
    set_prop_f64(scope, entry, "nextIter", 1.0);
    set_prop_bool(scope, entry, "paused", facts.paused);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    set_prop(scope, entry, "endTimer", null_v);
    set_prop(scope, entry, "iterTimer", null_v);
    let mut first_tracked = true;
    if let (Some(tracked), Some(nid)) = (
        st_map(scope, state, ST_ANIM_TRACKED),
        crate::dom_wrapper::dom_node_nid_opt(scope, el),
    ) {
        let _ = tracked.set(scope, nid, entry.into());
        first_tracked = tracked.size() <= 1;
    }
    sync_active_css_anim_count(scope, state);
    if first_tracked || start_elapsed > 0.0 {
        set_live_css_time_and_bump(scope, global, Some(start_elapsed.max(0.0)));
    }
    if !facts.paused && has_frame_observers(scope, global) {
        crate::webidl::core::runtime_shims::ensure_raf_scheduled(scope, global);
    }
    dispatch_animation_event(scope, global, el, "animationstart", name, start_elapsed);
    if !facts.paused {
        arm_anim_timers(
            scope,
            global,
            state,
            el,
            entry,
            name,
            facts,
            start_elapsed,
            0.0,
        );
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
    let Some(nid) = crate::dom_wrapper::dom_node_nid_opt(scope, el) else {
        return;
    };
    let existing = tracked.get(scope, nid).and_then(as_obj);
    if existing.is_none() && anim_cannot_animate(scope, global, state, el, false) {
        let u: Local<v8::Value> = v8::undefined(scope).into();
        priv_set(scope, el, PRIV_ANIM_STARTED, u);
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
    let started_epoch = st_i32(scope, state, ST_ANIM_STARTED_EPOCH);
    let prev = priv_get_obj(scope, el, PRIV_ANIM_STARTED)
        .filter(|p| prop_i32(scope, *p, "epoch") == Some(started_epoch));
    if let Some(p) = prev {
        let pname = prop_str_lossy(scope, p, "name");
        if pname.as_deref() != facts.name.as_deref() {
            let u: Local<v8::Value> = v8::undefined(scope).into();
            priv_set(scope, el, PRIV_ANIM_STARTED, u);
        }
    }
    let existing_name = existing
        .and_then(|ex| get_prop(scope, ex, "name"))
        .map(|v| v.to_rust_string_lossy(scope));
    if let Some(ex) = existing {
        if facts.display_none || existing_name.as_deref() != facts.name.as_deref() {
            cancel_animation(scope, global, state, nid, ex);
        } else if let Some(ref name) = facts.name {
            let prev_paused = prop_bool(scope, ex, "paused");
            let prev_delay = prop_f64(scope, ex, "delay").unwrap_or(facts.delay);
            if prev_paused != facts.paused {
                set_prop_bool(scope, ex, "paused", facts.paused);
                sync_active_css_anim_count(scope, state);
                let null_v: Local<v8::Value> = v8::null(scope).into();
                if let Some(et) =
                    get_prop(scope, ex, "endTimer").filter(|v| !v.is_null_or_undefined())
                {
                    let _ = call_global(scope, global, "clearTimeout", &[et]);
                    set_prop(scope, ex, "endTimer", null_v);
                }
                if let Some(it) =
                    get_prop(scope, ex, "iterTimer").filter(|v| !v.is_null_or_undefined())
                {
                    let _ = call_global(scope, global, "clearTimeout", &[it]);
                    set_prop(scope, ex, "iterTimer", null_v);
                }
                let now_w = date_now(scope, global);
                if facts.paused {
                    let sw = prop_f64(scope, ex, "startWall").unwrap_or(now_w);
                    let se = prop_f64(scope, ex, "startElapsed").unwrap_or(0.0);
                    set_prop_f64(
                        scope,
                        ex,
                        "startElapsed",
                        se + ((now_w - sw) / 1000.0).max(0.0),
                    );
                } else {
                    set_prop_f64(scope, ex, "startWall", now_w);
                    let se = prop_f64(scope, ex, "startElapsed").unwrap_or(0.0);
                    set_live_css_time_and_bump(scope, global, Some(se.max(0.0)));
                    if has_frame_observers(scope, global) {
                        crate::webidl::core::runtime_shims::ensure_raf_scheduled(scope, global);
                    }
                    arm_anim_timers(scope, global, state, el, ex, name, &facts, se, se);
                }
            } else if !facts.paused && (prev_delay - facts.delay).abs() > 1e-6 {
                set_prop_f64(scope, ex, "delay", facts.delay);
                let null_v: Local<v8::Value> = v8::null(scope).into();
                if let Some(et) =
                    get_prop(scope, ex, "endTimer").filter(|v| !v.is_null_or_undefined())
                {
                    let _ = call_global(scope, global, "clearTimeout", &[et]);
                    set_prop(scope, ex, "endTimer", null_v);
                }
                if let Some(it) =
                    get_prop(scope, ex, "iterTimer").filter(|v| !v.is_null_or_undefined())
                {
                    let _ = call_global(scope, global, "clearTimeout", &[it]);
                    set_prop(scope, ex, "iterTimer", null_v);
                }
                let start_wall =
                    prop_f64(scope, ex, "startWall").unwrap_or_else(|| date_now(scope, global));
                let elapsed_s = ((date_now(scope, global) - start_wall) / 1000.0) - facts.delay;
                let k = prop_f64(scope, ex, "nextIter").unwrap_or(1.0);
                if (facts.infinite || k < facts.iterations) && facts.duration > 0.0 {
                    let wait_ms = ((facts.duration * k - elapsed_s).max(0.0)) * 1000.0;
                    arm_iteration_timer(
                        scope,
                        global,
                        state,
                        el,
                        ex,
                        &IterSpec {
                            name,
                            delay: facts.delay,
                            duration: facts.duration,
                            infinite: facts.infinite,
                            iterations: facts.iterations,
                            k,
                            wait_ms,
                        },
                    );
                }
                if !facts.infinite {
                    let end_elapsed = facts.delay.max(0.0) + facts.duration * facts.iterations;
                    let rem_ms =
                        ((facts.duration * facts.iterations - elapsed_s).max(0.0)) * 1000.0;
                    let start_elapsed = prop_f64(scope, ex, "startElapsed").unwrap_or(0.0);
                    let cfg = v8::Array::new(scope, 6);
                    cfg.set_index(scope, 0, state.into());
                    cfg.set_index(scope, 1, el.into());
                    cfg.set_index(scope, 2, ex.into());
                    let nv2 = v8_str(scope, name);
                    cfg.set_index(scope, 3, nv2.into());
                    let sev2 = v8::Number::new(scope, start_elapsed);
                    cfg.set_index(scope, 4, sev2.into());
                    let eev = v8::Number::new(scope, end_elapsed);
                    cfg.set_index(scope, 5, eev.into());
                    if let Some(cb) =
                        make_native_fn(scope, cb_anim_end_timer, "", 0, Some(cfg.into()))
                    {
                        let av = v8::Number::new(scope, rem_ms);
                        if let Some(tid) =
                            call_global(scope, global, "setTimeout", &[cb.into(), av.into()])
                        {
                            set_prop(scope, ex, "endTimer", tid);
                        }
                    }
                }
            }
        }
    }
    if facts.display_none {
        let u: Local<v8::Value> = v8::undefined(scope).into();
        priv_set(scope, el, PRIV_ANIM_STARTED, u);
        return;
    }
    if let Some(ref name) = facts.name
        && (existing.is_none() || existing_name.as_deref() != Some(name.as_str()))
    {
        if existing.is_none()
            && let Some(p) = prev
        {
            let pname = prop_str_lossy(scope, p, "name");
            if pname.as_deref() == Some(name.as_str()) {
                let last_ins = priv_get(scope, el, PRIV_ANIM_LAST_INS)
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                let pgen = prop_i32(scope, p, "gen").unwrap_or(0);
                if last_ins <= pgen {
                    return;
                }
            }
        }
        let rec = v8::Object::new(scope);
        set_prop_str(scope, rec, "name", name);
        let cur_gen = st_i32(scope, state, ST_ANIM_INSERT_GEN);
        set_prop_i32(scope, rec, "gen", cur_gen);
        set_prop_i32(scope, rec, "epoch", started_epoch);
        priv_set(scope, el, PRIV_ANIM_STARTED, rec.into());
        start_animation(scope, global, state, el, name, &facts);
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
    let mut iters = 0usize;
    while iters < 4_096 && !scope.is_execution_terminating() {
        iters += 1;
        let arr = def.as_array(scope);
        if arr.length() == 0 {
            break;
        }
        let Some(first) = arr.get_index(scope, 0) else {
            break;
        };
        let _ = def.delete(scope, first);
        if let Some(el) = as_obj(first) {
            animation_check_in(scope, global, state, el, false);
        }
    }
    st_set_bool(scope, state, ST_ANIM_DRAINING_DEFERRED, false);
}

pub(crate) fn cancel_animations_in_subtree(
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
    if prop_i32(scope, root, "nodeType") != Some(1) {
        return;
    }
    let flat = tracked.as_array(scope);
    let len = flat.length();
    let mut i = 0u32;
    while i + 1 < len {
        let nid = flat.get_index(scope, i);
        let st_v = flat.get_index(scope, i + 1);
        i += 2;
        let (Some(nid), Some(entry)) = (nid, st_v.and_then(as_obj)) else {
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

pub(crate) fn animation_check_in(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'_, v8::Array>,
    root: Local<'_, v8::Object>,
    solo: bool,
) {
    if prop_i32(scope, root, "nodeType") != Some(1) {
        return;
    }
    if !prop_bool(scope, root, "isConnected") {
        return;
    }
    if st_i32(scope, state, ST_ANIM_SCAN_DEPTH) > 0 {
        if let Some(def) = st_set(scope, state, ST_ANIM_DEFERRED) {
            let _ = def.add(scope, root.into());
        }
        return;
    }
    if !animation_css_gate(scope, global, state) {
        if let Some(tracked) = st_map(scope, state, ST_ANIM_TRACKED)
            && tracked.size() > 0
            && let Some(de) = prop_obj(scope, global, "document")
                .and_then(|d| get_prop(scope, d, "documentElement"))
                .and_then(as_obj)
        {
            cancel_animations_in_subtree(scope, global, state, de, None);
        }
        let next_ep = st_i32(scope, state, ST_ANIM_STARTED_EPOCH).wrapping_add(1);
        st_set_i32(scope, state, ST_ANIM_STARTED_EPOCH, next_ep);
        return;
    }
    if st_i32(scope, state, ST_ANIM_CSS_TRANSITION) > 0 {
        st_set_i32(scope, state, ST_ANIM_CSS_TRANSITION, 0);
        if let Some(de) = prop_obj(scope, global, "document")
            .and_then(|d| get_prop(scope, d, "documentElement"))
            .and_then(as_obj)
            && !root.strict_equals(de.into())
        {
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
    st_set_i32(scope, state, ST_ANIM_SCAN_DEPTH, 1);
    {
        v8::tc_scope!(let tc, scope);
        let walk = v8::Array::new(tc, 1);
        walk.set_index(tc, 0, root.into());
        let mut wlen: u32 = 1;
        let stamp = if solo {
            0
        } else {
            priv_get(tc, root, PRIV_ANIM_INS_STAMP)
                .and_then(|v| v.int32_value(tc))
                .unwrap_or(0)
        };
        if !solo
            && let Some(rnid_i) =
                crate::dom_wrapper::dom_node_nid_opt(tc, root).and_then(|v| v.int32_value(tc))
        {
            let has_elem_child =
                crate::dom_direct::with_dom_tree_ref(tc, |h| h.element_nav(rnid_i, 3)).unwrap_or(1)
                    != 0;
            if has_elem_child {
                for sel in ["[class]", "[style]"] {
                    if let Some(Ok(ids)) = crate::dom_direct::with_dom_tree_ref(tc, |h| {
                        h.query_selector_all(rnid_i, sel)
                    }) {
                        for id in ids {
                            if wlen >= 128 {
                                break;
                            }
                            let nv = v8::Integer::new(tc, id);
                            if let Some(el) = crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(
                                tc,
                                global,
                                nv.into(),
                            )
                            .map::<Local<v8::Value>, _>(Into::into)
                                && !el.is_null_or_undefined()
                            {
                                walk.set_index(tc, wlen, el);
                                wlen += 1;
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
            let sv = v8::Integer::new(tc, stamp);
            for i in 0..wlen {
                if let Some(el) = walk.get_index(tc, i) {
                    let cur = priv_get_val(tc, el, PRIV_ANIM_LAST_INS)
                        .and_then(|v| v.int32_value(tc))
                        .unwrap_or(0);
                    if cur < stamp {
                        priv_set_val(tc, el, PRIV_ANIM_LAST_INS, sv.into());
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
            if let Some(el) = idx_obj(tc, walk, idx as u32) {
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

fn push_hide(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, name: &str) {
    let hl = priv_get_arr(scope, global, b"diting#g:hide_list").unwrap_or_else(|| {
        let a = v8::Array::new(scope, 0);
        priv_set(scope, global, b"diting#g:hide_list", a.into());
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
    state.set_index(scope, ST_ANIM_STARTED_EPOCH, z.into());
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
    let neg1_i = v8::Integer::new(scope, -1);
    state.set_index(scope, ST_ANIM_SEL_SHEET_EPOCH, neg1.into());
    state.set_index(scope, ST_ANIM_SEL_CSSOM_GEN, neg1_i.into());
    state.set_index(scope, ST_ANIM_SEL_ADOPTED_SIG, neg1.into());
    state.set_index(scope, ST_ANIM_CSS_SHEET_EPOCH, neg1.into());
    state.set_index(scope, ST_ANIM_CSS_HAS_SHEET, f.into());
    crate::webidl::dom::domcore_node::cache_anim_state(scope, global, state);
    priv_set(scope, global, b"diting#g:anim_state", state.into());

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

    let _ = priv_install_fn(
        scope,
        global,
        b"diting#g:cssomBump",
        "cssomBump",
        0,
        cb_cssom_bump,
        Some(slot),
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

fn has_frame_observers(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> bool {
    crate::webidl::dom::intersection_api::has_active_observers(scope, global)
        || crate::webidl::dom::resize_observer::has_active_observers(scope, global)
}

/// Update the live CSS animation clock on the layout host and bump the
/// animation snapshot epoch ONLY when the clock value actually changed.
/// Using `anim_override_epoch` instead of `mutation_epoch` invalidates
/// `getComputedStyle` snapshots without resetting the DOM-mutation animation
/// flood cap (`ANIM_EPOCH_CAP`) or forcing 600× selector/cascade invalidations.
pub(crate) fn set_live_css_time_and_bump(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    t: Option<f64>,
) {
    let changed =
        crate::layout_host::with_layout_host(scope, |h| h.set_live_css_time(t)).unwrap_or(false);
    if changed {
        super::anim_custom_sync::bump_anim_override_epoch(scope, global);
    }
}

/// Recompute and publish the O(1) active CSS animation/transition counter on
/// `WebidlRealmState`, returning `(running_anims, running_transitions)`.
pub(crate) fn sync_active_css_anim_count(
    scope: &mut v8::PinScope<'_, '_>,
    state: Local<'_, v8::Array>,
) -> (u32, u32) {
    let mut anim_running = 0u32;
    if let Some(tracked) = st_map(scope, state, ST_ANIM_TRACKED)
        && tracked.size() > 0
    {
        let flat = tracked.as_array(scope);
        let pairs = flat.length() / 2;
        for i in 0..pairs {
            if let Some(entry) = idx_obj(scope, flat, i * 2 + 1)
                && !prop_bool(scope, entry, "paused")
            {
                anim_running = anim_running.saturating_add(1);
            }
        }
    }
    let mut trans_running = 0u32;
    if let Some(ttracked) = st_map(scope, state, ST_TRANS_TRACKED)
        && ttracked.size() > 0
    {
        let flat = ttracked.as_array(scope);
        let pairs = flat.length() / 2;
        for i in 0..pairs {
            if let Some(tr) = idx_obj(scope, flat, i * 2 + 1)
                && let Some(timers) = prop_map(scope, tr, "timers")
            {
                trans_running = trans_running.saturating_add(timers.size() as u32);
            }
        }
    }
    crate::document::set_active_css_anims(scope, anim_running.saturating_add(trans_running));
    (anim_running, trans_running)
}

/// Advance the live CSS `@keyframes` clock on each rendering frame while any
/// tracked CSS animation is running, returning `true` if another animation
/// frame should be scheduled.
pub(crate) fn sync_live_css_animations_on_frame(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    let Some(state) = priv_get_arr(scope, global, b"diting#g:anim_state") else {
        return false;
    };
    let (_, trans_running) = sync_active_css_anim_count(scope, state);
    if trans_running == 0 {
        crate::document::set_has_css_transitions(scope, false);
    }
    let tracked = st_map(scope, state, ST_ANIM_TRACKED);
    let trans_tracked = st_map(scope, state, ST_TRANS_TRACKED);
    let anim_n = tracked.as_ref().map_or(0, |m| m.size());
    let trans_n = trans_tracked.as_ref().map_or(0, |m| m.size());
    if anim_n == 0 && trans_n == 0 {
        set_live_css_time_and_bump(scope, global, None);
        return false;
    }
    let now_wall = date_now(scope, global);
    let mut best_elapsed: Option<f64> = None;
    if let Some(tracked) = tracked {
        let flat = tracked.as_array(scope);
        let pairs = flat.length() / 2;
        for i in 0..pairs {
            let Some(entry) = idx_obj(scope, flat, i * 2 + 1) else {
                continue;
            };
            if prop_bool(scope, entry, "paused") {
                continue;
            }
            let sw = prop_f64(scope, entry, "startWall").unwrap_or(now_wall);
            let se = prop_f64(scope, entry, "startElapsed").unwrap_or(0.0);
            let el_t = ((now_wall - sw) / 1000.0 + se).max(0.0);
            best_elapsed = Some(best_elapsed.map_or(el_t, |cur| cur.max(el_t)));
        }
    }
    if best_elapsed.is_none()
        && let Some(trans_tracked) = trans_tracked
        && trans_n > 0
    {
        // CSS transitions are registered with `start: 0.0` (elapsed since the
        // transition started), so sample using the active transition's
        // `startWall` rather than `performance.now()` (which includes pre-load
        // navigation time and would immediately clamp transitions to 100%).
        let flat = trans_tracked.as_array(scope);
        let pairs = flat.length() / 2;
        for i in 0..pairs {
            let Some(tr) = idx_obj(scope, flat, i * 2 + 1) else {
                continue;
            };
            let Some(timers) = prop_map(scope, tr, "timers") else {
                continue;
            };
            let tflat = timers.as_array(scope);
            let tpairs = tflat.length() / 2;
            for j in 0..tpairs {
                let Some(t) = idx_obj(scope, tflat, j * 2 + 1) else {
                    continue;
                };
                if let Some(sw) = prop_f64(scope, t, "startWall") {
                    let el_t = ((now_wall - sw) / 1000.0).max(0.0);
                    best_elapsed = Some(best_elapsed.map_or(el_t, |cur| cur.min(el_t)));
                }
            }
        }
        if best_elapsed.is_none() {
            best_elapsed = Some(0.0);
        }
    }
    if let Some(t) = best_elapsed {
        set_live_css_time_and_bump(scope, global, Some(t));
        if has_frame_observers(scope, global) {
            crate::webidl::dom::intersection_api::schedule_intersection_recheck(scope, global);
            return true;
        }
        trans_n > 0
    } else {
        false
    }
}
