//! Native `MessagePort` / `MessageChannel` with #237 at-least-once delivery recovery.
//!
//! Replaces: `message_port.js`

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::priv_call;
use v8::{self, Local};

use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::dom::dom_wrap_sel::{def_acc_data, mk_ctor, mk_fn};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::window::tail_dom_canvas::alloc_patch_slot;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_mp_ctor, cb_mp_on_get, cb_mp_on_set, cb_mp_method, cb_mc_ctor, cb_mp_default_deliver,
    cb_mp_macrotask_deliver, cb_mp_arm_run, cb_mp_new_pair, cb_mp_sweep, cb_mp_recover_wrap,
    cb_mp_interval_sweep,
);

const STALL_MS: f64 = 5000.0;

// Shared state slot layout (Array len 6):
// 0: unused (MessagePort state migrated to PRIV_MP_REC)
// 1: port_reg Set (live MessagePort instances)
// 2: sweep_armed (Boolean)
// 3: orig_recover (Function | Null)
// 4: mint_tok Object (unforgeable internal constructor token)
// 5: sweep_timer_id (Number | Null)

fn mp_slot_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k =
        v8::String::new_from_one_byte(scope, b"diting:mp_slot", v8::NewStringType::Internalized)
            .unwrap();
    v8::Private::for_api(scope, Some(k))
}

fn mp_slot_of(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> Option<i32> {
    let key = mp_slot_priv_key(scope);
    global
        .get_private(scope, key)
        .and_then(|v| v.int32_value(scope))
}

use crate::webidl::core::v8_util::{
    as_arr, as_obj, as_set, idx_arr, idx_bool, idx_f64, idx_fn, idx_i32, idx_obj, idx_set,
    idx_str_lossy, priv_get, priv_set, prop_bool, prop_f64, prop_fn, prop_i32, prop_obj,
    read_slot_arr as mp_state, set_prop_bool, set_prop_f64, set_prop_i32, set_prop_str, webidl_cb,
};

const PRIV_MP_REC: &[u8] = b"diting#mp_rec";

fn mp_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    _slot: i32,
    port: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    priv_get(scope, port, PRIV_MP_REC).and_then(as_arr)
}

pub(crate) fn is_port_neutered(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
) -> bool {
    let Some(slot) = mp_slot_of(scope, global) else {
        return false;
    };
    let Some(rec) = mp_rec(scope, global, slot, port) else {
        return true;
    };
    idx_bool(scope, rec, 11)
}

pub(crate) use crate::webidl::worker::worker_port_bc::{
    bridge_ports_for_cross_thread_transfer, materialize_cross_thread_port,
};

pub(crate) fn mp_rec_for_port<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let slot = mp_slot_of(scope, global)?;
    mp_rec(scope, global, slot, port)
}

pub(crate) fn mp_unregister_port(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
) {
    if let Some(reg) = mp_slot_of(scope, global)
        .and_then(|slot| mp_state(scope, global, slot))
        .and_then(|st| st.get_index(scope, 1))
        .and_then(as_set)
    {
        let _ = reg.delete(scope, port.into());
    }
}

pub(crate) fn mp_mint_fresh_port<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let slot = mp_slot_of(scope, global)?;
    let st = mp_state(scope, global, slot)?;
    let mint = st.get_index(scope, 4)?;
    let deliver: Local<v8::Value> =
        if get_prop(scope, global, "_runAsMacrotask").is_some_and(|v| v.is_function()) {
            make_native_fn(scope, cb_mp_macrotask_deliver, "", 1, None)?.into()
        } else {
            make_native_fn(scope, cb_mp_default_deliver, "", 1, None)?.into()
        };
    let mp_ctor =
        crate::webidl::worker::clone_helpers::sc_intrinsic_fn(scope, global, "MessagePort")?;
    let port = mp_ctor.new_instance(scope, &[mint, deliver])?;
    if let Some(reg) = idx_set(scope, st, 1) {
        let _ = reg.add(scope, port.into());
    }
    Some(port)
}

pub(crate) fn mp_enqueue_on_port(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    data: Local<'_, v8::Value>,
    ports: Local<'_, v8::Value>,
) {
    mp_enqueue(scope, global, port, rec, data, ports);
}

pub(crate) fn mp_schedule_remote_close_event(
    _scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    _port: Local<'_, v8::Object>,
    _rec: Local<'_, v8::Array>,
) {
    // Per HTML spec (webmessaging/message-channels/historical.any.html),
    // closing an entangled port does NOT fire a `close` event on its peer.
}

pub(crate) fn mint_transferred_port<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    old_port: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let slot = mp_slot_of(scope, global)?;
    let st = mp_state(scope, global, slot)?;
    let mint = st.get_index(scope, 4)?;
    let old_rec = mp_rec(scope, global, slot, old_port)?;
    let deliver = old_rec
        .get_index(scope, 0)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let mp_ctor =
        crate::webidl::worker::clone_helpers::sc_intrinsic_fn(scope, global, "MessagePort")?;
    mp_ctor.new_instance(scope, &[mint, deliver])
}

pub(crate) fn commit_port_transfers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    pairs: &[(Local<'s, v8::Object>, Local<'s, v8::Object>)],
) {
    if pairs.is_empty() {
        return;
    }
    let Some(slot) = mp_slot_of(scope, global) else {
        return;
    };
    let Some(st) = mp_state(scope, global, slot) else {
        return;
    };
    let reg = idx_set(scope, st, 1);

    // Snapshot each old port's target peer before mutating any records,
    // handling simultaneous transfer of both entangled ends.
    let mut resolved_peers: Vec<Option<Local<'s, v8::Object>>> = Vec::with_capacity(pairs.len());
    for (old_p, _) in pairs {
        let old_peer = mp_rec(scope, global, slot, *old_p)
            .and_then(|r| r.get_index(scope, 3))
            .and_then(as_obj);
        let mapped = old_peer.map(|peer| {
            pairs
                .iter()
                .find(|(op, _)| op.strict_equals(peer.into()))
                .map(|(_, np)| *np)
                .unwrap_or(peer)
        });
        resolved_peers.push(mapped);
    }

    let tv = v8::Boolean::new(scope, true);
    let nv = v8::null(scope);
    for ((old_p, new_p), peer_opt) in pairs.iter().zip(resolved_peers) {
        let (Some(old_rec), Some(new_rec)) = (
            mp_rec(scope, global, slot, *old_p),
            mp_rec(scope, global, slot, *new_p),
        ) else {
            continue;
        };
        let new_q = v8::Array::new(scope, 0);
        let mut qidx = 0u32;
        if let Some(old_q) = idx_arr(scope, old_rec, 6) {
            for i in 0..old_q.length() {
                if let Some(item) = old_q.get_index(scope, i) {
                    new_q.set_index(scope, qidx, item);
                    qidx += 1;
                }
            }
        }
        if let Some(old_pend) = idx_arr(scope, old_rec, 7) {
            for i in 0..old_pend.length() {
                if let Some(entry) = idx_obj(scope, old_pend, i) {
                    // Invalidate old scheduled arm and move payload to new unstarted queue.
                    let g = prop_i32(scope, entry, "gen").unwrap_or(0) + 1;
                    set_prop_i32(scope, entry, "gen", g);
                    let item = v8::Array::new(scope, 2);
                    let d = get_prop(scope, entry, "data")
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let p = get_prop(scope, entry, "ports")
                        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
                    item.set_index(scope, 0, d);
                    item.set_index(scope, 1, p);
                    new_q.set_index(scope, qidx, item.into());
                    qidx += 1;
                }
            }
            set_prop_i32(scope, old_pend.into(), "length", 0);
        }
        new_rec.set_index(scope, 6, new_q.into());
        let empty_q = v8::Array::new(scope, 0);
        old_rec.set_index(scope, 3, nv.into());
        old_rec.set_index(scope, 5, tv.into());
        old_rec.set_index(scope, 6, empty_q.into());
        old_rec.set_index(scope, 11, tv.into());

        if let Some(peer) = peer_opt {
            new_rec.set_index(scope, 3, peer.into());
            let peer_was_transferred = pairs.iter().any(|(_, np)| np.strict_equals(peer.into()));
            if !peer_was_transferred {
                if let Some(peer_rec) = mp_rec(scope, global, slot, peer) {
                    peer_rec.set_index(scope, 3, (*new_p).into());
                }
            }
        }
        if let Some(r) = reg {
            let _ = r.delete(scope, (*old_p).into());
            let _ = r.add(scope, (*new_p).into());
        }
    }
}

use crate::webidl::core::v8_util::date_now;

webidl_cb!(fn cb_mp_default_deliver(scope, global, args) {
    if let Some(pctor) = prop_obj(scope, global, "Promise") {
        if let Some(p) = call_method(scope, pctor, "resolve", &[]).and_then(as_obj) {
            let _ = call_method(scope, p, "then", &[args.get(0)]);
        }
    }
});

webidl_cb!(fn cb_mp_macrotask_deliver(scope, global, args) {
    let _ = call_global(scope, global, "_runAsMacrotask", &[args.get(0)]);
});

fn mp_fire(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    data: Local<'_, v8::Value>,
    ports: Local<'_, v8::Value>,
) {
    let now = date_now(scope, global);
    if idx_bool(scope, rec, 8) {
        let t0 = idx_f64(scope, rec, 9).unwrap_or(now);
        let fn_s = idx_str_lossy(scope, rec, 1).unwrap_or_default();
        let short: String = fn_s.chars().take(100).collect();
        if let Some(cons) = prop_obj(scope, global, "console") {
            let msg = v8_str(
                scope,
                &format!(
                    "[PORT-REENTRY] new delivery while one in flight ({}ms); fn={short}",
                    (now - t0) as i64
                ),
            );
            let _ = call_method(scope, cons, "error", &[msg.into()]);
        }
    }
    let tv = v8::Boolean::new(scope, true);
    let t0v = v8::Number::new(scope, now);
    rec.set_index(scope, 8, tv.into());
    rec.set_index(scope, 9, t0v.into());

    let inc_win = rec
        .get_index(scope, 10)
        .filter(|v| v.is_object() && !v.is_null() && !v.strict_equals(global.into()));
    let saved_inc = inc_win
        .map(|inc| crate::webidl::iframe::iframe_nav::swap_incumbent_window(scope, global, inc));
    let sw_inst_for_port =
        get_prop(scope, port, "__diting_swInst").filter(|v| v.is_object() && !v.is_null());
    let sw_act_pk = v8::String::new_from_one_byte(
        scope,
        b"diting:active_sw_inst",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    let sw_act_priv = v8::Private::for_api(scope, Some(sw_act_pk));
    let prev_sw_inst = if let Some(sw) = sw_inst_for_port {
        let prev = global
            .get_private(scope, sw_act_priv)
            .unwrap_or_else(|| v8::null(scope).into());
        let _ = global.set_private(scope, sw_act_priv, sw);
        Some(prev)
    } else {
        None
    };
    let caught = {
        v8::tc_scope!(let tc, scope);
        if let Some(me_ctor) = prop_fn(tc, global, "MessageEvent") {
            let init = v8::Object::new(tc);
            if data.is_undefined() {
                set_prop_bool(tc, init, "__rawUndefinedData", true);
            }
            set_prop(tc, init, "data", data);
            if ports.is_array() {
                set_prop(tc, init, "ports", ports);
            }
            let ty = v8_str(tc, "message");
            if let Some(ev) = me_ctor.new_instance(tc, &[ty.into(), init.into()]) {
                if let Some(st) = crate::native::event::state_of(tc, ev) {
                    let t = v8::Boolean::new(tc, true);
                    st.set_index(tc, crate::native::event::S_TRUSTED, t.into());
                }
                let _ = call_method(tc, port, "dispatchEvent", &[ev.into()]);
            }
        }
        if tc.has_caught() {
            let ex = tc.exception();
            let msg = tc.message();
            if let Some(e) = ex {
                crate::webidl::worker::worker_classic::stamp_err_loc(tc, e, msg, None);
            }
            tc.reset();
            ex
        } else {
            None
        }
    };
    if let Some(prev) = prev_sw_inst {
        let _ = global.set_private(scope, sw_act_priv, prev);
    }
    if let Some(saved) = saved_inc {
        crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, saved);
    }

    let dur = date_now(scope, global) - now;
    let fv = v8::Boolean::new(scope, false);
    rec.set_index(scope, 8, fv.into());
    if dur > 2000.0 {
        let fn_s = idx_str_lossy(scope, rec, 1).unwrap_or_default();
        let short: String = fn_s.chars().take(100).collect();
        if let Some(cons) = prop_obj(scope, global, "console") {
            let msg = v8_str(
                scope,
                &format!("[PORT-SLOW] handler ran {}ms; fn={short}", dur as i64),
            );
            let _ = call_method(scope, cons, "error", &[msg.into()]);
        }
    }
    if let Some(e) = caught {
        if let Some(sw_inst) = prop_obj(scope, port, "__diting_swInst") {
            let wscope = prop_obj(scope, sw_inst, "scope");
            let wself = prop_obj(scope, sw_inst, "wself").or(wscope);
            let et = prop_obj(scope, sw_inst, "_et");
            let sw_url = prop_obj(scope, sw_inst, "shim")
                .and_then(|s| get_prop(scope, s, "_url"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            crate::webidl::worker::worker_classic::report_worker_exception(
                scope, global, wscope, wself, et, None, e, &sw_url,
            );
        } else {
            scope.throw_exception(e);
        }
    }
}

webidl_cb!(fn cb_mp_arm_run(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let (Some(port), Some(rec), Some(entry)) = (
        idx_obj(scope, ctx, 0),
        idx_arr(scope, ctx, 1),
        idx_obj(scope, ctx, 2),
    ) else {
        return None;
    };
    let my_gen = idx_i32(scope, ctx, 3).unwrap_or(0);
    let closed = idx_bool(scope, rec, 5);
    let cur_gen = prop_i32(scope, entry, "gen").unwrap_or(0);
    if closed || my_gen != cur_gen {
        return None;
    }
    if let Some(pend) = idx_arr(scope, rec, 7) {
        for i in 0..pend.length() {
            if crate::webidl::core::v8_util::own_index(scope, pend, i)
                .is_some_and(|v| v.strict_equals(entry.into()))
            {
                crate::webidl::core::v8_util::arr_splice_remove_one(scope, pend, i);
                break;
            }
        }
    }
    let owner_win = rec.get_index(scope, 10).and_then(as_obj);
    let owner_doc = rec.get_index(scope, 13).and_then(as_obj);
    if !crate::webidl::iframe::iframe_origin::is_win_doc_fully_active(
        scope, global, owner_win, owner_doc,
    ) {
        return None;
    }
    let is_err = prop_bool(scope, entry, "isError");
    let data = get_prop(scope, entry, "data").unwrap_or_else(|| v8::undefined(scope).into());
    let ports = get_prop(scope, entry, "ports").unwrap_or_else(|| v8::Array::new(scope, 0).into());
    if is_err {
        mp_fire_error(scope, global, port, rec);
    } else {
        mp_fire(scope, global, port, rec, data, ports);
    }
});

fn mp_arm_entry(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    entry: Local<'_, v8::Object>,
) {
    let gen = prop_i32(scope, entry, "gen").unwrap_or(0) + 1;
    set_prop_i32(scope, entry, "gen", gen);
    let since = prop_f64(scope, entry, "since").unwrap_or(0.0);
    if since == 0.0 {
        let now = date_now(scope, global);
        set_prop_f64(scope, entry, "since", now);
    }
    let ctx = v8::Array::new(scope, 4);
    ctx.set_index(scope, 0, port.into());
    ctx.set_index(scope, 1, rec.into());
    ctx.set_index(scope, 2, entry.into());
    let gv = v8::Integer::new(scope, gen);
    ctx.set_index(scope, 3, gv.into());
    let run_fn = mk_fn(scope, cb_mp_arm_run, "", 0, ctx.into());
    if let Some(deliver) = idx_fn(scope, rec, 0) {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = deliver.call(scope, undef, &[run_fn.into()]);
    }
}

fn mp_fire_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) {
    let inc_win = rec
        .get_index(scope, 10)
        .filter(|v| v.is_object() && !v.is_null() && !v.strict_equals(global.into()));
    let saved_inc = inc_win
        .map(|inc| crate::webidl::iframe::iframe_nav::swap_incumbent_window(scope, global, inc));
    {
        v8::tc_scope!(let tc, scope);
        if let Some(me_ctor) = prop_fn(tc, global, "MessageEvent") {
            let init = v8::Object::new(tc);
            let nl = v8::null(tc);
            set_prop(tc, init, "data", nl.into());
            let ty = v8_str(tc, "messageerror");
            if let Some(ev) = me_ctor.new_instance(tc, &[ty.into(), init.into()]) {
                if let Some(st) = crate::native::event::state_of(tc, ev) {
                    let t = v8::Boolean::new(tc, true);
                    st.set_index(tc, crate::native::event::S_TRUSTED, t.into());
                }
                let _ = call_method(tc, port, "dispatchEvent", &[ev.into()]);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    if let Some(saved) = saved_inc {
        crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, saved);
    }
}

pub(crate) fn mp_enqueue_error_on_port(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) {
    if idx_bool(scope, rec, 5) {
        return;
    }
    let nl: Local<v8::Value> = v8::null(scope).into();
    let empty_p: Local<v8::Value> = v8::Array::new(scope, 0).into();
    if !idx_bool(scope, rec, 4) {
        if let Some(q) = idx_arr(scope, rec, 6) {
            let triple = v8::Array::new(scope, 3);
            let tv = v8::Boolean::new(scope, true);
            triple.set_index(scope, 0, nl);
            triple.set_index(scope, 1, empty_p);
            triple.set_index(scope, 2, tv.into());
            let len = q.length();
            q.set_index(scope, len, triple.into());
        }
        return;
    }
    let entry = v8::Object::new(scope);
    let z = v8::Integer::new(scope, 0);
    set_prop(scope, entry, "data", nl);
    set_prop(scope, entry, "ports", empty_p);
    set_prop_bool(scope, entry, "isError", true);
    set_prop(scope, entry, "gen", z.into());
    set_prop(scope, entry, "since", z.into());
    if let Some(pend) = idx_arr(scope, rec, 7) {
        let len = pend.length();
        pend.set_index(scope, len, entry.into());
    }
    mp_arm_entry(scope, global, port, rec, entry);
}

fn mp_dispatch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    data: Local<'_, v8::Value>,
    ports: Local<'_, v8::Value>,
) {
    let entry = v8::Object::new(scope);
    let z = v8::Integer::new(scope, 0);
    set_prop(scope, entry, "data", data);
    set_prop(scope, entry, "ports", ports);
    set_prop(scope, entry, "gen", z.into());
    set_prop(scope, entry, "since", z.into());
    if let Some(pend) = idx_arr(scope, rec, 7) {
        let len = pend.length();
        pend.set_index(scope, len, entry.into());
    }
    mp_arm_entry(scope, global, port, rec, entry);
}

fn mp_enqueue(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    data: Local<'_, v8::Value>,
    ports: Local<'_, v8::Value>,
) {
    if idx_bool(scope, rec, 5) {
        return;
    }
    if !idx_bool(scope, rec, 4) {
        if let Some(q) = idx_arr(scope, rec, 6) {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, data);
            pair.set_index(scope, 1, ports);
            let len = q.length();
            q.set_index(scope, len, pair.into());
        }
        return;
    }
    mp_dispatch(scope, global, port, rec, data, ports);
}

fn mp_start(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) {
    if idx_bool(scope, rec, 4) {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 4, tv.into());
    let old_q = idx_arr(scope, rec, 6);
    let empty = v8::Array::new(scope, 0);
    rec.set_index(scope, 6, empty.into());
    if let Some(q) = old_q {
        for i in 0..q.length() {
            if let Some(item) = q.get_index(scope, i) {
                if let Some(pair) = as_arr(item) {
                    if pair
                        .get_index(scope, 2)
                        .is_some_and(|v| v.boolean_value(scope))
                    {
                        mp_enqueue_error_on_port(scope, global, port, rec);
                    } else {
                        let d = pair
                            .get_index(scope, 0)
                            .unwrap_or_else(|| v8::undefined(scope).into());
                        let p = pair
                            .get_index(scope, 1)
                            .unwrap_or_else(|| v8::Array::new(scope, 0).into());
                        mp_dispatch(scope, global, port, rec, d, p);
                    }
                } else {
                    let empty_p = v8::Array::new(scope, 0);
                    mp_dispatch(scope, global, port, rec, item, empty_p.into());
                }
            }
        }
    }
}

fn mp_recover_stalled(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    force: bool,
) -> u32 {
    if idx_bool(scope, rec, 5) || idx_bool(scope, rec, 8) {
        return 0;
    }
    let Some(pend) = idx_arr(scope, rec, 7) else {
        return 0;
    };
    let plen = pend.length();
    if plen == 0 {
        return 0;
    }
    let oldest_since = idx_obj(scope, pend, 0)
        .and_then(|e| get_prop(scope, e, "since"))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let now = date_now(scope, global);
    let has_onmsg = idx_bool(scope, rec, 1);
    let ms = v8_str(scope, "message");
    let has_lsn = priv_call(
        scope,
        global,
        b"diting#g:etHasListeners",
        &[port.into(), ms.into()],
    )
    .is_some_and(|v| v.boolean_value(scope));
    if !has_onmsg && !has_lsn {
        if force || now - oldest_since >= STALL_MS {
            set_prop_i32(scope, pend.into(), "length", 0);
        }
        return 0;
    }
    if !force && now - oldest_since < STALL_MS {
        return 0;
    }
    if !force {
        let qlen = if get_prop(scope, global, "__MT_STATE").is_some_and(|v| v.is_function()) {
            call_global(scope, global, "__MT_STATE", &[])
                .and_then(as_obj)
                .and_then(|o| get_prop(scope, o, "qlen"))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0)
        } else {
            0.0
        };
        let stalled = priv_call(scope, global, b"diting#g:mt_stalled", &[])
            .is_some_and(|v| v.boolean_value(scope));
        if qlen > 0.0 && !stalled {
            return 0;
        }
    }
    let mut entries = Vec::with_capacity(plen as usize);
    for i in 0..plen {
        if let Some(e) = idx_obj(scope, pend, i) {
            entries.push(e);
        }
    }
    for e in entries {
        mp_arm_entry(scope, global, port, rec, e);
    }
    plen
}

fn mp_port_sweep(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, slot: i32) {
    let Some(st) = mp_state(scope, global, slot) else {
        return;
    };
    let Some(reg) = idx_set(scope, st, 1) else {
        return;
    };
    let arr = reg.as_array(scope);
    let now = date_now(scope, global);
    let ms = v8_str(scope, "message");
    for i in 0..arr.length() {
        let Some(p) = idx_obj(scope, arr, i) else {
            continue;
        };
        let Some(rec) = mp_rec(scope, global, slot, p) else {
            continue;
        };
        let pend_len = idx_arr(scope, rec, 7).map(|a| a.length()).unwrap_or(0);
        if pend_len > 0 {
            let since = idx_arr(scope, rec, 7)
                .and_then(|a| a.get_index(scope, 0))
                .and_then(as_obj)
                .and_then(|e| get_prop(scope, e, "since"))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(now);
            if now - since > STALL_MS {
                let waited = now - since;
                let n = mp_recover_stalled(scope, global, p, rec, false);
                if n > 0 {
                    let fn_s = idx_str_lossy(scope, rec, 1).unwrap_or_default();
                    let short: String = fn_s.chars().take(120).collect();
                    if let Some(cons) = prop_obj(scope, global, "console") {
                        let msg = v8_str(
                            scope,
                            &format!(
                                "[PORT-RECOVER] re-armed {n} stalled message(s), waiting {}ms; fn={short}",
                                waited as i64
                            ),
                        );
                        let _ = call_method(scope, cons, "error", &[msg.into()]);
                    }
                }
            }
        }
        let closed = idx_bool(scope, rec, 5);
        let pend_len2 = idx_arr(scope, rec, 7).map(|a| a.length()).unwrap_or(0);
        let has_onmsg = idx_bool(scope, rec, 1);
        let has_lsn = priv_call(
            scope,
            global,
            b"diting#g:etHasListeners",
            &[p.into(), ms.into()],
        )
        .is_some_and(|v| v.boolean_value(scope));
        if closed || (pend_len2 == 0 && !has_onmsg && !has_lsn) {
            let _ = reg.delete(scope, p.into());
        }
    }
    if reg.size() == 0 && idx_bool(scope, st, 2) {
        if let Some(tid) = st.get_index(scope, 5).filter(|v| !v.is_null_or_undefined()) {
            let _ = call_global(scope, global, "clearInterval", &[tid]);
        }
        let fv = v8::Boolean::new(scope, false);
        let nv = v8::null(scope);
        st.set_index(scope, 2, fv.into());
        st.set_index(scope, 5, nv.into());
    }
}

webidl_cb!(fn cb_mp_ctor(scope, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let st = mp_state(scope, global, slot);
    let valid_mint = args.is_construct_call()
        && st
            .and_then(|s| s.get_index(scope, 4))
            .is_some_and(|m| args.get(0).strict_equals(m));
    if !valid_mint {
        crate::webidl::core::convert::throw_type_error(
            scope,
            "Failed to construct 'MessagePort': Illegal constructor",
        );
        return;
    }
    let deliver = if args.get(1).is_function() {
        args.get(1)
    } else {
        make_native_fn(scope, cb_mp_default_deliver, "", 1, None)
            .unwrap()
            .into()
    };
    let rec = v8::Array::new(scope, 14);
    let nv = v8::null(scope);
    let fv = v8::Boolean::new(scope, false);
    let q = v8::Array::new(scope, 0);
    let p = v8::Array::new(scope, 0);
    let z = v8::Number::new(scope, 0.0);
    let inc_win = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
        .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global));
    let inc = inc_win
        .map(Into::into)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let inc_doc: Local<v8::Value> = inc_win
        .and_then(|w| prop_obj(scope, w, "document"))
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    rec.set_index(scope, 0, deliver);
    rec.set_index(scope, 1, nv.into());
    rec.set_index(scope, 2, nv.into());
    rec.set_index(scope, 3, nv.into());
    rec.set_index(scope, 4, fv.into());
    rec.set_index(scope, 5, fv.into());
    rec.set_index(scope, 6, q.into());
    rec.set_index(scope, 7, p.into());
    rec.set_index(scope, 8, fv.into());
    rec.set_index(scope, 9, z.into());
    rec.set_index(scope, 10, inc);
    rec.set_index(scope, 11, fv.into());
    rec.set_index(scope, 12, nv.into());
    rec.set_index(scope, 13, inc_doc);
    if st.is_some() {
        priv_set(scope, args.this(), PRIV_MP_REC, rec.into());
    }
    set_prop(scope, args.this(), "_pending", p.into());
    rv.set(args.this().into());
});

webidl_cb!(fn cb_mp_on_get(scope, args, mut rv) {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 2, packed & 3);
    let global = scope.get_current_context().global(scope);
    let idx = match kind {
        1 => 2,
        2 => 12,
        _ => 1,
    };
    if let Some(v) = mp_rec(scope, global, slot, args.this()).and_then(|r| r.get_index(scope, idx))
    {
        rv.set(v);
    } else {
        rv.set_null();
    }
});

webidl_cb!(fn cb_mp_on_set(scope, args) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 2, packed & 3);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let rec = mp_rec(scope, global, slot, this)?;
    let val = args.get(0);
    // WebIDL EventHandler uses [LegacyTreatNonObjectAsNull]: functions and non-null
    // objects retain their identity, while primitives/null become null.
    let stored: Local<v8::Value> = if val.is_object() {
        if val.is_function() {
            crate::native::event_target::stamp_incumbent_on_handler(scope, val);
        }
        val
    } else {
        v8::null(scope).into()
    };
    let (idx, ev_name) = match kind {
        1 => (2, "messageerror"),
        2 => (12, "close"),
        _ => (1, "message"),
    };
    rec.set_index(scope, idx, stored);
    if kind == 0 {
        mp_start(scope, global, this, rec);
    }
    let listener_val: Local<v8::Value> = if stored.is_function() {
        stored
    } else {
        v8::null(scope).into()
    };
    crate::native::event_target::sync_on_handler_listener(scope, this, ev_name, listener_val);
});

pub(crate) fn close_port_internal(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
) {
    let Some(slot) = mp_slot_of(scope, global) else {
        return;
    };
    let Some(rec) = mp_rec(scope, global, slot, port) else {
        return;
    };
    crate::webidl::worker::worker_port_bc::notify_remote_port_close(scope, global, port);
    mp_close_rec(scope, global, slot, rec);
}

fn mp_close_rec(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    rec: Local<'_, v8::Array>,
) {
    if idx_bool(scope, rec, 5) {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    let nv = v8::null(scope);
    let q = v8::Array::new(scope, 0);
    let peer_opt = idx_obj(scope, rec, 3);
    rec.set_index(scope, 3, nv.into());
    rec.set_index(scope, 5, tv.into());
    rec.set_index(scope, 6, q.into());
    // Per HTML spec, closing a MessagePort detaches it (but NOT its entangled peer).
    rec.set_index(scope, 11, tv.into());
    if let Some(pend) = idx_arr(scope, rec, 7) {
        set_prop_i32(scope, pend.into(), "length", 0);
    }
    let Some(peer) = peer_opt else {
        return;
    };
    let Some(prec) = mp_rec(scope, global, slot, peer) else {
        return;
    };
    prec.set_index(scope, 3, nv.into());
}

webidl_cb!(fn cb_mp_method(scope, args) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 2, packed & 3);
    if kind == 0
        && !crate::webidl::finalize::finalize_ladders::check_min_args(
            scope,
            args.length(),
            1,
            "MessagePort",
            "postMessage",
        )
    {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let rec = mp_rec(scope, global, slot, this)?;
    match kind {
        // 0: postMessage(data, transferOrOptions)
        0 => {
            if args.length() < 1 {
                crate::webidl::core::convert::throw_type_error(
                    scope,
                    "Failed to execute 'postMessage' on 'MessagePort': 1 argument required, but only 0 present.",
                );
                return None;
            }
            let tx_opt = (args.length() >= 2).then(|| args.get(1));
            if crate::webidl::worker::worker_port_bc::try_remote_port_post_message(
                scope,
                global,
                this,
                rec,
                args.get(0),
                tx_opt,
            ) {
                return None;
            }
            let other_opt = idx_obj(scope, rec, 3);
            let mut doomed = false;
            if let Some(raw_tx) = tx_opt.filter(|v| v.is_object() && !v.is_null()) {
                if let Some(tx_obj) = as_obj(raw_tx) {
                    let check_arr = if tx_obj.is_array() {
                        Some(tx_obj)
                    } else {
                        prop_obj(scope, tx_obj, "transfer")
                    };
                    if let Some(arr) = check_arr.and_then(as_arr) {
                        for i in 0..arr.length() {
                            if let Some(item) = arr.get_index(scope, i) {
                                if item.strict_equals(this.into()) {
                                    crate::webidl::core::convert::throw_dom_exception(
                                        scope,
                                        "Failed to execute 'postMessage' on 'MessagePort': Port at index cannot be transferred.",
                                        "DataCloneError",
                                    );
                                    return None;
                                }
                                if other_opt.is_some_and(|o| item.strict_equals(o.into())) {
                                    doomed = true;
                                }
                            }
                        }
                    }
                }
            }
            let top_g =
                crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
                    .unwrap_or(global);
            let sender_win = rec
                .get_index(scope, 10)
                .filter(|v| v.is_object() && !v.is_null() && !v.strict_equals(top_g.into()))
                .and_then(as_obj);
            let receiver_win = other_opt
                .and_then(|o| mp_rec(scope, global, slot, o))
                .and_then(|orec| orec.get_index(scope, 10))
                .filter(|v| v.is_object() && !v.is_null() && !v.strict_equals(top_g.into()))
                .and_then(as_obj);
            let same_win = match (sender_win, receiver_win) {
                (None, None) => true,
                (Some(a), Some(b)) => a.strict_equals(b.into()),
                _ => false,
            };
            let cross_site = if same_win {
                false
            } else {
                let s_orig = crate::webidl::iframe::iframe_nav::window_origin(
                    scope, top_g, sender_win, "null",
                );
                let r_orig = crate::webidl::iframe::iframe_nav::window_origin(
                    scope,
                    top_g,
                    receiver_win,
                    "null",
                );
                !crate::worker_wire::stream_transfer::origins_same_site(&s_orig, &r_orig)
            };
            let (cloned, tx_ports, has_wasm) = crate::worker_wire::clone_in_realm_with_options(
                scope,
                global,
                args.get(0),
                tx_opt,
                true,
                receiver_win,
            )?;
            if doomed || idx_bool(scope, rec, 5) {
                return None;
            }
            let other = idx_obj(scope, rec, 3)?;
            if let Some(orec) = mp_rec(scope, global, slot, other) {
                if cross_site && has_wasm {
                    mp_enqueue_error_on_port(scope, global, other, orec);
                } else {
                    mp_enqueue(scope, global, other, orec, cloned, tx_ports.into());
                }
            }
        }
        // 1: start()
        1 => mp_start(scope, global, this, rec),
        // 2: close()
        2 => {
            crate::webidl::worker::worker_port_bc::notify_remote_port_close(scope, global, this);
            mp_close_rec(scope, global, slot, rec);
        }
        _ => {}
    }
});

fn new_port_pair_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    deliver: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    let st = mp_state(scope, global, slot)?;
    let mint = st.get_index(scope, 4)?;
    let mp_ctor =
        crate::webidl::worker::clone_helpers::sc_intrinsic_fn(scope, global, "MessagePort")?;
    let a = mp_ctor.new_instance(scope, &[mint, deliver])?;
    let b = mp_ctor.new_instance(scope, &[mint, deliver])?;
    if let (Some(ra), Some(rb)) = (
        mp_rec(scope, global, slot, a),
        mp_rec(scope, global, slot, b),
    ) {
        ra.set_index(scope, 3, b.into());
        rb.set_index(scope, 3, a.into());
    }
    if let Some(st) = mp_state(scope, global, slot) {
        if let Some(reg) = idx_set(scope, st, 1) {
            let _ = reg.add(scope, a.into());
            let _ = reg.add(scope, b.into());
        }
        if !idx_bool(scope, st, 2) {
            let tv = v8::Boolean::new(scope, true);
            st.set_index(scope, 2, tv.into());
            let sv: Local<v8::Value> = v8::Integer::new(scope, slot).into();
            let sweep_fn = mk_fn(scope, cb_mp_interval_sweep, "", 0, sv);
            let ms = v8::Integer::new(scope, 5000);
            if let Some(tid) =
                call_global(scope, global, "setInterval", &[sweep_fn.into(), ms.into()])
            {
                st.set_index(scope, 5, tid);
            }
        }
    }
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, a.into());
    pair.set_index(scope, 1, b.into());
    Some(pair)
}

pub(crate) fn stamp_port_owner_win(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) {
    let top_g = crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
        .unwrap_or_else(|| Local::new(scope, global));
    let Some(slot) = mp_slot_of(scope, top_g) else {
        return;
    };
    let Some(rec) = mp_rec(scope, top_g, slot, port) else {
        return;
    };
    rec.set_index(scope, 10, win.into());
    let doc_v: Local<v8::Value> = prop_obj(scope, win, "document")
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    rec.set_index(scope, 13, doc_v);
}

/// Create an internal entangled `(port1, port2)` pair for in-realm stream
/// transfer, stamping each port's owning window (`win1` / `win2`) so
/// cross-site `WebAssembly.Module` deserialization errors fire `messageerror`.
pub(crate) fn create_internal_port_pair<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win1: Option<Local<'_, v8::Object>>,
    win2: Option<Local<'_, v8::Object>>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let top_g = crate::webidl::iframe::iframe_context::top_global_for_child_global(scope, global)
        .unwrap_or_else(|| Local::new(scope, global));
    let slot = mp_slot_of(scope, top_g)?;
    let deliver = if get_prop(scope, top_g, "_runAsMacrotask").is_some_and(|v| v.is_function()) {
        make_native_fn(scope, cb_mp_macrotask_deliver, "", 1, None)?
    } else {
        make_native_fn(scope, cb_mp_default_deliver, "", 1, None)?
    };
    let pair = new_port_pair_impl(scope, top_g, slot, deliver.into())?;
    let p1 = idx_obj(scope, pair, 0)?;
    let p2 = idx_obj(scope, pair, 1)?;
    let set_owner = |sc: &mut v8::PinScope<'_, '_>,
                     p: Local<'_, v8::Object>,
                     w_opt: Option<Local<'_, v8::Object>>| {
        if let Some(rec) = mp_rec(sc, top_g, slot, p) {
            if let Some(w) = w_opt {
                rec.set_index(sc, 10, w.into());
                let doc_v: Local<v8::Value> = prop_obj(sc, w, "document")
                    .map(Into::into)
                    .unwrap_or_else(|| v8::null(sc).into());
                rec.set_index(sc, 13, doc_v);
            } else {
                rec.set_index(sc, 10, v8::undefined(sc).into());
                rec.set_index(sc, 13, v8::null(sc).into());
            }
        }
    };
    set_owner(scope, p1, win1);
    set_owner(scope, p2, win2);
    Some((p1, p2))
}

webidl_cb!(fn cb_mp_new_pair(scope, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let deliver = if args.get(0).is_function() {
        args.get(0)
    } else if get_prop(scope, global, "_runAsMacrotask").is_some_and(|v| v.is_function()) {
        make_native_fn(scope, cb_mp_macrotask_deliver, "", 1, None)
            .map(Into::into)
            .unwrap_or_else(|| args.get(0))
    } else {
        args.get(0)
    };
    rv_opt(&mut rv, new_port_pair_impl(scope, global, slot, deliver));
});

webidl_cb!(fn cb_mc_ctor(scope, args, mut rv) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let deliver = make_native_fn(scope, cb_mp_macrotask_deliver, "", 1, None).unwrap();
    let pair = new_port_pair_impl(scope, global, slot, deliver.into())?;
    let this = args.this();
    if let Some(ps) =
        Some(crate::webidl::core::runtime_shims::ensure_lift_slot(scope, this))
    {
        if let Some(p1) = pair.get_index(scope, 0) {
            set_prop(scope, ps, "port1", p1);
        }
        if let Some(p2) = pair.get_index(scope, 1) {
            set_prop(scope, ps, "port2", p2);
        }
    }
    rv.set(this.into());
});

webidl_cb!(fn cb_mp_sweep(scope, args) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    mp_port_sweep(scope, global, slot);
});

webidl_cb!(fn cb_mp_interval_sweep(scope, args) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    mp_port_sweep(scope, global, slot);
});

fn recover_stalled_ports_for_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Array>> {
    let st = mp_state(scope, global, slot)?;
    if let Some(reg) = idx_set(scope, st, 1) {
        let arr = reg.as_array(scope);
        for i in 0..arr.length() {
            if let Some(p) = idx_obj(scope, arr, i) {
                if let Some(rec) = mp_rec(scope, global, slot, p) {
                    v8::tc_scope!(let tc, scope);
                    let _ = mp_recover_stalled(tc, global, p, rec, true);
                }
            }
        }
    }
    Some(st)
}

pub(crate) fn recover_stalled_ports_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some(slot) = mp_slot_of(scope, global) {
        let _ = recover_stalled_ports_for_slot(scope, global, slot);
    }
}

webidl_cb!(fn cb_mp_recover_wrap(scope, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if let Some(st) = recover_stalled_ports_for_slot(scope, global, slot) {
        if let Some(orig) = idx_fn(scope, st, 3) {
            let mut a = Vec::with_capacity(args.length() as usize);
            for i in 0..args.length() {
                a.push(args.get(i));
            }
            rv_opt(&mut rv, orig.call(scope, args.this().into(), &a));
        }
    }
});

pub fn install_message_port(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let state = v8::Array::new(scope, 6);
    let reg = v8::Set::new(scope);
    let fv = v8::Boolean::new(scope, false);
    let orig_rec = priv_get(scope, global, b"diting#g:mt_recover_termination")
        .filter(|v| v.is_function())
        .unwrap_or_else(|| v8::null(scope).into());
    let mint = v8::Object::new(scope);
    state.set_index(scope, 0, v8::null(scope).into());
    state.set_index(scope, 1, reg.into());
    state.set_index(scope, 2, fv.into());
    state.set_index(scope, 3, orig_rec);
    state.set_index(scope, 4, mint.into());
    state.set_index(scope, 5, v8::null(scope).into());
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();
    let priv_k = mp_slot_priv_key(scope);
    let _ = global.set_private(scope, priv_k, slot_v);

    let mp_ctor = mk_ctor(scope, cb_mp_ctor, "MessagePort", 0, slot_v);
    let mp_proto = prop_obj(scope, mp_ctor.into(), "prototype").unwrap();

    let d_om: Local<v8::Value> = v8::Integer::new(scope, slot << 2).into();
    let d_ome: Local<v8::Value> = v8::Integer::new(scope, (slot << 2) | 1).into();
    def_acc_data(
        scope,
        mp_proto,
        "onmessage",
        cb_mp_on_get,
        Some(cb_mp_on_set),
        Some(d_om),
    );
    def_acc_data(
        scope,
        mp_proto,
        "onmessageerror",
        cb_mp_on_get,
        Some(cb_mp_on_set),
        Some(d_ome),
    );
    for (name, len, k) in [("postMessage", 1, 0), ("start", 0, 1), ("close", 0, 2)] {
        let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 2) | k).into();
        let f = mk_fn(scope, cb_mp_method, name, len, d);
        set_prop(scope, mp_proto, name, f.into());
    }
    if let Some(oc) = prop_obj(scope, global, "Object") {
        let sym = v8::Symbol::get_to_string_tag(scope);
        let desc = v8::Object::new(scope);
        let tv = v8::Boolean::new(scope, true);
        set_prop_str(scope, desc, "value", "MessagePort");
        set_prop(scope, desc, "configurable", tv.into());
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[mp_proto.into(), sym.into(), desc.into()],
        );
    }

    let mc_ctor = mk_ctor(scope, cb_mc_ctor, "MessageChannel", 0, slot_v);
    set_prop(scope, global, "MessageChannel", mc_ctor.into());
    set_prop(scope, global, "MessagePort", mp_ctor.into());
    let _ = call_global(scope, global, "_markNative", &[mp_ctor.into()]);
    let _ = call_global(scope, global, "_markNative", &[mc_ctor.into()]);

    let sweep_fn = mk_fn(scope, cb_mp_sweep, "", 0, slot_v);
    set_prop(scope, global, "__ditingPortSweep", sweep_fn.into());

    if !orig_rec.is_null() {
        let wrap = mk_fn(scope, cb_mp_recover_wrap, "", 0, slot_v);
        priv_set(
            scope,
            global,
            b"diting#g:mt_recover_termination",
            wrap.into(),
        );
    }

    let pair_fn = mk_fn(scope, cb_mp_new_pair, "_newPortPair", 1, slot_v);
    install_hidden_val(scope, global, "_newPortPair", pair_fn.into());
}
