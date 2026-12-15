//! Native Rust implementations of `ResizeObserver` and origin/`StorageKey`-partitioned
//! `BroadcastChannel` (split out of `async_shims_d1d.rs`).

use super::async_shims_d1d::{call_acc_helper, call_def_hidden, call_hide_own};
use super::convert::throw_dom_exception;
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{alloc_patch_slot, new_wm, read_patch_slot};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute};

// ---------------------------------------------------------------------------
// 3. resize_observer.js (ResizeObserver)
// ---------------------------------------------------------------------------

pub(super) unsafe extern "C" fn cb_ro_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let global = scope.get_current_context().global(scope);
    let k0 = v8::String::new(scope, "_callback").unwrap();
    let k1 = v8::String::new(scope, "_targets").unwrap();
    let k2 = v8::String::new(scope, "_connected").unwrap();
    let k3 = v8::String::new(scope, "_fireCount").unwrap();
    let k4 = v8::String::new(scope, "_sent").unwrap();
    let k5 = v8::String::new(scope, "_pending").unwrap();
    let k6 = v8::String::new(scope, "_queued").unwrap();
    let k7 = v8::String::new(scope, "_burstArmed").unwrap();
    let targets = v8::Set::new(scope);
    let pending = v8::Set::new(scope);
    let tv = v8::Boolean::new(scope, true);
    let fv = v8::Boolean::new(scope, false);
    let z = v8::Integer::new(scope, 0);
    this.set(scope, k0.into(), args.get(0));
    this.set(scope, k1.into(), targets.into());
    this.set(scope, k2.into(), tv.into());
    this.set(scope, k3.into(), z.into());
    this.set(scope, k5.into(), pending.into());
    this.set(scope, k6.into(), fv.into());
    this.set(scope, k7.into(), fv.into());
    if let Some(sent) = new_wm(scope, global) {
        this.set(scope, k4.into(), sent.into());
    }
    call_hide_own(scope, global, this.into());
}

fn ro_build_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    sent: Option<Local<v8::Object>>,
    target: Local<v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let gbcr_k = v8::String::new(scope, "getBoundingClientRect").unwrap();
    let rect = target
        .get(scope, gbcr_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|f| f.call(scope, target.into(), &[]))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let num_or = |sc: &mut v8::PinScope<'_, '_>, name: &str, def: f64| -> f64 {
        rect.and_then(|r| {
            let k = v8::String::new(sc, name).unwrap();
            let v = r.get(sc, k.into())?;
            if !v.is_number() {
                return None;
            }
            v.number_value(sc).filter(|n| !n.is_nan())
        })
        .unwrap_or(def)
    };
    let rx = num_or(scope, "x", 0.0);
    let ry = num_or(scope, "y", 0.0);
    let rw = num_or(scope, "width", 100.0);
    let rh = num_or(scope, "height", 20.0);
    let rtop = num_or(scope, "top", 0.0);
    let rleft = num_or(scope, "left", 0.0);
    let rbottom = num_or(scope, "bottom", rh);
    let rright = num_or(scope, "right", rw);
    let key = format!("{rw}x{rh}");
    if let Some(wm) = sent {
        if let Some(prev) = wm_get(scope, wm, target.into()) {
            if prev.is_string() && prev.to_rust_string_lossy(scope) == key {
                return None;
            }
        }
        let ks = v8::String::new(scope, &key).unwrap();
        wm_set(scope, wm, target.into(), ks.into());
    }
    let cr = v8::Object::new(scope);
    for (k, v) in [
        ("x", rx),
        ("y", ry),
        ("width", rw),
        ("height", rh),
        ("top", rtop),
        ("left", rleft),
        ("bottom", rbottom),
        ("right", rright),
    ] {
        let ks = v8::String::new(scope, k).unwrap();
        let nv = v8::Number::new(scope, v);
        cr.set(scope, ks.into(), nv.into());
    }
    fn mk_box<'s>(sc: &mut v8::PinScope<'s, '_>, rh: f64, rw: f64) -> Local<'s, v8::Array> {
        let arr = v8::Array::new(sc, 1);
        let b = v8::Object::new(sc);
        let k0 = v8::String::new(sc, "blockSize").unwrap();
        let k1 = v8::String::new(sc, "inlineSize").unwrap();
        let v0 = v8::Number::new(sc, rh);
        let v1 = v8::Number::new(sc, rw);
        b.set(sc, k0.into(), v0.into());
        b.set(sc, k1.into(), v1.into());
        arr.set_index(sc, 0, b.into());
        arr
    }
    let entry = v8::Object::new(scope);
    let tk = v8::String::new(scope, "target").unwrap();
    let crk = v8::String::new(scope, "contentRect").unwrap();
    let bbk = v8::String::new(scope, "borderBoxSize").unwrap();
    let cbk = v8::String::new(scope, "contentBoxSize").unwrap();
    let dbk = v8::String::new(scope, "devicePixelContentBoxSize").unwrap();
    let b1 = mk_box(scope, rh, rw);
    let b2 = mk_box(scope, rh, rw);
    let b3 = mk_box(scope, rh, rw);
    entry.set(scope, tk.into(), target.into());
    entry.set(scope, crk.into(), cr.into());
    entry.set(scope, bbk.into(), b1.into());
    entry.set(scope, cbk.into(), b2.into());
    entry.set(scope, dbk.into(), b3.into());
    Some(entry)
}

fn ro_fire_batch(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
    targets: &[Local<v8::Object>],
) {
    if targets.is_empty() {
        return;
    }
    let ck = v8::String::new(scope, "_connected").unwrap();
    if !this
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return;
    }
    let sk = v8::String::new(scope, "_sent").unwrap();
    let sent = this
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let records = v8::Array::new(scope, 0);
    let mut count = 0u32;
    for &target in targets {
        if let Some(entry) = ro_build_entry(scope, sent, target) {
            records.set_index(scope, count, entry.into());
            count += 1;
        }
    }
    if count == 0 {
        return;
    }
    let cbk_name = v8::String::new(scope, "_callback").unwrap();
    let Some(cb) = this
        .get(scope, cbk_name.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    v8::tc_scope!(let tc, scope);
    let _ = cb.call(tc, this.into(), &[records.into(), this.into()]);
    if tc.has_caught() {
        let exc = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
        tc.reset();
        let rk = v8::String::new(tc, "__diting_reportUncaughtError").unwrap();
        if let Some(rf) = global
            .get(tc, rk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let _ = rf.call(tc, global.into(), &[exc]);
        }
    }
}

pub(super) unsafe extern "C" fn cb_ro_fire_for(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(arr) = Local::<v8::Array>::try_from(args.get(0)) {
        const MAX_RO_BATCH: u32 = 65_536;
        let len = arr.length().min(MAX_RO_BATCH);
        let mut batch = Vec::with_capacity(len.min(4096) as usize);
        for i in 0..len {
            if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                break;
            }
            if let Some(el) = arr
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                batch.push(el);
            }
        }
        ro_fire_batch(scope, args.this(), &batch);
    }
}

pub(super) unsafe extern "C" fn cb_ro_microtask(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ro) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let qk = v8::String::new(scope, "_queued").unwrap();
    let fv = v8::Boolean::new(scope, false);
    ro.set(scope, qk.into(), fv.into());
    let pk = v8::String::new(scope, "_pending").unwrap();
    let tk = v8::String::new(scope, "_targets").unwrap();
    let (Some(pending), Some(targets)) = (
        ro.get(scope, pk.into())
            .and_then(|v| Local::<v8::Set>::try_from(v).ok()),
        ro.get(scope, tk.into())
            .and_then(|v| Local::<v8::Set>::try_from(v).ok()),
    ) else {
        return;
    };
    let arr = pending.as_array(scope);
    pending.clear();
    let mut batch = Vec::with_capacity(arr.length() as usize);
    for i in 0..arr.length() {
        if let Some(el) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if targets.has(scope, el.into()) == Some(true) {
                batch.push(el);
            }
        }
    }
    ro_fire_batch(scope, ro, &batch);
}

pub(super) unsafe extern "C" fn cb_ro_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ro) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let bk = v8::String::new(scope, "_burstArmed").unwrap();
    let fv = v8::Boolean::new(scope, false);
    ro.set(scope, bk.into(), fv.into());
    let ck = v8::String::new(scope, "_connected").unwrap();
    let tk = v8::String::new(scope, "_targets").unwrap();
    let fk = v8::String::new(scope, "_fireCount").unwrap();
    let connected = ro
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let Some(targets) = ro
        .get(scope, tk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    let fc = ro
        .get(scope, fk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(16);
    if !connected || targets.size() == 0 || fc >= 16 {
        return;
    }
    let next = v8::Integer::new(scope, fc + 1);
    ro.set(scope, fk.into(), next.into());
    let arr = targets.as_array(scope);
    let mut batch = Vec::with_capacity(arr.length() as usize);
    for i in 0..arr.length() {
        if let Some(el) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            batch.push(el);
        }
    }
    ro_fire_batch(scope, ro, &batch);
}

pub(super) unsafe extern "C" fn cb_ro_observe(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !super::value_families::is_instance_of_global(scope, global, this.into(), "ResizeObserver") {
        super::convert::illegal_invocation(scope);
        return;
    }
    if args.length() < 1 {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'observe' on 'ResizeObserver': 1 argument required, but only 0 present.",
        );
        return;
    }
    let arg0 = args.get(0);
    if !super::value_families::is_instance_of_global(scope, global, arg0, "Element") {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'observe' on 'ResizeObserver': parameter 1 is not of type 'Element'.",
        );
        return;
    }
    let Ok(el) = Local::<v8::Object>::try_from(arg0) else {
        return;
    };
    let ck = v8::String::new(scope, "_connected").unwrap();
    let tv = v8::Boolean::new(scope, true);
    this.set(scope, ck.into(), tv.into());
    let tk = v8::String::new(scope, "_targets").unwrap();
    let Some(targets) = this
        .get(scope, tk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    if targets.has(scope, el.into()) == Some(true) {
        return;
    }
    let _ = targets.add(scope, el.into());
    let pk = v8::String::new(scope, "_pending").unwrap();
    if let Some(pending) = this
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = pending.add(scope, el.into());
    }
    let qk = v8::String::new(scope, "_queued").unwrap();
    let already_queued = this
        .get(scope, qk.into())
        .is_some_and(|v| v.boolean_value(scope));
    if !already_queued {
        this.set(scope, qk.into(), tv.into());
        if let Some(res) = v8::PromiseResolver::new(scope) {
            let p = res.get_promise(scope);
            let u = v8::undefined(scope);
            res.resolve(scope, u.into());
            if let Some(cb) = v8::Function::builder_raw(cb_ro_microtask)
                .data(this.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                let _ = p.then(scope, cb);
            }
        }
    }
    let bk = v8::String::new(scope, "_burstArmed").unwrap();
    let burst_armed = this
        .get(scope, bk.into())
        .is_some_and(|v| v.boolean_value(scope));
    if !burst_armed {
        this.set(scope, bk.into(), tv.into());
        let stk = v8::String::new(scope, "setTimeout").unwrap();
        if let Some(stf) = global
            .get(scope, stk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(tcb) = v8::Function::builder_raw(cb_ro_timer)
                .data(this.into())
                .constructor_behavior(v8::ConstructorBehavior::Throw)
                .build(scope)
            {
                let d = v8::Integer::new(scope, 120);
                let _ = stf.call(scope, global.into(), &[tcb.into(), d.into()]);
            }
        }
    }
}

pub(super) unsafe extern "C" fn cb_ro_unobserve(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !super::value_families::is_instance_of_global(scope, global, this.into(), "ResizeObserver") {
        super::convert::illegal_invocation(scope);
        return;
    }
    if args.length() < 1 {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'unobserve' on 'ResizeObserver': 1 argument required, but only 0 present.",
        );
        return;
    }
    let el = args.get(0);
    if !super::value_families::is_instance_of_global(scope, global, el, "Element") {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'unobserve' on 'ResizeObserver': parameter 1 is not of type 'Element'.",
        );
        return;
    }
    let tk = v8::String::new(scope, "_targets").unwrap();
    if let Some(targets) = this
        .get(scope, tk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = targets.delete(scope, el);
    }
    let pk = v8::String::new(scope, "_pending").unwrap();
    if let Some(pending) = this
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = pending.delete(scope, el);
    }
    let sk = v8::String::new(scope, "_sent").unwrap();
    if let Some(sent) = this
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let dk = v8::String::new(scope, "delete").unwrap();
        if let Some(df) = sent
            .get(scope, dk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let _ = df.call(scope, sent.into(), &[el]);
        }
    }
}

pub(super) unsafe extern "C" fn cb_ro_disconnect(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !super::value_families::is_instance_of_global(scope, global, this.into(), "ResizeObserver") {
        super::convert::illegal_invocation(scope);
        return;
    }
    let ck = v8::String::new(scope, "_connected").unwrap();
    let fv = v8::Boolean::new(scope, false);
    this.set(scope, ck.into(), fv.into());
    let tk = v8::String::new(scope, "_targets").unwrap();
    if let Some(targets) = this
        .get(scope, tk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        targets.clear();
    }
    let pk = v8::String::new(scope, "_pending").unwrap();
    if let Some(pending) = this
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        pending.clear();
    }
    let k4 = v8::String::new(scope, "_sent").unwrap();
    if let Some(sent) = new_wm(scope, global) {
        this.set(scope, k4.into(), sent.into());
    }
}

pub fn install_resize_observer(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(ctor) = make_ctor(scope, cb_ro_ctor, "ResizeObserver", 1, None) else {
        return;
    };
    let pk = v8::String::new(scope, "prototype").unwrap();
    if let Some(proto) = ctor
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for (name, cb, len) in [
            ("_fireFor", cb_ro_fire_for as RawCb, 1),
            ("observe", cb_ro_observe as RawCb, 1),
            ("unobserve", cb_ro_unobserve as RawCb, 1),
            ("disconnect", cb_ro_disconnect as RawCb, 0),
        ] {
            if let Some(f) = make_native_fn(scope, cb, name, len, None) {
                let k = v8::String::new(scope, name).unwrap();
                let _ = proto.define_own_property(
                    scope,
                    k.into(),
                    f.into(),
                    PropertyAttribute::DONT_ENUM,
                );
            }
        }
    }
    let gk = v8::String::new(scope, "ResizeObserver").unwrap();
    global.set(scope, gk.into(), ctor.into());
}

// ---------------------------------------------------------------------------
// 4. broadcastchannel.js (BroadcastChannel — origin/StorageKey partitioned)
// ---------------------------------------------------------------------------

pub(super) unsafe extern "C" fn cb_bc_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        super::convert::throw_type_error(
            scope,
            "Failed to construct 'BroadcastChannel': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    if args.length() < 1 {
        super::convert::throw_type_error(
            scope,
            "Failed to construct 'BroadcastChannel': 1 argument required, but only 0 present.",
        );
        return;
    }
    let this = args.this();
    let Some(name_s) = args.get(0).to_string(scope) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let name_rust = name_s.to_rust_string_lossy(scope);
    let (origin_s, part_s) = super::clone_worker_d1h::context_partition_key(scope, global);
    let bucket_key = format!("{part_s}\0{name_rust}");
    let bucket_v = v8::String::new(scope, &bucket_key).unwrap();
    let orig_v = v8::String::new(scope, &origin_s).unwrap();
    let inc_v: Local<v8::Value> = super::iframe_nav_d1n::active_incumbent_window(scope, global)
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());

    call_def_hidden(scope, global, this, "_name", name_s.into());
    call_def_hidden(scope, global, this, "_partKey", bucket_v.into());
    call_def_hidden(scope, global, this, "_origin", orig_v.into());
    call_def_hidden(scope, global, this, "_incWin", inc_v);
    let nv = v8::null(scope);
    let fv = v8::Boolean::new(scope, false);
    let k0 = v8::String::new(scope, "onmessage").unwrap();
    let k1 = v8::String::new(scope, "onmessageerror").unwrap();
    let k2 = v8::String::new(scope, "_closed").unwrap();
    this.set(scope, k0.into(), nv.into());
    this.set(scope, k1.into(), nv.into());
    this.set(scope, k2.into(), fv.into());
    let reg_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(reg) =
        read_patch_slot(scope, global, reg_slot).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let set = match reg
            .get(scope, bucket_v.into())
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        {
            Some(s) => s,
            None => {
                let s = v8::Set::new(scope);
                let _ = reg.set(scope, bucket_v.into(), s.into());
                s
            }
        };
        let _ = set.add(scope, this.into());
    }
    super::worker_port_bc_d1r::on_bc_open(scope, global, reg_slot, &bucket_key);
    call_hide_own(scope, global, this.into());
    let hook_k = v8::String::new(scope, "__diting_onBroadcastOpen").unwrap();
    if let Some(hook) = global
        .get(scope, hook_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        v8::tc_scope!(let tc, scope);
        let _ = hook.call(tc, global.into(), &[this.into()]);
        if tc.has_caught() {
            tc.reset();
        }
    }
}

fn bc_fire(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    ch: Local<v8::Object>,
    data: Local<v8::Value>,
    origin: Option<Local<v8::Value>>,
) {
    let iwk = v8::String::new(scope, "_incWin").unwrap();
    let inc_win = ch
        .get(scope, iwk.into())
        .filter(|v| v.is_object() && !v.is_null() && !v.strict_equals(global.into()));
    let saved_inc =
        inc_win.map(|inc| super::iframe_nav_d1n::swap_incumbent_window(scope, global, inc));
    {
        v8::tc_scope!(let tc, scope);
        let mk = v8::String::new(tc, "MessageEvent").unwrap();
        let dk = v8::String::new(tc, "dispatchEvent").unwrap();
        if let (Some(mc), Some(df)) = (
            global
                .get(tc, mk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ch.get(tc, dk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
        ) {
            let init = v8::Object::new(tc);
            if data.is_undefined() {
                let raw_k = v8::String::new(tc, "__rawUndefinedData").unwrap();
                let tv = v8::Boolean::new(tc, true);
                init.set(tc, raw_k.into(), tv.into());
            }
            let datak = v8::String::new(tc, "data").unwrap();
            init.set(tc, datak.into(), data);
            if let Some(ov) = origin.filter(|v| v.is_string()) {
                let ok = v8::String::new(tc, "origin").unwrap();
                init.set(tc, ok.into(), ov);
            }
            let mt = v8::String::new(tc, "message").unwrap();
            if let Some(ev) = mc.new_instance(tc, &[mt.into(), init.into()]) {
                if let Some(st) = crate::native::event::state_of(tc, ev) {
                    let tv = v8::Boolean::new(tc, true);
                    st.set_index(tc, crate::native::event::S_TRUSTED, tv.into());
                }
                let _ = df.call(tc, ch.into(), &[ev.into()]);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    if let Some(saved) = saved_inc {
        super::iframe_nav_d1n::restore_incumbent_window(scope, global, saved);
    }
}

pub(super) unsafe extern "C" fn cb_bc_fire(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let ok = v8::String::new(scope, "_origin").unwrap();
    let orig = args.this().get(scope, ok.into());
    bc_fire(scope, global, args.this(), args.get(0), orig);
}

pub(super) unsafe extern "C" fn cb_bc_deliver(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(pair) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(ch) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ck = v8::String::new(scope, "_closed").unwrap();
    if ch
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return;
    }
    let msg = pair
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::undefined(scope).into());
    let orig = pair.get_index(scope, 2);
    let global = scope.get_current_context().global(scope);
    bc_fire(scope, global, ch, msg, orig);
}

pub(super) unsafe extern "C" fn cb_bc_post_message(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        super::convert::throw_type_error(
            scope,
            "Failed to execute 'postMessage' on 'BroadcastChannel': 1 argument required, but only 0 present.",
        );
        return;
    }
    let this = args.this();
    let ck = v8::String::new(scope, "_closed").unwrap();
    if this
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        throw_dom_exception(
            scope,
            "Failed to execute 'postMessage' on 'BroadcastChannel': the channel is closed.",
            "InvalidStateError",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let cl_k = v8::String::new(scope, "_closing").unwrap();
    if global
        .get(scope, cl_k.into())
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let reg_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(reg) =
        read_patch_slot(scope, global, reg_slot).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let pkk = v8::String::new(scope, "_partKey").unwrap();
    let nk = v8::String::new(scope, "name").unwrap();
    let Some(bucket_v) = this
        .get(scope, pkk.into())
        .filter(|v| v.is_string())
        .or_else(|| this.get(scope, nk.into()))
    else {
        return;
    };
    let ok = v8::String::new(scope, "_origin").unwrap();
    let sender_orig = this
        .get(scope, ok.into())
        .unwrap_or_else(|| v8::String::new(scope, "").unwrap().into());
    let msg = args.get(0);
    let Some(first_clone) = super::clone_worker_d1h::structured_clone_value(scope, global, msg)
    else {
        return;
    };
    {
        let bucket_rust = bucket_v.to_rust_string_lossy(scope);
        let orig_rust = sender_orig.to_rust_string_lossy(scope);
        super::worker_port_bc_d1r::on_bc_post(scope, global, &bucket_rust, &orig_rust, first_clone);
    }
    let Some(set) = reg
        .get(scope, bucket_v)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    let rmk = v8::String::new(scope, "_runAsMacrotask").unwrap();
    let Some(run_mt) = global
        .get(scope, rmk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let arr = set.as_array(scope);
    let mut used_first = false;
    for i in 0..arr.length() {
        let Some(ch) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if ch.strict_equals(this.into()) {
            continue;
        }
        if ch
            .get(scope, ck.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            continue;
        }
        let payload = if !used_first {
            used_first = true;
            first_clone
        } else {
            super::clone_worker_d1h::structured_clone_value(scope, global, first_clone)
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
    let hook_k = v8::String::new(scope, "__diting_onBroadcastPost").unwrap();
    if let Some(hook) = global
        .get(scope, hook_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let name_v = this
            .get(scope, nk.into())
            .unwrap_or_else(|| v8::String::empty(scope).into());
        let cross_payload = if !used_first {
            first_clone
        } else {
            super::clone_worker_d1h::structured_clone_value(scope, global, first_clone)
                .unwrap_or(first_clone)
        };
        v8::tc_scope!(let tc, scope);
        let _ = hook.call(tc, global.into(), &[sender_orig, name_v, cross_payload]);
        if tc.has_caught() {
            tc.reset();
        }
    }
}

pub(super) unsafe extern "C" fn cb_bc_close(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let ck = v8::String::new(scope, "_closed").unwrap();
    if this
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    this.set(scope, ck.into(), tv.into());
    let global = scope.get_current_context().global(scope);
    let reg_slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(reg) =
        read_patch_slot(scope, global, reg_slot).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let pkk = v8::String::new(scope, "_partKey").unwrap();
    let nk = v8::String::new(scope, "name").unwrap();
    let Some(bucket_v) = this
        .get(scope, pkk.into())
        .filter(|v| v.is_string())
        .or_else(|| this.get(scope, nk.into()))
    else {
        return;
    };
    let bucket_rust = bucket_v.to_rust_string_lossy(scope);
    super::worker_port_bc_d1r::on_bc_close(scope, &bucket_rust);
    if let Some(set) = reg
        .get(scope, bucket_v)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let _ = set.delete(scope, this.into());
        if set.size() == 0 {
            let _ = reg.delete(scope, bucket_v);
        }
    }
    let hook_k = v8::String::new(scope, "__diting_onBroadcastClose").unwrap();
    if let Some(hook) = global
        .get(scope, hook_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        v8::tc_scope!(let tc, scope);
        let _ = hook.call(tc, global.into(), &[this.into()]);
        if tc.has_caught() {
            tc.reset();
        }
    }
}

pub(super) fn deliver_remote_broadcast_to_realm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    reg_slot: i32,
    bucket_key: &str,
    sender_origin: &str,
    first_val: Local<'s, v8::Value>,
) {
    let Some(reg) =
        read_patch_slot(scope, global, reg_slot).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let bucket_v = v8::String::new(scope, bucket_key).unwrap();
    let Some(set) = reg
        .get(scope, bucket_v.into())
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return;
    };
    let rmk = v8::String::new(scope, "_runAsMacrotask").unwrap();
    let run_mt = global
        .get(scope, rmk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let ck = v8::String::new(scope, "_closed").unwrap();
    let sender_orig_v: Local<v8::Value> = v8::String::new(scope, sender_origin).unwrap().into();
    let arr = set.as_array(scope);
    let mut used_first = false;
    for i in 0..arr.length() {
        let Some(ch) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if ch
            .get(scope, ck.into())
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            continue;
        }
        let payload = if !used_first {
            used_first = true;
            first_val
        } else {
            super::clone_worker_d1h::structured_clone_value(scope, global, first_val)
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
    let bk = v8::String::new(scope, "BroadcastChannel").unwrap();
    if global
        .get(scope, bk.into())
        .map(|v| !v.is_undefined())
        .unwrap_or(false)
    {
        return;
    }
    let reg = v8::Map::new(scope);
    let reg_slot = alloc_patch_slot(scope, global, reg.into());
    let rsmi = v8::Integer::new(scope, reg_slot);
    let Some(ctor) = make_ctor(scope, cb_bc_ctor, "BroadcastChannel", 1, Some(rsmi.into())) else {
        return;
    };
    let pk = v8::String::new(scope, "prototype").unwrap();
    if let Some(proto) = ctor
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(f) = make_native_fn(
            scope,
            cb_bc_post_message,
            "postMessage",
            1,
            Some(rsmi.into()),
        ) {
            let k = v8::String::new(scope, "postMessage").unwrap();
            let _ =
                proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
        if let Some(f) = make_native_fn(scope, cb_bc_fire, "_fire", 1, None) {
            let k = v8::String::new(scope, "_fire").unwrap();
            let _ =
                proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
        if let Some(f) = make_native_fn(scope, cb_bc_close, "close", 0, Some(rsmi.into())) {
            let k = v8::String::new(scope, "close").unwrap();
            let _ =
                proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
    }
    global.set(scope, bk.into(), ctor.into());
    call_acc_helper(scope, global, "__accRo", ctor, &["name"]);
    call_acc_helper(
        scope,
        global,
        "__acc",
        ctor,
        &["onmessage", "onmessageerror"],
    );
}
