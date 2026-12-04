//! Native WebIDL Generic `Sensor` API family (Phase C3a).
//! Replaces `platform/sensor.impl.js`.

use super::convert::{dom_string, double, enum_str, fail, illegal_invocation, throw_dom_exception};
use super::finalize::{obj_helpers, ObjHelpers};
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::notification_api::call_event_state_trusted;
use super::value_families::{
    build_sub_iface, call_method, define_method_on, is_instance_of_global, parse_optional_dict,
    reflect_construct, require_args, require_new, seal_iface,
};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

pub(crate) fn sensor_external_refs() -> [RawCb; 12] {
    [
        cb_sensor_illegal_ctor,
        cb_sensor_concrete_ctor,
        cb_sensor_const_get,
        cb_sensor_handler_get,
        cb_sensor_handler_set,
        cb_sensor_start,
        cb_sensor_stop,
        cb_sensor_fire_error,
        cb_sensor_kind_null_get,
        cb_orient_populate_matrix,
        cb_sensor_err_ev_ctor,
        cb_sensor_err_ev_get,
    ]
}

// ---------------------------------------------------------------------------
// Generic Sensor API
// ---------------------------------------------------------------------------

const SENSOR_ABSTRACT_NAMES: &[&str] = &["Sensor", "OrientationSensor"];
const SENSOR_CONCRETE: &[(&str, &str, i32)] = &[
    ("Accelerometer", "Sensor", 1),
    ("LinearAccelerationSensor", "Accelerometer", 1),
    ("GravitySensor", "Accelerometer", 1),
    ("Gyroscope", "Sensor", 2),
    ("AbsoluteOrientationSensor", "OrientationSensor", 3),
    ("RelativeOrientationSensor", "OrientationSensor", 3),
];
const COORD_SYSTEMS: &[&str] = &["device", "screen"];

unsafe extern "C" fn cb_sensor_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let name = SENSOR_ABSTRACT_NAMES.get(idx).copied().unwrap_or("Sensor");
    fail(
        scope,
        "Illegal constructor",
        Some(&format!("Failed to construct '{name}'")),
    );
}

unsafe extern "C" fn cb_sensor_concrete_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let idx = data
        .get_index(scope, 0)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let Some(&(name, _, kind)) = SENSOR_CONCRETE.get(idx) else {
        return;
    };
    let Some(wm) = data
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let ctx = format!("Failed to construct '{name}'");
    if !require_new(scope, &args, &ctx) {
        return;
    }
    let Some(opt) = parse_optional_dict(scope, args.get(0), "SpatialSensorOptions", &ctx) else {
        return;
    };
    if let Some(o) = opt {
        let fk = v8::String::new(scope, "frequency").unwrap();
        let Some(fv) = o.get(scope, fk.into()) else {
            return;
        };
        if !fv.is_undefined() {
            let fpre =
                format!("{ctx}: Failed to read the 'frequency' property from 'SensorOptions'");
            if double(scope, fv, &fpre).is_none() {
                return;
            }
        }
        let rk = v8::String::new(scope, "referenceFrame").unwrap();
        let Some(rv_val) = o.get(scope, rk.into()) else {
            return;
        };
        if !rv_val.is_undefined() {
            let rpre = format!(
                "{ctx}: Failed to read the 'referenceFrame' property from 'SpatialSensorOptions'"
            );
            if enum_str(scope, rv_val, "LocalCoordinateSystem", COORD_SYSTEMS, &rpre).is_none() {
                return;
            }
        }
    }

    let global = scope.get_current_context().global(scope);
    let Some(self_v) = reflect_construct(scope, global, "EventTarget", &[], args.new_target())
    else {
        return;
    };
    let st = v8::Object::new(scope);
    let handlers = v8::Array::new(scope, 3);
    for i in 0..3 {
        handlers.set_index(scope, i, v8::null(scope).into());
    }
    let kh = v8::String::new(scope, "h").unwrap();
    let kt = v8::String::new(scope, "t").unwrap();
    let kk = v8::String::new(scope, "k").unwrap();
    let _ = st.set(scope, kh.into(), handlers.into());
    let _ = st.set(scope, kt.into(), v8::null(scope).into());
    let _ = st.set(scope, kk.into(), v8::Integer::new(scope, kind).into());
    wm_set(scope, wm, self_v, st.into());
    rv.set(self_v);
}

unsafe extern "C" fn cb_sensor_const_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    if wm_get(scope, wm, args.this().into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_none()
    {
        illegal_invocation(scope);
        return;
    }
    let mode = data
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if mode == 0 {
        rv.set(v8::Boolean::new(scope, false).into());
    } else {
        rv.set(v8::null(scope).into());
    }
}

unsafe extern "C" fn cb_sensor_handler_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let kh = v8::String::new(scope, "h").unwrap();
    if let Some(val) = st
        .get(scope, kh.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|a| a.get_index(scope, idx))
    {
        rv.set(val);
    }
}

unsafe extern "C" fn cb_sensor_handler_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let idx = data
        .get_index(scope, 1)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let Some(st) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let kh = v8::String::new(scope, "h").unwrap();
    if let Some(arr) = st
        .get(scope, kh.into())
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let v = args.get(0);
        let next: Local<v8::Value> = if v.is_function() {
            v
        } else {
            v8::null(scope).into()
        };
        arr.set_index(scope, idx, next);
    }
}

unsafe extern "C" fn cb_sensor_fire_error(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);

    let Ok(pair) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(self_obj), Some(st)) = (
        pair.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        pair.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let kt = v8::String::new(scope, "t").unwrap();
    let _ = st.set(scope, kt.into(), v8::null(scope).into());

    let global = scope.get_current_context().global(scope);
    let ek = v8::String::new(scope, "SensorErrorEvent").unwrap();
    let Some(ev_ctor) = global
        .get(scope, ek.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let dom_err = super::convert::new_dom_exception(
        scope,
        "Could not connect to a sensor",
        "NotReadableError",
    );
    let init = v8::Object::new(scope);
    let err_k = v8::String::new(scope, "error").unwrap();
    let _ = init.set(scope, err_k.into(), dom_err);
    let err_s: Local<v8::Value> = v8::String::new(scope, "error").unwrap().into();
    let Some(ev) = ev_ctor.new_instance(scope, &[err_s, init.into()]) else {
        return;
    };
    call_event_state_trusted(scope, global, ev.into());
    let _ = call_method(scope, self_obj, "dispatchEvent", &[ev.into()]);
}

unsafe extern "C" fn cb_sensor_start(info: *const FunctionCallbackInfo) {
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
    let this = args.this();
    let Some(st) =
        wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let kt = v8::String::new(scope, "t").unwrap();
    if let Some(cur) = st.get(scope, kt.into()) {
        if !cur.is_null() && !cur.is_undefined() {
            return;
        }
    }
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, this.into());
    pair.set_index(scope, 1, st.into());
    let Some(fire_fn) = v8::Function::builder_raw(cb_sensor_fire_error)
        .data(pair.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    if let Some(tid) = call_method(scope, global, "setTimeout", &[fire_fn.into(), zero]) {
        let _ = st.set(scope, kt.into(), tid);
    }
}

unsafe extern "C" fn cb_sensor_stop(info: *const FunctionCallbackInfo) {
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
    let kt = v8::String::new(scope, "t").unwrap();
    if let Some(tid) = st.get(scope, kt.into()) {
        if !tid.is_null() && !tid.is_undefined() {
            let global = scope.get_current_context().global(scope);
            let _ = call_method(scope, global, "clearTimeout", &[tid]);
            let _ = st.set(scope, kt.into(), v8::null(scope).into());
        }
    }
}

fn check_sensor_kind(
    scope: &mut v8::PinScope<'_, '_>,
    wm: Local<v8::Object>,
    this: Local<v8::Object>,
    want_kind: i32,
) -> bool {
    let Some(st) =
        wm_get(scope, wm, this.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return false;
    };
    let kk = v8::String::new(scope, "k").unwrap();
    let got = st
        .get(scope, kk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if got != want_kind {
        illegal_invocation(scope);
        return false;
    }
    true
}

unsafe extern "C" fn cb_sensor_kind_null_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    let Some(data) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let Some(wm) = data
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal_invocation(scope);
        return;
    };
    let want = data
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if !check_sensor_kind(scope, wm, args.this(), want) {
        return;
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_orient_populate_matrix(info: *const FunctionCallbackInfo) {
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
    if !check_sensor_kind(scope, wm, args.this(), 3) {
        return;
    }
    const PRE: &str = "Failed to execute 'populateMatrix' on 'OrientationSensor'";
    if !require_args(scope, args.length(), 1, PRE) {
        return;
    }
    let m = args.get(0);
    let global = scope.get_current_context().global(scope);
    let is_f32 = m.is_float32_array();
    let is_f64 = m.is_float64_array();
    let is_arr = is_f32 || is_f64;
    let is_mat = is_instance_of_global(scope, global, m, "DOMMatrix");
    if !is_arr && !is_mat {
        fail(
            scope,
            "The provided value is not of type '(DOMMatrix or Float32Array or Float64Array)'.",
            Some(PRE),
        );
        return;
    }
    if is_arr {
        if let Ok(ta) = Local::<v8::TypedArray>::try_from(m) {
            if ta.length() < 16 {
                fail(
                    scope,
                    "Target buffer must have at least 16 elements.",
                    Some(PRE),
                );
                return;
            }
        }
    }
    throw_dom_exception(
        scope,
        &format!("{PRE}: Sensor data is not available."),
        "NotReadableError",
    );
}

unsafe extern "C" fn cb_sensor_err_ev_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);

    const PRE: &str = "Failed to construct 'SensorErrorEvent'";
    if !require_new(scope, &args, PRE) || !require_args(scope, args.length(), 2, PRE) {
        return;
    }
    let Some(wm) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(type_s) = dom_string(scope, args.get(0), PRE) else {
        return;
    };
    let init = args.get(1);
    if init.is_null_or_undefined() || (!init.is_object() && !init.is_function()) {
        fail(
            scope,
            "The provided value is not of type 'SensorErrorEventInit'.",
            Some(PRE),
        );
        return;
    }
    let Ok(init_obj) = Local::<v8::Object>::try_from(init) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let type_v: Local<v8::Value> = v8::String::new(scope, &type_s).unwrap().into();
    let Some(ev) = reflect_construct(scope, global, "Event", &[type_v, init], args.new_target())
    else {
        return;
    };
    let ek = v8::String::new(scope, "error").unwrap();
    let Some(err) = init_obj.get(scope, ek.into()) else {
        return;
    };
    let epre = format!("{PRE}: Failed to read the 'error' property from 'SensorErrorEventInit'");
    if err.is_undefined() {
        fail(scope, "Required member is undefined.", Some(&epre));
        return;
    }
    if !is_instance_of_global(scope, global, err, "DOMException") {
        fail(
            scope,
            "Failed to convert value to 'DOMException'.",
            Some(&epre),
        );
        return;
    }
    wm_set(scope, wm, ev, err);
    rv.set(ev);
}

unsafe extern "C" fn cb_sensor_err_ev_get(info: *const FunctionCallbackInfo) {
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
    let Some(err) = wm_get(scope, wm, args.this().into()) else {
        illegal_invocation(scope);
        return;
    };
    if err.is_undefined() {
        illegal_invocation(scope);
        return;
    }
    rv.set(err);
}

// ---------------------------------------------------------------------------
// Installers
// ---------------------------------------------------------------------------

fn install_xyz_getters(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    wm: Local<v8::Object>,
    kind: i32,
) {
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, wm.into());
    pair.set_index(scope, 1, v8::Integer::new(scope, kind).into());
    let slot = alloc_patch_slot(scope, global, pair.into());
    for axis in ["x", "y", "z"] {
        let gname = format!("get {axis}");
        if let Some(gf) = make_native_fn(scope, cb_sensor_kind_null_get, &gname, 0, Some(slot)) {
            let k: Local<Name> = v8::String::new(scope, axis).unwrap().into();
            define_accessor(scope, h, proto, k, Some(gf), None, true, true);
        }
    }
}

pub fn install_sensor_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    // --- Generic Sensor family ---
    if let (Some(wm), Some(ev_wm)) = (new_weak_map(scope, global), new_weak_map(scope, global)) {
        // Sensor (abstract)
        let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        if let Some((ctor_obj, sp)) = build_sub_iface(
            scope,
            global,
            "Sensor",
            0,
            "EventTarget",
            cb_sensor_illegal_ctor,
            Some(zero),
        ) {
            let bool_pair = v8::Array::new(scope, 2);
            bool_pair.set_index(scope, 0, wm.into());
            bool_pair.set_index(scope, 1, v8::Integer::new(scope, 0).into());
            let bool_slot = alloc_patch_slot(scope, global, bool_pair.into());
            for name in ["activated", "hasReading"] {
                if let Some(gf) = make_native_fn(
                    scope,
                    cb_sensor_const_get,
                    &format!("get {name}"),
                    0,
                    Some(bool_slot),
                ) {
                    let fk: Local<Name> = v8::String::new(scope, name).unwrap().into();
                    define_accessor(scope, &h, sp, fk, Some(gf), None, true, true);
                }
            }
            let null_pair = v8::Array::new(scope, 2);
            null_pair.set_index(scope, 0, wm.into());
            null_pair.set_index(scope, 1, v8::Integer::new(scope, 1).into());
            let null_slot = alloc_patch_slot(scope, global, null_pair.into());
            if let Some(gf) = make_native_fn(
                scope,
                cb_sensor_const_get,
                "get timestamp",
                0,
                Some(null_slot),
            ) {
                let fk: Local<Name> = v8::String::new(scope, "timestamp").unwrap().into();
                define_accessor(scope, &h, sp, fk, Some(gf), None, true, true);
            }
            for (i, ev) in ["error", "reading", "activate"].iter().enumerate() {
                let pair = v8::Array::new(scope, 2);
                pair.set_index(scope, 0, wm.into());
                pair.set_index(scope, 1, v8::Integer::new(scope, i as i32).into());
                let slot = alloc_patch_slot(scope, global, pair.into());
                let prop = format!("on{ev}");
                let gf = make_native_fn(
                    scope,
                    cb_sensor_handler_get,
                    &format!("get {prop}"),
                    0,
                    Some(slot),
                );
                let sf = make_native_fn(
                    scope,
                    cb_sensor_handler_set,
                    &format!("set {prop}"),
                    1,
                    Some(slot),
                );
                let fk: Local<Name> = v8::String::new(scope, &prop).unwrap().into();
                define_accessor(scope, &h, sp, fk, gf, sf, true, true);
            }
            let wm_slot = alloc_patch_slot(scope, global, wm.into());
            define_method_on(scope, sp, "start", 0, cb_sensor_start, Some(wm_slot));
            define_method_on(scope, sp, "stop", 0, cb_sensor_stop, Some(wm_slot));
            seal_iface(scope, ctor_obj, sp);
        }

        // OrientationSensor (abstract)
        let one: Local<v8::Value> = v8::Integer::new(scope, 1).into();
        if let Some((ctor_obj, op)) = build_sub_iface(
            scope,
            global,
            "OrientationSensor",
            0,
            "Sensor",
            cb_sensor_illegal_ctor,
            Some(one),
        ) {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, wm.into());
            pair.set_index(scope, 1, v8::Integer::new(scope, 3).into());
            let qslot = alloc_patch_slot(scope, global, pair.into());
            if let Some(gf) = make_native_fn(
                scope,
                cb_sensor_kind_null_get,
                "get quaternion",
                0,
                Some(qslot),
            ) {
                let fk: Local<Name> = v8::String::new(scope, "quaternion").unwrap().into();
                define_accessor(scope, &h, op, fk, Some(gf), None, true, true);
            }
            let wm_slot = alloc_patch_slot(scope, global, wm.into());
            define_method_on(
                scope,
                op,
                "populateMatrix",
                1,
                cb_orient_populate_matrix,
                Some(wm_slot),
            );
            seal_iface(scope, ctor_obj, op);
        }

        // Concrete sensors
        for (idx, &(name, parent, kind)) in SENSOR_CONCRETE.iter().enumerate() {
            let pair = v8::Array::new(scope, 2);
            pair.set_index(scope, 0, v8::Integer::new(scope, idx as i32).into());
            pair.set_index(scope, 1, wm.into());
            let slot = alloc_patch_slot(scope, global, pair.into());
            if let Some((ctor_obj, proto)) = build_sub_iface(
                scope,
                global,
                name,
                0,
                parent,
                cb_sensor_concrete_ctor,
                Some(slot),
            ) {
                if name == "Accelerometer" || name == "Gyroscope" {
                    install_xyz_getters(scope, global, &h, proto, wm, kind);
                }
                seal_iface(scope, ctor_obj, proto);
            }
        }

        // SensorErrorEvent
        let ev_slot = alloc_patch_slot(scope, global, ev_wm.into());
        if let Some((ctor_obj, ep)) = build_sub_iface(
            scope,
            global,
            "SensorErrorEvent",
            2,
            "Event",
            cb_sensor_err_ev_ctor,
            Some(ev_slot),
        ) {
            if let Some(gf) =
                make_native_fn(scope, cb_sensor_err_ev_get, "get error", 0, Some(ev_slot))
            {
                let fk: Local<Name> = v8::String::new(scope, "error").unwrap().into();
                define_accessor(scope, &h, ep, fk, Some(gf), None, true, true);
            }
            seal_iface(scope, ctor_obj, ep);
        }
    }
}
