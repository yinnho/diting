//! Phase D1f: AbortSignal / AbortController and EventSource (SSE).
//!
//! Replaces:
//! - `abort_signals.js`
//! - `eventsource.js`

use v8::{
    self, FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue,
};

use super::blob_form_d1e::{
    call_global, call_method, def_named_accessor, get_prop, set_prop, v8_str,
};
use super::convert::{new_dom_exception, throw_type_error};
pub use super::eventsource_d1f::install_eventsource;
use super::eventsource_d1f::{cb_es_close, cb_eventsource_ctor};
use super::finalize_window::RawCb;
use super::tail_chrome157::make_ctor;
use super::tail_dom_canvas::{alloc_patch_slot, define_method_on, proto_of, read_patch_slot};
use super::value_families::{reflect_construct, seal_iface_ro};

pub(crate) fn abort_sse_d1f_external_refs() -> [RawCb; 15] {
    [
        cb_abort_signal_ctor,
        cb_as_aborted_get,
        cb_as_reason_get,
        cb_as_onabort_get,
        cb_as_onabort_set,
        cb_as_throw_if_aborted,
        cb_as_signal_abort,
        cb_as_static_abort,
        cb_as_static_timeout,
        cb_as_static_any,
        cb_abort_controller_ctor,
        cb_ac_abort,
        cb_eventsource_ctor,
        cb_es_close,
        cb_as_unused,
    ]
}

unsafe extern "C" fn cb_as_unused(_info: *const FunctionCallbackInfo) {}

use super::v8_util::mark_native_val as mark_native;

// ============================================================================
// 1. abort_signals.js
// ============================================================================

// Gate object in patch slot holds `{ open: false }`.
unsafe extern "C" fn cb_abort_signal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor AbortSignal cannot be invoked without 'new'",
        );
        return;
    }
    let nt = args.new_target();
    let nt_fn = Local::<v8::Function>::try_from(nt).ok().or_else(|| {
        get_prop(scope, global, "AbortSignal").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    });
    let Some(nt_fn) = nt_fn else {
        return;
    };
    let Some(inst_v) = reflect_construct(scope, global, "EventTarget", &[], nt_fn.into()) else {
        return;
    };
    let Ok(inst) = Local::<v8::Object>::try_from(inst_v) else {
        return;
    };

    let gate_slot = args.data().int32_value(scope).unwrap_or(-1);
    let gate = read_patch_slot(scope, global, gate_slot)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let is_open = gate
        .and_then(|g| get_prop(scope, g, "open"))
        .is_some_and(|v| v.boolean_value(scope));
    if !is_open {
        let nt_name = Local::<v8::Object>::try_from(nt)
            .ok()
            .and_then(|o| get_prop(scope, o, "name"))
            .filter(|v| v.boolean_value(scope))
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "?".to_string());
        let msg = format!("Failed to construct '{nt_name}': Illegal constructor");
        throw_type_error(scope, &msg);
        return;
    }
    if let Some(g) = gate {
        let f = v8::Boolean::new(scope, false);
        set_prop(scope, g, "open", f.into());
    }
    let f = v8::Boolean::new(scope, false);
    let u = v8::undefined(scope);
    let ka = v8_str(scope, "_aborted");
    let kr = v8_str(scope, "_reason");
    let _ = inst.define_own_property(scope, ka.into(), f.into(), PropertyAttribute::DONT_ENUM);
    let _ = inst.define_own_property(scope, kr.into(), u.into(), PropertyAttribute::DONT_ENUM);
    rv.set(inst.into());
}

unsafe extern "C" fn cb_as_aborted_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(v) = get_prop(scope, args.this(), "_aborted") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_as_reason_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(v) = get_prop(scope, args.this(), "_reason") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_as_onabort_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let v = get_prop(scope, args.this(), "_onabort")
        .filter(|x| x.boolean_value(scope))
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(v);
}

unsafe extern "C" fn cb_as_onabort_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let val: Local<'_, v8::Value> = if args.get(0).is_function() {
        args.get(0)
    } else {
        v8::null(scope).into()
    };
    let k = v8_str(scope, "_onabort");
    let _ = args
        .this()
        .define_own_property(scope, k.into(), val, PropertyAttribute::DONT_ENUM);
    crate::native::event_target::sync_on_handler_listener(scope, args.this(), "abort", val);
}

unsafe extern "C" fn cb_as_throw_if_aborted(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if get_prop(scope, this, "_aborted").is_some_and(|v| v.boolean_value(scope)) {
        let reason =
            get_prop(scope, this, "_reason").unwrap_or_else(|| v8::undefined(scope).into());
        scope.throw_exception(reason);
    }
}

unsafe extern "C" fn cb_as_signal_abort(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let aborted = get_prop(scope, this, "_aborted").is_some_and(|v| v.boolean_value(scope));
    if aborted {
        return;
    }
    let reason_arg = args.get(0);
    let realm_win =
        get_prop(scope, this, "_realmWin").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let reason: Local<'_, v8::Value> = if !reason_arg.is_undefined() {
        reason_arg
    } else {
        new_realm_dom_exception(
            scope,
            global,
            realm_win,
            "The operation was aborted.",
            "AbortError",
        )
    };
    let t = v8::Boolean::new(scope, true);
    set_prop(scope, this, "_aborted", t.into());
    set_prop(scope, this, "_reason", reason);
    let mut deps_to_fire: Vec<Local<v8::Object>> = Vec::new();
    if let Some(deps) =
        get_prop(scope, this, "_depSignals").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..deps.length() {
            if let Some(dep) = deps
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if !get_prop(scope, dep, "_aborted").is_some_and(|v| v.boolean_value(scope)) {
                    set_prop(scope, dep, "_aborted", t.into());
                    set_prop(scope, dep, "_reason", reason);
                    deps_to_fire.push(dep);
                }
            }
        }
    }
    dispatch_trusted_abort(scope, global, this);
    for dep in deps_to_fire {
        dispatch_trusted_abort(scope, global, dep);
    }
}

fn realm_win_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let wm = get_prop(scope, global, "__diting_fnRealmWin")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, wm, "get", &[obj.into()]).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn new_realm_dom_exception<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    realm_win: Option<Local<'_, v8::Object>>,
    msg: &str,
    name: &str,
) -> Local<'s, v8::Value> {
    if let Some(rw) = realm_win {
        if !rw.strict_equals(global.into()) {
            if let Some(ctor) = get_prop(scope, rw, "DOMException")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let mv = v8_str(scope, msg);
                let nv = v8_str(scope, name);
                if let Some(inst) = ctor.new_instance(scope, &[mv.into(), nv.into()]) {
                    return inst.into();
                }
            }
        }
    }
    new_dom_exception(scope, msg, name)
}

fn dispatch_trusted_abort(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) {
    if let Some(ev_ctor_v) = get_prop(scope, global, "Event") {
        if let Ok(ev_ctor) = Local::<v8::Function>::try_from(ev_ctor_v) {
            let ab = v8_str(scope, "abort");
            if let Some(ev) = ev_ctor.new_instance(scope, &[ab.into()]) {
                if let Some(st) = crate::native::event::state_of(scope, ev) {
                    let tr = v8::Boolean::new(scope, true);
                    let _ = st.set_index(scope, crate::native::event::S_TRUSTED, tr.into());
                }
                let _ = call_method(scope, target, "dispatchEvent", &[ev.into()]);
            }
        }
    }
}

fn push_unique_obj(
    scope: &mut v8::PinScope<'_, '_>,
    arr: Local<'_, v8::Array>,
    item: Local<'_, v8::Object>,
) {
    let len = arr.length();
    for i in 0..len {
        if arr
            .get_index(scope, i)
            .is_some_and(|v| v.strict_equals(item.into()))
        {
            return;
        }
    }
    arr.set_index(scope, len, item.into());
}

fn get_or_create_hidden_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    key: &str,
) -> Local<'s, v8::Array> {
    if let Some(a) = get_prop(scope, obj, key).and_then(|v| Local::<v8::Array>::try_from(v).ok()) {
        return a;
    }
    let a = v8::Array::new(scope, 0);
    let k = v8_str(scope, key);
    let _ = obj.define_own_property(scope, k.into(), a.into(), PropertyAttribute::DONT_ENUM);
    a
}

fn new_abort_controller<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let ac_ctor_v = get_prop(scope, global, "AbortController")?;
    let ac_ctor = Local::<v8::Function>::try_from(ac_ctor_v).ok()?;
    ac_ctor.new_instance(scope, &[])
}

unsafe extern "C" fn cb_as_static_abort(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let realm_win = realm_win_of(scope, global, args.this());
    let Some(ac) = new_abort_controller(scope, global) else {
        return;
    };
    let reason = if !args.get(0).is_undefined() {
        args.get(0)
    } else {
        new_realm_dom_exception(
            scope,
            global,
            realm_win,
            "The operation was aborted.",
            "AbortError",
        )
    };
    let _ = call_method(scope, ac, "abort", &[reason]);
    if let Some(sig) = get_prop(scope, ac, "signal") {
        rv.set(sig);
    }
}

unsafe extern "C" fn cb_as_static_timeout(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let ms_v = args.get(0);
    let is_valid = ms_v.is_number()
        && ms_v
            .number_value(scope)
            .is_some_and(|n| n.is_finite() && n >= 0.0);
    if !is_valid {
        throw_type_error(
            scope,
            "The provided value is negative or not a finite number",
        );
        return;
    }
    let realm_win = realm_win_of(scope, global, args.this());
    let Some(ac) = new_abort_controller(scope, global) else {
        return;
    };
    let rw_val: Local<v8::Value> = realm_win
        .map(Into::into)
        .unwrap_or_else(|| v8::null(scope).into());
    let payload = v8::Array::new_with_elements(scope, &[ac.into(), rw_val]);
    if let Some(cb) = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         _rv: v8::ReturnValue<'_>| {
            let global = scope.get_current_context().global(scope);
            if let Ok(arr) = Local::<v8::Array>::try_from(args.data()) {
                let rw = arr
                    .get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                if let Some(w) = rw {
                    if !w.strict_equals(global.into())
                        && !super::iframe_proxy_d1n::is_iframe_win_live(scope, w)
                    {
                        return;
                    }
                }
                if let Some(ac) = arr
                    .get_index(scope, 0)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let err = new_realm_dom_exception(
                        scope,
                        global,
                        rw,
                        "signal timed out",
                        "TimeoutError",
                    );
                    let _ = call_method(scope, ac, "abort", &[err]);
                }
            }
        },
    )
    .data(payload.into())
    .build(scope)
    {
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), ms_v]);
    }
    if let Some(sig) = get_prop(scope, ac, "signal") {
        rv.set(sig);
    }
}

unsafe extern "C" fn cb_as_static_any(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let signals_arg = args.get(0);
    let items: Vec<Local<'_, v8::Value>> = if signals_arg.boolean_value(scope) {
        let Some(v) = super::blob_form_d1e::collect_iterable(scope, signals_arg) else {
            return;
        };
        v
    } else {
        Vec::new()
    };
    let mut sig_objs: Vec<Local<'_, v8::Object>> = Vec::with_capacity(items.len());
    for s in items {
        if !s.is_object() || s.is_null() {
            throw_type_error(scope, "Argument 1 can not be converted to a sequence");
            return;
        }
        sig_objs.push(Local::<v8::Object>::try_from(s).unwrap());
    }
    let Some(ac) = new_abort_controller(scope, global) else {
        return;
    };
    let Some(res_sig) =
        get_prop(scope, ac, "signal").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    for &s_obj in &sig_objs {
        if get_prop(scope, s_obj, "aborted").is_some_and(|v| v.boolean_value(scope)) {
            let reason =
                get_prop(scope, s_obj, "reason").unwrap_or_else(|| v8::undefined(scope).into());
            let tr = v8::Boolean::new(scope, true);
            set_prop(scope, res_sig, "_aborted", tr.into());
            set_prop(scope, res_sig, "_reason", reason);
            rv.set(res_sig.into());
            return;
        }
    }
    let k_dep = v8_str(scope, "_isDependent");
    let tr = v8::Boolean::new(scope, true);
    let _ =
        res_sig.define_own_property(scope, k_dep.into(), tr.into(), PropertyAttribute::DONT_ENUM);
    let res_sources = get_or_create_hidden_array(scope, res_sig, "_sourceSignals");
    for s_obj in sig_objs {
        if get_prop(scope, s_obj, "_isDependent").is_some_and(|v| v.boolean_value(scope)) {
            if let Some(srcs) = get_prop(scope, s_obj, "_sourceSignals")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                for i in 0..srcs.length() {
                    if let Some(src) = srcs
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        push_unique_obj(scope, res_sources, src);
                        let deps = get_or_create_hidden_array(scope, src, "_depSignals");
                        push_unique_obj(scope, deps, res_sig);
                    }
                }
            }
        } else {
            push_unique_obj(scope, res_sources, s_obj);
            let deps = get_or_create_hidden_array(scope, s_obj, "_depSignals");
            push_unique_obj(scope, deps, res_sig);
        }
    }
    rv.set(res_sig.into());
}

unsafe extern "C" fn cb_abort_controller_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor AbortController cannot be invoked without 'new'",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    let gate_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(gate) = read_patch_slot(scope, global, gate_slot)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let t = v8::Boolean::new(scope, true);
        set_prop(scope, gate, "open", t.into());
    }
    if let Some(as_ctor_v) = get_prop(scope, global, "AbortSignal") {
        if let Ok(as_ctor) = Local::<v8::Function>::try_from(as_ctor_v) {
            if let Some(sig) = as_ctor.new_instance(scope, &[]) {
                if let Some(slot_v) =
                    call_global(scope, global, "__diting_liftSlot", &[this.into()])
                {
                    if let Ok(slot) = Local::<v8::Object>::try_from(slot_v) {
                        set_prop(scope, slot, "signal", sig.into());
                    }
                }
            }
        }
    }
    rv.set(this.into());
}

unsafe extern "C" fn cb_ac_abort(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(sig) =
        get_prop(scope, args.this(), "signal").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let _ = call_method(scope, sig, "_signalAbort", &[args.get(0)]);
}

pub fn install_abort_signals(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let gate = v8::Object::new(scope);
    let f = v8::Boolean::new(scope, false);
    set_prop(scope, gate, "open", f.into());
    let gate_slot = alloc_patch_slot(scope, global, gate.into());
    let gate_smi = v8::Integer::new(scope, gate_slot);

    let Some(as_ctor) = make_ctor(
        scope,
        cb_abort_signal_ctor,
        "AbortSignal",
        0,
        Some(gate_smi.into()),
    ) else {
        return;
    };
    let as_proto = get_prop(scope, as_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    if let Some(et_ctor) = get_prop(scope, global, "EventTarget") {
        let _ = as_ctor.set_prototype(scope, et_ctor);
    }
    if let Some(et_proto) = proto_of(scope, global, "EventTarget") {
        let _ = as_proto.set_prototype(scope, et_proto.into());
    }
    def_named_accessor(scope, as_proto, "aborted", Some(cb_as_aborted_get), None);
    def_named_accessor(scope, as_proto, "reason", Some(cb_as_reason_get), None);
    def_named_accessor(
        scope,
        as_proto,
        "onabort",
        Some(cb_as_onabort_get),
        Some(cb_as_onabort_set),
    );
    define_method_on(
        scope,
        as_proto,
        "throwIfAborted",
        cb_as_throw_if_aborted,
        0,
        None,
    );
    define_method_on(scope, as_proto, "_signalAbort", cb_as_signal_abort, 1, None);
    define_method_on(scope, as_ctor.into(), "abort", cb_as_static_abort, 1, None);
    define_method_on(
        scope,
        as_ctor.into(),
        "timeout",
        cb_as_static_timeout,
        1,
        None,
    );
    define_method_on(scope, as_ctor.into(), "any", cb_as_static_any, 1, None);
    seal_iface_ro(scope, as_ctor.into(), as_proto);
    set_prop(scope, global, "AbortSignal", as_ctor.into());

    let Some(ac_ctor) = make_ctor(
        scope,
        cb_abort_controller_ctor,
        "AbortController",
        0,
        Some(gate_smi.into()),
    ) else {
        return;
    };
    let ac_proto = get_prop(scope, ac_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    define_method_on(scope, ac_proto, "abort", cb_ac_abort, 1, None);
    seal_iface_ro(scope, ac_ctor.into(), ac_proto);
    set_prop(scope, global, "AbortController", ac_ctor.into());

    mark_native(scope, global, as_ctor.into());
    if let Some(m) = get_prop(scope, as_proto, "throwIfAborted") {
        mark_native(scope, global, m);
    }
    for name in ["abort", "timeout", "any"] {
        if let Some(m) = get_prop(scope, as_ctor.into(), name) {
            mark_native(scope, global, m);
        }
    }
    mark_native(scope, global, ac_ctor.into());
}
