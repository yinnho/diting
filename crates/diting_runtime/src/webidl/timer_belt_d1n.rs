//! Native WebIDL timer APIs (`setTimeout`/`setInterval`/`rAF`), stall predicates, and recover hooks (Phase D1n-2).
//! Replaces `crates/diting_js/js/timer_belt.js` (together with `timer_wheel_d1n.rs`).

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use super::timer_wheel_d1n::{
    cb_tb_noop, mt_arm, mt_qlen, now_ms, run_as_macrotask, sc_bool, sc_f64, sc_idx_i32,
    sc_set_bool, sc_set_f64, sc_set_idx_i32, schedule_after, st_arr, st_obj, st_vec, timer_align,
    timer_arm_next, timer_pop, SC_TIMER_NESTING, ST_CLEARED, ST_FETCH_REPORTED, ST_FETCH_RING,
    ST_HEAP, ST_INTERVALS, ST_MT_QUEUE, ST_NOOP, ST_SCALARS, ST_SLOW_RING,
};
use super::value_families::call_method;
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

pub(crate) fn timer_belt_d1n_external_refs() -> [RawCb; 7] {
    [
        cb_tb_global_fn,
        cb_tb_timer_api,
        cb_tb_str_eval,
        cb_tb_raf_caf,
        cb_tb_queue_mt,
        cb_tb_run_mt,
        cb_tb_live_acc,
    ]
}

unsafe extern "C" fn cb_tb_global_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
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
    let op = cfg
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(st) = st_arr(scope, slot_v) else {
        return;
    };
    let Some(sc) = st_obj(scope, st, ST_SCALARS) else {
        return;
    };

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
            let prev = sc_f64(scope, sc, "timerBackground") as i32;
            if level == prev {
                return;
            }
            sc_set_f64(scope, sc, "timerBackground", level as f64);
            let Some(heap) = st_vec(scope, st, ST_HEAP) else {
                return;
            };
            let hlen = heap.length();
            if hlen == 0 {
                return;
            }
            let mut entries = Vec::with_capacity(hlen as usize);
            for i in 0..hlen {
                if let Some(e) = heap
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(ov) = e.get_index(scope, 0).filter(|v| !v.is_undefined()) {
                        let o = ov.number_value(scope).unwrap_or(0.0);
                        let l = e
                            .get_index(scope, 1)
                            .and_then(|v| v.int32_value(scope))
                            .unwrap_or(0);
                        let aligned = timer_align(level, o, l);
                        let av = v8::Number::new(scope, aligned);
                        set_prop(scope, e, "d", av.into());
                    }
                    let d = get_prop(scope, e, "d")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    let s = e
                        .get_index(scope, 2)
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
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
        4 => {
            let cur = sc_f64(scope, sc, "mtHostWait");
            let next = if args.get(0).boolean_value(scope) {
                cur + 1.0
            } else {
                (cur - 1.0).max(0.0)
            };
            sc_set_f64(scope, sc, "mtHostWait", next);
        }
        5 => run_as_macrotask(scope, global, slot_v, st, args.get(0)),
        6 => {
            let d = sc_f64(scope, sc, "mtDepth") + 1.0;
            sc_set_f64(scope, sc, "mtDepth", d);
            let call_res = if let Ok(body) = Local::<v8::Function>::try_from(args.get(0)) {
                v8::tc_scope!(let tc, scope);
                match body.call(tc, global.into(), &[]) {
                    Some(v) => Ok(Some(v)),
                    None => {
                        let ex = tc.exception();
                        tc.reset();
                        Err(ex)
                    }
                }
            } else {
                Ok(None)
            };
            let d2 = (sc_f64(scope, sc, "mtDepth") - 1.0).max(0.0);
            sc_set_f64(scope, sc, "mtDepth", d2);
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
            sc_set_f64(scope, sc, "mtDepth", 0.0);
            let _ = call_global(scope, global, "__probeInflightFetches", &[]);
            {
                v8::tc_scope!(let tc, scope);
                let _ = call_global(tc, global, "_animHealAfterBehead", &[]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
            if mt_qlen(scope, st) > 0 {
                mt_arm(scope, global, slot_v, st);
            }
            sc_set_bool(scope, sc, "timerPatrol", false);
            if let Some(heap) = st_vec(scope, st, ST_HEAP) {
                if heap.length() > 0 {
                    sc_set_f64(scope, sc, "timerArmed", f64::INFINITY);
                    let now = now_ms(scope, global);
                    while let Some(top) = heap
                        .get_index(scope, 0)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        if scope.is_execution_terminating() {
                            return;
                        }
                        let ed = get_prop(scope, top, "d")
                            .and_then(|v| v.number_value(scope))
                            .unwrap_or(f64::INFINITY);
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
                                if let Ok(f) = Local::<v8::Function>::try_from(fv) {
                                    let _ = f.call(tc, global.into(), &[]);
                                } else if let Ok(fcfg) = Local::<v8::Array>::try_from(fv) {
                                    fire_tb_timer(tc, global, fcfg);
                                }
                            }
                            let cc = tc.can_continue();
                            let ex = if tc.has_caught() {
                                let ex = tc.exception();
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
                            let _ =
                                call_global(scope, global, "__diting_reportUncaughtError", &[err]);
                        }
                    }
                    timer_arm_next(scope, global, slot_v, st);
                }
            }
        }
        8 => {
            let stalled = sc_bool(scope, sc, "mtArmed")
                && mt_qlen(scope, st) > 0
                && (now_ms(scope, global) - sc_f64(scope, sc, "mtLastBeat")) > 600.0;
            rv.set(v8::Boolean::new(scope, stalled).into());
        }
        9 => {
            let now = now_ms(scope, global);
            let top_d = st_vec(scope, st, ST_HEAP)
                .and_then(|h| h.get_index(scope, 0))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|e| get_prop(scope, e, "d"))
                .and_then(|v| v.number_value(scope));
            if top_d.map(|d| d > now - 600.0).unwrap_or(true) {
                sc_set_f64(scope, sc, "wheelSeenProgress", -1.0);
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            }
            let progress =
                sc_f64(scope, sc, "wheelWakes") + sc_f64(scope, sc, "wheelRecoverDelivers");
            if progress != sc_f64(scope, sc, "wheelSeenProgress") {
                sc_set_f64(scope, sc, "wheelSeenProgress", progress);
                sc_set_f64(scope, sc, "wheelSeenAt", now);
                rv.set(v8::Boolean::new(scope, false).into());
                return;
            }
            let stalled = (now - sc_f64(scope, sc, "wheelSeenAt")) > 1500.0;
            rv.set(v8::Boolean::new(scope, stalled).into());
        }
        10 => {
            let now = (now_ms(scope, global) as i64) % 100000;
            let mut seen = std::collections::HashSet::new();
            let mut stalled = false;
            if let (Some(ring), Some(rep)) = (
                st_vec(scope, st, ST_FETCH_RING),
                st_obj(scope, st, ST_FETCH_REPORTED),
            ) {
                for i in (0..ring.length()).rev() {
                    let Some(row) = ring
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    else {
                        continue;
                    };
                    let tag = row
                        .get_index(scope, 0)
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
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
            rv.set(v8::Boolean::new(scope, stalled).into());
        }
        11 => {
            let o = v8::Object::new(scope);
            let mt_v = call_global(scope, global, "__MT_STATE", &[])
                .unwrap_or_else(|| v8::null(scope).into());
            let infl = get_prop(scope, global, "__inflightFetches")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
            if let Some(json) =
                get_prop(scope, global, "JSON").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(s) = call_method(scope, json, "stringify", &[o.into()]) {
                    rv.set(s);
                }
            }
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
            let n_depth = sc_f64(scope, sc, "mtDepth");
            let b_armed = sc_bool(scope, sc, "mtArmed");
            let n_defers = sc_f64(scope, sc, "mtDefers");
            let n_beats = sc_f64(scope, sc, "mtBeats");
            let n_items = sc_f64(scope, sc, "mtItems");
            let n_rearms = sc_f64(scope, sc, "mtRearms");
            let n_tms = sc_f64(scope, sc, "mtTaskMs");
            let n_tmax = sc_f64(scope, sc, "mtTaskMax");
            let n_yms = sc_f64(scope, sc, "mtYieldMs");
            let n_gen = sc_f64(scope, sc, "mtGen");
            let n_stale = sc_f64(scope, sc, "mtStale");
            let n_lag = now - sc_f64(scope, sc, "mtLastBeat");
            let v_depth = v8::Number::new(scope, n_depth);
            let v_armed = v8::Boolean::new(scope, b_armed);
            let v_qlen = v8::Integer::new_from_unsigned(scope, qlen);
            let v_defers = v8::Number::new(scope, n_defers);
            let v_beats = v8::Number::new(scope, n_beats);
            let v_items = v8::Number::new(scope, n_items);
            let v_rearms = v8::Number::new(scope, n_rearms);
            let v_tms = v8::Number::new(scope, n_tms);
            let v_tmax = v8::Number::new(scope, n_tmax);
            let v_yms = v8::Number::new(scope, n_yms);
            let v_gen = v8::Number::new(scope, n_gen);
            let v_stale = v8::Number::new(scope, n_stale);
            let v_lag = v8::Number::new(scope, n_lag);
            set_prop(scope, o, "depth", v_depth.into());
            set_prop(scope, o, "armed", v_armed.into());
            set_prop(scope, o, "qlen", v_qlen.into());
            set_prop(scope, o, "defers", v_defers.into());
            set_prop(scope, o, "beats", v_beats.into());
            set_prop(scope, o, "items", v_items.into());
            set_prop(scope, o, "rearms", v_rearms.into());
            set_prop(scope, o, "taskMs", v_tms.into());
            set_prop(scope, o, "taskMax", v_tmax.into());
            set_prop(scope, o, "yieldMs", v_yms.into());
            set_prop(scope, o, "slow", slow);
            set_prop(scope, o, "gen", v_gen.into());
            set_prop(scope, o, "stale", v_stale.into());
            set_prop(scope, o, "lag", v_lag.into());

            let w = v8::Object::new(scope);
            let hlen = st_vec(scope, st, ST_HEAP).map(|h| h.length()).unwrap_or(0);
            let iv_len = st
                .get_index(scope, ST_INTERVALS)
                .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                .map(|s| s.size() as u32)
                .unwrap_or(0);
            let wh_ivs = v8::Integer::new_from_unsigned(scope, iv_len);
            let armed_d = sc_f64(scope, sc, "timerArmed");
            let armed_in: Local<v8::Value> = if armed_d == f64::INFINITY {
                v8::null(scope).into()
            } else {
                v8::Number::new(scope, armed_d - now).into()
            };
            let b_pat = sc_bool(scope, sc, "timerPatrol");
            let n_wk = sc_f64(scope, sc, "wheelWakes");
            let n_st = sc_f64(scope, sc, "wheelStale");
            let n_th = sc_f64(scope, sc, "wheelThrows");
            let n_pa = sc_f64(scope, sc, "wheelPatrols");
            let n_rd = sc_f64(scope, sc, "wheelRecoverDelivers");
            let wh_len = v8::Integer::new_from_unsigned(scope, hlen);
            let wh_pat = v8::Boolean::new(scope, b_pat);
            let wh_wk = v8::Number::new(scope, n_wk);
            let wh_st = v8::Number::new(scope, n_st);
            let wh_th = v8::Number::new(scope, n_th);
            let wh_pa = v8::Number::new(scope, n_pa);
            let wh_rd = v8::Number::new(scope, n_rd);
            set_prop(scope, w, "heap", wh_len.into());
            set_prop(scope, w, "intervals", wh_ivs.into());
            set_prop(scope, w, "armedIn", armed_in);
            set_prop(scope, w, "patrol", wh_pat.into());
            set_prop(scope, w, "wakes", wh_wk.into());
            set_prop(scope, w, "staleWakes", wh_st.into());
            set_prop(scope, w, "throws", wh_th.into());
            set_prop(scope, w, "patrols", wh_pa.into());
            set_prop(scope, w, "recovers", wh_rd.into());
            set_prop(scope, o, "wheel", w.into());
            rv.set(o.into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_tb_str_eval(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(ev) =
        get_prop(scope, global, "eval").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let code = args.data();
        crate::vm::with_internal_codegen_allowed(scope, |s| {
            let _ = ev.call(s, global.into(), &[code]);
        });
    }
}

// Payload tuple: [st, is_interval, id, level_or_fires, handler, extra_args_or_undef, ...]
pub(super) fn run_tb_payload(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    sc: Local<'_, v8::Object>,
    cfg: Local<'_, v8::Array>,
) {
    let is_iv = cfg
        .get_index(scope, 1)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let Some(id_v) = cfg.get_index(scope, 2) else {
        return;
    };
    let level = cfg
        .get_index(scope, 3)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(1);
    let Some(handler) = cfg
        .get_index(scope, 4)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    if is_iv {
        let active = st
            .get_index(scope, ST_INTERVALS)
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
            .and_then(|s| s.has(scope, id_v))
            .unwrap_or(false);
        if !active {
            return;
        }
    } else if let Some(cl) = st
        .get_index(scope, ST_CLEARED)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        if cl.size() > 0 && cl.delete(scope, id_v).unwrap_or(false) {
            return;
        }
    }
    let extra_opt = cfg
        .get_index(scope, 5)
        .filter(|v| !v.is_undefined())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let prev = sc_idx_i32(scope, sc, SC_TIMER_NESTING);
    sc_set_idx_i32(scope, sc, SC_TIMER_NESTING, level);
    if let Some(ea) = extra_opt {
        let mut call_args = Vec::with_capacity(ea.length() as usize);
        for i in 0..ea.length() {
            if let Some(v) = ea.get_index(scope, i) {
                call_args.push(v);
            }
        }
        let _ = handler.call(scope, global.into(), &call_args);
    } else {
        let _ = handler.call(scope, global.into(), &[]);
    }
    sc_set_idx_i32(scope, sc, SC_TIMER_NESTING, prev);
}

// Timer wheel fire tuple:
// timeout:  [st, false, id, level, handler, extra_args, slot_v]
// interval: [st, true, id, base_delay, handler, extra_args, fires_box_arr, slot_v]
pub(super) fn fire_tb_timer(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cfg: Local<'_, v8::Array>,
) {
    let Some(st) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let is_iv = cfg
        .get_index(scope, 1)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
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
        let active = st
            .get_index(scope, ST_INTERVALS)
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
            .and_then(|s| s.has(scope, id_v))
            .unwrap_or(false);
        if !active {
            return;
        }
        let Some(fbox) = cfg
            .get_index(scope, 6)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            return;
        };
        let fires = fbox
            .get_index(scope, 0)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0)
            + 1;
        let fv = v8::Integer::new(scope, fires);
        fbox.set_index(scope, 0, fv.into());

        let pcfg = v8::Array::new(scope, 6);
        let tr = v8::Boolean::new(scope, true);
        pcfg.set_index(scope, 0, st.into());
        pcfg.set_index(scope, 1, tr.into());
        pcfg.set_index(scope, 2, id_v);
        pcfg.set_index(scope, 3, fv.into());
        pcfg.set_index(scope, 4, handler);
        pcfg.set_index(scope, 5, extra);
        run_as_macrotask(scope, global, slot_v, st, pcfg.into());
        let still = st
            .get_index(scope, ST_INTERVALS)
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
            .and_then(|s| s.has(scope, id_v))
            .unwrap_or(false);
        if !still {
            return;
        }
        let base = cfg
            .get_index(scope, 3)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        schedule_after(scope, global, slot_v, st, base, fires + 1, cfg.into());
    }
}

// Public timer APIs: packed Smi `(slot_idx << 3) | op`
// (0=setTimeout, 1=clearTimeout, 2=setInterval, 3=clearInterval)
unsafe extern "C" fn cb_tb_timer_api(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    if packed < 0 {
        return;
    }
    let op = packed & 7;
    if (op == 0 || op == 2)
        && !super::finalize_ladders::check_min_args(
            scope,
            args.length(),
            1,
            "Window",
            if op == 0 { "setTimeout" } else { "setInterval" },
        )
    {
        return;
    }
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, packed >> 3).into();
    let Some(st) = st_arr(scope, slot_v) else {
        return;
    };
    let Some(sc) = st_obj(scope, st, ST_SCALARS) else {
        return;
    };

    match op {
        0 | 2 => {
            let fn_arg = args.get(0);
            let handler: Option<Local<v8::Function>> = if let Ok(f) =
                Local::<v8::Function>::try_from(fn_arg)
            {
                Some(f)
            } else {
                let is_window = get_prop(scope, global, "document").is_some_and(|v| v.is_object());
                let sink = match (is_window, op == 0) {
                    (true, true) => "Window setTimeout",
                    (true, false) => "Window setInterval",
                    (false, true) => "WorkerGlobalScope setTimeout",
                    (false, false) => "WorkerGlobalScope setInterval",
                };
                let Some((s, was_trusted)) =
                    super::trusted_types_d2::get_trusted_type_compliant_string(
                        scope, global, 1, fn_arg, sink,
                    )
                else {
                    return;
                };
                let code_s = s.to_rust_string_lossy(scope);
                if !super::csp_report_d2::check_eval_csp(scope, global, false, was_trusted, &code_s)
                {
                    rv.set(v8::Integer::new(scope, 0).into());
                    return;
                }
                make_native_fn(scope, cb_tb_str_eval, "", 0, Some(s.into())).inspect(|f| {
                    let tr = v8::Boolean::new(scope, true);
                    set_prop(scope, (*f).into(), "_isTimerStrEval", tr.into());
                })
            };
            let delay = if args.get(1).is_undefined() {
                0.0
            } else {
                let Some(d) = args.get(1).int32_value(scope) else {
                    return;
                };
                if d > 0 {
                    f64::from(d)
                } else {
                    0.0
                }
            };
            let id = sc_f64(scope, sc, "tid") + 1.0;
            sc_set_f64(scope, sc, "tid", id);
            let id_v = v8::Number::new(scope, id);
            let Some(h) = handler else {
                rv.set(id_v.into());
                return;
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
            if op == 0 {
                let level = (sc_f64(scope, sc, "timerNesting") as i32) + 1;
                let fcfg = v8::Array::new(scope, 7);
                let fl = v8::Boolean::new(scope, false);
                let lv = v8::Integer::new(scope, level);
                fcfg.set_index(scope, 0, st.into());
                fcfg.set_index(scope, 1, fl.into());
                fcfg.set_index(scope, 2, id_v.into());
                fcfg.set_index(scope, 3, lv.into());
                fcfg.set_index(scope, 4, h.into());
                fcfg.set_index(scope, 5, extra_v);
                fcfg.set_index(scope, 6, slot_v);
                schedule_after(scope, global, slot_v, st, delay, level, fcfg.into());
            } else {
                if let Some(ivs) = st
                    .get_index(scope, ST_INTERVALS)
                    .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                {
                    let _ = ivs.add(scope, id_v.into());
                }
                let fbox = v8::Array::new(scope, 1);
                let z = v8::Integer::new(scope, 0);
                fbox.set_index(scope, 0, z.into());
                let fcfg = v8::Array::new(scope, 8);
                let tr = v8::Boolean::new(scope, true);
                let bv = v8::Number::new(scope, delay);
                fcfg.set_index(scope, 0, st.into());
                fcfg.set_index(scope, 1, tr.into());
                fcfg.set_index(scope, 2, id_v.into());
                fcfg.set_index(scope, 3, bv.into());
                fcfg.set_index(scope, 4, h.into());
                fcfg.set_index(scope, 5, extra_v);
                fcfg.set_index(scope, 6, fbox.into());
                fcfg.set_index(scope, 7, slot_v);
                schedule_after(scope, global, slot_v, st, delay, 1, fcfg.into());
            }
            rv.set(id_v.into());
        }
        1 | 3 => {
            if args.get(0).is_undefined() {
                return;
            }
            let Some(id_i32) = args.get(0).int32_value(scope) else {
                return;
            };
            if id_i32 <= 0 {
                return;
            }
            let id_f = f64::from(id_i32);
            let id_v = v8::Number::new(scope, id_f);
            let was_iv = st_obj(scope, st, ST_INTERVALS)
                .and_then(|ivs| call_method(scope, ivs, "delete", &[id_v.into()]))
                .is_some_and(|v| v.boolean_value(scope));
            if !was_iv && id_f <= sc_f64(scope, sc, "tid") {
                if let Some(cl) = st_obj(scope, st, ST_CLEARED) {
                    let _ = call_method(scope, cl, "add", &[id_v.into()]);
                }
            }
        }
        _ => {}
    }
}

// 0=rAF, 1=cAF, 2=webkitRequestAnimationFrame
unsafe extern "C" fn cb_tb_raf_caf(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let op = args.data().int32_value(scope).unwrap_or(0);
    let mth = match op {
        0 => "requestAnimationFrame",
        1 => "cancelAnimationFrame",
        _ => "webkitRequestAnimationFrame",
    };
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Window", mth) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let name = if op == 1 {
        "__diting_caf"
    } else {
        "__diting_raf"
    };
    if let Some(r) = call_global(scope, global, name, &[args.get(0)]) {
        rv.set(r);
    }
}

unsafe extern "C" fn cb_tb_run_mt(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(cb) = Local::<v8::Function>::try_from(args.data()) else {
        return;
    };
    let caught = {
        v8::tc_scope!(let tc, scope);
        let undef = v8::undefined(tc);
        let _ = cb.call(tc, undef.into(), &[]);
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
}

unsafe extern "C" fn cb_tb_queue_mt(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Window", "queueMicrotask")
    {
        return;
    }
    let Ok(cb) = Local::<v8::Function>::try_from(args.get(0)) else {
        throw_type_error(
            scope,
            "Failed to execute 'queueMicrotask' on 'Window': parameter 1 is not of type 'Function'.",
        );
        return;
    };
    if let Some(runner) = make_native_fn(scope, cb_tb_run_mt, "", 0, Some(cb.into())) {
        scope.enqueue_microtask(runner);
    }
}

// Live hidden accessors: [slot_v, op]
// 0=get _fetchRing, 1=set _fetchRing, 2=get _mtDepth, 3=set _mtDepth,
// 4=get _timerArmed, 5=set _timerArmed, 6=get _timerPatrol, 7=set _timerPatrol
unsafe extern "C" fn cb_tb_live_acc(info: *const FunctionCallbackInfo) {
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
    let Some(st) = st_arr(scope, slot_v) else {
        return;
    };
    let Some(sc) = st_obj(scope, st, ST_SCALARS) else {
        return;
    };
    match op {
        0 => {
            if let Some(v) = st.get_index(scope, ST_FETCH_RING) {
                rv.set(v);
            }
        }
        1 => {
            st.set_index(scope, ST_FETCH_RING, args.get(0));
        }
        2 => {
            if let Some(v) = get_prop(scope, sc, "mtDepth") {
                rv.set(v);
            }
        }
        3 => {
            set_prop(scope, sc, "mtDepth", args.get(0));
        }
        4 => {
            if let Some(v) = get_prop(scope, sc, "timerArmed") {
                rv.set(v);
            }
        }
        5 => {
            set_prop(scope, sc, "timerArmed", args.get(0));
        }
        6 => {
            if let Some(v) = get_prop(scope, sc, "timerPatrol") {
                rv.set(v);
            }
        }
        7 => {
            set_prop(scope, sc, "timerPatrol", args.get(0));
        }
        _ => {}
    }
}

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
        if let Some(hide) = get_prop(scope, global, "__diting_hide_list")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let idx = hide.length();
            hide.set_index(scope, idx, ks.into());
        }
    }
}

pub fn install_timer_belt(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(set_ctor) =
        get_prop(scope, global, "Set").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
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

    if let Some(nf) = make_native_fn(scope, cb_tb_noop, "", 0, None) {
        st.set_index(scope, ST_NOOP, nf.into());
    }

    // Public/internal globals
    for (name, len, op) in [
        ("__diting_set_background", 1, 3),
        ("__diting_mt_host_wait", 1, 4),
        ("__diting_mt_recover_termination", 0, 7),
        ("__diting_mt_stalled", 0, 8),
        ("__diting_wheel_stalled", 0, 9),
        ("__diting_fetch_stalled", 0, 10),
        ("__diting_mt_dump", 0, 11),
        ("__MT_STATE", 0, 12),
    ] {
        let os = mk_slot_op(scope, global, slot_v, op);
        if let Some(f) = make_native_fn(scope, cb_tb_global_fn, name, len, Some(os)) {
            set_prop(scope, global, name, f.into());
        }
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
            let _ = call_global(scope, global, "__diting_markNative", &[f.into()]);
            if op == 0 || op == 2 {
                super::finalize_ladders::mark_self_arity(scope, f, "Window", name, 1, false);
            }
        }
    }

    // rAF / webkitRequestAnimationFrame / cAF / queueMicrotask
    let d0 = v8::Integer::new(scope, 0);
    let d1 = v8::Integer::new(scope, 1);
    let d2 = v8::Integer::new(scope, 2);
    if let Some(raf) = make_native_fn(
        scope,
        cb_tb_raf_caf,
        "requestAnimationFrame",
        1,
        Some(d0.into()),
    ) {
        set_prop(scope, global, "requestAnimationFrame", raf.into());
        let _ = call_global(scope, global, "__diting_markNative", &[raf.into()]);
        super::finalize_ladders::mark_self_arity(
            scope,
            raf,
            "Window",
            "requestAnimationFrame",
            1,
            false,
        );
    }
    if let Some(wraf) = make_native_fn(
        scope,
        cb_tb_raf_caf,
        "webkitRequestAnimationFrame",
        1,
        Some(d2.into()),
    ) {
        set_prop(scope, global, "webkitRequestAnimationFrame", wraf.into());
        let _ = call_global(scope, global, "__diting_markNative", &[wraf.into()]);
        super::finalize_ladders::mark_self_arity(
            scope,
            wraf,
            "Window",
            "webkitRequestAnimationFrame",
            1,
            false,
        );
    }
    if let Some(caf) = make_native_fn(
        scope,
        cb_tb_raf_caf,
        "cancelAnimationFrame",
        1,
        Some(d1.into()),
    ) {
        set_prop(scope, global, "cancelAnimationFrame", caf.into());
        let _ = call_global(scope, global, "__diting_markNative", &[caf.into()]);
        super::finalize_ladders::mark_self_arity(
            scope,
            caf,
            "Window",
            "cancelAnimationFrame",
            1,
            false,
        );
    }
    let has_qm = get_prop(scope, global, "queueMicrotask")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !has_qm {
        if let Some(qm) = make_native_fn(scope, cb_tb_queue_mt, "queueMicrotask", 1, None) {
            set_prop(scope, global, "queueMicrotask", qm.into());
            super::finalize_ladders::mark_self_arity(
                scope,
                qm,
                "Window",
                "queueMicrotask",
                1,
                false,
            );
        }
    }
    if let Some(qm) = get_prop(scope, global, "queueMicrotask") {
        let _ = call_global(scope, global, "__diting_markNative", &[qm]);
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
