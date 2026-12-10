//! Native WebIDL `IdleDetector` API and CDP `Emulation.setIdleOverride` /
//! `Emulation.clearIdleOverride` runtime hooks.

use super::convert::{illegal_invocation, new_dom_exception};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::notification_api::call_event_state_trusted;
use super::value_families::{
    build_sub_iface, call_method, define_method_on, is_instance_of_global, reflect_construct,
    require_new, seal_iface,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn idle_detector_external_refs() -> [RawCb; 9] {
    [
        cb_idle_ctor,
        cb_idle_user_state_get,
        cb_idle_screen_state_get,
        cb_idle_onchange_get,
        cb_idle_onchange_set,
        cb_idle_start,
        cb_idle_req_perm,
        cb_idle_abort,
        cb_idle_override_op,
    ]
}

fn get_or_create_win_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win_wm: Local<'_, v8::Object>,
    win: Local<'_, v8::Value>,
) -> Local<'s, v8::Object> {
    if let Some(existing) =
        wm_get(scope, win_wm, win).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return existing;
    }
    let entry = v8::Object::new(scope);
    let ko = v8::String::new(scope, "override").unwrap();
    let kd = v8::String::new(scope, "detectors").unwrap();
    let arr = v8::Array::new(scope, 0);
    let _ = entry.set(scope, ko.into(), v8::null(scope).into());
    let _ = entry.set(scope, kd.into(), arr.into());
    wm_set(scope, win_wm, win, entry.into());
    entry
}

fn fire_change_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    detector: Local<v8::Object>,
) {
    let ek = v8::String::new(scope, "Event").unwrap();
    let Some(ev_ctor) = global
        .get(scope, ek.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let change_s: Local<v8::Value> = v8::String::new(scope, "change").unwrap().into();
    let Some(ev) = ev_ctor.new_instance(scope, &[change_s]) else {
        return;
    };
    call_event_state_trusted(scope, global, ev.into());
    v8::tc_scope!(let tc, scope);
    let _ = call_method(tc, detector, "dispatchEvent", &[ev.into()]);
    if tc.has_caught() {
        tc.reset();
    }
}

fn notify_detectors(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    wm: Local<v8::Object>,
    win_entry: Local<v8::Object>,
    user_state: &str,
    screen_state: &str,
) {
    let kd = v8::String::new(scope, "detectors").unwrap();
    let Some(detectors) = win_entry
        .get(scope, kd.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let len = detectors.length();
    let ku = v8::String::new(scope, "userState").unwrap();
    let ks = v8::String::new(scope, "screenState").unwrap();
    let kst = v8::String::new(scope, "started").unwrap();
    let kab = v8::String::new(scope, "aborted").unwrap();
    for i in 0..len {
        let Some(det_v) = detectors.get_index(scope, i) else {
            continue;
        };
        let Ok(det) = Local::<v8::Object>::try_from(det_v) else {
            continue;
        };
        let Some(st) = wm_get(scope, wm, det_v).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let started = st
            .get(scope, kst.into())
            .is_some_and(|v| v.boolean_value(scope));
        let aborted = st
            .get(scope, kab.into())
            .is_some_and(|v| v.boolean_value(scope));
        if !started || aborted {
            continue;
        }
        let cur_u = st
            .get(scope, ku.into())
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope));
        let cur_s = st
            .get(scope, ks.into())
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope));
        if cur_u.as_deref() == Some(user_state) && cur_s.as_deref() == Some(screen_state) {
            continue;
        }
        let uv: Local<v8::Value> = v8::String::new(scope, user_state).unwrap().into();
        let sv: Local<v8::Value> = v8::String::new(scope, screen_state).unwrap().into();
        let _ = st.set(scope, ku.into(), uv);
        let _ = st.set(scope, ks.into(), sv);
        fire_change_event(scope, global, det);
    }
}

fn reject_type_error(
    scope: &mut v8::PinScope<'_, '_>,
    msg: &str,
    rv: &mut ReturnValue<'_, v8::Value>,
) {
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let s = v8::String::new(scope, msg).unwrap();
    let err = v8::Exception::type_error(scope, s);
    let _ = resolver.reject(scope, err);
    rv.set(resolver.get_promise(scope).into());
}

unsafe extern "C" fn cb_idle_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    if !require_new(scope, &args, "Failed to construct 'IdleDetector'") {
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(self_v) = reflect_construct(scope, global, "EventTarget", &[], args.new_target())
    else {
        return;
    };
    let kcw = v8::String::new(scope, "__diting_current_win").unwrap();
    let owner_win: Local<v8::Value> = global
        .get(scope, kcw.into())
        .filter(|v| v.is_object() && !v.is_null())
        .unwrap_or_else(|| global.into());

    let st = v8::Object::new(scope);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let false_v: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    for (k, v) in [
        ("userState", null_v),
        ("screenState", null_v),
        ("onchange", null_v),
        ("started", false_v),
        ("aborted", false_v),
        ("win", owner_win),
    ] {
        let key = v8::String::new(scope, k).unwrap();
        let _ = st.set(scope, key.into(), v);
    }
    wm_set(scope, wm, self_v, st.into());
    rv.set(self_v);
}

unsafe extern "C" fn cb_idle_user_state_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let k = v8::String::new(scope, "userState").unwrap();
    rv.set(
        st.get(scope, k.into())
            .unwrap_or_else(|| v8::null(scope).into()),
    );
}

unsafe extern "C" fn cb_idle_screen_state_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let k = v8::String::new(scope, "screenState").unwrap();
    rv.set(
        st.get(scope, k.into())
            .unwrap_or_else(|| v8::null(scope).into()),
    );
}

unsafe extern "C" fn cb_idle_onchange_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let k = v8::String::new(scope, "onchange").unwrap();
    rv.set(
        st.get(scope, k.into())
            .unwrap_or_else(|| v8::null(scope).into()),
    );
}

unsafe extern "C" fn cb_idle_onchange_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let v = args.get(0);
    let next: Local<v8::Value> = if v.is_function() {
        v
    } else {
        v8::null(scope).into()
    };
    let k = v8::String::new(scope, "onchange").unwrap();
    let _ = st.set(scope, k.into(), next);
}

unsafe extern "C" fn cb_idle_abort(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Ok(st) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let kab = v8::String::new(scope, "aborted").unwrap();
    let kst = v8::String::new(scope, "started").unwrap();
    let _ = st.set(scope, kab.into(), v8::Boolean::new(scope, true).into());
    let _ = st.set(scope, kst.into(), v8::Boolean::new(scope, false).into());
}

unsafe extern "C" fn cb_idle_start(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        reject_type_error(scope, "Illegal invocation", &mut rv);
        return;
    };
    let (Some(wm), Some(win_wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        reject_type_error(scope, "Illegal invocation", &mut rv);
        return;
    };
    let this = args.this();
    let Some(st) =
        wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        reject_type_error(scope, "Illegal invocation", &mut rv);
        return;
    };

    let global = scope.get_current_context().global(scope);
    let opt = args.get(0);
    let mut signal_obj: Option<Local<v8::Object>> = None;
    if !opt.is_undefined() && !opt.is_null() {
        if !opt.is_object() && !opt.is_function() {
            reject_type_error(
                scope,
                "Failed to execute 'start' on 'IdleDetector': The provided value is not of type 'IdleOptions'.",
                &mut rv,
            );
            return;
        }
        let Ok(o) = Local::<v8::Object>::try_from(opt) else {
            reject_type_error(
                scope,
                "Failed to execute 'start' on 'IdleDetector': The provided value is not of type 'IdleOptions'.",
                &mut rv,
            );
            return;
        };
        let tk = v8::String::new(scope, "threshold").unwrap();
        if let Some(tv) = o.get(scope, tk.into()) {
            if !tv.is_undefined() {
                let n = tv.number_value(scope).unwrap_or(f64::NAN);
                if n.is_nan() || n < 60_000.0 {
                    reject_type_error(
                        scope,
                        "Failed to execute 'start' on 'IdleDetector': Threshold must be at least 60000ms.",
                        &mut rv,
                    );
                    return;
                }
            }
        }
        let sk = v8::String::new(scope, "signal").unwrap();
        if let Some(sv) = o.get(scope, sk.into()) {
            if !sv.is_undefined() {
                if !is_instance_of_global(scope, global, sv, "AbortSignal") {
                    reject_type_error(
                        scope,
                        "Failed to execute 'start' on 'IdleDetector': Failed to read the 'signal' property from 'IdleOptions': Failed to convert value to 'AbortSignal'.",
                        &mut rv,
                    );
                    return;
                }
                if let Ok(sig) = Local::<v8::Object>::try_from(sv) {
                    let abk = v8::String::new(scope, "aborted").unwrap();
                    if sig
                        .get(scope, abk.into())
                        .is_some_and(|v| v.boolean_value(scope))
                    {
                        let rk = v8::String::new(scope, "reason").unwrap();
                        let reason = sig
                            .get(scope, rk.into())
                            .filter(|v| !v.is_undefined())
                            .unwrap_or_else(|| {
                                new_dom_exception(scope, "The operation was aborted.", "AbortError")
                            });
                        if let Some(resolver) = v8::PromiseResolver::new(scope) {
                            let _ = resolver.reject(scope, reason);
                            rv.set(resolver.get_promise(scope).into());
                        }
                        return;
                    }
                    signal_obj = Some(sig);
                }
            }
        }
    }

    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let promise = resolver.get_promise(scope);

    let kst = v8::String::new(scope, "started").unwrap();
    let kab = v8::String::new(scope, "aborted").unwrap();
    let already_started = st
        .get(scope, kst.into())
        .is_some_and(|v| v.boolean_value(scope))
        && !st
            .get(scope, kab.into())
            .is_some_and(|v| v.boolean_value(scope));
    if already_started {
        let _ = resolver.resolve(scope, v8::undefined(scope).into());
        rv.set(promise.into());
        return;
    }

    if let Some(sig) = signal_obj {
        if let Some(ab_fn) = v8::Function::builder_raw(cb_idle_abort)
            .data(st.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            let ev_s: Local<v8::Value> = v8::String::new(scope, "abort").unwrap().into();
            let _ = call_method(scope, sig, "addEventListener", &[ev_s, ab_fn.into()]);
        }
    }

    let _ = st.set(scope, kst.into(), v8::Boolean::new(scope, true).into());
    let _ = st.set(scope, kab.into(), v8::Boolean::new(scope, false).into());

    let kw = v8::String::new(scope, "win").unwrap();
    let owner_win = st
        .get(scope, kw.into())
        .filter(|v| v.is_object() && !v.is_null())
        .unwrap_or_else(|| global.into());

    let win_entry = get_or_create_win_entry(scope, win_wm, owner_win);
    let kd = v8::String::new(scope, "detectors").unwrap();
    if let Some(detectors) = win_entry
        .get(scope, kd.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let mut found = false;
        let len = detectors.length();
        for i in 0..len {
            if detectors
                .get_index(scope, i)
                .is_some_and(|v| v.strict_equals(this.into()))
            {
                found = true;
                break;
            }
        }
        if !found {
            detectors.set_index(scope, len, this.into());
        }
    }

    let ko = v8::String::new(scope, "override").unwrap();
    let ku = v8::String::new(scope, "userState").unwrap();
    let ks = v8::String::new(scope, "screenState").unwrap();
    let (user_s, screen_s) = match win_entry
        .get(scope, ko.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        Some(ov) => (
            ov.get(scope, ku.into())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "active".to_string()),
            ov.get(scope, ks.into())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "unlocked".to_string()),
        ),
        None => ("active".to_string(), "unlocked".to_string()),
    };

    let uv: Local<v8::Value> = v8::String::new(scope, &user_s).unwrap().into();
    let sv: Local<v8::Value> = v8::String::new(scope, &screen_s).unwrap().into();
    let _ = st.set(scope, ku.into(), uv);
    let _ = st.set(scope, ks.into(), sv);

    fire_change_event(scope, global, this);

    let _ = resolver.resolve(scope, v8::undefined(scope).into());
    rv.set(promise.into());
}

unsafe extern "C" fn cb_idle_req_perm(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let global = scope.get_current_context().global(scope);
    let mut perm = "prompt".to_string();
    let pk = v8::String::new(scope, "__diting_permissions").unwrap();
    if let Some(map) = global
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for key_name in ["idleDetection", "idle-detection"] {
            let k = v8::String::new(scope, key_name).unwrap();
            if let Some(val) = map.get(scope, k.into()).filter(|v| v.is_string()) {
                perm = val.to_rust_string_lossy(scope);
                break;
            }
        }
    }
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let pv: Local<v8::Value> = v8::String::new(scope, &perm).unwrap().into();
    let _ = resolver.resolve(scope, pv);
    rv.set(resolver.get_promise(scope).into());
}

unsafe extern "C" fn cb_idle_override_op(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let (Some(wm), Some(win_wm)) = (
        data.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        data.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let is_clear = data
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        != 0;
    let global = scope.get_current_context().global(scope);
    let win_entry = get_or_create_win_entry(scope, win_wm, global.into());
    let ko = v8::String::new(scope, "override").unwrap();

    if is_clear {
        let _ = win_entry.set(scope, ko.into(), v8::null(scope).into());
        notify_detectors(scope, global, wm, win_entry, "active", "unlocked");
    } else {
        let user_s = if args.get(0).boolean_value(scope) {
            "active"
        } else {
            "idle"
        };
        let screen_s = if args.get(1).boolean_value(scope) {
            "unlocked"
        } else {
            "locked"
        };
        let ov = v8::Object::new(scope);
        let ku = v8::String::new(scope, "userState").unwrap();
        let ks = v8::String::new(scope, "screenState").unwrap();
        let uv: Local<v8::Value> = v8::String::new(scope, user_s).unwrap().into();
        let sv: Local<v8::Value> = v8::String::new(scope, screen_s).unwrap().into();
        let _ = ov.set(scope, ku.into(), uv);
        let _ = ov.set(scope, ks.into(), sv);
        let _ = win_entry.set(scope, ko.into(), ov.into());
        notify_detectors(scope, global, wm, win_entry, user_s, screen_s);
    }
}

pub fn install_idle_detector(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let (Some(wm), Some(win_wm)) = (new_weak_map(scope, global), new_weak_map(scope, global))
    else {
        return;
    };
    let wm_slot = alloc_patch_slot(scope, global, wm.into());

    let start_data = v8::Array::new(scope, 2);
    start_data.set_index(scope, 0, wm.into());
    start_data.set_index(scope, 1, win_wm.into());
    let start_slot = alloc_patch_slot(scope, global, start_data.into());

    if let Some((ctor_obj, proto)) = build_sub_iface(
        scope,
        global,
        "IdleDetector",
        0,
        "EventTarget",
        cb_idle_ctor,
        Some(wm_slot),
    ) {
        if let Some(gf) = make_native_fn(
            scope,
            cb_idle_user_state_get,
            "get userState",
            0,
            Some(wm_slot),
        ) {
            let k: Local<Name> = v8::String::new(scope, "userState").unwrap().into();
            define_accessor(scope, &h, proto, k, Some(gf), None, true, true);
        }
        if let Some(gf) = make_native_fn(
            scope,
            cb_idle_screen_state_get,
            "get screenState",
            0,
            Some(wm_slot),
        ) {
            let k: Local<Name> = v8::String::new(scope, "screenState").unwrap().into();
            define_accessor(scope, &h, proto, k, Some(gf), None, true, true);
        }
        let og = make_native_fn(
            scope,
            cb_idle_onchange_get,
            "get onchange",
            0,
            Some(wm_slot),
        );
        let os = make_native_fn(
            scope,
            cb_idle_onchange_set,
            "set onchange",
            1,
            Some(wm_slot),
        );
        let ok: Local<Name> = v8::String::new(scope, "onchange").unwrap().into();
        define_accessor(scope, &h, proto, ok, og, os, true, true);

        define_method_on(scope, proto, "start", 0, cb_idle_start, Some(start_slot));
        seal_iface(scope, ctor_obj, proto);

        if let Some(rf) = make_native_fn(scope, cb_idle_req_perm, "requestPermission", 0, None) {
            let rk = v8::String::new(scope, "requestPermission").unwrap();
            let _ =
                ctor_obj.define_own_property(scope, rk.into(), rf.into(), PropertyAttribute::NONE);
        }
    }

    for (is_clear, name, arity) in [
        (0, "__diting_setIdleOverride", 2),
        (1, "__diting_clearIdleOverride", 0),
    ] {
        let op_data = v8::Array::new(scope, 3);
        op_data.set_index(scope, 0, wm.into());
        op_data.set_index(scope, 1, win_wm.into());
        op_data.set_index(scope, 2, v8::Integer::new(scope, is_clear).into());
        let op_slot = alloc_patch_slot(scope, global, op_data.into());
        if let Some(f) = make_native_fn(scope, cb_idle_override_op, name, arity, Some(op_slot)) {
            let k = v8::String::new(scope, name).unwrap();
            let _ =
                global.define_own_property(scope, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
    }
}
