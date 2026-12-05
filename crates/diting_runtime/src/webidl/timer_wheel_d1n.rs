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
pub(super) const ST_DRAIN_FN0: u32 = 8; // pre-allocated drain phase 0
pub(super) const ST_DRAIN_FN1: u32 = 9; // pre-allocated drain phase 1
pub(super) const ST_DRAIN_FN2: u32 = 10; // pre-allocated drain phase 2
pub(super) const ST_NOOP: u32 = 11; // pre-allocated noop fn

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
    slot_v: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    Local::<v8::Array>::try_from(read_patch_slot(scope, slot_v)?).ok()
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

pub(super) fn now_ms(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    get_prop(scope, global, "Date")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| call_method(scope, d, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

pub(super) fn sc_f64(scope: &mut v8::PinScope<'_, '_>, sc: Local<'_, v8::Object>, k: &str) -> f64 {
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
    let nv = v8::Number::new(scope, v);
    set_prop(scope, sc, k, nv.into());
}

pub(super) fn sc_bool(
    scope: &mut v8::PinScope<'_, '_>,
    sc: Local<'_, v8::Object>,
    k: &str,
) -> bool {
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
    set_prop(scope, sc, k, bv.into());
}

pub(super) fn timer_less(
    scope: &mut v8::PinScope<'_, '_>,
    a: Local<'_, v8::Object>,
    b: Local<'_, v8::Object>,
) -> bool {
    let ad = get_prop(scope, a, "d")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let bd = get_prop(scope, b, "d")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if ad < bd {
        return true;
    }
    if ad > bd {
        return false;
    }
    let a_s = get_prop(scope, a, "s")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let b_s = get_prop(scope, b, "s")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    a_s < b_s
}

pub(super) fn timer_push(
    scope: &mut v8::PinScope<'_, '_>,
    heap: Local<'_, v8::Array>,
    entry: Local<'_, v8::Object>,
) {
    let mut i = heap.length();
    heap.set_index(scope, i, entry.into());
    while i > 0 {
        let p = (i - 1) >> 1;
        let (Some(hi), Some(hp)) = (
            heap.get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            heap.get_index(scope, p)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ) else {
            break;
        };
        if !timer_less(scope, hi, hp) {
            break;
        }
        heap.set_index(scope, i, hp.into());
        heap.set_index(scope, p, hi.into());
        i = p;
    }
}

pub(super) fn timer_pop<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    heap: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    let top = heap
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let last = call_method(scope, heap.into(), "pop", &[])?;
    let hlen = heap.length();
    if hlen > 0 {
        heap.set_index(scope, 0, last);
        let mut i = 0u32;
        loop {
            let l = 2 * i + 1;
            let r = l + 1;
            let mut m = i;
            if l < hlen {
                if let (Some(hl), Some(hm)) = (
                    heap.get_index(scope, l)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                    heap.get_index(scope, m)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ) {
                    if timer_less(scope, hl, hm) {
                        m = l;
                    }
                }
            }
            if r < hlen {
                if let (Some(hr), Some(hm)) = (
                    heap.get_index(scope, r)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                    heap.get_index(scope, m)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ) {
                    if timer_less(scope, hr, hm) {
                        m = r;
                    }
                }
            }
            if m == i {
                break;
            }
            if let (Some(hi), Some(hm)) = (heap.get_index(scope, i), heap.get_index(scope, m)) {
                heap.set_index(scope, i, hm);
                heap.set_index(scope, m, hi);
            }
            i = m;
        }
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
        let _ = call_method(scope, pr, "then", &[next.into(), next.into()]);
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
    while let Some(top) = heap
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let ed = get_prop(scope, top, "d")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(f64::INFINITY);
        if ed > now {
            break;
        }
        let Some(e) = timer_pop(scope, heap) else {
            break;
        };
        let caught = {
            v8::tc_scope!(let tc, scope);
            if let Some(f) =
                get_prop(tc, e, "f").and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = f.call(tc, global.into(), &[]);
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
                let _ = call_method(tc, pr, "then", &[wcb.into(), rcb.into()]);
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
    let bg = sc_f64(scope, sc, "timerBackground") as i32;
    let aligned = timer_align(bg, orig, level);
    let seq = sc_f64(scope, sc, "timerSeq");
    sc_set_f64(scope, sc, "timerSeq", seq + 1.0);
    let entry = v8::Object::new(scope);
    let dv = v8::Number::new(scope, aligned);
    let ov = v8::Number::new(scope, orig);
    let lv = v8::Integer::new(scope, level);
    let sv = v8::Number::new(scope, seq);
    set_prop(scope, entry, "d", dv.into());
    set_prop(scope, entry, "o", ov.into());
    set_prop(scope, entry, "l", lv.into());
    set_prop(scope, entry, "s", sv.into());
    set_prop(scope, entry, "f", fn_val);
    timer_push(scope, heap, entry);
    timer_arm_next(scope, global, slot_v, st);
}

pub(super) fn mt_qlen(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Array>) -> u32 {
    let qlen = st_vec(scope, st, ST_MT_QUEUE)
        .map(|a| a.length())
        .unwrap_or(0);
    let head = st_obj(scope, st, ST_SCALARS)
        .map(|sc| sc_f64(scope, sc, "mtHead") as u32)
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
    sc_set_f64(scope, sc, "drainGen", gen);
    sc_set_f64(scope, sc, "drainTick", 0.0);

    let noop = st
        .get_index(scope, ST_NOOP)
        .unwrap_or_else(|| v8::undefined(scope).into());
    if let (Some(pr), Some(d0)) = (
        op_sleep(scope, global, 0.0),
        st.get_index(scope, ST_DRAIN_FN0),
    ) {
        let _ = call_method(scope, pr, "then", &[d0, noop]);
    }
    let pcfg = v8::Array::new(scope, 2);
    pcfg.set_index(scope, 0, slot_v);
    let gv = v8::Number::new(scope, gen);
    pcfg.set_index(scope, 1, gv.into());
    if let (Some(pr), Some(pcb)) = (
        op_sleep(scope, global, 1500.0),
        make_native_fn(scope, cb_tb_mt_patrol, "", 0, Some(pcfg.into())),
    ) {
        let _ = call_method(scope, pr, "then", &[pcb.into(), noop]);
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
    let st_cnt = sc_f64(scope, sc, "mtStale") + 1.0;
    sc_set_f64(scope, sc, "mtStale", st_cnt);
    if sc_bool(scope, sc, "mtArmed")
        && (now_ms(scope, global) - sc_f64(scope, sc, "mtLastBeat")) < 250.0
    {
        return;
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
        && gen == sc_f64(scope, sc, "mtGen")
        && (now_ms(scope, global) - sc_f64(scope, sc, "mtLastBeat")) > 1200.0
    {
        mt_arm(scope, global, slot_v, st);
    }
}

// Pre-allocated drain phase callback: data = [slot_v, phase (0|1|2)]
pub(super) unsafe extern "C" fn cb_tb_drain_step(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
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
    let phase = cfg
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(st) = st_arr(scope, slot_v) else {
        return;
    };
    let Some(sc) = st_obj(scope, st, ST_SCALARS) else {
        return;
    };
    let noop = st
        .get_index(scope, ST_NOOP)
        .unwrap_or_else(|| v8::undefined(scope).into());

    if phase == 2 {
        let yt0 = sc_f64(scope, sc, "drainYt0");
        let yms = sc_f64(scope, sc, "mtYieldMs") + (now_ms(scope, global) - yt0);
        sc_set_f64(scope, sc, "mtYieldMs", yms);
    }
    if phase == 1 {
        let qlen = mt_qlen(scope, st);
        let deep = qlen > 64;
        let yt0 = now_ms(scope, global);
        let host_wait = sc_f64(scope, sc, "mtHostWait");
        if host_wait > 0.0 && qlen > 0 {
            sc_set_f64(scope, sc, "drainTick", 0.0);
            sc_set_f64(scope, sc, "drainYt0", yt0);
            if let (Some(pr), Some(d2)) = (
                op_sleep(scope, global, 0.0),
                st.get_index(scope, ST_DRAIN_FN2),
            ) {
                let _ = call_method(scope, pr, "then", &[d2, noop]);
            }
            return;
        }
        let next_tick = (sc_f64(scope, sc, "drainTick") as u32).wrapping_add(1);
        sc_set_f64(scope, sc, "drainTick", next_tick as f64);
        let mask = if deep { 7 } else { 63 };
        if (next_tick & mask) == 0 {
            sc_set_f64(scope, sc, "drainYt0", yt0);
            if let (Some(pr), Some(d2)) = (
                op_sleep(scope, global, 0.0),
                st.get_index(scope, ST_DRAIN_FN2),
            ) {
                let _ = call_method(scope, pr, "then", &[d2, noop]);
            }
            return;
        }
        let yms = sc_f64(scope, sc, "mtYieldMs") + (now_ms(scope, global) - yt0);
        sc_set_f64(scope, sc, "mtYieldMs", yms);
    }

    // Phase 0 (also fallthrough after phase 1 non-yield and phase 2)
    if sc_f64(scope, sc, "drainGen") != sc_f64(scope, sc, "mtGen") {
        return;
    }
    let now = now_ms(scope, global);
    sc_set_f64(scope, sc, "mtLastBeat", now);
    if sc_f64(scope, sc, "mtDepth") > 0.0 {
        let def = sc_f64(scope, sc, "mtDefers") + 1.0;
        sc_set_f64(scope, sc, "mtDefers", def);
        let wait = if def > 8.0 { 4.0 } else { 0.0 };
        if let (Some(pr), Some(d0)) = (
            op_sleep(scope, global, wait),
            st.get_index(scope, ST_DRAIN_FN0),
        ) {
            let _ = call_method(scope, pr, "then", &[d0, noop]);
        }
        return;
    }
    sc_set_f64(scope, sc, "mtDefers", 0.0);
    if mt_qlen(scope, st) == 0 {
        sc_set_bool(scope, sc, "mtArmed", false);
        mt_compact(scope, st);
        return;
    }
    let d_in = sc_f64(scope, sc, "mtDepth") + 1.0;
    sc_set_f64(scope, sc, "mtDepth", d_in);
    let items = sc_f64(scope, sc, "mtItems") + 1.0;
    sc_set_f64(scope, sc, "mtItems", items);
    sc_set_f64(scope, sc, "mtStale", 0.0);

    let head = sc_f64(scope, sc, "mtHead") as u32;
    sc_set_f64(scope, sc, "mtHead", (head + 1) as f64);
    let fn_val = st_vec(scope, st, ST_MT_QUEUE).and_then(|q| q.get_index(scope, head));
    let t0 = now_ms(scope, global);
    let caught = {
        v8::tc_scope!(let tc, scope);
        if let Some(f) = fn_val.and_then(|v| Local::<v8::Function>::try_from(v).ok()) {
            let _ = f.call(tc, global.into(), &[]);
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
        let _ = call_global(scope, global, "__diting_reportUncaughtError", &[err]);
    }
    let d_out = sc_f64(scope, sc, "mtDepth") - 1.0;
    sc_set_f64(scope, sc, "mtDepth", d_out);
    let dt = now_ms(scope, global) - t0;
    let tms = sc_f64(scope, sc, "mtTaskMs") + dt;
    sc_set_f64(scope, sc, "mtTaskMs", tms);
    if dt > sc_f64(scope, sc, "mtTaskMax") {
        sc_set_f64(scope, sc, "mtTaskMax", dt);
    }
    if dt > 500.0 {
        let tag = {
            v8::tc_scope!(let tc, scope);
            let fn_obj = fn_val.and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let explicit = fn_obj
                .and_then(|o| get_prop(tc, o, "_dtag"))
                .filter(|v| v.boolean_value(tc))
                .and_then(|v| v.to_string(tc))
                .map(|s| s.to_rust_string_lossy(tc));
            let res = if let Some(t) = explicit {
                t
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
    let beats = sc_f64(scope, sc, "mtBeats") + 1.0;
    sc_set_f64(scope, sc, "mtBeats", beats);

    if let (Some(pc), Some(d1)) = (
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        st.get_index(scope, ST_DRAIN_FN1),
    ) {
        if let Some(p) = call_method(scope, pc, "resolve", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, p, "then", &[d1]);
        }
    }
}

// Helper/global functions: data = [slot_v, op]
// 0=_fetchStage, 1=_timerArmNext, 2=_scheduleAfter, 3=__diting_set_background,
// 4=__diting_mt_host_wait, 5=_runAsMacrotask, 6=_mtWindow, 7=__diting_mt_recover_termination,
// 8=__diting_mt_stalled, 9=__diting_wheel_stalled, 10=__diting_fetch_stalled,
// 11=__diting_mt_dump, 12=__MT_STATE
