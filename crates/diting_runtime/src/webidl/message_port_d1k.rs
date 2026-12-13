//! Phase D1k: Native `MessagePort` / `MessageChannel` with #237 at-least-once delivery recovery.
//!
//! Replaces: `message_port.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::clone_worker_d1h::structured_clone_with_transfer_ports;
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm, read_patch_slot};

pub(crate) fn message_port_d1k_external_refs() -> [RawCb; 12] {
    [
        cb_mp_ctor,
        cb_mp_on_get,
        cb_mp_on_set,
        cb_mp_method,
        cb_mc_ctor,
        cb_mp_default_deliver,
        cb_mp_macrotask_deliver,
        cb_mp_arm_run,
        cb_mp_new_pair,
        cb_mp_sweep,
        cb_mp_recover_wrap,
        cb_mp_interval_sweep,
    ]
}

const STALL_MS: f64 = 5000.0;

// Shared state slot layout (Array len 5):
// 0: port_state WeakMap (MessagePort -> Array[deliver, onmessage, onmessageerror, other, started, closed, queue, pending, inflight, inflightT, incWin, neutered])
// 1: port_reg Set (live MessagePort instances)
// 2: sweep_armed (Boolean)
// 3: orig_recover (Function | Null)
// 4: mint_tok Object (unforgeable internal constructor token)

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

fn mp_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Array>> {
    read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

fn mp_rec<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    port: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let wm = mp_state(scope, global, slot)?
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    wm_get(scope, wm, port.into()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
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
    rec.get_index(scope, 11)
        .is_some_and(|v| v.boolean_value(scope))
}

pub(crate) use super::worker_port_bc_d1r::{
    bridge_ports_for_cross_thread_transfer, materialize_cross_thread_port,
};

pub(super) fn mp_rec_for_port<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let slot = mp_slot_of(scope, global)?;
    mp_rec(scope, global, slot, port)
}

pub(super) fn mp_unregister_port(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
) {
    if let Some(reg) = mp_slot_of(scope, global)
        .and_then(|slot| mp_state(scope, global, slot))
        .and_then(|st| st.get_index(scope, 1))
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = reg.delete(scope, port.into());
    }
}

pub(super) fn mp_mint_fresh_port<'s>(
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
    let mp_ctor = get_prop(scope, global, "MessagePort")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let port = mp_ctor.new_instance(scope, &[mint, deliver])?;
    if let Some(reg) = st
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = reg.add(scope, port.into());
    }
    Some(port)
}

pub(super) fn mp_enqueue_on_port(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    data: Local<'_, v8::Value>,
    ports: Local<'_, v8::Value>,
) {
    mp_enqueue(scope, global, port, rec, data, ports);
}

pub(super) fn mp_schedule_remote_close_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
) {
    if rec
        .get_index(scope, 5)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    if let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ty = v8_str(scope, "close");
        if let Some(ev) = ev_ctor.new_instance(scope, &[ty.into()]) {
            if let Some(st) = crate::native::event::state_of(scope, ev) {
                st.set_index(scope, crate::native::event::S_TRUSTED, tv.into());
            }
            if let Some(dis_fn) = get_prop(scope, port, "dispatchEvent")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(bound) = call_method(scope, dis_fn, "bind", &[port.into(), ev.into()]) {
                    if let Some(deliver) = rec
                        .get_index(scope, 0)
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        let undef: Local<v8::Value> = v8::undefined(scope).into();
                        let _ = deliver.call(scope, undef, &[bound]);
                    }
                }
            }
        }
    }
}

pub(super) fn mint_transferred_port<'s>(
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
    let mp_ctor = get_prop(scope, global, "MessagePort")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    mp_ctor.new_instance(scope, &[mint, deliver])
}

pub(super) fn commit_port_transfers<'s>(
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
    let reg = st
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok());

    // Snapshot each old port's target peer before mutating any records,
    // handling simultaneous transfer of both entangled ends.
    let mut resolved_peers: Vec<Option<Local<'s, v8::Object>>> = Vec::with_capacity(pairs.len());
    for (old_p, _) in pairs {
        let old_peer = mp_rec(scope, global, slot, *old_p)
            .and_then(|r| r.get_index(scope, 3))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
        if let Some(old_q) = old_rec
            .get_index(scope, 6)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            for i in 0..old_q.length() {
                if let Some(item) = old_q.get_index(scope, i) {
                    new_q.set_index(scope, qidx, item);
                    qidx += 1;
                }
            }
        }
        if let Some(old_pend) = old_rec
            .get_index(scope, 7)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            for i in 0..old_pend.length() {
                if let Some(entry) = old_pend
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    // Invalidate old scheduled arm and move payload to new unstarted queue.
                    let g = get_prop(scope, entry, "gen")
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(0)
                        + 1;
                    let gv = v8::Integer::new(scope, g);
                    set_prop(scope, entry, "gen", gv.into());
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
            let z = v8::Integer::new(scope, 0);
            set_prop(scope, old_pend.into(), "length", z.into());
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

fn date_now(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    get_prop(scope, global, "Date")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| call_method(scope, d, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

unsafe extern "C" fn cb_mp_default_deliver(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(pctor) =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(p) = call_method(scope, pctor, "resolve", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, p, "then", &[args.get(0)]);
        }
    }
}

unsafe extern "C" fn cb_mp_macrotask_deliver(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let _ = call_global(scope, global, "_runAsMacrotask", &[args.get(0)]);
}

fn mp_fire(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    data: Local<'_, v8::Value>,
    ports: Local<'_, v8::Value>,
) {
    let now = date_now(scope, global);
    if rec
        .get_index(scope, 8)
        .is_some_and(|v| v.boolean_value(scope))
    {
        let t0 = rec
            .get_index(scope, 9)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(now);
        let fn_s = rec
            .get_index(scope, 1)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let short: String = fn_s.chars().take(100).collect();
        if let Some(cons) =
            get_prop(scope, global, "console").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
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
    let saved_inc =
        inc_win.map(|inc| super::iframe_nav_d1n::swap_incumbent_window(scope, global, inc));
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
        if let Some(me_ctor) = get_prop(tc, global, "MessageEvent")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let init = v8::Object::new(tc);
            if data.is_undefined() {
                let raw_t = v8::Boolean::new(tc, true);
                set_prop(tc, init, "__rawUndefinedData", raw_t.into());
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
                super::worker_classic_d1m::stamp_err_loc(tc, e, msg, None);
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
        super::iframe_nav_d1n::restore_incumbent_window(scope, global, saved);
    }

    let dur = date_now(scope, global) - now;
    let fv = v8::Boolean::new(scope, false);
    rec.set_index(scope, 8, fv.into());
    if dur > 2000.0 {
        let fn_s = rec
            .get_index(scope, 1)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let short: String = fn_s.chars().take(100).collect();
        if let Some(cons) =
            get_prop(scope, global, "console").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let msg = v8_str(
                scope,
                &format!("[PORT-SLOW] handler ran {}ms; fn={short}", dur as i64),
            );
            let _ = call_method(scope, cons, "error", &[msg.into()]);
        }
    }
    if let Some(e) = caught {
        if let Some(sw_inst) = get_prop(scope, port, "__diting_swInst")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let wscope = get_prop(scope, sw_inst, "scope")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let wself = get_prop(scope, sw_inst, "wself")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .or(wscope);
            let et =
                get_prop(scope, sw_inst, "_et").and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let sw_url = get_prop(scope, sw_inst, "shim")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|s| get_prop(scope, s, "_url"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            super::worker_classic_d1m::report_worker_exception(
                scope, global, wscope, wself, et, None, e, &sw_url,
            );
        } else {
            scope.throw_exception(e);
        }
    }
}

unsafe extern "C" fn cb_mp_arm_run(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(port), Some(rec), Some(entry)) = (
        ctx.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        ctx.get_index(scope, 1)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        ctx.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let my_gen = ctx
        .get_index(scope, 3)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let closed = rec
        .get_index(scope, 5)
        .is_some_and(|v| v.boolean_value(scope));
    let cur_gen = get_prop(scope, entry, "gen")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if closed || my_gen != cur_gen {
        return;
    }
    if let Some(pend) = rec
        .get_index(scope, 7)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..pend.length() {
            if pend
                .get_index(scope, i)
                .is_some_and(|v| v.strict_equals(entry.into()))
            {
                let iv = v8::Integer::new_from_unsigned(scope, i);
                let one = v8::Integer::new(scope, 1);
                let _ = call_method(scope, pend.into(), "splice", &[iv.into(), one.into()]);
                break;
            }
        }
    }
    let data = get_prop(scope, entry, "data").unwrap_or_else(|| v8::undefined(scope).into());
    let ports = get_prop(scope, entry, "ports").unwrap_or_else(|| v8::Array::new(scope, 0).into());
    mp_fire(scope, global, port, rec, data, ports);
}

fn mp_arm_entry(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    port: Local<'_, v8::Object>,
    rec: Local<'_, v8::Array>,
    entry: Local<'_, v8::Object>,
) {
    let gen = get_prop(scope, entry, "gen")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        + 1;
    let gv = v8::Integer::new(scope, gen);
    set_prop(scope, entry, "gen", gv.into());
    let since = get_prop(scope, entry, "since")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if since == 0.0 {
        let now = date_now(scope, global);
        let nv = v8::Number::new(scope, now);
        set_prop(scope, entry, "since", nv.into());
    }
    let ctx = v8::Array::new(scope, 4);
    ctx.set_index(scope, 0, port.into());
    ctx.set_index(scope, 1, rec.into());
    ctx.set_index(scope, 2, entry.into());
    ctx.set_index(scope, 3, gv.into());
    let run_fn = mk_fn(scope, cb_mp_arm_run, "", 0, ctx.into());
    if let Some(deliver) = rec
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = deliver.call(scope, undef, &[run_fn.into()]);
    }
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
    if let Some(pend) = rec
        .get_index(scope, 7)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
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
    if rec
        .get_index(scope, 5)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    if !rec
        .get_index(scope, 4)
        .is_some_and(|v| v.boolean_value(scope))
    {
        if let Some(q) = rec
            .get_index(scope, 6)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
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
    if rec
        .get_index(scope, 4)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    rec.set_index(scope, 4, tv.into());
    let old_q = rec
        .get_index(scope, 6)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let empty = v8::Array::new(scope, 0);
    rec.set_index(scope, 6, empty.into());
    if let Some(q) = old_q {
        for i in 0..q.length() {
            if let Some(item) = q.get_index(scope, i) {
                if let Ok(pair) = Local::<v8::Array>::try_from(item) {
                    let d = pair
                        .get_index(scope, 0)
                        .unwrap_or_else(|| v8::undefined(scope).into());
                    let p = pair
                        .get_index(scope, 1)
                        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
                    mp_dispatch(scope, global, port, rec, d, p);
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
    if rec
        .get_index(scope, 5)
        .is_some_and(|v| v.boolean_value(scope))
        || rec
            .get_index(scope, 8)
            .is_some_and(|v| v.boolean_value(scope))
    {
        return 0;
    }
    let Some(pend) = rec
        .get_index(scope, 7)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return 0;
    };
    let plen = pend.length();
    if plen == 0 {
        return 0;
    }
    let oldest_since = pend
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|e| get_prop(scope, e, "since"))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let now = date_now(scope, global);
    let has_onmsg = rec
        .get_index(scope, 1)
        .is_some_and(|v| v.boolean_value(scope));
    let has_lsn =
        if get_prop(scope, global, "__diting_etHasListeners").is_some_and(|v| v.is_function()) {
            let ms = v8_str(scope, "message");
            call_global(
                scope,
                global,
                "__diting_etHasListeners",
                &[port.into(), ms.into()],
            )
            .is_some_and(|v| v.boolean_value(scope))
        } else {
            false
        };
    if !has_onmsg && !has_lsn {
        if force || now - oldest_since >= STALL_MS {
            let z = v8::Integer::new(scope, 0);
            set_prop(scope, pend.into(), "length", z.into());
        }
        return 0;
    }
    if !force && now - oldest_since < STALL_MS {
        return 0;
    }
    if !force {
        let qlen = if get_prop(scope, global, "__MT_STATE").is_some_and(|v| v.is_function()) {
            call_global(scope, global, "__MT_STATE", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|o| get_prop(scope, o, "qlen"))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0)
        } else {
            0.0
        };
        let stalled = get_prop(scope, global, "__diting_mt_stalled")
            .is_some_and(|v| v.is_function())
            && call_global(scope, global, "__diting_mt_stalled", &[])
                .is_some_and(|v| v.boolean_value(scope));
        if qlen > 0.0 && !stalled {
            return 0;
        }
    }
    let mut entries = Vec::with_capacity(plen as usize);
    for i in 0..plen {
        if let Some(e) = pend
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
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
    let Some(reg) = st
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    let arr = reg.as_array(scope);
    let now = date_now(scope, global);
    let ms = v8_str(scope, "message");
    for i in 0..arr.length() {
        let Some(p) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(rec) = mp_rec(scope, global, slot, p) else {
            continue;
        };
        let pend_len = rec
            .get_index(scope, 7)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .map(|a| a.length())
            .unwrap_or(0);
        if pend_len > 0 {
            let since = rec
                .get_index(scope, 7)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|a| a.get_index(scope, 0))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|e| get_prop(scope, e, "since"))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(now);
            if now - since > STALL_MS {
                let waited = now - since;
                let n = mp_recover_stalled(scope, global, p, rec, false);
                if n > 0 {
                    let fn_s = rec
                        .get_index(scope, 1)
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let short: String = fn_s.chars().take(120).collect();
                    if let Some(cons) = get_prop(scope, global, "console")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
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
        let closed = rec
            .get_index(scope, 5)
            .is_some_and(|v| v.boolean_value(scope));
        let pend_len2 = rec
            .get_index(scope, 7)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .map(|a| a.length())
            .unwrap_or(0);
        let has_onmsg = rec
            .get_index(scope, 1)
            .is_some_and(|v| v.boolean_value(scope));
        let has_lsn = call_global(
            scope,
            global,
            "__diting_etHasListeners",
            &[p.into(), ms.into()],
        )
        .is_some_and(|v| v.boolean_value(scope));
        if closed || (pend_len2 == 0 && !has_onmsg && !has_lsn) {
            let _ = reg.delete(scope, p.into());
        }
    }
}

unsafe extern "C" fn cb_mp_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let st = mp_state(scope, global, slot);
    let valid_mint = args.is_construct_call()
        && st
            .and_then(|s| s.get_index(scope, 4))
            .is_some_and(|m| args.get(0).strict_equals(m));
    if !valid_mint {
        super::convert::throw_type_error(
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
    let rec = v8::Array::new(scope, 13);
    let nv = v8::null(scope);
    let fv = v8::Boolean::new(scope, false);
    let q = v8::Array::new(scope, 0);
    let p = v8::Array::new(scope, 0);
    let z = v8::Number::new(scope, 0.0);
    let inc = super::iframe_nav_d1n::active_incumbent_window(scope, global)
        .map(Into::into)
        .unwrap_or_else(|| v8::undefined(scope).into());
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
    if let Some(wm) = st
        .and_then(|s| s.get_index(scope, 0))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        wm_set(scope, wm, args.this().into(), rec.into());
    }
    set_prop(scope, args.this(), "_pending", p.into());
    rv.set(args.this().into());
}

unsafe extern "C" fn cb_mp_on_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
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
        rv.set(v8::null(scope).into());
    }
}

unsafe extern "C" fn cb_mp_on_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 2, packed & 3);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(rec) = mp_rec(scope, global, slot, this) else {
        return;
    };
    let val = args.get(0);
    // WebIDL EventHandler uses [LegacyTreatNonObjectAsNull]: functions and non-null
    // objects retain their identity, while primitives/null become null.
    let stored: Local<v8::Value> = if val.is_object() {
        if val.is_function() {
            crate::native::event_target::stamp_incumbent_on_handler(scope, val);
            if let Some(inc) = super::iframe_nav_d1n::active_incumbent_window(scope, global) {
                rec.set_index(scope, 10, inc.into());
            }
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
}

pub(super) fn close_port_internal(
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
    super::worker_port_bc_d1r::notify_remote_port_close(scope, global, port);
    mp_close_rec(scope, global, slot, rec);
}

fn mp_close_rec(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    rec: Local<'_, v8::Array>,
) {
    if rec
        .get_index(scope, 5)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    let nv = v8::null(scope);
    let q = v8::Array::new(scope, 0);
    let peer_opt = rec
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    rec.set_index(scope, 3, nv.into());
    rec.set_index(scope, 5, tv.into());
    rec.set_index(scope, 6, q.into());
    if let Some(pend) = rec
        .get_index(scope, 7)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let z = v8::Integer::new(scope, 0);
        set_prop(scope, pend.into(), "length", z.into());
    }
    let Some(peer) = peer_opt else {
        return;
    };
    let Some(prec) = mp_rec(scope, global, slot, peer) else {
        return;
    };
    prec.set_index(scope, 3, nv.into());
    if prec
        .get_index(scope, 5)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    if let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ty = v8_str(scope, "close");
        if let Some(ev) = ev_ctor.new_instance(scope, &[ty.into()]) {
            if let Some(st) = crate::native::event::state_of(scope, ev) {
                st.set_index(scope, crate::native::event::S_TRUSTED, tv.into());
            }
            if let Some(dis_fn) = get_prop(scope, peer, "dispatchEvent")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(bound) = call_method(scope, dis_fn, "bind", &[peer.into(), ev.into()]) {
                    if let Some(deliver) = prec
                        .get_index(scope, 0)
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                    {
                        let undef: Local<v8::Value> = v8::undefined(scope).into();
                        let _ = deliver.call(scope, undef, &[bound]);
                    }
                }
            }
        }
    }
}

unsafe extern "C" fn cb_mp_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 2, packed & 3);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let Some(rec) = mp_rec(scope, global, slot, this) else {
        return;
    };
    match kind {
        // 0: postMessage(data, transferOrOptions)
        0 => {
            if args.length() < 1 {
                super::convert::throw_type_error(
                    scope,
                    "Failed to execute 'postMessage' on 'MessagePort': 1 argument required, but only 0 present.",
                );
                return;
            }
            let tx_opt = (args.length() >= 2).then(|| args.get(1));
            if super::worker_port_bc_d1r::try_remote_port_post_message(
                scope,
                global,
                this,
                rec,
                args.get(0),
                tx_opt,
            ) {
                return;
            }
            let other_opt = rec
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if let Some(raw_tx) = tx_opt.filter(|v| v.is_object() && !v.is_null()) {
                if let Ok(tx_obj) = Local::<v8::Object>::try_from(raw_tx) {
                    let check_arr = if tx_obj.is_array() {
                        Some(tx_obj)
                    } else {
                        get_prop(scope, tx_obj, "transfer")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    };
                    if let Some(arr) = check_arr.and_then(|o| Local::<v8::Array>::try_from(o).ok())
                    {
                        for i in 0..arr.length() {
                            if let Some(item) = arr.get_index(scope, i) {
                                if item.strict_equals(this.into())
                                    || other_opt.is_some_and(|o| item.strict_equals(o.into()))
                                {
                                    super::convert::throw_dom_exception(
                                        scope,
                                        "Failed to execute 'postMessage' on 'MessagePort': Port at index cannot be transferred.",
                                        "DataCloneError",
                                    );
                                    return;
                                }
                            }
                        }
                    }
                }
            }
            let Some((cloned, tx_ports)) =
                structured_clone_with_transfer_ports(scope, global, args.get(0), tx_opt, true)
            else {
                return;
            };
            if rec
                .get_index(scope, 5)
                .is_some_and(|v| v.boolean_value(scope))
            {
                return;
            }
            let Some(other) = rec
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            if let Some(orec) = mp_rec(scope, global, slot, other) {
                mp_enqueue(scope, global, other, orec, cloned, tx_ports.into());
            }
        }
        // 1: start()
        1 => mp_start(scope, global, this, rec),
        // 2: close()
        2 => {
            super::worker_port_bc_d1r::notify_remote_port_close(scope, global, this);
            mp_close_rec(scope, global, slot, rec);
        }
        _ => {}
    }
}

fn new_port_pair_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    deliver: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    let st = mp_state(scope, global, slot)?;
    let mint = st.get_index(scope, 4)?;
    let mp_ctor = get_prop(scope, global, "MessagePort")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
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
        if let Some(reg) = st
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        {
            let _ = reg.add(scope, a.into());
            let _ = reg.add(scope, b.into());
        }
        if !st
            .get_index(scope, 2)
            .is_some_and(|v| v.boolean_value(scope))
        {
            let tv = v8::Boolean::new(scope, true);
            st.set_index(scope, 2, tv.into());
            let sv: Local<v8::Value> = v8::Integer::new(scope, slot).into();
            let sweep_fn = mk_fn(scope, cb_mp_interval_sweep, "", 0, sv);
            let ms = v8::Integer::new(scope, 5000);
            let _ = call_global(scope, global, "setInterval", &[sweep_fn.into(), ms.into()]);
        }
    }
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, a.into());
    pair.set_index(scope, 1, b.into());
    Some(pair)
}

unsafe extern "C" fn cb_mp_new_pair(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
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
    if let Some(pair) = new_port_pair_impl(scope, global, slot, deliver) {
        rv.set(pair.into());
    }
}

unsafe extern "C" fn cb_mc_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let deliver = make_native_fn(scope, cb_mp_macrotask_deliver, "", 1, None).unwrap();
    let Some(pair) = new_port_pair_impl(scope, global, slot, deliver.into()) else {
        return;
    };
    let this = args.this();
    if let Some(ps) = call_global(scope, global, "__diting_liftSlot", &[this.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(p1) = pair.get_index(scope, 0) {
            set_prop(scope, ps, "port1", p1);
        }
        if let Some(p2) = pair.get_index(scope, 1) {
            set_prop(scope, ps, "port2", p2);
        }
    }
    rv.set(this.into());
}

unsafe extern "C" fn cb_mp_sweep(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    mp_port_sweep(scope, global, slot);
}

unsafe extern "C" fn cb_mp_interval_sweep(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    mp_port_sweep(scope, global, slot);
}

unsafe extern "C" fn cb_mp_recover_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if let Some(st) = mp_state(scope, global, slot) {
        if let Some(reg) = st
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        {
            let arr = reg.as_array(scope);
            for i in 0..arr.length() {
                if let Some(p) = arr
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(rec) = mp_rec(scope, global, slot, p) {
                        v8::tc_scope!(let tc, scope);
                        let _ = mp_recover_stalled(tc, global, p, rec, true);
                    }
                }
            }
        }
        if let Some(orig) = st
            .get_index(scope, 3)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let mut a = Vec::with_capacity(args.length() as usize);
            for i in 0..args.length() {
                a.push(args.get(i));
            }
            if let Some(res) = orig.call(scope, args.this().into(), &a) {
                rv.set(res);
            }
        }
    }
}

pub fn install_message_port(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let state = v8::Array::new(scope, 5);
    let wm = new_wm(scope, global).unwrap();
    let reg = v8::Set::new(scope);
    let fv = v8::Boolean::new(scope, false);
    let orig_rec = get_prop(scope, global, "__diting_mt_recover_termination")
        .filter(|v| v.is_function())
        .unwrap_or_else(|| v8::null(scope).into());
    let mint = v8::Object::new(scope);
    state.set_index(scope, 0, wm.into());
    state.set_index(scope, 1, reg.into());
    state.set_index(scope, 2, fv.into());
    state.set_index(scope, 3, orig_rec);
    state.set_index(scope, 4, mint.into());
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();
    let priv_k = mp_slot_priv_key(scope);
    let _ = global.set_private(scope, priv_k, slot_v);

    let mp_ctor = mk_ctor(scope, cb_mp_ctor, "MessagePort", 0, slot_v);
    let mp_proto = get_prop(scope, mp_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();

    let d_om: Local<v8::Value> = v8::Integer::new(scope, slot << 2).into();
    let d_ome: Local<v8::Value> = v8::Integer::new(scope, (slot << 2) | 1).into();
    let d_ocl: Local<v8::Value> = v8::Integer::new(scope, (slot << 2) | 2).into();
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
    def_acc_data(
        scope,
        mp_proto,
        "onclose",
        cb_mp_on_get,
        Some(cb_mp_on_set),
        Some(d_ocl),
    );
    for (name, len, k) in [("postMessage", 1, 0), ("start", 0, 1), ("close", 0, 2)] {
        let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 2) | k).into();
        let f = mk_fn(scope, cb_mp_method, name, len, d);
        set_prop(scope, mp_proto, name, f.into());
    }
    if let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let sym = v8::Symbol::get_to_string_tag(scope);
        let desc = v8::Object::new(scope);
        let tv = v8::Boolean::new(scope, true);
        let s = v8_str(scope, "MessagePort");
        set_prop(scope, desc, "value", s.into());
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
        set_prop(
            scope,
            global,
            "__diting_mt_recover_termination",
            wrap.into(),
        );
    }

    let pair_fn = mk_fn(scope, cb_mp_new_pair, "_newPortPair", 1, slot_v);
    install_hidden_val(scope, global, "_newPortPair", pair_fn.into());
}
