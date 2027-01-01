//! Native Rust origin/`StorageKey`-partitioned `BroadcastChannel`
//! (split out of `async_shims_d1d.rs`; `ResizeObserver` now lives in
//! `webidl::dom::resize_observer`).

use crate::webidl::core::async_shims::{call_acc_helper, call_hide_own};
use crate::webidl::core::convert::{illegal_invocation, throw_dom_exception};
use crate::webidl::core::v8_helpers::{def_fn_ne, def_getter, set_istr};
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, as_set, idx_obj, istr, priv_get, priv_get_map, priv_set, webidl_cb,
};
use crate::webidl::window::tail_chrome157::make_ctor;
use v8::Local;

const PRIV_BC_NAME: &[u8] = b"diting#bc:name";
const PRIV_BC_PART_KEY: &[u8] = b"diting#bc:partKey";
const PRIV_BC_ORIGIN: &[u8] = b"diting#bc:origin";
const PRIV_BC_INC_WIN: &[u8] = b"diting#bc:incWin";
const PRIV_BC_INC_DOC: &[u8] = b"diting#bc:incDoc";
const PRIV_BC_CLOSED: &[u8] = b"diting#bc:closed";
pub(crate) const PRIV_BC_DETACHED: &[u8] = b"diting#bc:detached";

#[inline]
fn bc_flag(scope: &mut v8::PinScope<'_, '_>, obj: Local<v8::Object>, key: &[u8]) -> bool {
    priv_get(scope, obj, key).is_some_and(|v| v.boolean_value(scope))
}

webidl_cb!(pub(crate) fn cb_bc_get_name(scope, args, mut rv) {
    let this = args.this();
    if let Some(v) = priv_get(scope, this, PRIV_BC_NAME) {
        rv.set(v);
    } else {
        illegal_invocation(scope);
    }
});

// ---------------------------------------------------------------------------
// 4. broadcastchannel.js (BroadcastChannel — origin/StorageKey partitioned)
// ---------------------------------------------------------------------------

webidl_cb!(pub(crate) fn cb_bc_ctor(scope, args) -> Option<()> {
    if !args.is_construct_call() {
        crate::webidl::core::convert::throw_type_error(
            scope,
            "Failed to construct 'BroadcastChannel': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    if args.length() < 1 {
        crate::webidl::core::convert::throw_type_error(
            scope,
            "Failed to construct 'BroadcastChannel': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let this = args.this();
    let name_s = args.get(0).to_string(scope)?;
    let global = scope.get_current_context().global(scope);
    let name_rust = name_s.to_rust_string_lossy(scope);
    let (origin_s, part_s) = crate::webidl::worker::clone_worker::context_partition_key(scope, global);
    let bucket_key = format!("{part_s}\0{name_rust}");
    let bucket_v = v8::String::new(scope, &bucket_key)?;
    let orig_v = v8::String::new(scope, &origin_s)?;
    let inc_win = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
        .or_else(|| crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global));
    let inc_v: Local<v8::Value> = inc_win
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    let inc_doc_v: Local<v8::Value> = inc_win
        .and_then(|w| crate::webidl::core::v8_util::prop_obj(scope, w, "document"))
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());

    priv_set(scope, this, PRIV_BC_NAME, name_s.into());
    priv_set(scope, this, PRIV_BC_PART_KEY, bucket_v.into());
    priv_set(scope, this, PRIV_BC_ORIGIN, orig_v.into());
    priv_set(scope, this, PRIV_BC_INC_WIN, inc_v);
    priv_set(scope, this, PRIV_BC_INC_DOC, inc_doc_v);
    let nv = v8::null(scope);
    let fv = v8::Boolean::new(scope, false);
    priv_set(scope, this, PRIV_BC_CLOSED, fv.into());
    let k0 = istr(scope, b"onmessage");
    let k1 = istr(scope, b"onmessageerror");
    this.set(scope, k0.into(), nv.into());
    this.set(scope, k1.into(), nv.into());
    if let Some(reg) = priv_get_map(scope, global, b"diting#s:bc_reg") {
        let set = match reg.get(scope, bucket_v.into()).and_then(as_set) {
            Some(s) => s,
            None => {
                let s = v8::Set::new(scope);
                let _ = reg.set(scope, bucket_v.into(), s.into());
                s
            }
        };
        let _ = set.add(scope, this.into());
    }
    crate::webidl::worker::worker_port_bc::on_bc_open(scope, &bucket_key);
    call_hide_own(scope, global, this.into());
    if let Some(hook) = priv_get(scope, global, b"diting#g:onBroadcastOpen").and_then(as_fn) {
        v8::tc_scope!(let tc, scope);
        let _ = hook.call(tc, global.into(), &[this.into(), orig_v.into()]);
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
    }
});

fn bc_fire_kind(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    ch: Local<v8::Object>,
    ev_type: &str,
    data: Local<v8::Value>,
    origin: Option<Local<v8::Value>>,
) {
    let inc_win = priv_get(scope, ch, PRIV_BC_INC_WIN)
        .filter(|v| v.is_object() && !v.is_null() && !v.strict_equals(global.into()));
    let saved_inc = inc_win
        .map(|inc| crate::webidl::iframe::iframe_nav::swap_incumbent_window(scope, global, inc));
    {
        v8::tc_scope!(let tc, scope);
        let mk = istr(tc, b"MessageEvent");
        let dk = istr(tc, b"dispatchEvent");
        if let (Some(mc), Some(df)) = (
            global.get(tc, mk.into()).and_then(as_fn),
            ch.get(tc, dk.into()).and_then(as_fn),
        ) {
            let init = v8::Object::new(tc);
            if data.is_undefined() {
                let raw_k = istr(tc, b"__rawUndefinedData");
                let tv = v8::Boolean::new(tc, true);
                init.set(tc, raw_k.into(), tv.into());
            }
            set_istr(tc, init, b"data", data);
            if let Some(ov) = origin.filter(|v| v.is_string()) {
                set_istr(tc, init, b"origin", ov);
            }
            if let Some(mt) = v8::String::new(tc, ev_type)
                && let Some(ev) = mc.new_instance(tc, &[mt.into(), init.into()])
            {
                if let Some(st) = crate::native::event::state_of(tc, ev) {
                    let tv = v8::Boolean::new(tc, true);
                    st.set_index(tc, crate::native::event::S_TRUSTED, tv.into());
                }
                let _ = df.call(tc, ch.into(), &[ev.into()]);
            }
        }
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
    }
    if let Some(saved) = saved_inc {
        crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, saved);
    }
}

fn bc_fire(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    ch: Local<v8::Object>,
    data: Local<v8::Value>,
    origin: Option<Local<v8::Value>>,
) {
    bc_fire_kind(scope, global, ch, "message", data, origin);
}

webidl_cb!(pub(crate) fn cb_bc_fire(scope, global, args) {
    let orig = priv_get(scope, args.this(), PRIV_BC_ORIGIN);
    bc_fire(scope, global, args.this(), args.get(0), orig);
});

webidl_cb!(pub(crate) fn cb_bc_deliver(scope, args) -> Option<()> {
    let pair = as_arr(args.data())?;
    let ch = idx_obj(scope, pair, 0)?;
    if bc_flag(scope, ch, PRIV_BC_CLOSED) || bc_flag(scope, ch, PRIV_BC_DETACHED) {
        return None;
    }
    let msg = pair
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let orig = pair.get_index(scope, 2);
    let global = scope.get_current_context().global(scope);
    let owner_win = priv_get(scope, ch, PRIV_BC_INC_WIN).and_then(as_obj);
    let owner_doc = priv_get(scope, ch, PRIV_BC_INC_DOC).and_then(as_obj);
    if !crate::webidl::iframe::iframe_origin::is_win_doc_fully_active(
        scope, global, owner_win, owner_doc,
    ) {
        return None;
    }
    let is_err = pair
        .get_index(scope, 3)
        .is_some_and(|v| v.boolean_value(scope));
    if is_err {
        let nl: Local<v8::Value> = v8::null(scope).into();
        bc_fire_kind(scope, global, ch, "messageerror", nl, orig);
    } else {
        bc_fire(scope, global, ch, msg, orig);
    }
});

webidl_cb!(pub(crate) fn cb_bc_post_message(scope, args) {
    if !crate::webidl::finalize::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "BroadcastChannel",
        "postMessage",
    ) {
        return;
    }
    let this = args.this();
    let Some(bucket_v) = priv_get(scope, this, PRIV_BC_PART_KEY).filter(|v| v.is_string()) else {
        illegal_invocation(scope);
        return;
    };
    if bc_flag(scope, this, PRIV_BC_CLOSED) {
        throw_dom_exception(
            scope,
            "Failed to execute 'postMessage' on 'BroadcastChannel': the channel is closed.",
            "InvalidStateError",
        );
        return;
    }
    // HTML §9.5: a channel whose browsing context was detached/unloaded is not
    // fully active (silently ignore `postMessage` without throwing `InvalidStateError`).
    if bc_flag(scope, this, PRIV_BC_DETACHED) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let owner_win = priv_get(scope, this, PRIV_BC_INC_WIN).and_then(as_obj);
    let owner_doc = priv_get(scope, this, PRIV_BC_INC_DOC).and_then(as_obj);
    if !crate::webidl::iframe::iframe_origin::is_win_doc_fully_active(
        scope, global, owner_win, owner_doc,
    ) {
        return;
    }
    let cl_k = istr(scope, b"_closing");
    if global
        .get(scope, cl_k.into())
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let Some(reg) = priv_get_map(scope, global, b"diting#s:bc_reg") else {
        return;
    };
    let sender_orig = priv_get(scope, this, PRIV_BC_ORIGIN)
        .filter(|v| v.is_string())
        .unwrap_or_else(|| istr(scope, b"").into());
    let msg = args.get(0);
    let Some(first_clone) = crate::webidl::worker::clone_worker::structured_clone_value(scope, global, msg)
    else {
        return;
    };
    {
        let bucket_rust = bucket_v.to_rust_string_lossy(scope);
        let orig_rust = sender_orig.to_rust_string_lossy(scope);
        crate::webidl::worker::worker_port_bc::on_bc_post(scope, global, &bucket_rust, &orig_rust, first_clone);
    }
    let Some(set) = reg.get(scope, bucket_v).and_then(as_set) else {
        return;
    };
    let rmk = istr(scope, b"_runAsMacrotask");
    let Some(run_mt) = global.get(scope, rmk.into()).and_then(as_fn) else {
        return;
    };
    let arr = set.as_array(scope);
    let mut used_first = false;
    for i in 0..arr.length() {
        let Some(ch) = idx_obj(scope, arr, i) else {
            continue;
        };
        if ch.strict_equals(this.into()) {
            continue;
        }
        if bc_flag(scope, ch, PRIV_BC_CLOSED) || bc_flag(scope, ch, PRIV_BC_DETACHED) {
            continue;
        }
        let payload = if !used_first {
            used_first = true;
            first_clone
        } else {
            crate::webidl::worker::clone_worker::structured_clone_value(scope, global, first_clone)
                .unwrap_or(first_clone)
        };
        let triple = v8::Array::new(scope, 3);
        triple.set_index(scope, 0, ch.into());
        triple.set_index(scope, 1, payload);
        triple.set_index(scope, 2, sender_orig);
        if let Some(cb) = v8::Function::builder_raw(cb_bc_deliver)
            .data(triple.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            let _ = run_mt.call(scope, global.into(), &[cb.into()]);
        }
    }
    if let Some(hook) = priv_get(scope, global, b"diting#g:onBroadcastPost").and_then(as_fn) {
        let name_v = priv_get(scope, this, PRIV_BC_NAME)
            .unwrap_or_else(|| v8::String::empty(scope).into());
        let cross_payload = if !used_first {
            first_clone
        } else {
            crate::webidl::worker::clone_worker::structured_clone_value(scope, global, first_clone)
                .unwrap_or(first_clone)
        };
        v8::tc_scope!(let tc, scope);
        let _ = hook.call(tc, global.into(), &[sender_orig, name_v, cross_payload]);
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
    }
});

webidl_cb!(pub(crate) fn cb_bc_close(scope, args) -> Option<()> {
    let this = args.this();
    let Some(bucket_v) = priv_get(scope, this, PRIV_BC_PART_KEY).filter(|v| v.is_string()) else {
        illegal_invocation(scope);
        return None;
    };
    if bc_flag(scope, this, PRIV_BC_CLOSED) {
        return None;
    }
    let was_detached = bc_flag(scope, this, PRIV_BC_DETACHED);
    let tv = v8::Boolean::new(scope, true);
    priv_set(scope, this, PRIV_BC_CLOSED, tv.into());
    let global = scope.get_current_context().global(scope);
    if !was_detached {
        let reg = priv_get_map(scope, global, b"diting#s:bc_reg")?;
        let bucket_rust = bucket_v.to_rust_string_lossy(scope);
        crate::webidl::worker::worker_port_bc::on_bc_close(scope, &bucket_rust);
        if let Some(set) = reg.get(scope, bucket_v).and_then(as_set) {
            let _ = set.delete(scope, this.into());
            if set.size() == 0 {
                let _ = reg.delete(scope, bucket_v);
            }
        }
    }
    if let Some(hook) = priv_get(scope, global, b"diting#g:onBroadcastClose").and_then(as_fn) {
        v8::tc_scope!(let tc, scope);
        let _ = hook.call(tc, global.into(), &[this.into()]);
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
    }
});

pub(crate) fn deliver_remote_broadcast_error_to_realm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    bucket_key: &str,
    sender_origin: &str,
) {
    let Some(reg) = priv_get_map(scope, global, b"diting#s:bc_reg") else {
        return;
    };
    let Some(bucket_v) = v8::String::new(scope, bucket_key) else {
        return;
    };
    let Some(set) = reg.get(scope, bucket_v.into()).and_then(as_set) else {
        return;
    };
    let rmk = istr(scope, b"_runAsMacrotask");
    let run_mt = global.get(scope, rmk.into()).and_then(as_fn);
    let Some(sender_orig_s) = v8::String::new(scope, sender_origin) else {
        return;
    };
    let sender_orig_v: Local<v8::Value> = sender_orig_s.into();
    let nl: Local<v8::Value> = v8::null(scope).into();
    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let arr = set.as_array(scope);
    for i in 0..arr.length() {
        let Some(ch) = idx_obj(scope, arr, i) else {
            continue;
        };
        if bc_flag(scope, ch, PRIV_BC_CLOSED) || bc_flag(scope, ch, PRIV_BC_DETACHED) {
            continue;
        }
        if let Some(rm) = run_mt {
            let quad = v8::Array::new(scope, 4);
            quad.set_index(scope, 0, ch.into());
            quad.set_index(scope, 1, nl);
            quad.set_index(scope, 2, sender_orig_v);
            quad.set_index(scope, 3, tv);
            if let Some(cb) = v8::Function::builder_raw(cb_bc_deliver)
                .data(quad.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                let _ = rm.call(scope, global.into(), &[cb.into()]);
            }
        } else {
            bc_fire_kind(scope, global, ch, "messageerror", nl, Some(sender_orig_v));
        }
    }
}

pub(crate) fn deliver_remote_broadcast_to_realm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    bucket_key: &str,
    sender_origin: &str,
    first_val: Local<'s, v8::Value>,
) {
    let Some(reg) = priv_get_map(scope, global, b"diting#s:bc_reg") else {
        return;
    };
    let Some(bucket_v) = v8::String::new(scope, bucket_key) else {
        return;
    };
    let Some(set) = reg.get(scope, bucket_v.into()).and_then(as_set) else {
        return;
    };
    let rmk = istr(scope, b"_runAsMacrotask");
    let run_mt = global.get(scope, rmk.into()).and_then(as_fn);
    let Some(sender_orig_s) = v8::String::new(scope, sender_origin) else {
        return;
    };
    let sender_orig_v: Local<v8::Value> = sender_orig_s.into();
    let arr = set.as_array(scope);
    let mut used_first = false;
    for i in 0..arr.length() {
        let Some(ch) = idx_obj(scope, arr, i) else {
            continue;
        };
        if bc_flag(scope, ch, PRIV_BC_CLOSED) || bc_flag(scope, ch, PRIV_BC_DETACHED) {
            continue;
        }
        let payload = if !used_first {
            used_first = true;
            first_val
        } else {
            crate::webidl::worker::clone_worker::structured_clone_value(scope, global, first_val)
                .unwrap_or(first_val)
        };
        if let Some(rm) = run_mt {
            let triple = v8::Array::new(scope, 3);
            triple.set_index(scope, 0, ch.into());
            triple.set_index(scope, 1, payload);
            triple.set_index(scope, 2, sender_orig_v);
            if let Some(cb) = v8::Function::builder_raw(cb_bc_deliver)
                .data(triple.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                let _ = rm.call(scope, global.into(), &[cb.into()]);
            }
        } else {
            bc_fire(scope, global, ch, payload, Some(sender_orig_v));
        }
    }
}

pub fn install_broadcastchannel(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let bk = istr(scope, b"BroadcastChannel");
    if global
        .get(scope, bk.into())
        .map(|v| !v.is_undefined())
        .unwrap_or(false)
    {
        return;
    }
    let reg = v8::Map::new(scope);
    priv_set(scope, global, b"diting#s:bc_reg", reg.into());
    let Some(ctor) = make_ctor(scope, cb_bc_ctor, "BroadcastChannel", 1, None) else {
        return;
    };
    let pk = istr(scope, b"prototype");
    if let Some(proto) = ctor.get(scope, pk.into()).and_then(as_obj) {
        def_getter(scope, proto, "name", cb_bc_get_name);
        def_fn_ne(scope, proto, "postMessage", 1, cb_bc_post_message);
        def_fn_ne(scope, proto, "_fire", 1, cb_bc_fire);
        def_fn_ne(scope, proto, "close", 0, cb_bc_close);
    }
    global.set(scope, bk.into(), ctor.into());
    call_acc_helper(
        scope,
        global,
        "__acc",
        ctor,
        &["onmessage", "onmessageerror"],
    );
}
