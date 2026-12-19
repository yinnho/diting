//! Native WebIDL Generic `Sensor` API family (Phase C3a).
//! Replaces `platform/sensor.impl.js`.

use super::convert::{dom_string, double, enum_str, fail, illegal_invocation, throw_dom_exception};
use super::finalize::{obj_helpers, ObjHelpers};
use super::finalize_window::{define_accessor, make_native_fn};
use super::notification_api::call_event_state_trusted;
use super::v8_util::{
    as_arr, as_fn, as_obj, idx_obj, istr, priv_get, priv_get_obj, priv_set_val, webidl_cb,
};
use super::value_families::{
    build_sub_iface, call_method, define_method_on, is_instance_of_global, parse_optional_dict,
    reflect_construct, require_args, require_new, seal_iface,
};
use v8::{Local, Name};

const PRIV_SENSOR: &[u8] = b"diting#sensor";
const PRIV_SENSOR_ERR_EV: &[u8] = b"diting#sensor_err_ev";

crate::webidl::v8_util::ext_refs!(=>
    cb_sensor_illegal_ctor, cb_sensor_concrete_ctor, cb_sensor_const_get, cb_sensor_start,
    cb_sensor_stop, cb_sensor_fire_error, cb_sensor_kind_null_get, cb_orient_populate_matrix,
    cb_sensor_err_ev_ctor, cb_sensor_err_ev_get,
);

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

webidl_cb!(fn cb_sensor_illegal_ctor(scope, args) {
    let idx = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let name = SENSOR_ABSTRACT_NAMES.get(idx).copied().unwrap_or("Sensor");
    fail(
        scope,
        "Illegal constructor",
        Some(&format!("Failed to construct '{name}'")),
    );
});

webidl_cb!(fn cb_sensor_concrete_ctor(scope, args, mut rv) {
    let idx = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let Some(&(name, _, kind)) = SENSOR_CONCRETE.get(idx) else {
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
        let fk = istr(scope, b"frequency");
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
        let rk = istr(scope, b"referenceFrame");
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
    let kh = istr(scope, b"h");
    let kt = istr(scope, b"t");
    let kk = istr(scope, b"k");
    let _ = st.set(scope, kh.into(), handlers.into());
    let _ = st.set(scope, kt.into(), v8::null(scope).into());
    let _ = st.set(scope, kk.into(), v8::Integer::new(scope, kind).into());
    priv_set_val(scope, self_v, PRIV_SENSOR, st.into());
    rv.set(self_v);
});

webidl_cb!(fn cb_sensor_const_get(scope, args, mut rv) {
    if priv_get_obj(scope, args.this(), PRIV_SENSOR).is_none() {
        illegal_invocation(scope);
        return;
    }
    let mode = args.data().int32_value(scope).unwrap_or(0);
    if mode == 0 {
        rv.set(v8::Boolean::new(scope, false).into());
    } else {
        rv.set(v8::null(scope).into());
    }
});

webidl_cb!(fn cb_sensor_fire_error(scope, args) {
    let Some(pair) = as_arr(args.data()) else {
        return;
    };
    let (Some(self_obj), Some(st)) = (idx_obj(scope, pair, 0), idx_obj(scope, pair, 1)) else {
        return;
    };
    let kt = istr(scope, b"t");
    let _ = st.set(scope, kt.into(), v8::null(scope).into());

    let global = scope.get_current_context().global(scope);
    let ek = istr(scope, b"SensorErrorEvent");
    let Some(ev_ctor) = global.get(scope, ek.into()).and_then(as_fn) else {
        return;
    };
    let dom_err = super::convert::new_dom_exception(
        scope,
        "Could not connect to a sensor",
        "NotReadableError",
    );
    let init = v8::Object::new(scope);
    let err_k = istr(scope, b"error");
    let _ = init.set(scope, err_k.into(), dom_err);
    let err_s: Local<v8::Value> = istr(scope, b"error").into();
    let Some(ev) = ev_ctor.new_instance(scope, &[err_s, init.into()]) else {
        return;
    };
    call_event_state_trusted(scope, global, ev.into());
    let _ = call_method(scope, self_obj, "dispatchEvent", &[ev.into()]);
});

webidl_cb!(fn cb_sensor_start(scope, args) {
    let this = args.this();
    let Some(st) = priv_get_obj(scope, this, PRIV_SENSOR) else {
        illegal_invocation(scope);
        return;
    };
    let kt = istr(scope, b"t");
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
});

webidl_cb!(fn cb_sensor_stop(scope, args) {
    let Some(st) = priv_get_obj(scope, args.this(), PRIV_SENSOR) else {
        illegal_invocation(scope);
        return;
    };
    let kt = istr(scope, b"t");
    if let Some(tid) = st.get(scope, kt.into()) {
        if !tid.is_null() && !tid.is_undefined() {
            let global = scope.get_current_context().global(scope);
            let _ = call_method(scope, global, "clearTimeout", &[tid]);
            let _ = st.set(scope, kt.into(), v8::null(scope).into());
        }
    }
});

fn check_sensor_kind(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<v8::Object>,
    want_kind: i32,
) -> bool {
    let Some(st) = priv_get_obj(scope, this, PRIV_SENSOR) else {
        illegal_invocation(scope);
        return false;
    };
    let kk = istr(scope, b"k");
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

webidl_cb!(fn cb_sensor_kind_null_get(scope, args, mut rv) {
    let want = args.data().int32_value(scope).unwrap_or(0);
    if !check_sensor_kind(scope, args.this(), want) {
        return;
    }
    rv.set(v8::null(scope).into());
});

webidl_cb!(fn cb_orient_populate_matrix(scope, args) {
    if !check_sensor_kind(scope, args.this(), 3) {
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
});

webidl_cb!(fn cb_sensor_err_ev_ctor(scope, args, mut rv) {
    const PRE: &str = "Failed to construct 'SensorErrorEvent'";
    if !require_new(scope, &args, PRE) || !require_args(scope, args.length(), 2, PRE) {
        return;
    }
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
    let Some(init_obj) = as_obj(init) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let type_v: Local<v8::Value> = v8::String::new(scope, &type_s).unwrap().into();
    let Some(ev) = reflect_construct(scope, global, "Event", &[type_v, init], args.new_target())
    else {
        return;
    };
    let ek = istr(scope, b"error");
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
    priv_set_val(scope, ev, PRIV_SENSOR_ERR_EV, err);
    rv.set(ev);
});

webidl_cb!(fn cb_sensor_err_ev_get(scope, args, mut rv) {
    let Some(err) = priv_get(scope, args.this(), PRIV_SENSOR_ERR_EV) else {
        illegal_invocation(scope);
        return;
    };
    rv.set(err);
});

// ---------------------------------------------------------------------------
// Installers
// ---------------------------------------------------------------------------

fn install_xyz_getters(
    scope: &mut v8::PinScope<'_, '_>,
    h: &ObjHelpers<'_>,
    proto: Local<v8::Object>,
    kind: i32,
) {
    let kv: Local<v8::Value> = v8::Integer::new(scope, kind).into();
    for axis in ["x", "y", "z"] {
        let gname = format!("get {axis}");
        if let Some(gf) = make_native_fn(scope, cb_sensor_kind_null_get, &gname, 0, Some(kv)) {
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
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let one: Local<v8::Value> = v8::Integer::new(scope, 1).into();
    // Sensor (abstract)
    if let Some((ctor_obj, sp)) = build_sub_iface(
        scope,
        global,
        "Sensor",
        0,
        "EventTarget",
        cb_sensor_illegal_ctor,
        Some(zero),
    ) {
        for name in ["activated", "hasReading"] {
            if let Some(gf) = make_native_fn(
                scope,
                cb_sensor_const_get,
                &format!("get {name}"),
                0,
                Some(zero),
            ) {
                let fk: Local<Name> = v8::String::new(scope, name).unwrap().into();
                define_accessor(scope, &h, sp, fk, Some(gf), None, true, true);
            }
        }
        if let Some(gf) = make_native_fn(scope, cb_sensor_const_get, "get timestamp", 0, Some(one))
        {
            let fk: Local<Name> = istr(scope, b"timestamp").into();
            define_accessor(scope, &h, sp, fk, Some(gf), None, true, true);
        }
        super::v8_util::install_priv_event_handlers(
            scope,
            &h,
            sp,
            "diting#sensor",
            &["error", "reading", "activate"],
        );
        define_method_on(scope, sp, "start", 0, cb_sensor_start, None);
        define_method_on(scope, sp, "stop", 0, cb_sensor_stop, None);
        seal_iface(scope, ctor_obj, sp);
    }

    // OrientationSensor (abstract)
    if let Some((ctor_obj, op)) = build_sub_iface(
        scope,
        global,
        "OrientationSensor",
        0,
        "Sensor",
        cb_sensor_illegal_ctor,
        Some(one),
    ) {
        let three: Local<v8::Value> = v8::Integer::new(scope, 3).into();
        if let Some(gf) = make_native_fn(
            scope,
            cb_sensor_kind_null_get,
            "get quaternion",
            0,
            Some(three),
        ) {
            let fk: Local<Name> = istr(scope, b"quaternion").into();
            define_accessor(scope, &h, op, fk, Some(gf), None, true, true);
        }
        define_method_on(
            scope,
            op,
            "populateMatrix",
            1,
            cb_orient_populate_matrix,
            None,
        );
        seal_iface(scope, ctor_obj, op);
    }

    // Concrete sensors
    for (idx, &(name, parent, kind)) in SENSOR_CONCRETE.iter().enumerate() {
        let iv: Local<v8::Value> = v8::Integer::new(scope, idx as i32).into();
        if let Some((ctor_obj, proto)) = build_sub_iface(
            scope,
            global,
            name,
            0,
            parent,
            cb_sensor_concrete_ctor,
            Some(iv),
        ) {
            if name == "Accelerometer" || name == "Gyroscope" {
                install_xyz_getters(scope, &h, proto, kind);
            }
            seal_iface(scope, ctor_obj, proto);
        }
    }

    // SensorErrorEvent
    if let Some((ctor_obj, ep)) = build_sub_iface(
        scope,
        global,
        "SensorErrorEvent",
        2,
        "Event",
        cb_sensor_err_ev_ctor,
        None,
    ) {
        if let Some(gf) = make_native_fn(scope, cb_sensor_err_ev_get, "get error", 0, None) {
            let fk: Local<Name> = istr(scope, b"error").into();
            define_accessor(scope, &h, ep, fk, Some(gf), None, true, true);
        }
        seal_iface(scope, ctor_obj, ep);
    }
}
