//! Native WebIDL timer APIs (`setTimeout`/`setInterval`/`rAF`), stall predicates, and recover hooks.
//! Replaces `crates/diting_js/js/timer_belt.js` (together with `timer_wheel_d1n.rs`).

use super::timer_wheel::{
    SC_TID, SC_TIMER_NESTING, ST_CLEARED, ST_FETCH_REPORTED, ST_FETCH_RING, ST_HEAP, ST_INTERVALS,
    ST_MT_QUEUE, ST_NOOP, ST_SCALARS, ST_SLOW_RING, mt_arm, mt_qlen, now_ms, run_as_macrotask,
    sc_bool, sc_f64, sc_idx_f64, sc_idx_i32, sc_set_bool, sc_set_f64, sc_set_idx_f64,
    sc_set_idx_i32, schedule_after, st_arr, st_obj, st_vec, timer_align, timer_arm_next, timer_pop,
};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_bool, idx_f64, idx_fn, idx_i32, idx_obj, idx_set,
    idx_str_lossy, priv_call, priv_get_arr, priv_get_obj, priv_set, prop_bool, prop_f64, prop_fn,
    prop_obj, set_prop_bool, set_prop_f64, webidl_cb,
};
use crate::webidl::core::value_families::call_method;
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot};
use v8::Local;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_tb_global_fn, cb_tb_timer_api, cb_tb_str_eval, cb_tb_raf_caf, cb_tb_queue_mt,
    cb_tb_run_mt, cb_tb_live_acc,
);

fn timer_belt_slot_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    crate::webidl::core::v8_util::priv_key_bytes(scope, b"diting:timerBeltSlot")
}

pub(crate) fn lookup_timer_belt<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(
    Local<'s, v8::Value>,
    Local<'s, v8::Array>,
    Local<'s, v8::Object>,
)> {
    let pk = timer_belt_slot_priv_key(scope);
    let slot_v = global.get_private(scope, pk)?;
    if slot_v.is_undefined() {
        return None;
    }
    let st = st_arr(scope, slot_v)?;
    let sc = st_obj(scope, st, ST_SCALARS)?;
    Some((slot_v, st, sc))
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct TimerBeltSnapshot {
    pub depth: f64,
    pub armed: bool,
    pub qlen: u32,
    pub heap_len: u32,
    pub intervals: u32,
    pub armed_in: Option<f64>,
}

fn set_timer_background_in(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot_v: Local<'_, v8::Value>,
    st: Local<'_, v8::Array>,
    sc: Local<'_, v8::Object>,
    level: i32,
) {
    let prev = sc_f64(scope, sc, "timerBackground") as i32;
    if level == prev {
        return;
    }
    sc_set_f64(scope, sc, "timerBackground", level as f64);
    if let Some(heap) = st_vec(scope, st, ST_HEAP) {
        let hlen = heap.length();
        if hlen > 0 {
            let mut entries = Vec::with_capacity(hlen as usize);
            for i in 0..hlen {
                if let Some(e) = idx_obj(scope, heap, i) {
                    if let Some(ov) = e.get_index(scope, 0).filter(|v| !v.is_undefined()) {
                        let o = ov.number_value(scope).unwrap_or(0.0);
                        let l = idx_i32(scope, e, 1).unwrap_or(0);
                        let aligned = timer_align(level, o, l);
                        set_prop_f64(scope, e, "d", aligned);
                    }
                    let d = prop_f64(scope, e, "d").unwrap_or(0.0);
                    let s = idx_f64(scope, e, 2).unwrap_or(0.0);
                    entries.push((d, s, e));
                }
            }
            entries.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1)));
            for (i, (_, _, e)) in entries.into_iter().enumerate() {
                heap.set_index(scope, i as u32, e.into());
            }
            sc_set_f64(scope, sc, "timerArmed", f64::INFINITY);
            timer_arm_next(scope, global, slot_v, st);
        }
    }
    if level < prev {
        crate::webidl::core::runtime_shims::reschedule_raf_on_background_lift(scope, global);
    }
}

fn set_mt_host_wait_in(scope: &mut v8::PinScope<'_, '_>, sc: Local<'_, v8::Object>, on: bool) {
    let cur = sc_f64(scope, sc, "mtHostWait");
    let next = if on { cur + 1.0 } else { (cur - 1.0).max(0.0) };
    sc_set_f64(scope, sc, "mtHostWait", next);
}

fn recover_mt_termination_in(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot_v: Local<'_, v8::Value>,
    st: Local<'_, v8::Array>,
    sc: Local<'_, v8::Object>,
) {
    if !super::timer_wheel::mt_depth_set(scope, 0.0) {
        sc_set_f64(scope, sc, "mtDepth", 0.0);
    }
    let _ = call_global(scope, global, "__probeInflightFetches", &[]);
    {
        v8::tc_scope!(let tc, scope);
        let _ = call_global(tc, global, "_animHealAfterBehead", &[]);
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    if mt_qlen(scope, st) > 0 {
        mt_arm(scope, global, slot_v, st);
    }
    sc_set_bool(scope, sc, "timerPatrol", false);
    if let Some(heap) = st_vec(scope, st, ST_HEAP)
        && heap.length() > 0
    {
        sc_set_f64(scope, sc, "timerArmed", f64::INFINITY);
        let now = now_ms(scope, global);
        while let Some(top) = idx_obj(scope, heap, 0) {
            if scope.is_execution_terminating() {
                return;
            }
            let ed = prop_f64(scope, top, "d").unwrap_or(f64::INFINITY);
            if ed > now {
                break;
            }
            let Some(e) = timer_pop(scope, heap) else {
                break;
            };
            let rd = sc_f64(scope, sc, "wheelRecoverDelivers") + 1.0;
            sc_set_f64(scope, sc, "wheelRecoverDelivers", rd);
            let (caught, can_cont) = {
                v8::tc_scope!(let tc, scope);
                if let Some(fv) = e.get_index(tc, 3) {
                    if let Some(f) = as_fn(fv) {
                        let _ = f.call(tc, global.into(), &[]);
                    } else if let Some(fcfg) = as_arr(fv) {
                        fire_tb_timer(tc, global, fcfg);
                    }
                }
                let cc = tc.can_continue();
                let terminating = tc.has_terminated() || tc.is_execution_terminating() || !cc;
                let ex = if terminating {
                    if tc.has_caught() {
                        let _ = tc.rethrow();
                    }
                    None
                } else if tc.has_caught() {
                    let ex = tc.exception();
                    diting_runtime::tc_reset_safe!(tc);
                    ex
                } else {
                    None
                };
                (ex, !terminating)
            };
            if !can_cont || scope.is_execution_terminating() {
                return;
            }
            if let Some(err) = caught {
                let t = sc_f64(scope, sc, "wheelThrows") + 1.0;
                sc_set_f64(scope, sc, "wheelThrows", t);
                let _ = crate::webidl::core::v8_util::priv_call(
                    scope,
                    global,
                    b"diting#g:reportUncaughtError",
                    &[err],
                );
            }
        }
        timer_arm_next(scope, global, slot_v, st);
    }
}

fn is_mt_stalled_in(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    sc: Local<'_, v8::Object>,
) -> bool {
    sc_bool(scope, sc, "mtArmed")
        && mt_qlen(scope, st) > 0
        && (now_ms(scope, global) - sc_f64(scope, sc, "mtLastBeat")) > 600.0
}

fn is_wheel_stalled_in(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    sc: Local<'_, v8::Object>,
) -> bool {
    let now = now_ms(scope, global);
    let top_d = st_vec(scope, st, ST_HEAP)
        .and_then(|h| h.get_index(scope, 0))
        .and_then(as_obj)
        .and_then(|e| get_prop(scope, e, "d"))
        .and_then(|v| v.number_value(scope));
    if top_d.map(|d| d > now - 600.0).unwrap_or(true) {
        sc_set_f64(scope, sc, "wheelSeenProgress", -1.0);
        return false;
    }
    let progress = sc_f64(scope, sc, "wheelWakes") + sc_f64(scope, sc, "wheelRecoverDelivers");
    if progress != sc_f64(scope, sc, "wheelSeenProgress") {
        sc_set_f64(scope, sc, "wheelSeenProgress", progress);
        sc_set_f64(scope, sc, "wheelSeenAt", now);
        return false;
    }
    (now - sc_f64(scope, sc, "wheelSeenAt")) > 1500.0
}

fn is_fetch_stalled_in(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
) -> bool {
    let now = (now_ms(scope, global) as i64) % 100000;
    let mut seen = std::collections::HashSet::new();
    let mut stalled = false;
    if let (Some(ring), Some(rep)) = (
        st_vec(scope, st, ST_FETCH_RING),
        st_obj(scope, st, ST_FETCH_REPORTED),
    ) {
        for i in (0..ring.length()).rev() {
            let Some(row) = idx_obj(scope, ring, i) else {
                continue;
            };
            let tag = idx_str_lossy(scope, row, 0).unwrap_or_default();
            let Some(fk_v) = row.get_index(scope, 1) else {
                continue;
            };
            let fk_s = fk_v.to_rust_string_lossy(scope);
            let t = row
                .get_index(scope, 2)
                .and_then(|v| v.integer_value(scope))
                .unwrap_or(0);
            if !seen.insert(fk_s) {
                continue;
            }
            let age = if t <= now { now - t } else { now + 100000 - t };
            if matches!(tag.as_str(), "opok" | "operr" | "takeok") && age > 8000 {
                let already = call_method(scope, rep, "has", &[fk_v])
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false);
                if !already {
                    let _ = call_method(scope, rep, "add", &[fk_v]);
                    stalled = true;
                }
            }
        }
    }
    stalled
}

fn mt_dump_in<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Value>> {
    let o = v8::Object::new(scope);
    let mt_v =
        call_global(scope, global, "__MT_STATE", &[]).unwrap_or_else(|| v8::null(scope).into());
    let infl = prop_obj(scope, global, "__inflightFetches")
        .and_then(|s| get_prop(scope, s, "size"))
        .unwrap_or_else(|| v8::null(scope).into());
    let tail = st_vec(scope, st, ST_FETCH_RING)
        .and_then(|r| {
            let n16 = v8::Integer::new(scope, -16);
            call_method(scope, r.into(), "slice", &[n16.into()])
        })
        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
    set_prop(scope, o, "mt", mt_v);
    set_prop(scope, o, "inflight", infl);
    set_prop(scope, o, "fetchTail", tail);
    let json = prop_obj(scope, global, "JSON")?;
    call_method(scope, json, "stringify", &[o.into()])
}

pub(crate) fn set_mt_host_wait_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    on: bool,
) {
    if let Some((_, _, sc)) = lookup_timer_belt(scope, global) {
        set_mt_host_wait_in(scope, sc, on);
    }
}

pub(crate) fn timer_background_level(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> i32 {
    let Some((_, _, sc)) = lookup_timer_belt(scope, global) else {
        return 0;
    };
    sc_f64(scope, sc, "timerBackground") as i32
}

pub(crate) fn set_timer_background_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    level: u8,
) {
    if let Some((slot_v, st, sc)) = lookup_timer_belt(scope, global) {
        set_timer_background_in(scope, global, slot_v, st, sc, i32::from(level));
    }
}

pub(crate) fn recover_mt_termination_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    crate::webidl::streams::message_port::recover_stalled_ports_native(scope, global);
    if let Some((slot_v, st, sc)) = lookup_timer_belt(scope, global) {
        recover_mt_termination_in(scope, global, slot_v, st, sc);
    }
}

pub(crate) fn is_event_loop_stalled_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    let Some((_, st, sc)) = lookup_timer_belt(scope, global) else {
        return false;
    };
    is_mt_stalled_in(scope, global, st, sc)
        || is_wheel_stalled_in(scope, global, st, sc)
        || is_fetch_stalled_in(scope, global, st)
}

pub(crate) fn mt_dump_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> Option<String> {
    let (_, st, _) = lookup_timer_belt(scope, global)?;
    let v = mt_dump_in(scope, global, st)?;
    v.is_string().then(|| v.to_rust_string_lossy(scope))
}

pub(crate) fn macrotask_backlog_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> u64 {
    let Some((_, st, _)) = lookup_timer_belt(scope, global) else {
        return 0;
    };
    u64::from(mt_qlen(scope, st))
}

pub(crate) fn timer_belt_snapshot(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> Option<TimerBeltSnapshot> {
    let (_, st, sc) = lookup_timer_belt(scope, global)?;
    let now = now_ms(scope, global);
    let depth =
        super::timer_wheel::mt_depth_get(scope).unwrap_or_else(|| sc_f64(scope, sc, "mtDepth"));
    let armed = sc_bool(scope, sc, "mtArmed");
    let qlen = mt_qlen(scope, st);
    let heap_len = st_vec(scope, st, ST_HEAP).map(|h| h.length()).unwrap_or(0);
    let intervals = idx_set(scope, st, ST_INTERVALS)
        .map(|s| s.size() as u32)
        .unwrap_or(0);
    let armed_d = sc_f64(scope, sc, "timerArmed");
    let armed_in = if armed_d == f64::INFINITY {
        None
    } else {
        Some(armed_d - now)
    };
    Some(TimerBeltSnapshot {
        depth,
        armed,
        qlen,
        heap_len,
        intervals,
        armed_in,
    })
}

webidl_cb!(fn cb_tb_global_fn(scope, global, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let slot_v = cfg.get_index(scope, 0)?;
    let op = idx_i32(scope, cfg, 1).unwrap_or(-1);
    let st = st_arr(scope, slot_v)?;
    let sc = st_obj(scope, st, ST_SCALARS)?;

    match op {
        0 => {
            if let Some(ring) = st_vec(scope, st, ST_FETCH_RING) {
                let row = v8::Array::new(scope, 3);
                let ts = (now_ms(scope, global) as i64) % 100000;
                let tv = v8::Number::new(scope, ts as f64);
                row.set_index(scope, 0, args.get(0));
                row.set_index(scope, 1, args.get(1));
                row.set_index(scope, 2, tv.into());
                let idx = ring.length();
                ring.set_index(scope, idx, row.into());
                if ring.length() > 64 {
                    let _ = call_method(scope, ring.into(), "shift", &[]);
                }
            }
        }
        1 => timer_arm_next(scope, global, slot_v, st),
        2 => {
            let delay = args.get(0).number_value(scope).unwrap_or(0.0);
            let level = args.get(1).int32_value(scope).unwrap_or(0);
            schedule_after(scope, global, slot_v, st, delay, level, args.get(2));
        }
        3 => {
            let level = args.get(0).int32_value(scope).unwrap_or(0);
            set_timer_background_in(scope, global, slot_v, st, sc, level);
        }
        4 => {
            let on = args.get(0).boolean_value(scope);
            set_mt_host_wait_in(scope, sc, on);
        }
        5 => run_as_macrotask(scope, global, slot_v, st, args.get(0)),
        6 => {
            if !super::timer_wheel::mt_depth_add(scope, 1.0) {
                let d = sc_f64(scope, sc, "mtDepth") + 1.0;
                sc_set_f64(scope, sc, "mtDepth", d);
            }
            let call_res = if let Some(body) = as_fn(args.get(0)) {
                v8::tc_scope!(let tc, scope);
                match body.call(tc, global.into(), &[]) {
                    Some(v) => Ok(Some(v)),
                    None => {
                        if tc.has_terminated() || tc.is_execution_terminating() {
                            Err(None)
                        } else {
                            let ex = tc.exception();
                            tc.reset();
                            Err(ex)
                        }
                    }
                }
            } else {
                Ok(None)
            };
            if let Some(cur) = super::timer_wheel::mt_depth_get(scope) {
                super::timer_wheel::mt_depth_set(scope, (cur - 1.0).max(0.0));
            } else {
                let d2 = (sc_f64(scope, sc, "mtDepth") - 1.0).max(0.0);
                sc_set_f64(scope, sc, "mtDepth", d2);
            }
            match call_res {
                Ok(Some(v)) => rv.set(v),
                Ok(None) => {}
                Err(Some(ex)) => {
                    scope.throw_exception(ex);
                }
                Err(None) => {}
            }
        }
        7 => {
            recover_mt_termination_in(scope, global, slot_v, st, sc);
        }
        8 => {
            let stalled = is_mt_stalled_in(scope, global, st, sc);
            rv.set_bool(stalled);
        }
        9 => {
            let stalled = is_wheel_stalled_in(scope, global, st, sc);
            rv.set_bool(stalled);
        }
        10 => {
            let stalled = is_fetch_stalled_in(scope, global, st);
            rv.set_bool(stalled);
        }
        11 => {
            rv_opt(&mut rv, mt_dump_in(scope, global, st));
        }
        12 => {
            let now = now_ms(scope, global);
            let o = v8::Object::new(scope);
            let qlen = mt_qlen(scope, st);
            let slow = st_vec(scope, st, ST_SLOW_RING)
                .and_then(|r| {
                    let n6 = v8::Integer::new(scope, -6);
                    call_method(scope, r.into(), "slice", &[n6.into()])
                })
                .unwrap_or_else(|| v8::Array::new(scope, 0).into());
            let n_depth = super::timer_wheel::mt_depth_get(scope)
                .unwrap_or_else(|| sc_f64(scope, sc, "mtDepth"));
            let b_armed = sc_bool(scope, sc, "mtArmed");
            let n_lag = now - sc_f64(scope, sc, "mtLastBeat");
            let v_depth = v8::Number::new(scope, n_depth);
            let v_armed = v8::Boolean::new(scope, b_armed);
            let v_qlen = v8::Integer::new_from_unsigned(scope, qlen);
            let v_lag = v8::Number::new(scope, n_lag);
            set_prop(scope, o, "depth", v_depth.into());
            set_prop(scope, o, "armed", v_armed.into());
            set_prop(scope, o, "qlen", v_qlen.into());
            for (dst, src) in [
                ("defers", "mtDefers"),
                ("beats", "mtBeats"),
                ("items", "mtItems"),
                ("rearms", "mtRearms"),
                ("taskMs", "mtTaskMs"),
                ("taskMax", "mtTaskMax"),
                ("yieldMs", "mtYieldMs"),
                ("gen", "mtGen"),
                ("stale", "mtStale"),
            ] {
                let n = sc_f64(scope, sc, src);
                let v = v8::Number::new(scope, n);
                set_prop(scope, o, dst, v.into());
            }
            set_prop(scope, o, "slow", slow);
            set_prop(scope, o, "lag", v_lag.into());

            let w = v8::Object::new(scope);
            let hlen = st_vec(scope, st, ST_HEAP).map(|h| h.length()).unwrap_or(0);
            let iv_len = idx_set(scope, st, ST_INTERVALS)
                .map(|s| s.size() as u32)
                .unwrap_or(0);
            let armed_d = sc_f64(scope, sc, "timerArmed");
            let armed_in: Local<v8::Value> = if armed_d == f64::INFINITY {
                v8::null(scope).into()
            } else {
                v8::Number::new(scope, armed_d - now).into()
            };
            let b_pat = sc_bool(scope, sc, "timerPatrol");
            let wh_len = v8::Integer::new_from_unsigned(scope, hlen);
            let wh_ivs = v8::Integer::new_from_unsigned(scope, iv_len);
            let wh_pat = v8::Boolean::new(scope, b_pat);
            set_prop(scope, w, "heap", wh_len.into());
            set_prop(scope, w, "intervals", wh_ivs.into());
            set_prop(scope, w, "armedIn", armed_in);
            set_prop(scope, w, "patrol", wh_pat.into());
            for (dst, src) in [
                ("wakes", "wheelWakes"),
                ("staleWakes", "wheelStale"),
                ("throws", "wheelThrows"),
                ("patrols", "wheelPatrols"),
                ("recovers", "wheelRecoverDelivers"),
            ] {
                let n = sc_f64(scope, sc, src);
                let v = v8::Number::new(scope, n);
                set_prop(scope, w, dst, v.into());
            }
            set_prop(scope, o, "wheel", w.into());
            rv.set(o.into());
        }
        _ => {}
    }
});

webidl_cb!(fn cb_tb_str_eval(scope, _global, args) {
    let (src, host_opts_opt) = if let Some(pair) = as_arr(args.data()) {
        let Some(sv) = pair.get_index(scope, 0).and_then(|v| v.to_string(scope)) else {
            return;
        };
        let get_s = |scope: &mut v8::PinScope<'_, '_>, idx: u32| -> String {
            pair.get_index(scope, idx)
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default()
        };
        let base_url = get_s(scope, 1);
        let nonce = get_s(scope, 2);
        let credentials = get_s(scope, 3);
        let referrer_policy = get_s(scope, 4);
        let opaque_base = pair
            .get_index(scope, 5)
            .is_some_and(|v| v.boolean_value(scope));
        let opts = if !base_url.is_empty()
            || !nonce.is_empty()
            || !credentials.is_empty()
            || !referrer_policy.is_empty()
            || opaque_base
        {
            Some(diting_runtime::modules::ScriptHostOptions {
                base_url,
                nonce,
                credentials,
                referrer_policy,
                opaque_base,
            })
        } else {
            None
        };
        (sv, opts)
    } else {
        let Some(sv) = args.data().to_string(scope) else {
            return;
        };
        (sv, None)
    };
    // Compile-only internal gate: `setTimeout`/`setInterval` already enforced
    // CSP/Trusted Types when the timer was scheduled; executing `script.run`
    // outside `with_internal_codegen_allowed` ensures nested `eval()` /
    // `new Function()` / `WebAssembly.compile()` remain fully gated.
    let compiled = diting_runtime::vm::with_internal_codegen_allowed(scope, |s| {
        if let Some(ref opts) = host_opts_opt {
            let name_s = v8_str(s, &opts.base_url);
            let opts_v8 = diting_runtime::modules::host_options::to_v8(opts, s);
            let origin = v8::ScriptOrigin::new(
                s,
                name_s.into(),
                0,
                0,
                false,
                -1,
                None,
                false,
                false,
                false,
                Some(opts_v8),
            );
            v8::Script::compile(s, src, Some(&origin))
        } else {
            v8::Script::compile(s, src, None)
        }
    });
    if let Some(script) = compiled {
        if let Some(ref opts) = host_opts_opt {
            crate::document::register_script_id_options(scope, script.script_id(), opts.clone());
            crate::document::push_script_ctx(scope, &opts.base_url, &opts.nonce);
            let saved_cped = diting_runtime::modules::host_options::enter_cped(opts, scope);
            let _ = script.run(scope);
            if let Some(prev) = saved_cped {
                scope.set_continuation_preserved_embedder_data(prev);
            }
            crate::document::pop_script_ctx(scope);
        } else {
            let _ = script.run(scope);
        }
    }
});

#[inline]
fn invoke_timer_handler(
    scope: &mut v8::PinScope<'_, '_>,
    recv: Local<'_, v8::Object>,
    handler: Local<'_, v8::Function>,
    extra_opt: Option<Local<'_, v8::Array>>,
) {
    if let Some(ea) = extra_opt {
        let len = ea.length() as usize;
        if len <= 8 {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            let mut stack = [undef; 8];
            for (i, slot) in stack.iter_mut().take(len).enumerate() {
                if let Some(v) = ea.get_index(scope, i as u32) {
                    *slot = v;
                }
            }
            let _ = handler.call(scope, recv.into(), &stack[..len]);
        } else {
            let mut call_args = Vec::with_capacity(len);
            for i in 0..len {
                if let Some(v) = ea.get_index(scope, i as u32) {
                    call_args.push(v);
                }
            }
            let _ = handler.call(scope, recv.into(), &call_args);
        }
    } else {
        let _ = handler.call(scope, recv.into(), &[]);
    }
}

// Payload tuple: [st, is_interval, id, level_or_fires, handler, extra_args_or_undef, slot_v, init_url, (opt) iframe_win]
pub(crate) fn run_tb_payload(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    sc: Local<'_, v8::Object>,
    cfg: Local<'_, v8::Array>,
) {
    let is_iv = idx_bool(scope, cfg, 1);
    let Some(id_v) = cfg.get_index(scope, 2) else {
        return;
    };
    let level = idx_i32(scope, cfg, 3).unwrap_or(1);
    let Some(handler) = idx_fn(scope, cfg, 4) else {
        return;
    };
    if is_iv {
        let active = idx_set(scope, st, ST_INTERVALS)
            .and_then(|s| s.has(scope, id_v))
            .unwrap_or(false);
        if !active {
            return;
        }
    } else if let Some(cl) = idx_set(scope, st, ST_CLEARED)
        && cl.size() > 0
        && cl.delete(scope, id_v).unwrap_or(false)
    {
        return;
    }
    let iframe_win_opt = (cfg.length() >= 9)
        .then(|| idx_obj(scope, cfg, 8))
        .flatten();
    if let Some(target_win) = iframe_win_opt
        && !crate::webidl::iframe::iframe_proxy::is_iframe_win_live(scope, target_win)
    {
        return;
    }
    let extra_opt = cfg
        .get_index(scope, 5)
        .filter(|v| !v.is_undefined())
        .and_then(as_arr);
    let _init_guard = cfg
        .get_index(scope, 7)
        .map(|v| super::initiator_url::TaskInitiatorGuard::enter_v8(scope, v));
    let prev = sc_idx_i32(scope, sc, SC_TIMER_NESTING);
    sc_set_idx_i32(scope, sc, SC_TIMER_NESTING, level);
    if let Some(target_win) = iframe_win_opt {
        let is_xo = crate::webidl::iframe::iframe_context::is_win_xo_or_sb(scope, target_win);
        let saved = crate::webidl::iframe::iframe_nav::swap_incumbent_window(
            scope,
            global,
            target_win.into(),
        );
        let recv =
            crate::webidl::iframe::iframe_context::existing_child_global_for_win(scope, target_win)
                .unwrap_or(target_win);
        let (caught, term) = {
            v8::tc_scope!(let tc, scope);
            let _xo_guard = crate::realm_state::enter_xo_child_guard(tc, is_xo);
            invoke_timer_handler(tc, recv, handler, extra_opt);
            let t = tc.has_terminated() || tc.is_execution_terminating();
            let ex = if t {
                if tc.has_caught() {
                    let _ = tc.rethrow();
                }
                None
            } else if tc.has_caught() {
                let e = tc.exception();
                diting_runtime::tc_reset_safe!(tc);
                e
            } else {
                None
            };
            (ex, t)
        };
        sc_set_idx_i32(scope, sc, SC_TIMER_NESTING, prev);
        if !term {
            crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, saved);
            if let Some(ex) = caught {
                scope.throw_exception(ex);
            }
        }
    } else {
        invoke_timer_handler(scope, global, handler, extra_opt);
        sc_set_idx_i32(scope, sc, SC_TIMER_NESTING, prev);
    }
}

// Timer wheel fire tuple:
// timeout:  [st, false, id, level, handler, extra_args, slot_v, initiator_url, (opt) iframe_win]
// interval: [st, true, id, base_delay, handler, extra_args, fires_box_arr, slot_v, initiator_url, (opt) iframe_win]
pub(crate) fn fire_tb_timer(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cfg: Local<'_, v8::Array>,
) {
    let Some(st) = idx_arr(scope, cfg, 0) else {
        return;
    };
    let is_iv = idx_bool(scope, cfg, 1);
    let Some(id_v) = cfg.get_index(scope, 2) else {
        return;
    };
    let Some(handler) = cfg.get_index(scope, 4) else {
        return;
    };
    let extra = cfg
        .get_index(scope, 5)
        .unwrap_or_else(|| v8::undefined(scope).into());

    if !is_iv {
        let Some(slot_v) = cfg.get_index(scope, 6) else {
            return;
        };
        run_as_macrotask(scope, global, slot_v, st, cfg.into());
    } else {
        let Some(slot_v) = cfg.get_index(scope, 7) else {
            return;
        };
        let active = idx_set(scope, st, ST_INTERVALS)
            .and_then(|s| s.has(scope, id_v))
            .unwrap_or(false);
        if !active {
            return;
        }
        let direct_iframe_win = (cfg.length() >= 10)
            .then(|| idx_obj(scope, cfg, 9))
            .flatten();
        let timer_iframe_win = direct_iframe_win.or_else(|| {
            as_obj(handler).and_then(|ho| {
                priv_get_obj(
                    scope,
                    ho,
                    crate::webidl::iframe::iframe_win::PRIV_TIMER_OWNER_WIN,
                )
                .or_else(|| {
                    priv_get_obj(
                        scope,
                        ho,
                        crate::webidl::iframe::iframe_win::PRIV_TIMER_REALM_WIN,
                    )
                })
            })
        });
        if let Some(rw) = timer_iframe_win
            && !crate::webidl::iframe::iframe_proxy::is_iframe_win_live(scope, rw)
        {
            if let Some(s) = idx_set(scope, st, ST_INTERVALS) {
                let _ = s.delete(scope, id_v);
            }
            return;
        }
        let Some(fbox) = idx_arr(scope, cfg, 6) else {
            return;
        };
        let fires = idx_i32(scope, fbox, 0).unwrap_or(0) + 1;
        let fv = v8::Integer::new(scope, fires);
        fbox.set_index(scope, 0, fv.into());

        let pcfg = v8::Array::new(scope, if direct_iframe_win.is_some() { 9 } else { 8 });
        let tr = v8::Boolean::new(scope, true);
        pcfg.set_index(scope, 0, st.into());
        pcfg.set_index(scope, 1, tr.into());
        pcfg.set_index(scope, 2, id_v);
        pcfg.set_index(scope, 3, fv.into());
        pcfg.set_index(scope, 4, handler);
        pcfg.set_index(scope, 5, extra);
        pcfg.set_index(scope, 6, slot_v);
        let iu = cfg
            .get_index(scope, 8)
            .unwrap_or_else(|| v8::undefined(scope).into());
        pcfg.set_index(scope, 7, iu);
        if let Some(iw) = direct_iframe_win {
            pcfg.set_index(scope, 8, iw.into());
        }
        run_as_macrotask(scope, global, slot_v, st, pcfg.into());
        if let Some(rw) = timer_iframe_win
            && !crate::webidl::iframe::iframe_proxy::is_iframe_win_live(scope, rw)
        {
            if let Some(s) = idx_set(scope, st, ST_INTERVALS) {
                let _ = s.delete(scope, id_v);
            }
            return;
        }
        let still = idx_set(scope, st, ST_INTERVALS)
            .and_then(|s| s.has(scope, id_v))
            .unwrap_or(false);
        if !still {
            return;
        }
        let base = idx_f64(scope, cfg, 3).unwrap_or(0.0);
        schedule_after(scope, global, slot_v, st, base, fires + 1, cfg.into());
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn schedule_timer_in_belt<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot_v: Local<'_, v8::Value>,
    st: Local<'_, v8::Array>,
    sc: Local<'_, v8::Object>,
    handler: Local<'_, v8::Function>,
    delay: f64,
    is_interval: bool,
    extra_v: Local<'_, v8::Value>,
    init_url_v: Local<'_, v8::Value>,
    iframe_win: Option<Local<'_, v8::Object>>,
) -> Local<'s, v8::Number> {
    let id = sc_idx_f64(scope, sc, SC_TID) + 1.0;
    sc_set_idx_f64(scope, sc, SC_TID, id);
    let id_v = v8::Number::new(scope, id);
    if !is_interval {
        let level = sc_idx_i32(scope, sc, SC_TIMER_NESTING) + 1;
        let fcfg = v8::Array::new(scope, if iframe_win.is_some() { 9 } else { 8 });
        let fl = v8::Boolean::new(scope, false);
        let lv = v8::Integer::new(scope, level);
        fcfg.set_index(scope, 0, st.into());
        fcfg.set_index(scope, 1, fl.into());
        fcfg.set_index(scope, 2, id_v.into());
        fcfg.set_index(scope, 3, lv.into());
        fcfg.set_index(scope, 4, handler.into());
        fcfg.set_index(scope, 5, extra_v);
        fcfg.set_index(scope, 6, slot_v);
        fcfg.set_index(scope, 7, init_url_v);
        if let Some(iw) = iframe_win {
            fcfg.set_index(scope, 8, iw.into());
        }
        schedule_after(scope, global, slot_v, st, delay, level, fcfg.into());
    } else {
        if let Some(ivs) = idx_set(scope, st, ST_INTERVALS) {
            let _ = ivs.add(scope, id_v.into());
        }
        let fbox = v8::Array::new(scope, 1);
        let z = v8::Integer::new(scope, 0);
        fbox.set_index(scope, 0, z.into());
        let fcfg = v8::Array::new(scope, if iframe_win.is_some() { 10 } else { 9 });
        let tr = v8::Boolean::new(scope, true);
        let bv = v8::Number::new(scope, delay);
        fcfg.set_index(scope, 0, st.into());
        fcfg.set_index(scope, 1, tr.into());
        fcfg.set_index(scope, 2, id_v.into());
        fcfg.set_index(scope, 3, bv.into());
        fcfg.set_index(scope, 4, handler.into());
        fcfg.set_index(scope, 5, extra_v);
        fcfg.set_index(scope, 6, fbox.into());
        fcfg.set_index(scope, 7, slot_v);
        fcfg.set_index(scope, 8, init_url_v);
        if let Some(iw) = iframe_win {
            fcfg.set_index(scope, 9, iw.into());
        }
        schedule_after(scope, global, slot_v, st, delay, 1, fcfg.into());
    }
    id_v
}

/// Direct Rust fast path for scheduling an iframe `setTimeout`/`setInterval`
/// with a `v8::Function` callback (zero `wrap_iframe_timer_cb`, zero
/// `cb_post_msg_microtask` closure allocation, zero `SetPrivate`, zero
/// `call_global("setTimeout")` bounce).
#[allow(clippy::too_many_arguments)]
pub(crate) fn schedule_iframe_fn_timer_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    top_global: Local<'_, v8::Object>,
    handler: Local<'_, v8::Function>,
    delay: f64,
    is_interval: bool,
    extra_args: &[Local<'_, v8::Value>],
    init_url_v: Local<'_, v8::Value>,
    iframe_win: Option<Local<'_, v8::Object>>,
) -> Option<Local<'s, v8::Number>> {
    let (slot_v, st, sc) = lookup_timer_belt(scope, top_global)?;
    let extra_v: Local<v8::Value> = if extra_args.is_empty() {
        v8::undefined(scope).into()
    } else {
        v8::Array::new_with_elements(scope, extra_args).into()
    };
    Some(schedule_timer_in_belt(
        scope,
        top_global,
        slot_v,
        st,
        sc,
        handler,
        delay,
        is_interval,
        extra_v,
        init_url_v,
        iframe_win,
    ))
}

#[inline]
pub(crate) fn clear_timer_in_belt(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot_v: Local<'_, v8::Value>,
    st: Local<'_, v8::Array>,
    sc: Local<'_, v8::Object>,
    id_i32: i32,
) {
    if id_i32 <= 0 {
        return;
    }
    let id_f = f64::from(id_i32);
    let id_v = v8::Number::new(scope, id_f);
    let was_iv = idx_set(scope, st, ST_INTERVALS)
        .and_then(|ivs| ivs.delete(scope, id_v.into()))
        .unwrap_or(false);
    if !was_iv
        && id_f <= sc_idx_f64(scope, sc, SC_TID)
        && let Some(cl) = idx_set(scope, st, ST_CLEARED)
    {
        let _ = cl.add(scope, id_v.into());
    }
    if let Some(heap) = st_vec(scope, st, ST_HEAP) {
        let len_before = heap.length();
        super::timer_wheel::prune_cleared_timer_heap_top(scope, st, heap);
        if heap.length() != len_before {
            sc_set_f64(scope, sc, "timerArmed", f64::INFINITY);
            timer_arm_next(scope, global, slot_v, st);
        }
    }
}

pub(crate) fn clear_timer_by_id(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    id_i32: i32,
) {
    if id_i32 <= 0 {
        return;
    }
    if let Some((slot_v, st, sc)) = lookup_timer_belt(scope, top_global) {
        clear_timer_in_belt(scope, top_global, slot_v, st, sc, id_i32);
    }
}

// Public timer APIs: packed Smi `(slot_idx << 3) | op`
// (0=setTimeout, 1=clearTimeout, 2=setInterval, 3=clearInterval)
webidl_cb!(fn cb_tb_timer_api(scope, global, args, mut rv) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    if packed < 0 {
        return None;
    }
    let op = packed & 7;
    if (op == 0 || op == 2)
        && !crate::webidl::finalize::finalize_ladders::check_min_args(
            scope,
            args.length(),
            1,
            "Window",
            if op == 0 { "setTimeout" } else { "setInterval" },
        )
    {
        return None;
    }
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, packed >> 3).into();
    let st = st_arr(scope, slot_v)?;
    let sc = st_obj(scope, st, ST_SCALARS)?;

    match op {
        0 | 2 => {
            let fn_arg = args.get(0);
            let handler: Option<Local<v8::Function>> = if let Some(f) = as_fn(fn_arg) {
                Some(f)
            } else {
                let is_window = get_prop(scope, global, "document").is_some_and(|v| v.is_object());
                let sink = match (is_window, op == 0) {
                    (true, true) => "Window setTimeout",
                    (true, false) => "Window setInterval",
                    (false, true) => "WorkerGlobalScope setTimeout",
                    (false, false) => "WorkerGlobalScope setInterval",
                };
                let this_win = crate::webidl::iframe::iframe_context::unwrap_iframe_win(
                    scope,
                    args.this(),
                );
                let is_iframe_this = !this_win.strict_equals(global.into())
                    && crate::webidl::iframe::iframe_nav::frame_el_of_win(scope, this_win)
                        .is_some();
                if is_iframe_this {
                    let Some(checked) =
                        crate::webidl::security::csp_report::check_iframe_timer_csp(
                            scope, global, this_win, fn_arg, sink,
                        )
                    else {
                        rv.set_int32(0);
                        return None;
                    };
                    crate::webidl::iframe::iframe_win::wrap_iframe_timer_cb(
                        scope, this_win, checked, true,
                    )
                    .and_then(as_fn)
                } else {
                    let (s, was_trusted) =
                        crate::webidl::security::trusted_types::get_trusted_type_compliant_string(
                            scope, global, 1, fn_arg, sink,
                        )?;
                    let code_s = s.to_rust_string_lossy(scope);
                    if !crate::webidl::security::csp_report::check_eval_csp(
                        scope,
                        global,
                        false,
                        was_trusted,
                        &code_s,
                    ) {
                        rv.set_int32(0);
                        return None;
                    }
                    let captured = crate::document::capture_active_script_options(scope);
                    let doc_base_fallback = prop_obj(scope, global, "document")
                        .and_then(|d| get_prop(scope, d, "baseURI"))
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let opts = captured.unwrap_or_else(|| diting_runtime::modules::ScriptHostOptions {
                        base_url: doc_base_fallback,
                        credentials: "same-origin".to_string(),
                        ..Default::default()
                    });
                    let pair = v8::Array::new(scope, 6);
                    pair.set_index(scope, 0, s.into());
                    let bu_v = v8_str(scope, &opts.base_url);
                    let nc_v = v8_str(scope, &opts.nonce);
                    let cr_v = v8_str(scope, &opts.credentials);
                    let rp_v = v8_str(scope, &opts.referrer_policy);
                    let op_v = v8::Boolean::new(scope, opts.opaque_base);
                    pair.set_index(scope, 1, bu_v.into());
                    pair.set_index(scope, 2, nc_v.into());
                    pair.set_index(scope, 3, cr_v.into());
                    pair.set_index(scope, 4, rp_v.into());
                    pair.set_index(scope, 5, op_v.into());
                    make_native_fn(scope, cb_tb_str_eval, "", 0, Some(pair.into())).inspect(|f| {
                        set_prop_bool(scope, (*f).into(), "_isTimerStrEval", true);
                    })
                }
            };
            let delay = if args.get(1).is_undefined() {
                0.0
            } else {
                let d = args.get(1).int32_value(scope)?;
                if d > 0 { f64::from(d) } else { 0.0 }
            };
            let Some(h) = handler else {
                let id = sc_idx_f64(scope, sc, SC_TID) + 1.0;
                sc_set_idx_f64(scope, sc, SC_TID, id);
                rv.set(v8::Number::new(scope, id).into());
                return None;
            };
            let extra_cnt = (args.length() - 2).max(0);
            let extra_v: Local<v8::Value> = if extra_cnt == 0 {
                v8::undefined(scope).into()
            } else {
                let extra = v8::Array::new(scope, extra_cnt);
                for i in 0..extra_cnt {
                    extra.set_index(scope, i as u32, args.get(i + 2));
                }
                extra.into()
            };
            let init_url_v: Local<v8::Value> =
                super::initiator_url::capture_task_schedule_initiator_url_v8(scope, global)
                    .unwrap_or_else(|| v8::undefined(scope).into());
            let id_v = schedule_timer_in_belt(
                scope,
                global,
                slot_v,
                st,
                sc,
                h,
                delay,
                op == 2,
                extra_v,
                init_url_v,
                None,
            );
            rv.set(id_v.into());
        }
        1 | 3 => {
            if args.get(0).is_undefined() {
                return None;
            }
            let id_i32 = args.get(0).int32_value(scope)?;
            clear_timer_in_belt(scope, global, slot_v, st, sc, id_i32);
        }
        _ => {}
    }
});

// 0=rAF, 1=cAF, 2=webkitRequestAnimationFrame
webidl_cb!(fn cb_tb_raf_caf(scope, args, mut rv) {
    let op = args.data().int32_value(scope).unwrap_or(0);
    let mth = match op {
        0 => "requestAnimationFrame",
        1 => "cancelAnimationFrame",
        _ => "webkitRequestAnimationFrame",
    };
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "Window", mth) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let key: &[u8] = if op == 1 {
        b"diting#g:caf"
    } else {
        b"diting#g:raf"
    };
    rv_opt(&mut rv, priv_call(scope, global, key, &[args.get(0)]));
});

webidl_cb!(fn cb_tb_run_mt(scope, global, args) -> Option<()> {
    let cb = as_fn(args.data())?;
    let caught = {
        v8::tc_scope!(let tc, scope);
        let undef = v8::undefined(tc);
        let _ = cb.call(tc, undef.into(), &[]);
        if tc.has_caught() {
            let ex = tc.exception();
            diting_runtime::tc_reset_safe!(tc);
            ex
        } else {
            None
        }
    };
    if let Some(err) = caught {
        let _ = crate::webidl::core::v8_util::priv_call(scope, global, b"diting#g:reportUncaughtError", &[err]);
    }
});

webidl_cb!(fn cb_tb_queue_mt(scope, args) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(scope, args.length(), 1, "Window", "queueMicrotask")
    {
        return;
    }
    let Some(cb) = as_fn(args.get(0)) else {
        throw_type_error(
            scope,
            "Failed to execute 'queueMicrotask' on 'Window': parameter 1 is not of type 'Function'.",
        );
        return;
    };
    if let Some(runner) = make_native_fn(scope, cb_tb_run_mt, "", 0, Some(cb.into())) {
        diting_runtime::vm::enqueue_current_microtask(scope, runner);
    }
});

// Live hidden accessors: [slot_v, op]
// 0=get _fetchRing, 1=set _fetchRing, 2=get _mtDepth, 3=set _mtDepth,
// 4=get _timerArmed, 5=set _timerArmed, 6=get _timerPatrol, 7=set _timerPatrol
webidl_cb!(fn cb_tb_live_acc(scope, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let slot_v = cfg.get_index(scope, 0)?;
    let op = idx_i32(scope, cfg, 1).unwrap_or(-1);
    let st = st_arr(scope, slot_v)?;
    let sc = st_obj(scope, st, ST_SCALARS)?;
    match op {
        0 => {
            rv_opt(&mut rv, st.get_index(scope, ST_FETCH_RING));
        }
        1 => {
            st.set_index(scope, ST_FETCH_RING, args.get(0));
        }
        2 => {
            if let Some(d) = super::timer_wheel::mt_depth_get(scope) {
                rv.set(v8::Number::new(scope, d).into());
            } else {
                rv_opt(&mut rv, get_prop(scope, sc, "mtDepth"));
            }
        }
        3 => {
            if !diting_runtime::vm::is_cdp_bridge_privileged() {
                return None;
            }
            let v = args.get(0);
            let n = v
                .number_value(scope)
                .filter(|x| x.is_finite())
                .unwrap_or(0.0)
                .max(0.0);
            if !super::timer_wheel::mt_depth_set(scope, n) {
                let nv = v8::Number::new(scope, n);
                set_prop(scope, sc, "mtDepth", nv.into());
            }
        }
        4 => {
            rv_opt(&mut rv, get_prop(scope, sc, "timerArmed"));
        }
        5 => {
            set_prop(scope, sc, "timerArmed", args.get(0));
        }
        6 => {
            rv_opt(&mut rv, get_prop(scope, sc, "timerPatrol"));
        }
        7 => {
            set_prop(scope, sc, "timerPatrol", args.get(0));
        }
        _ => {}
    }
});

fn mk_slot_op<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot_v: Local<'_, v8::Value>,
    op: i32,
) -> Local<'s, v8::Value> {
    let a = v8::Array::new(scope, 2);
    a.set_index(scope, 0, slot_v);
    let ov = v8::Integer::new(scope, op);
    a.set_index(scope, 1, ov.into());
    alloc_patch_slot(scope, global, a.into())
}

fn install_hidden_live_acc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    slot_v: Local<v8::Value>,
    name: &str,
    gop: i32,
    sop: i32,
) {
    let ks = v8_str(scope, name);
    if global.has_own_property(scope, ks.into()).unwrap_or(false) {
        return;
    }
    let gs = mk_slot_op(scope, global, slot_v, gop);
    let ss = mk_slot_op(scope, global, slot_v, sop);
    if let (Some(gf), Some(sf)) = (
        make_native_fn(scope, cb_tb_live_acc, "", 0, Some(gs)),
        make_native_fn(scope, cb_tb_live_acc, "", 1, Some(ss)),
    ) {
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let _ = global.define_property(scope, ks.into(), &desc);
        if let Some(hide) = priv_get_arr(scope, global, b"diting#g:hide_list") {
            let idx = hide.length();
            hide.set_index(scope, idx, ks.into());
        }
    }
}

pub fn install_timer_belt(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(set_ctor) = prop_fn(scope, global, "Set") else {
        return;
    };
    let st = v8::Array::new(scope, 12);
    let heap = v8::Array::new(scope, 0);
    let mt_queue = v8::Array::new(scope, 0);
    let fetch_ring = v8::Array::new(scope, 0);
    let slow_ring = v8::Array::new(scope, 0);
    let (Some(cleared), Some(intervals), Some(fetch_rep)) = (
        set_ctor.new_instance(scope, &[]),
        set_ctor.new_instance(scope, &[]),
        set_ctor.new_instance(scope, &[]),
    ) else {
        return;
    };
    let sc = v8::Array::new(scope, 32);
    for k in [
        "tid",
        "timerNesting",
        "timerSeq",
        "wheelWakes",
        "wheelStale",
        "wheelThrows",
        "wheelPatrols",
        "timerPatrolGen",
        "timerBackground",
        "mtDepth",
        "mtHead",
        "mtDefers",
        "mtTaskMs",
        "mtTaskMax",
        "mtYieldMs",
        "mtBeats",
        "mtItems",
        "mtRearms",
        "mtGen",
        "mtStale",
        "mtLastBeat",
        "mtHostWait",
        "wheelRecoverDelivers",
        "wheelSeenAt",
        "drainGen",
        "drainTick",
        "drainYt0",
        "rafSeq",
    ] {
        sc_set_f64(scope, sc.into(), k, 0.0);
    }
    sc_set_f64(scope, sc.into(), "timerArmed", f64::INFINITY);
    sc_set_bool(scope, sc.into(), "timerPatrol", false);
    sc_set_bool(scope, sc.into(), "mtArmed", false);
    sc_set_f64(scope, sc.into(), "wheelSeenProgress", -1.0);

    st.set_index(scope, ST_HEAP, heap.into());
    st.set_index(scope, ST_MT_QUEUE, mt_queue.into());
    st.set_index(scope, ST_FETCH_RING, fetch_ring.into());
    st.set_index(scope, ST_SLOW_RING, slow_ring.into());
    st.set_index(scope, ST_CLEARED, cleared.into());
    st.set_index(scope, ST_INTERVALS, intervals.into());
    st.set_index(scope, ST_FETCH_REPORTED, fetch_rep.into());
    st.set_index(scope, ST_SCALARS, sc.into());

    let slot_v = alloc_patch_slot(scope, global, st.into());
    let slot_pk = timer_belt_slot_priv_key(scope);
    let _ = global.set_private(scope, slot_pk, slot_v);

    if let Some(nf) = make_native_fn(scope, crate::webidl::core::v8_util::cb_noop, "", 0, None) {
        st.set_index(scope, ST_NOOP, nf.into());
    }

    // Internal private realm hooks (no globalThis.__diting_* pollution)
    for (priv_k, name, len, op) in [
        (&b"diting#g:set_background"[..], "set_background", 1, 3),
        (
            &b"diting#g:mt_recover_termination"[..],
            "mt_recover_termination",
            0,
            7,
        ),
        (&b"diting#g:mt_stalled"[..], "mt_stalled", 0, 8),
        (&b"diting#g:wheel_stalled"[..], "wheel_stalled", 0, 9),
        (&b"diting#g:fetch_stalled"[..], "fetch_stalled", 0, 10),
        (&b"diting#g:mt_dump"[..], "mt_dump", 0, 11),
    ] {
        let os = mk_slot_op(scope, global, slot_v, op);
        if let Some(f) = make_native_fn(scope, cb_tb_global_fn, name, len, Some(os)) {
            priv_set(scope, global, priv_k, f.into());
        }
    }
    let mt_os = mk_slot_op(scope, global, slot_v, 12);
    if let Some(f) = make_native_fn(scope, cb_tb_global_fn, "__MT_STATE", 0, Some(mt_os)) {
        set_prop(scope, global, "__MT_STATE", f.into());
    }

    // setTimeout / clearTimeout / setInterval / clearInterval
    let slot_idx = slot_v.int32_value(scope).unwrap_or(0);
    for (name, len, op) in [
        ("setTimeout", 1, 0),
        ("clearTimeout", 1, 1),
        ("setInterval", 1, 2),
        ("clearInterval", 1, 3),
    ] {
        let packed = v8::Integer::new(scope, (slot_idx << 3) | op);
        if let Some(f) = make_native_fn(scope, cb_tb_timer_api, name, len, Some(packed.into())) {
            set_prop(scope, global, name, f.into());
            let _ = crate::webidl::core::v8_util::priv_call(
                scope,
                global,
                b"diting#g:markNative",
                &[f.into()],
            );
        }
    }

    // rAF / webkitRequestAnimationFrame / cAF / queueMicrotask
    for (name, op) in [
        ("requestAnimationFrame", 0),
        ("webkitRequestAnimationFrame", 2),
        ("cancelAnimationFrame", 1),
    ] {
        let dv = v8::Integer::new(scope, op);
        if let Some(f) = make_native_fn(scope, cb_tb_raf_caf, name, 1, Some(dv.into())) {
            set_prop(scope, global, name, f.into());
            let _ = crate::webidl::core::v8_util::priv_call(
                scope,
                global,
                b"diting#g:markNative",
                &[f.into()],
            );
        }
    }
    let has_qm = prop_bool(scope, global, "queueMicrotask");
    if !has_qm && let Some(qm) = make_native_fn(scope, cb_tb_queue_mt, "queueMicrotask", 1, None) {
        set_prop(scope, global, "queueMicrotask", qm.into());
    }
    if let Some(qm) = get_prop(scope, global, "queueMicrotask") {
        let _ =
            crate::webidl::core::v8_util::priv_call(scope, global, b"diting#g:markNative", &[qm]);
    }

    // Hidden exports matching timer_belt.js @@EXPORTS
    install_hidden_live_acc(scope, global, slot_v, "_fetchRing", 0, 1);
    install_hidden_live_acc(scope, global, slot_v, "_mtDepth", 2, 3);
    install_hidden_live_acc(scope, global, slot_v, "_timerArmed", 4, 5);
    install_hidden_live_acc(scope, global, slot_v, "_timerPatrol", 6, 7);
    install_hidden_val(scope, global, "_mtQueue", mt_queue.into());
    install_hidden_val(scope, global, "_timerHeap", heap.into());
    for (name, len, op) in [
        ("_fetchStage", 2, 0),
        ("_timerArmNext", 0, 1),
        ("_scheduleAfter", 3, 2),
        ("_runAsMacrotask", 1, 5),
        ("_mtWindow", 1, 6),
    ] {
        let os = mk_slot_op(scope, global, slot_v, op);
        if let Some(f) = make_native_fn(scope, cb_tb_global_fn, name, len, Some(os)) {
            install_hidden_val(scope, global, name, f.into());
        }
    }
}
