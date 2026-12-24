//! AbortSignal / AbortController and EventSource (SSE).
//!
//! Replaces:
//! - `abort_signals.js`
//! - `eventsource.js`

use crate::webidl::core::v8_helpers::rv_opt;
use v8::{self, Local, PropertyAttribute};

use super::blob_form::{call_global, call_method, def_named_accessor, get_prop, set_prop, v8_str};
pub use super::eventsource::install_eventsource;
use super::eventsource::{cb_es_close, cb_eventsource_ctor};
use crate::webidl::core::convert::{new_dom_exception, throw_type_error};
use crate::webidl::core::value_families::{reflect_construct, seal_iface_ro};
use crate::webidl::window::tail_chrome157::make_ctor;
use crate::webidl::window::tail_dom_canvas::{alloc_patch_slot, define_method_on, proto_of};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_abort_signal_ctor, cb_as_aborted_get, cb_as_reason_get, cb_as_onabort_get,
    cb_as_onabort_set, cb_as_throw_if_aborted, cb_as_signal_abort, cb_as_static_abort,
    cb_as_static_timeout, cb_as_static_any, cb_abort_controller_ctor, cb_ac_abort,
    cb_eventsource_ctor, cb_es_close,
);

use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_obj, mark_native_val as mark_native, priv_get_obj, prop_arr,
    prop_bool, prop_fn, prop_obj, read_slot_obj, set_prop_bool, webidl_cb,
};

// ============================================================================
// 1. abort_signals.js
// ============================================================================

// Gate object in patch slot holds `{ open: false }`.
webidl_cb!(fn cb_abort_signal_ctor(scope, global, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor AbortSignal cannot be invoked without 'new'",
        );
        return None;
    }
    let nt = args.new_target();
    let nt_fn = as_fn(nt).or_else(|| prop_fn(scope, global, "AbortSignal"));
    let nt_fn = nt_fn?;
    let inst_v = reflect_construct(scope, global, "EventTarget", &[], nt_fn.into())?;
    let inst = as_obj(inst_v)?;

    let gate_slot = args.data().int32_value(scope).unwrap_or(-1);
    let gate = read_slot_obj(scope, global, gate_slot);
    let is_open = gate
        .and_then(|g| get_prop(scope, g, "open"))
        .is_some_and(|v| v.boolean_value(scope));
    if !is_open {
        let nt_name = as_obj(nt)
            .and_then(|o| get_prop(scope, o, "name"))
            .filter(|v| v.boolean_value(scope))
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "?".to_string());
        let msg = format!("Failed to construct '{nt_name}': Illegal constructor");
        throw_type_error(scope, &msg);
        return None;
    }
    if let Some(g) = gate {
        set_prop_bool(scope, g, "open", false);
    }
    let f = v8::Boolean::new(scope, false);
    let u = v8::undefined(scope);
    let ka = v8_str(scope, "_aborted");
    let kr = v8_str(scope, "_reason");
    let _ = inst.define_own_property(scope, ka.into(), f.into(), PropertyAttribute::DONT_ENUM);
    let _ = inst.define_own_property(scope, kr.into(), u.into(), PropertyAttribute::DONT_ENUM);
    rv.set(inst.into());
});

webidl_cb!(fn cb_as_aborted_get(scope, args, mut rv) {
    rv_opt(&mut rv, get_prop(scope, args.this(), "_aborted"));
});

webidl_cb!(fn cb_as_reason_get(scope, args, mut rv) {
    rv_opt(&mut rv, get_prop(scope, args.this(), "_reason"));
});

webidl_cb!(fn cb_as_onabort_get(scope, args, mut rv) {
    let v = get_prop(scope, args.this(), "_onabort")
        .filter(|x| x.boolean_value(scope))
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(v);
});

webidl_cb!(fn cb_as_onabort_set(scope, args) {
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
});

webidl_cb!(fn cb_as_throw_if_aborted(scope, args) {
    let this = args.this();
    if prop_bool(scope, this, "_aborted") {
        let reason =
            get_prop(scope, this, "_reason").unwrap_or_else(|| v8::undefined(scope).into());
        scope.throw_exception(reason);
    }
});

webidl_cb!(fn cb_as_signal_abort(scope, global, args) {
    let this = args.this();
    let aborted = prop_bool(scope, this, "_aborted");
    if aborted {
        return;
    }
    let reason_arg = args.get(0);
    let realm_win = prop_obj(scope, this, "_realmWin");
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
    set_prop_bool(scope, this, "_aborted", true);
    set_prop(scope, this, "_reason", reason);
    let mut deps_to_fire: Vec<Local<v8::Object>> = Vec::new();
    let mut scan_idx = 0usize;
    let mut cur_src = this;
    loop {
        if let Some(deps) = prop_arr(scope, cur_src, "_depSignals") {
            for i in 0..deps.length() {
                if let Some(dep) = idx_obj(scope, deps, i) {
                    if !prop_bool(scope, dep, "_aborted") {
                        set_prop_bool(scope, dep, "_aborted", true);
                        set_prop(scope, dep, "_reason", reason);
                        deps_to_fire.push(dep);
                    }
                }
            }
        }
        if scan_idx >= deps_to_fire.len() {
            break;
        }
        cur_src = deps_to_fire[scan_idx];
        scan_idx += 1;
    }
    run_abort_steps(scope, this);
    dispatch_trusted_abort(scope, global, this);
    for dep in deps_to_fire {
        run_abort_steps(scope, dep);
        dispatch_trusted_abort(scope, global, dep);
    }
});

fn realm_win_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let target = Local::<v8::Proxy>::try_from(obj)
        .ok()
        .and_then(|p| as_obj(p.get_target(scope)))
        .unwrap_or(obj);
    priv_get_obj(
        scope,
        target,
        crate::webidl::iframe::iframe_win_native::PRIV_FN_REALM_WIN,
    )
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
            if let Some(ctor) = prop_fn(scope, rw, "DOMException") {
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

const PRIV_ABORT_STEPS: &[u8] = b"diting#abort_steps";

/// DOM Standard §3.1.2: add an internal abort algorithm callback to an
/// `AbortSignal`. Unlike `addEventListener("abort", ...)`, internal abort
/// algorithms run before JS `"abort"` listeners, are immune to JS prototype
/// patching, and still execute when a browsing context is being torn down.
pub(crate) fn add_abort_step(
    scope: &mut v8::PinScope<'_, '_>,
    sig: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
) {
    let arr = match crate::webidl::core::v8_util::priv_get_arr(scope, sig, PRIV_ABORT_STEPS) {
        Some(a) => a,
        None => {
            let a = v8::Array::new(scope, 0);
            crate::webidl::core::v8_util::priv_set(scope, sig, PRIV_ABORT_STEPS, a.into());
            a
        }
    };
    let len = arr.length();
    arr.set_index(scope, len, cb.into());
}

/// DOM Standard §3.1.2: remove a previously registered internal abort algorithm.
pub(crate) fn remove_abort_step(
    scope: &mut v8::PinScope<'_, '_>,
    sig: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
) {
    let Some(arr) = crate::webidl::core::v8_util::priv_get_arr(scope, sig, PRIV_ABORT_STEPS) else {
        return;
    };
    let nv = v8::null(scope);
    for i in 0..arr.length() {
        if arr
            .get_index(scope, i)
            .is_some_and(|v| v.strict_equals(cb.into()))
        {
            arr.set_index(scope, i, nv.into());
        }
    }
}

pub(crate) fn run_abort_steps(scope: &mut v8::PinScope<'_, '_>, sig: Local<'_, v8::Object>) {
    let Some(arr) = crate::webidl::core::v8_util::priv_get_arr(scope, sig, PRIV_ABORT_STEPS) else {
        return;
    };
    let nv = v8::null(scope);
    crate::webidl::core::v8_util::priv_set(scope, sig, PRIV_ABORT_STEPS, nv.into());
    for i in 0..arr.length() {
        if let Some(f) = arr.get_index(scope, i).and_then(as_fn) {
            v8::tc_scope!(let tc, scope);
            let _ = f.call(tc, sig.into(), &[]);
            if tc.has_caught() {
                tc.reset();
            }
        }
    }
}

fn dispatch_trusted_abort(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
) {
    if let Some(ev_ctor_v) = get_prop(scope, global, "Event") {
        if let Some(ev_ctor) = as_fn(ev_ctor_v) {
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
    if let Some(a) = prop_arr(scope, obj, key) {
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
    let ac_ctor = as_fn(ac_ctor_v)?;
    ac_ctor.new_instance(scope, &[])
}

webidl_cb!(fn cb_as_static_abort(scope, global, args, mut rv) -> Option<()> {
    let realm_win = realm_win_of(scope, global, args.this());
    let ac = new_abort_controller(scope, global)?;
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
    rv_opt(&mut rv, get_prop(scope, ac, "signal"));
});

webidl_cb!(fn cb_as_static_timeout(scope, global, args, mut rv) {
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
         rv: v8::ReturnValue<'_>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, args, _rv| {
                let global = scope.get_current_context().global(scope);
                if let Some(arr) = as_arr(args.data()) {
                    let rw = idx_obj(scope, arr, 1);
                    if let Some(w) = rw {
                        if !w.strict_equals(global.into())
                            && !crate::webidl::iframe::iframe_proxy::is_iframe_win_live(scope, w)
                        {
                            return;
                        }
                    }
                    if let Some(ac) = idx_obj(scope, arr, 0) {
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
            });
        },
    )
    .data(payload.into())
    .build(scope)
    {
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), ms_v]);
    }
    rv_opt(&mut rv, get_prop(scope, ac, "signal"));
});

webidl_cb!(fn cb_as_static_any(scope, global, args, mut rv) -> Option<()> {
    let signals_arg = args.get(0);
    let items: Vec<Local<'_, v8::Value>> = if signals_arg.boolean_value(scope) {
        let v = super::blob_form::collect_iterable(scope, signals_arg)?;
        v
    } else {
        Vec::new()
    };
    let mut sig_objs: Vec<Local<'_, v8::Object>> = Vec::with_capacity(items.len());
    for s in items {
        if !s.is_object() || s.is_null() {
            throw_type_error(scope, "Argument 1 can not be converted to a sequence");
            return None;
        }
        sig_objs.push(Local::<v8::Object>::try_from(s).unwrap());
    }
    let ac = new_abort_controller(scope, global)?;
    let res_sig = prop_obj(scope, ac, "signal")?;
    for &s_obj in &sig_objs {
        if prop_bool(scope, s_obj, "aborted") {
            let reason =
                get_prop(scope, s_obj, "reason").unwrap_or_else(|| v8::undefined(scope).into());
            set_prop_bool(scope, res_sig, "_aborted", true);
            set_prop(scope, res_sig, "_reason", reason);
            rv.set(res_sig.into());
            return None;
        }
    }
    let k_dep = v8_str(scope, "_isDependent");
    let tr = v8::Boolean::new(scope, true);
    let _ =
        res_sig.define_own_property(scope, k_dep.into(), tr.into(), PropertyAttribute::DONT_ENUM);
    let res_sources = get_or_create_hidden_array(scope, res_sig, "_sourceSignals");
    for s_obj in sig_objs {
        if prop_bool(scope, s_obj, "_isDependent") {
            if let Some(srcs) = prop_arr(scope, s_obj, "_sourceSignals") {
                for i in 0..srcs.length() {
                    if let Some(src) = idx_obj(scope, srcs, i) {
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
});

webidl_cb!(fn cb_abort_controller_ctor(scope, args, mut rv) {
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
    if let Some(gate) = read_slot_obj(scope, global, gate_slot) {
        set_prop_bool(scope, gate, "open", true);
    }
    if let Some(as_ctor_v) = get_prop(scope, global, "AbortSignal") {
        if let Some(as_ctor) = as_fn(as_ctor_v) {
            if let Some(sig) = as_ctor.new_instance(scope, &[]) {
                if let Some(rw) =
                    crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
                {
                    let rwk = v8_str(scope, "_realmWin");
                    let _ = sig.define_own_property(
                        scope,
                        rwk.into(),
                        rw.into(),
                        PropertyAttribute::DONT_ENUM,
                    );
                }
                let slot = crate::webidl::core::runtime_shims::ensure_lift_slot(scope, this);
                set_prop(scope, slot, "signal", sig.into());
            }
        }
    }
    rv.set(this.into());
});

webidl_cb!(fn cb_ac_abort(scope, args) {
    let Some(sig) = prop_obj(scope, args.this(), "signal") else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let _ = call_method(scope, sig, "_signalAbort", &[args.get(0)]);
});

pub fn install_abort_signals(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let gate = v8::Object::new(scope);
    set_prop_bool(scope, gate, "open", false);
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
    let as_proto = prop_obj(scope, as_ctor.into(), "prototype").unwrap();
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
    let ac_proto = prop_obj(scope, ac_ctor.into(), "prototype").unwrap();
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
