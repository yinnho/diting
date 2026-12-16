//! Native WebIDL sorted timer wheel and macrotask trampoline drain (Phase D1n-2).
//! Split partner of `timer_belt_d1n.rs`.

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::finalize_window::{make_native_fn, read_patch_slot, RawCb};
use super::value_families::call_method;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local};

// State array indices (stored in one patch slot):
pub(super) const ST_HEAP: u32 = 0; // _timerHeap: Array
pub(super) const ST_MT_QUEUE: u32 = 1; // _mtQueue: Array
pub(super) const ST_FETCH_RING: u32 = 2; // _fetchRing: Array (replaceable via setter)
pub(super) const ST_SLOW_RING: u32 = 3; // _mtSlowRing: Array
pub(super) const ST_CLEARED: u32 = 4; // _clearedTimers: Set
pub(super) const ST_INTERVALS: u32 = 5; // _intervals: Set
pub(super) const ST_FETCH_REPORTED: u32 = 6; // _fetchStallReported: Set
pub(super) const ST_SCALARS: u32 = 7; // Object holding all scalar counters/flags
pub(super) const ST_NOOP: u32 = 8; // pre-allocated noop fn

pub(super) const TIMER_FLOOR_MS: f64 = 4.0;

pub(crate) fn timer_wheel_d1n_external_refs() -> [RawCb; 4] {
    [
        cb_tb_noop,
        cb_tb_wake_or_patrol,
        cb_tb_drain_step,
        cb_tb_mt_patrol,
    ]
}

pub(super) fn st_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    slot_or_st: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    if let Ok(arr) = Local::<v8::Array>::try_from(slot_or_st) {
        return Some(arr);
    }
    Local::<v8::Array>::try_from(read_patch_slot(scope, slot_or_st)?).ok()
}

pub(super) fn st_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Object>> {
    Local::<v8::Object>::try_from(st.get_index(scope, idx)?).ok()
}

pub(super) fn st_vec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    idx: u32,
) -> Option<Local<'s, v8::Array>> {
    Local::<v8::Array>::try_from(st.get_index(scope, idx)?).ok()
}

pub(super) fn now_ms(_scope: &mut v8::PinScope<'_, '_>, _global: Local<'_, v8::Object>) -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

pub(super) const SC_TIMER_NESTING: u32 = 1;
const SC_TIMER_SEQ: u32 = 2;
const SC_TIMER_BG: u32 = 8;
const SC_MT_DEPTH: u32 = 9;
const SC_MT_HEAD: u32 = 10;
const SC_MT_DEFERS: u32 = 11;
const SC_MT_TASK_MS: u32 = 12;
const SC_MT_TASK_MAX: u32 = 13;
const SC_MT_YIELD_MS: u32 = 14;
const SC_MT_BEATS: u32 = 15;
const SC_MT_ITEMS: u32 = 16;
const SC_MT_GEN: u32 = 18;
const SC_MT_STALE: u32 = 19;
const SC_MT_LAST_BEAT: u32 = 20;
const SC_MT_HOST_WAIT: u32 = 21;
const SC_TIMER_ARMED: u32 = 27;
const SC_MT_ARMED: u32 = 29;

#[inline]
pub(super) fn sc_idx_i32(
    scope: &mut v8::PinScope<'_, '_>,
    sc: Local<'_, v8::Object>,
    i: u32,
) -> i32 {
    sc.get_index(scope, i)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
}

#[inline]
pub(super) fn sc_set_idx_i32(
    scope: &mut v8::PinScope<'_, '_>,
    sc: Local<'_, v8::Object>,
    i: u32,
    v: i32,
) {
    let iv = v8::Integer::new(scope, v);
    sc.set_index(scope, i, iv.into());
}

#[inline]
fn sc_idx_f64(scope: &mut v8::PinScope<'_, '_>, sc: Local<'_, v8::Object>, i: u32) -> f64 {
    sc.get_index(scope, i)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

#[inline]
fn sc_set_idx_f64(scope: &mut v8::PinScope<'_, '_>, sc: Local<'_, v8::Object>, i: u32, v: f64) {
    let nv = v8::Number::new(scope, v);
    sc.set_index(scope, i, nv.into());
}

#[inline]
fn sc_slot(k: &str) -> Option<u32> {
    match k {
        "tid" => Some(0),
        "timerNesting" => Some(1),
        "timerSeq" => Some(2),
        "wheelWakes" => Some(3),
        "wheelStale" => Some(4),
        "wheelThrows" => Some(5),
        "wheelPatrols" => Some(6),
        "timerPatrolGen" => Some(7),
        "timerBackground" => Some(8),
        "mtDepth" => Some(9),
        "mtHead" => Some(10),
        "mtDefers" => Some(11),
        "mtTaskMs" => Some(12),
        "mtTaskMax" => Some(13),
        "mtYieldMs" => Some(14),
        "mtBeats" => Some(15),
        "mtItems" => Some(16),
        "mtRearms" => Some(17),
        "mtGen" => Some(18),
        "mtStale" => Some(19),
        "mtLastBeat" => Some(20),
        "mtHostWait" => Some(21),
        "wheelRecoverDelivers" => Some(22),
        "wheelSeenAt" => Some(23),
        "drainGen" => Some(24),
        "drainTick" => Some(25),
        "drainYt0" => Some(26),
        "timerArmed" => Some(27),
        "timerPatrol" => Some(28),
        "mtArmed" => Some(29),
        "wheelSeenProgress" => Some(30),
        "rafSeq" => Some(31),
        _ => None,
    }
}

pub(super) fn sc_f64(scope: &mut v8::PinScope<'_, '_>, sc: Local<'_, v8::Object>, k: &str) -> f64 {
    if let Some(idx) = sc_slot(k) {
        return sc
            .get_index(scope, idx)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
    }
    get_prop(scope, sc, k)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

pub(super) fn sc_set_f64(
    scope: &mut v8::PinScope<'_, '_>,
    sc: Local<'_, v8::Object>,
    k: &str,
    v: f64,
) {
    let nv: Local<v8::Value> =
        if v.fract() == 0.0 && v >= (i32::MIN as f64) && v <= (i32::MAX as f64) {
            v8::Integer::new(scope, v as i32).into()
        } else {
            v8::Number::new(scope, v).into()
        };
    if let Some(idx) = sc_slot(k) {
        sc.set_index(scope, idx, nv);
        return;
    }
    set_prop(scope, sc, k, nv);
}

pub(super) fn sc_bool(
    scope: &mut v8::PinScope<'_, '_>,
    sc: Local<'_, v8::Object>,
    k: &str,
) -> bool {
    if let Some(idx) = sc_slot(k) {
        return sc
            .get_index(scope, idx)
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false);
    }
    get_prop(scope, sc, k)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
}

pub(super) fn sc_set_bool(
    scope: &mut v8::PinScope<'_, '_>,
    sc: Local<'_, v8::Object>,
    k: &str,
    v: bool,
) {
    let bv = v8::Boolean::new(scope, v);
    if let Some(idx) = sc_slot(k) {
        sc.set_index(scope, idx, bv.into());
        return;
    }
    set_prop(scope, sc, k, bv.into());
}

fn intern_key<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: &[u8]) -> Local<'s, v8::Value> {
    v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Internalized)
        .unwrap()
        .into()
}

// Heap entry layout: JS Object with named `.d` (deadline, read/mutated by `_timerHeap[0].d` tests)
// and indexed elements `[0]=o (orig), [1]=l (level), [2]=s (seq), [3]=f (fn or tuple)`.
fn entry_ds(
    scope: &mut v8::PinScope<'_, '_>,
    e: Local<'_, v8::Object>,
    k_d: Local<'_, v8::Value>,
) -> (f64, f64) {
    let d = e
        .get(scope, k_d)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let s = e
        .get_index(scope, 2)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    (d, s)
}

pub(super) fn timer_push(
    scope: &mut v8::PinScope<'_, '_>,
    heap: Local<'_, v8::Array>,
    entry: Local<'_, v8::Object>,
    ed: f64,
    es: f64,
) {
    let k_d = intern_key(scope, b"d");
    let mut i = heap.length();
    while i > 0 {
        let p = (i - 1) >> 1;
        let Some(hp) = heap
            .get_index(scope, p)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            break;
        };
        let (pd, ps) = entry_ds(scope, hp, k_d);
        if ed > pd || (ed == pd && es >= ps) {
            break;
        }
        heap.set_index(scope, i, hp.into());
        i = p;
    }
    heap.set_index(scope, i, entry.into());
}

pub(super) fn timer_pop<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    heap: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    let hlen_before = heap.length();
    if hlen_before == 0 {
        return None;
    }
    let top = heap
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let hlen = hlen_before - 1;
    let last_v = heap.get_index(scope, hlen)?;
    let k_len = intern_key(scope, b"length");
    let new_len = v8::Integer::new_from_unsigned(scope, hlen);
    let _ = heap.set(scope, k_len, new_len.into());
    if hlen > 0 {
        let k_d = intern_key(scope, b"d");
        let last_obj = Local::<v8::Object>::try_from(last_v).ok()?;
        let (ld, ls) = entry_ds(scope, last_obj, k_d);
        let mut i = 0u32;
        loop {
            let l = 2 * i + 1;
            if l >= hlen {
                break;
            }
            let Some(hl) = heap
                .get_index(scope, l)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                break;
            };
            let (mut cd, mut cs) = entry_ds(scope, hl, k_d);
            let mut c_idx = l;
            let mut c_obj = hl;
            let r = l + 1;
            if r < hlen {
                if let Some(hr) = heap
                    .get_index(scope, r)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let (rd, rs) = entry_ds(scope, hr, k_d);
                    if rd < cd || (rd == cd && rs < cs) {
                        cd = rd;
                        cs = rs;
                        c_idx = r;
                        c_obj = hr;
                    }
                }
            }
            if ld < cd || (ld == cd && ls <= cs) {
                break;
            }
            heap.set_index(scope, i, c_obj.into());
            i = c_idx;
        }
        heap.set_index(scope, i, last_v);
    }
    Some(top)
}

pub(super) fn timer_align(bg: i32, orig: f64, level: i32) -> f64 {
    if bg == 0 {
        return orig;
    }
    let step = if bg >= 2 && level > 4 {
        60000.0
    } else {
        1000.0
    };
    (orig / step).ceil() * step
}

pub(super) fn op_sleep<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ms: f64,
) -> Option<Local<'s, v8::Object>> {
    let ops =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let mv = v8::Number::new(scope, ms);
    let pr = call_method(scope, ops, "op_sleep", &[mv.into()])?;
    Local::<v8::Object>::try_from(pr).ok()
}

pub(super) fn promise_then_native(
    scope: &mut v8::PinScope<'_, '_>,
    pr_obj: Local<'_, v8::Object>,
    on_fulfilled: Local<'_, v8::Value>,
    on_rejected: Local<'_, v8::Value>,
) {
    if let (Ok(pr), Ok(f1), Ok(f2)) = (
        Local::<v8::Promise>::try_from(Local::<v8::Value>::from(pr_obj)),
        Local::<v8::Function>::try_from(on_fulfilled),
        Local::<v8::Function>::try_from(on_rejected),
    ) {
        let _ = pr.then2(scope, f1, f2);
    } else {
        let _ = call_method(scope, pr_obj, "then", &[on_fulfilled, on_rejected]);
    }
}

pub(super) fn timer_arm_patrol(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot_v: Local<'_, v8::Value>,
    st: Local<'_, v8::Array>,
) {
    let Some(sc) = st_obj(scope, st, ST_SCALARS) else {
        return;
    };
    sc_set_bool(scope, sc, "timerPatrol", true);
    let gen = sc_f64(scope, sc, "timerPatrolGen") + 1.0;
    sc_set_f64(scope, sc, "timerPatrolGen", gen);
    let cfg = v8::Array::new(scope, 3);
    let k1 = v8::Integer::new(scope, 1);
    let gv = v8::Number::new(scope, gen);
    cfg.set_index(scope, 0, k1.into());
    cfg.set_index(scope, 1, slot_v);
    cfg.set_index(scope, 2, gv.into());
    if let (Some(pr), Some(next)) = (
        op_sleep(scope, global, 1500.0),
        make_native_fn(scope, cb_tb_wake_or_patrol, "", 0, Some(cfg.into())),
    ) {
        promise_then_native(scope, pr, next.into(), next.into());
    }
}

pub(super) fn timer_patrol_fn(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot_v: Local<'_, v8::Value>,
    st: Local<'_, v8::Array>,
    gen_opt: Option<f64>,
) {
    let Some(sc) = st_obj(scope, st, ST_SCALARS) else {
        return;
    };
    if let Some(g) = gen_opt {
        if g != sc_f64(scope, sc, "timerPatrolGen") {
            return;
        }
    }
    sc_set_bool(scope, sc, "timerPatrol", false);
    let p = sc_f64(scope, sc, "wheelPatrols") + 1.0;
    sc_set_f64(scope, sc, "wheelPatrols", p);
    let Some(heap) = st_vec(scope, st, ST_HEAP) else {
        return;
    };
    if let Some(e) = heap
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let ed = get_prop(scope, e, "d")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(f64::INFINITY);
        if ed <= now_ms(scope, global) {
            let armed = sc_f64(scope, sc, "timerArmed");
            if armed != f64::INFINITY {
                timer_wake(scope, global, slot_v, st, armed);
            } else {
                timer_arm_next(scope, global, slot_v, st);
            }
        }
    }
    if heap.length() > 0 && !sc_bool(scope, sc, "timerPatrol") {
        timer_arm_patrol(scope, global, slot_v, st);
    }
}

pub(super) fn timer_wake(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot_v: Local<'_, v8::Value>,
    st: Local<'_, v8::Array>,
    d: f64,
) {
    let Some(sc) = st_obj(scope, st, ST_SCALARS) else {
        return;
    };
    if d != sc_f64(scope, sc, "timerArmed") {
        let s = sc_f64(scope, sc, "wheelStale") + 1.0;
        sc_set_f64(scope, sc, "wheelStale", s);
        return;
    }
    let w = sc_f64(scope, sc, "wheelWakes") + 1.0;
    sc_set_f64(scope, sc, "wheelWakes", w);
    sc_set_f64(scope, sc, "timerArmed", f64::INFINITY);
    let now = now_ms(scope, global);
    let Some(heap) = st_vec(scope, st, ST_HEAP) else {
        return;
    };
    let k_d = intern_key(scope, b"d");
    let hlen0 = heap.length();
    if hlen0 > 64 {
        let mut due = Vec::new();
        let mut rem = Vec::new();
        for i in 0..hlen0 {
            if let Some(obj) = heap
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let (ed, es) = entry_ds(scope, obj, k_d);
                if ed <= now {
                    due.push((ed, es, obj));
                } else {
                    rem.push((ed, es, obj));
                }
            }
        }
        if !due.is_empty() {
            rem.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
            for (i, (_, _, obj)) in rem.iter().enumerate() {
                heap.set_index(scope, i as u32, (*obj).into());
            }
            let k_len = intern_key(scope, b"length");
            let new_len = v8::Integer::new_from_unsigned(scope, rem.len() as u32);
            let _ = heap.set(scope, k_len, new_len.into());

            due.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
            for idx in 0..due.len() {
                if scope.is_execution_terminating() {
                    for &(rd, rs, robj) in &due[idx..] {
                        timer_push(scope, heap, robj, rd, rs);
                    }
                    return;
                }
                let e = due[idx].2;
                let (caught, can_cont) = {
                    v8::tc_scope!(let tc, scope);
                    if let Some(fv) = e.get_index(tc, 3) {
                        if let Ok(f) = Local::<v8::Function>::try_from(fv) {
                            let _ = f.call(tc, global.into(), &[]);
                        } else if let Ok(fcfg) = Local::<v8::Array>::try_from(fv) {
                            super::timer_belt_d1n::fire_tb_timer(tc, global, fcfg);
                        }
                    }
                    let cc = tc.can_continue();
                    let ex = if tc.has_caught() {
                        let ex = tc.exception();
                        let msg = tc.message();
                        if let Some(e) = ex {
                            super::worker_isolate_d1r::stamp_direct_script_err_loc(tc, e, msg, "");
                        }
                        tc.reset();
                        ex
                    } else {
                        None
                    };
                    (ex, cc)
                };
                if !can_cont || scope.is_execution_terminating() {
                    for &(rd, rs, robj) in &due[(idx + 1)..] {
                        timer_push(scope, heap, robj, rd, rs);
                    }
                    return;
                }
                if let Some(err) = caught {
                    let t = sc_f64(scope, sc, "wheelThrows") + 1.0;
                    sc_set_f64(scope, sc, "wheelThrows", t);
                    let _ = call_global(scope, global, "__diting_reportUncaughtError", &[err]);
                }
            }
        }
    }
    while let Some(top) = heap
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if scope.is_execution_terminating() {
            return;
        }
        let ed = top
            .get(scope, k_d)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(f64::INFINITY);
        if ed > now {
            break;
        }
        let Some(e) = timer_pop(scope, heap) else {
            break;
        };
        let (caught, can_cont) = {
            v8::tc_scope!(let tc, scope);
            if let Some(fv) = e.get_index(tc, 3) {
                if let Ok(f) = Local::<v8::Function>::try_from(fv) {
                    let _ = f.call(tc, global.into(), &[]);
                } else if let Ok(fcfg) = Local::<v8::Array>::try_from(fv) {
                    super::timer_belt_d1n::fire_tb_timer(tc, global, fcfg);
                }
            }
            let cc = tc.can_continue();
            let ex = if tc.has_caught() {
                let ex = tc.exception();
                let msg = tc.message();
                if let Some(e) = ex {
                    super::worker_isolate_d1r::stamp_direct_script_err_loc(tc, e, msg, "");
                }
                tc.reset();
                ex
            } else {
                None
            };
            (ex, cc)
        };
        if !can_cont || scope.is_execution_terminating() {
            return;
        }
        if let Some(err) = caught {
            let t = sc_f64(scope, sc, "wheelThrows") + 1.0;
            sc_set_f64(scope, sc, "wheelThrows", t);
            let _ = call_global(scope, global, "__diting_reportUncaughtError", &[err]);
        }
    }
    timer_arm_next(scope, global, slot_v, st);
}

pub(super) fn timer_arm_next(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot_v: Local<'_, v8::Value>,
    st: Local<'_, v8::Array>,
) {
    let Some(heap) = st_vec(scope, st, ST_HEAP) else {
        return;
    };
    let Some(sc) = st_obj(scope, st, ST_SCALARS) else {
        return;
    };
    let Some(e) = heap
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ed = get_prop(scope, e, "d")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(f64::INFINITY);
    let prev = sc_f64(scope, sc, "timerArmed");
    if ed >= prev {
        return;
    }
    sc_set_f64(scope, sc, "timerArmed", ed);
    let caught = {
        v8::tc_scope!(let tc, scope);
        if !sc_bool(tc, sc, "timerPatrol") && heap.length() > 0 {
            timer_arm_patrol(tc, global, slot_v, st);
        }
        let wait = (ed - now_ms(tc, global)).max(0.0);
        if let Some(pr) = op_sleep(tc, global, wait) {
            let wcfg = v8::Array::new(tc, 3);
            let k0 = v8::Integer::new(tc, 0);
            let dv = v8::Number::new(tc, ed);
            wcfg.set_index(tc, 0, k0.into());
            wcfg.set_index(tc, 1, slot_v);
            wcfg.set_index(tc, 2, dv.into());
            let rcfg = v8::Array::new(tc, 2);
            let k2 = v8::Integer::new(tc, 2);
            rcfg.set_index(tc, 0, k2.into());
            rcfg.set_index(tc, 1, slot_v);
            if let (Some(wcb), Some(rcb)) = (
                make_native_fn(tc, cb_tb_wake_or_patrol, "", 0, Some(wcfg.into())),
                make_native_fn(tc, cb_tb_wake_or_patrol, "", 0, Some(rcfg.into())),
            ) {
                promise_then_native(tc, pr, wcb.into(), rcb.into());
            }
        }
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            ex
        } else {
            None
        }
    };
    if let Some(err) = caught {
        let t = sc_f64(scope, sc, "wheelThrows") + 1.0;
        sc_set_f64(scope, sc, "wheelThrows", t);
        sc_set_f64(scope, sc, "timerArmed", prev);
        scope.throw_exception(err);
    }
}

pub(super) fn schedule_after(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot_v: Local<'_, v8::Value>,
    st: Local<'_, v8::Array>,
    delay: f64,
    level: i32,
    fn_val: Local<'_, v8::Value>,
) {
    let Some(sc) = st_obj(scope, st, ST_SCALARS) else {
        return;
    };
    let Some(heap) = st_vec(scope, st, ST_HEAP) else {
        return;
    };
    let d0 = if delay.is_nan() || delay < 0.0 {
        0.0
    } else {
        delay
    };
    let d = if level > 4 {
        d0.max(TIMER_FLOOR_MS)
    } else {
        d0
    };
    let orig = now_ms(scope, global) + d;
    let bg = sc_idx_i32(scope, sc, SC_TIMER_BG);
    let aligned = timer_align(bg, orig, level);
    let seq = sc_idx_f64(scope, sc, SC_TIMER_SEQ);
    sc_set_idx_f64(scope, sc, SC_TIMER_SEQ, seq + 1.0);
    let entry = v8::Object::new(scope);
    let dv = v8::Number::new(scope, aligned);
    let ov = v8::Number::new(scope, orig);
    let lv = v8::Integer::new(scope, level);
    let sv: Local<v8::Value> = if seq <= (i32::MAX as f64) {
        v8::Integer::new(scope, seq as i32).into()
    } else {
        v8::Number::new(scope, seq).into()
    };
    let k_d = intern_key(scope, b"d");
    let _ = entry.set(scope, k_d, dv.into());
    entry.set_index(scope, 0, ov.into());
    entry.set_index(scope, 1, lv.into());
    entry.set_index(scope, 2, sv);
    entry.set_index(scope, 3, fn_val);
    timer_push(scope, heap, entry, aligned, seq);
    if aligned < sc_idx_f64(scope, sc, SC_TIMER_ARMED) {
        timer_arm_next(scope, global, slot_v, st);
    }
}

pub(super) fn mt_qlen(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>) -> u32 {
    let qlen = st_vec(scope, st, ST_MT_QUEUE)
        .map(|a| a.length())
        .unwrap_or(0);
    let head = st_obj(scope, st, ST_SCALARS)
        .map(|sc| sc_idx_i32(scope, sc, SC_MT_HEAD) as u32)
        .unwrap_or(0);
    qlen.saturating_sub(head)
}

pub(super) fn mt_compact(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>) {
    let Some(sc) = st_obj(scope, st, ST_SCALARS) else {
        return;
    };
    let Some(q) = st_vec(scope, st, ST_MT_QUEUE) else {
        return;
    };
    let head = sc_f64(scope, sc, "mtHead") as u32;
    let len = q.length();
    if head > 0 && head >= len.saturating_sub(head) {
        let z = v8::Integer::new(scope, 0);
        let hv = v8::Integer::new_from_unsigned(scope, head);
        let _ = call_method(scope, q.into(), "splice", &[z.into(), hv.into()]);
        sc_set_f64(scope, sc, "mtHead", 0.0);
    }
}

pub(super) fn mt_arm(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot_v: Local<'_, v8::Value>,
    st: Local<'_, v8::Array>,
) {
    let Some(sc) = st_obj(scope, st, ST_SCALARS) else {
        return;
    };
    sc_set_f64(scope, sc, "mtStale", 0.0);
    sc_set_bool(scope, sc, "mtArmed", true);
    let rearms = sc_f64(scope, sc, "mtRearms") + 1.0;
    sc_set_f64(scope, sc, "mtRearms", rearms);
    let gen = sc_f64(scope, sc, "mtGen") + 1.0;
    sc_set_f64(scope, sc, "mtGen", gen);
    let now = now_ms(scope, global);
    sc_set_f64(scope, sc, "mtLastBeat", now);

    // Per-generation state: [slot_v, gen, tick, yt0, d0, d1, d2, ops, op_sleep_fn].
    // Held only via JS function data (young-gen GC, zero patch-slot growth);
    // any older generation exits immediately once `mtGen` advances.
    let chain = v8::Array::new(scope, 9);
    let gv = v8::Number::new(scope, gen);
    let z_i = v8::Integer::new(scope, 0);
    let z_f = v8::Number::new(scope, 0.0);
    chain.set_index(scope, 0, st.into());
    chain.set_index(scope, 1, gv.into());
    chain.set_index(scope, 2, z_i.into());
    chain.set_index(scope, 3, z_f.into());
    if let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        chain.set_index(scope, 7, ops.into());
        if let Some(sf) =
            get_prop(scope, ops, "op_sleep").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            chain.set_index(scope, 8, sf.into());
        }
    }
    for (idx, phase) in [(4u32, 0i32), (5u32, 1i32), (6u32, 2i32)] {
        let step_cfg = v8::Array::new(scope, 2);
        let pv = v8::Integer::new(scope, phase);
        step_cfg.set_index(scope, 0, chain.into());
        step_cfg.set_index(scope, 1, pv.into());
        if let Some(f) = make_native_fn(scope, cb_tb_drain_step, "", 0, Some(step_cfg.into())) {
            chain.set_index(scope, idx, f.into());
        }
    }

    let noop = st
        .get_index(scope, ST_NOOP)
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let (Some(pr), Some(d0)) = (op_sleep(scope, global, 0.0), chain.get_index(scope, 4)) {
        promise_then_native(scope, pr, d0, noop);
    }
    let pcfg = v8::Array::new(scope, 2);
    pcfg.set_index(scope, 0, slot_v);
    pcfg.set_index(scope, 1, gv.into());
    if let (Some(pr), Some(pcb)) = (
        op_sleep(scope, global, 1500.0),
        make_native_fn(scope, cb_tb_mt_patrol, "", 0, Some(pcfg.into())),
    ) {
        promise_then_native(scope, pr, pcb.into(), noop);
    }
}

pub(super) fn run_as_macrotask(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot_v: Local<'_, v8::Value>,
    st: Local<'_, v8::Array>,
    fn_val: Local<'_, v8::Value>,
) {
    let Some(q) = st_vec(scope, st, ST_MT_QUEUE) else {
        return;
    };
    let Some(sc) = st_obj(scope, st, ST_SCALARS) else {
        return;
    };
    let idx = q.length();
    q.set_index(scope, idx, fn_val);
    let st_cnt = sc_idx_i32(scope, sc, SC_MT_STALE).saturating_add(1);
    sc_set_idx_i32(scope, sc, SC_MT_STALE, st_cnt);
    let armed = sc
        .get_index(scope, SC_MT_ARMED)
        .is_some_and(|v| v.boolean_value(scope));
    if armed {
        // A macrotask is actively executing inside `cb_tb_drain_step`; its
        // tail will enqueue the next beat when it returns, so never bump
        // `mtGen` and kill the active drain chain mid-task.
        if sc_idx_i32(scope, sc, SC_MT_DEPTH) > 0 {
            return;
        }
        if (st_cnt & 63) != 1 {
            return;
        }
        if (now_ms(scope, global) - sc_idx_f64(scope, sc, SC_MT_LAST_BEAT)) < 250.0 {
            return;
        }
    }
    mt_arm(scope, global, slot_v, st);
}

pub(super) unsafe extern "C" fn cb_tb_noop(_info: *const FunctionCallbackInfo) {}

// [kind, slot_v, arg] (0=timer_wake(d), 1=timer_patrol_fn(Some(gen)), 2=timer_patrol_fn(None))
pub(super) unsafe extern "C" fn cb_tb_wake_or_patrol(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let kind = cfg
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(slot_v) = cfg.get_index(scope, 1) else {
        return;
    };
    let Some(st) = st_arr(scope, slot_v) else {
        return;
    };
    match kind {
        0 => {
            let d = cfg
                .get_index(scope, 2)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            timer_wake(scope, global, slot_v, st, d);
        }
        1 => {
            let g = cfg.get_index(scope, 2).and_then(|v| v.number_value(scope));
            timer_patrol_fn(scope, global, slot_v, st, g);
        }
        2 => timer_patrol_fn(scope, global, slot_v, st, None),
        _ => {}
    }
}

pub(super) unsafe extern "C" fn cb_tb_mt_patrol(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(cfg) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(slot_v) = cfg.get_index(scope, 0) else {
        return;
    };
    let Some(st) = st_arr(scope, slot_v) else {
        return;
    };
    let Some(sc) = st_obj(scope, st, ST_SCALARS) else {
        return;
    };
    let gen = cfg
        .get_index(scope, 1)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    if sc_bool(scope, sc, "mtArmed")
        && sc_idx_i32(scope, sc, SC_MT_DEPTH) == 0
        && gen == sc_f64(scope, sc, "mtGen")
        && (now_ms(scope, global) - sc_f64(scope, sc, "mtLastBeat")) > 1200.0
    {
        mt_arm(scope, global, slot_v, st);
    }
}

fn schedule_chain_sleep(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    chain: Local<'_, v8::Array>,
    ms: f64,
    next_idx: u32,
    noop: Local<'_, v8::Value>,
) {
    let Some(next_fn) = chain
        .get_index(scope, next_idx)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let pr_opt = if let (Some(ops), Some(sf)) = (
        chain.get_index(scope, 7).filter(|v| v.is_object()),
        chain
            .get_index(scope, 8)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) {
        let mv: Local<v8::Value> = if ms == 0.0 {
            v8::Integer::new(scope, 0).into()
        } else {
            v8::Number::new(scope, ms).into()
        };
        sf.call(scope, ops, &[mv])
    } else {
        op_sleep(scope, global, ms).map(Into::into)
    };
    let Some(pr_v) = pr_opt else {
        return;
    };
    if let (Ok(pr), Ok(nf)) = (
        Local::<v8::Promise>::try_from(pr_v),
        Local::<v8::Function>::try_from(noop),
    ) {
        let _ = pr.then2(scope, next_fn, nf);
    } else if let Ok(pr_obj) = Local::<v8::Object>::try_from(pr_v) {
        let _ = call_method(scope, pr_obj, "then", &[next_fn.into(), noop]);
    }
}

// Per-generation drain phase callback: data = [chain, phase (0|1|2)]
// where chain = [slot_v, gen, tick, yt0, d0, d1, d2, ops, op_sleep_fn].
pub(super) unsafe extern "C" fn cb_tb_drain_step(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(step_cfg) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(chain) = step_cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let phase = step_cfg
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(slot_v) = chain.get_index(scope, 0) else {
        return;
    };
    let my_gen = chain
        .get_index(scope, 1)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    let Some(st) = st_arr(scope, slot_v) else {
        return;
    };
    let Some(sc) = st_obj(scope, st, ST_SCALARS) else {
        return;
    };
    if my_gen != sc_idx_f64(scope, sc, SC_MT_GEN) {
        return;
    }
    let noop = st
        .get_index(scope, ST_NOOP)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let Some(q) = st_vec(scope, st, ST_MT_QUEUE) else {
        return;
    };

    if phase == 2 {
        let now = now_ms(scope, global);
        let yt0 = chain
            .get_index(scope, 3)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        let dy = now - yt0;
        if dy >= 1.0 {
            let yms = sc_idx_f64(scope, sc, SC_MT_YIELD_MS) + dy;
            sc_set_idx_f64(scope, sc, SC_MT_YIELD_MS, yms);
        }
    } else if phase == 1 {
        let head0 = sc_idx_i32(scope, sc, SC_MT_HEAD) as u32;
        let qlen = q.length().saturating_sub(head0);
        let host_wait = sc_idx_i32(scope, sc, SC_MT_HOST_WAIT);
        if host_wait > 0 && qlen > 0 {
            let now = now_ms(scope, global);
            let z_i = v8::Integer::new(scope, 0);
            let yt_v = v8::Number::new(scope, now);
            chain.set_index(scope, 2, z_i.into());
            chain.set_index(scope, 3, yt_v.into());
            schedule_chain_sleep(scope, global, chain, 0.0, 6, noop);
            return;
        }
        let cur_tick = chain
            .get_index(scope, 2)
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        let next_tick = cur_tick.wrapping_add(1);
        let tv = v8::Integer::new_from_unsigned(scope, next_tick);
        chain.set_index(scope, 2, tv.into());
        let mask = if qlen > 256 { 255 } else { 63 };
        if (next_tick & mask) == 0 {
            let now = now_ms(scope, global);
            let yt_v = v8::Number::new(scope, now);
            chain.set_index(scope, 3, yt_v.into());
            schedule_chain_sleep(scope, global, chain, 0.0, 6, noop);
            return;
        }
    }

    // Phase 0 (also fallthrough after phase 1 non-yield and phase 2)
    let sample_clock = phase != 1
        || chain
            .get_index(scope, 2)
            .and_then(|v| v.uint32_value(scope))
            .is_none_or(|t| (t & 15) == 0);
    let t0_inst = std::time::Instant::now();
    if sample_clock {
        let now = now_ms(scope, global);
        sc_set_idx_f64(scope, sc, SC_MT_LAST_BEAT, now);
    }
    let depth0 = sc_idx_i32(scope, sc, SC_MT_DEPTH);
    if depth0 > 0 {
        let def = sc_idx_i32(scope, sc, SC_MT_DEFERS) + 1;
        sc_set_idx_i32(scope, sc, SC_MT_DEFERS, def);
        let wait = if def > 8 { 4.0 } else { 0.0 };
        if let (Some(pr), Some(d0)) = (op_sleep(scope, global, wait), chain.get_index(scope, 4)) {
            promise_then_native(scope, pr, d0, noop);
        }
        return;
    }
    if sc_idx_i32(scope, sc, SC_MT_DEFERS) != 0 {
        sc_set_idx_i32(scope, sc, SC_MT_DEFERS, 0);
    }
    let head = sc_idx_i32(scope, sc, SC_MT_HEAD) as u32;
    if q.length() <= head {
        sc_set_bool(scope, sc, "mtArmed", false);
        mt_compact(scope, st);
        return;
    }
    let items = sc_idx_i32(scope, sc, SC_MT_ITEMS) + 1;
    sc_set_idx_i32(scope, sc, SC_MT_DEPTH, 1);
    sc_set_idx_i32(scope, sc, SC_MT_ITEMS, items);
    sc_set_idx_i32(scope, sc, SC_MT_STALE, 0);
    sc_set_idx_i32(scope, sc, SC_MT_HEAD, (head + 1) as i32);

    let fn_val = q.get_index(scope, head);
    let (caught, can_cont) = {
        v8::tc_scope!(let tc, scope);
        if let Some(fv) = fn_val {
            if let Ok(f) = Local::<v8::Function>::try_from(fv) {
                let _ = f.call(tc, global.into(), &[]);
            } else if let Ok(pcfg) = Local::<v8::Array>::try_from(fv) {
                super::timer_belt_d1n::run_tb_payload(tc, global, st, sc, pcfg);
            }
        }
        let cc = tc.can_continue();
        let ex = if tc.has_caught() {
            let ex = tc.exception();
            let msg = tc.message();
            if let Some(e) = ex {
                super::worker_isolate_d1r::stamp_direct_script_err_loc(tc, e, msg, "");
            }
            tc.reset();
            ex
        } else {
            None
        };
        (ex, cc)
    };
    if let Some(err) = caught {
        let handler_obj = fn_val.and_then(|fv| {
            if let Ok(f) = Local::<v8::Object>::try_from(fv) {
                if let Ok(pcfg) = Local::<v8::Array>::try_from(fv) {
                    pcfg.get_index(scope, 4)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                } else {
                    Some(f)
                }
            } else {
                None
            }
        });
        let realm_win = handler_obj
            .and_then(|h| get_prop(scope, h, "__diting_realmGlobal"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|w| !w.strict_equals(global.into()));
        if let Some(rw) = realm_win {
            let msg = Local::<v8::Object>::try_from(err)
                .ok()
                .and_then(|o| get_prop(scope, o, "message"))
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| err.to_rust_string_lossy(scope));
            let mv = v8_str(scope, &msg);
            let sv = v8_str(scope, "");
            let zv = v8::Integer::new(scope, 0);
            let mut handled = false;
            if let Some(oe) =
                get_prop(scope, rw, "onerror").and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                v8::tc_scope!(let tc, scope);
                if let Some(r) = oe.call(
                    tc,
                    rw.into(),
                    &[mv.into(), sv.into(), zv.into(), zv.into(), err],
                ) {
                    handled = r.is_true();
                }
                if tc.has_caught() {
                    tc.reset();
                }
            }
            if !handled {
                if let Some(ee_ctor) = get_prop(scope, global, "ErrorEvent")
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let init = v8::Object::new(scope);
                    set_prop(scope, init, "message", mv.into());
                    set_prop(scope, init, "filename", sv.into());
                    set_prop(scope, init, "lineno", zv.into());
                    set_prop(scope, init, "colno", zv.into());
                    set_prop(scope, init, "error", err);
                    let tr = v8::Boolean::new(scope, true);
                    set_prop(scope, init, "cancelable", tr.into());
                    let et = v8_str(scope, "error");
                    if let Some(ev) = ee_ctor.new_instance(scope, &[et.into(), init.into()]) {
                        let fl = v8::Boolean::new(scope, false);
                        set_prop(scope, rw, "_ditingIframeReportingError", tr.into());
                        let _ = call_method(scope, rw, "dispatchEvent", &[ev.into()]);
                        set_prop(scope, rw, "_ditingIframeReportingError", fl.into());
                    }
                }
            }
        } else if handler_obj
            .and_then(|h| get_prop(scope, h, "_isTimerStrEval"))
            .is_some_and(|v| v.boolean_value(scope))
        {
            let loc = get_prop(scope, global, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|l| get_prop(scope, l, "href"))
                .unwrap_or_else(|| v8_str(scope, "").into());
            let _ = call_global(scope, global, "__diting_reportUncaughtError", &[err, loc]);
        } else {
            let _ = call_global(scope, global, "__diting_reportUncaughtError", &[err]);
        }
    }
    let d_out = sc_idx_i32(scope, sc, SC_MT_DEPTH) - 1;
    sc_set_idx_i32(scope, sc, SC_MT_DEPTH, d_out);
    if !can_cont || scope.is_execution_terminating() {
        sc_set_bool(scope, sc, "mtArmed", false);
        return;
    }
    let dt = t0_inst.elapsed().as_secs_f64() * 1000.0;
    if dt >= 1.0 {
        let tms = sc_idx_f64(scope, sc, SC_MT_TASK_MS) + dt;
        sc_set_idx_f64(scope, sc, SC_MT_TASK_MS, tms);
        if dt > sc_idx_f64(scope, sc, SC_MT_TASK_MAX) {
            sc_set_idx_f64(scope, sc, SC_MT_TASK_MAX, dt);
        }
        let now_after = now_ms(scope, global);
        sc_set_idx_f64(scope, sc, SC_MT_LAST_BEAT, now_after);
    }
    if dt > 500.0 {
        let tag = {
            v8::tc_scope!(let tc, scope);
            let tuple_opt = fn_val.and_then(|v| Local::<v8::Array>::try_from(v).ok());
            let fn_obj = fn_val.and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let explicit = fn_obj
                .and_then(|o| get_prop(tc, o, "_dtag"))
                .filter(|v| v.boolean_value(tc))
                .and_then(|v| v.to_string(tc))
                .map(|s| s.to_rust_string_lossy(tc));
            let res = if let Some(t) = explicit {
                t
            } else if let Some(arr) = tuple_opt {
                let is_iv = arr
                    .get_index(tc, 1)
                    .map(|v| v.boolean_value(tc))
                    .unwrap_or(false);
                let k = if is_iv { "interval" } else { "timeout" };
                let hs: String = arr
                    .get_index(tc, 4)
                    .and_then(|h| h.to_string(tc))
                    .map(|s| s.to_rust_string_lossy(tc).chars().take(4000).collect())
                    .unwrap_or_else(|| "<fn>".to_string());
                format!("{k}:{hs}")
            } else if let Some((k, h)) = fn_obj.and_then(|o| {
                let k = get_prop(tc, o, "_dkind")?.to_string(tc)?;
                let h = get_prop(tc, o, "_dhandler")?;
                Some((k.to_rust_string_lossy(tc), h))
            }) {
                let hs: String = h
                    .to_string(tc)
                    .map(|s| s.to_rust_string_lossy(tc).chars().take(4000).collect())
                    .unwrap_or_else(|| "<fn>".to_string());
                format!("{k}:{hs}")
            } else {
                fn_val
                    .and_then(|v| v.to_string(tc))
                    .map(|s| s.to_rust_string_lossy(tc).chars().take(4000).collect())
                    .unwrap_or_else(|| "?".to_string())
            };
            if tc.has_caught() {
                tc.reset();
            }
            res
        };
        if let Some(sr) = st_vec(scope, st, ST_SLOW_RING) {
            let pair = v8::Array::new(scope, 2);
            let dtv = v8::Number::new(scope, dt);
            let tv = v8_str(scope, &tag);
            pair.set_index(scope, 0, dtv.into());
            pair.set_index(scope, 1, tv.into());
            let idx = sr.length();
            sr.set_index(scope, idx, pair.into());
            if sr.length() > 12 {
                let _ = call_method(scope, sr.into(), "shift", &[]);
            }
        }
    }
    let beats = sc_idx_i32(scope, sc, SC_MT_BEATS) + 1;
    sc_set_idx_i32(scope, sc, SC_MT_BEATS, beats);

    if let Some(d1) = chain
        .get_index(scope, 5)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        scope.enqueue_microtask(d1);
    }
}

/// True when the macrotask queue currently has a shallow, responsive batch of
/// pending items and is not stalled.
/// Used by task sources such as `fetch()` settlement (HTML §8.1.7.3) so async
/// op completions do not preempt a shallow pending MessageChannel/timer turn,
/// while never starving completed network responses behind a deep or sluggish
/// SPA timer backlog (networking and timer task sources are distinct queues).
pub(super) fn mt_queue_pending(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    const MAX_FETCH_DEFER_QLEN: f64 = 8.0;
    const MAX_FETCH_DEFER_LAG_MS: f64 = 50.0;
    let Some(state) = get_prop(scope, global, "__MT_STATE")
        .filter(|v| v.is_function())
        .and_then(|_| call_global(scope, global, "__MT_STATE", &[]))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let qlen = get_prop(scope, state, "qlen")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if qlen <= 0.0 || qlen > MAX_FETCH_DEFER_QLEN {
        return false;
    }
    let lag = get_prop(scope, state, "lag")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if lag >= MAX_FETCH_DEFER_LAG_MS {
        return false;
    }
    !get_prop(scope, global, "__diting_mt_stalled")
        .filter(|v| v.is_function())
        .and_then(|_| call_global(scope, global, "__diting_mt_stalled", &[]))
        .is_some_and(|v| v.boolean_value(scope))
}

// Helper/global functions: data = [slot_v, op]
// 0=_fetchStage, 1=_timerArmNext, 2=_scheduleAfter, 3=__diting_set_background,
// 4=__diting_mt_host_wait, 5=_runAsMacrotask, 6=_mtWindow, 7=__diting_mt_recover_termination,
// 8=__diting_mt_stalled, 9=__diting_wheel_stalled, 10=__diting_fetch_stalled,
// 11=__diting_mt_dump, 12=__MT_STATE
