//! Native WebIDL UIEvent family (`UIEvent`, `MouseEvent`, `WheelEvent`,
//! `KeyboardEvent`, `InputEvent`, `FocusEvent`, `CompositionEvent`,
//! `PointerEvent`, and `__diting_uiOffset`) (Phase C3c-2).
//! Replaces `platform/uievent.impl.js`.

use super::convert::{dom_string, fail, illegal_invocation};
use super::finalize::obj_helpers;
use super::finalize_window::{define_accessor, make_native_fn, RawCb};
use super::uievent_defs::{
    chain_for, conv_event_target, conv_window, convert_ui_val, default_to_js, kind_for,
    spherical_to_tilt, tilt_to_spherical, wrap_int, CLS_NAMES,
};
use super::v8_util::{
    as_arr, as_obj, istr, priv_get, priv_get_obj, priv_get_val_obj, priv_set, priv_set_val,
    webidl_cb,
};
use super::value_families::{
    build_sub_iface, call_method, define_method_on, push_hide_list, require_args, require_new,
    seal_iface,
};
use v8::{FunctionCallbackArguments, Local, Name, PropertyAttribute};

const PRIV_UIEVENT_SLOT: &[u8] = b"diting#uievent_slot";
const PRIV_UIEVENT_EV_CTOR: &[u8] = b"diting#uievent_ev_ctor";

crate::webidl::v8_util::ext_refs!(=>
    cb_uievent_ctor, cb_uievent_slot_getter, cb_uievent_derived_getter,
    cb_uievent_get_mod_state, cb_uievent_empty_array, cb_uievent_init_ui, cb_uievent_init_mouse,
    cb_uievent_init_key, cb_uievent_init_comp, cb_uievent_set_offset, cb_uievent_null_getter,
    cb_uievent_which_getter,
);

fn get_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(s) = priv_get_val_obj(scope, this, PRIV_UIEVENT_SLOT) {
        return Some(s);
    }
    illegal_invocation(scope);
    None
}

fn scroll_offset(scope: &mut v8::PinScope<'_, '_>, x: bool) -> f64 {
    let global = scope.get_current_context().global(scope);
    let (k1, k2) = if x {
        ("scrollX", "pageXOffset")
    } else {
        ("scrollY", "pageYOffset")
    };
    for k in [k1, k2] {
        let sk = v8::String::new(scope, k).unwrap();
        if let Some(v) = global.get(scope, sk.into()) {
            if v.boolean_value(scope) {
                if let Some(n) = v.number_value(scope) {
                    return n;
                }
            }
        }
    }
    0.0
}

fn legacy_init(
    scope: &mut v8::PinScope<'_, '_>,
    ev: Local<v8::Object>,
    args: &FunctionCallbackArguments<'_>,
) -> bool {
    let epk = istr(scope, b"eventPhase");
    if ev
        .get(scope, epk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        != 0
    {
        return false;
    }
    let Some(t) = dom_string(scope, args.get(0), "") else {
        return false;
    };
    let t_js: Local<v8::Value> = v8::String::new(scope, &t).unwrap().into();
    let b: Local<v8::Value> = v8::Boolean::new(scope, args.get(1).boolean_value(scope)).into();
    let c: Local<v8::Value> = v8::Boolean::new(scope, args.get(2).boolean_value(scope)).into();
    call_method(scope, ev, "initEvent", &[t_js, b, c]);
    true
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

webidl_cb!(fn cb_uievent_ctor(scope, args, mut rv) {
    let cls_id = args.data().uint32_value(scope).unwrap_or(0) as usize;
    let name = CLS_NAMES[cls_id];
    let pre = format!("Failed to construct '{name}'");

    if !require_new(scope, &args, &pre) {
        return;
    }
    if !require_args(scope, args.length(), 1, &pre) {
        return;
    }
    let Some(ev_type) = dom_string(scope, args.get(0), &pre) else {
        return;
    };
    let init = args.get(1);
    let chain = chain_for(cls_id);
    let last_dict = chain[chain.len() - 1].dict_name;
    let init_obj = if init.is_undefined() || init.is_null() {
        None
    } else if init.is_object() || init.is_function() {
        as_obj(init)
    } else {
        fail(
            scope,
            &format!("The provided value is not of type '{last_dict}'."),
            Some(&pre),
        );
        return;
    };

    let global = scope.get_current_context().global(scope);
    let Some(native_event) = priv_get(scope, global, PRIV_UIEVENT_EV_CTOR) else {
        return;
    };
    let rk = istr(scope, b"Reflect");
    let Some(refl) = global.get(scope, rk.into()).and_then(as_obj) else {
        return;
    };
    let ev_args = if let Some(io) = init_obj {
        let a = v8::Array::new(scope, 2);
        a.set_index(scope, 0, v8::String::new(scope, &ev_type).unwrap().into());
        a.set_index(scope, 1, io.into());
        a
    } else {
        let a = v8::Array::new(scope, 1);
        a.set_index(scope, 0, v8::String::new(scope, &ev_type).unwrap().into());
        a
    };
    let Some(ev) = call_method(
        scope,
        refl,
        "construct",
        &[native_event, ev_args.into(), args.new_target()],
    ) else {
        return;
    };

    let s = v8::Object::new(scope);
    let kk = istr(scope, b"_kind");
    s.set(
        scope,
        kk.into(),
        v8::Integer::new(scope, kind_for(cls_id)).into(),
    );

    for dict in chain {
        for field in dict.fields {
            let fk = v8::String::new(scope, field.name).unwrap();
            let raw = if let Some(io) = init_obj {
                let Some(v) = io.get(scope, fk.into()) else {
                    return;
                };
                v
            } else {
                v8::undefined(scope).into()
            };
            let val = if raw.is_undefined() {
                default_to_js(scope, field.default)
            } else {
                let fpre = format!(
                    "{pre}: Failed to read the '{}' property from '{}'",
                    field.name, dict.dict_name
                );
                let Some(c) = convert_ui_val(scope, field.conv, raw, &fpre) else {
                    return;
                };
                c
            };
            s.set(scope, fk.into(), val);
        }
    }

    if cls_id == 7 {
        let txk = istr(scope, b"tiltX");
        let tyk = istr(scope, b"tiltY");
        let altk = istr(scope, b"altitudeAngle");
        let azk = istr(scope, b"azimuthAngle");
        let tx_v = s
            .get(scope, txk.into())
            .unwrap_or_else(|| v8::undefined(scope).into());
        let ty_v = s
            .get(scope, tyk.into())
            .unwrap_or_else(|| v8::undefined(scope).into());
        let alt_v = s
            .get(scope, altk.into())
            .unwrap_or_else(|| v8::undefined(scope).into());
        let az_v = s
            .get(scope, azk.into())
            .unwrap_or_else(|| v8::undefined(scope).into());
        let has_tilt = !tx_v.is_undefined() || !ty_v.is_undefined();
        let has_ang = !alt_v.is_undefined() || !az_v.is_undefined();

        let mut tx = if tx_v.is_undefined() {
            None
        } else {
            tx_v.number_value(scope)
        };
        let mut ty = if ty_v.is_undefined() {
            None
        } else {
            ty_v.number_value(scope)
        };
        let mut alt = if alt_v.is_undefined() {
            None
        } else {
            alt_v.number_value(scope)
        };
        let mut az = if az_v.is_undefined() {
            None
        } else {
            az_v.number_value(scope)
        };

        if has_ang && !has_tilt {
            let (ntx, nty) = spherical_to_tilt(
                alt.unwrap_or(std::f64::consts::FRAC_PI_2),
                az.unwrap_or(0.0),
            );
            tx = Some(ntx);
            ty = Some(nty);
        }
        let tx_f = tx.unwrap_or(0.0);
        let ty_f = ty.unwrap_or(0.0);
        s.set(scope, txk.into(), v8::Number::new(scope, tx_f).into());
        s.set(scope, tyk.into(), v8::Number::new(scope, ty_f).into());

        if !has_ang || alt.is_none() || az.is_none() {
            let (nalt, naz) = tilt_to_spherical(tx_f, ty_f);
            if alt.is_none() {
                alt = Some(nalt);
            }
            if az.is_none() {
                az = Some(naz);
            }
        }
        s.set(
            scope,
            altk.into(),
            v8::Number::new(scope, alt.unwrap_or(0.0)).into(),
        );
        s.set(
            scope,
            azk.into(),
            v8::Number::new(scope, az.unwrap_or(0.0)).into(),
        );
    }

    let oxk = istr(scope, b"offX");
    let oyk = istr(scope, b"offY");
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    s.set(scope, oxk.into(), undef);
    s.set(scope, oyk.into(), undef);

    priv_set_val(scope, ev, PRIV_UIEVENT_SLOT, s.into());
    rv.set(ev);
});

webidl_cb!(fn cb_uievent_slot_getter(scope, args, mut rv) {
    let fk = args.data();
    let Some(s) = get_slot(scope, args.this().into()) else {
        return;
    };
    if let Some(v) = s.get(scope, fk) {
        let out = if fk.to_rust_string_lossy(scope) == "relatedTarget" {
            super::event_hooks_d1j::retarget_value_for_event(scope, args.this(), v)
        } else {
            v
        };
        rv.set(out);
    }
});

webidl_cb!(fn cb_uievent_null_getter(scope, args, mut rv) {
    if get_slot(scope, args.this().into()).is_none() {
        return;
    }
    rv.set(v8::null(scope).into());
});

webidl_cb!(fn cb_uievent_which_getter(scope, args, mut rv) {
    let Some(s) = get_slot(scope, args.this().into()) else {
        return;
    };
    let kk = istr(scope, b"_kind");
    let kind = s
        .get(scope, kk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let val = match kind {
        1 => {
            let bk = istr(scope, b"button");
            s.get(scope, bk.into())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0)
                + 1.0
        }
        2 => {
            let kck = istr(scope, b"keyCode");
            s.get(scope, kck.into())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0)
        }
        _ => 0.0,
    };
    rv.set(v8::Number::new(scope, val).into());
});

webidl_cb!(fn cb_uievent_derived_getter(scope, args, mut rv) {
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let Some(s) = get_slot(scope, args.this().into()) else {
        return;
    };
    let read_f = |sc: &mut v8::PinScope<'_, '_>, k: &str| -> f64 {
        let sk = v8::String::new(sc, k).unwrap();
        s.get(sc, sk.into())
            .and_then(|v| v.number_value(sc))
            .unwrap_or(0.0)
    };
    let out = match tag {
        0 => read_f(scope, "clientX") + scroll_offset(scope, true),
        1 => read_f(scope, "clientY") + scroll_offset(scope, false),
        2 => {
            let oxk = istr(scope, b"offX");
            if let Some(v) = s.get(scope, oxk.into()).filter(|v| !v.is_undefined()) {
                rv.set(v);
                return;
            }
            read_f(scope, "clientX") + scroll_offset(scope, true)
        }
        3 => {
            let oyk = istr(scope, b"offY");
            if let Some(v) = s.get(scope, oyk.into()).filter(|v| !v.is_undefined()) {
                rv.set(v);
                return;
            }
            read_f(scope, "clientY") + scroll_offset(scope, false)
        }
        4 => {
            let t = read_f(scope, "deltaX").trunc();
            if t == 0.0 {
                0.0
            } else {
                t
            }
        }
        5 => {
            let t = read_f(scope, "deltaY").trunc();
            if t == 0.0 {
                0.0
            } else {
                t
            }
        }
        6 => {
            let dy = read_f(scope, "deltaY").trunc();
            let dx = read_f(scope, "deltaX").trunc();
            let r = if dy != 0.0 { dy } else { dx };
            if r == 0.0 {
                0.0
            } else {
                r
            }
        }
        _ => 0.0,
    };
    rv.set(v8::Number::new(scope, out).into());
});

webidl_cb!(fn cb_uievent_get_mod_state(scope, args, mut rv) {
    let tag = args.data().int32_value(scope).unwrap_or(0);
    let cls = if tag == 0 {
        "MouseEvent"
    } else {
        "KeyboardEvent"
    };
    let pre = format!("Failed to execute 'getModifierState' on '{cls}'");
    let Some(s) = get_slot(scope, args.this().into()) else {
        return;
    };
    if !require_args(scope, args.length(), 1, &pre) {
        return;
    }
    let Some(k) = dom_string(scope, args.get(0), &pre) else {
        return;
    };
    let prop = match k.as_str() {
        "Control" => Some("ctrlKey".to_string()),
        "Shift" => Some("shiftKey".to_string()),
        "Alt" => Some("altKey".to_string()),
        "Meta" => Some("metaKey".to_string()),
        "AltGraph" | "CapsLock" | "Fn" | "FnLock" | "Hyper" | "NumLock" | "ScrollLock"
        | "Super" | "Symbol" | "SymbolLock" => Some(format!("modifier{k}")),
        _ => None,
    };
    let res = prop
        .and_then(|p| {
            let pk = v8::String::new(scope, &p).unwrap();
            s.get(scope, pk.into())
        })
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    rv.set(v8::Boolean::new(scope, res).into());
});

webidl_cb!(fn cb_uievent_empty_array(scope, args, mut rv) {
    if get_slot(scope, args.this().into()).is_none() {
        return;
    }
    rv.set(v8::Array::new(scope, 0).into());
});

webidl_cb!(fn cb_uievent_init_ui(scope, args) {
    let pre = "Failed to execute 'initUIEvent' on 'UIEvent'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(s) = get_slot(scope, args.this().into()) else {
        return;
    };
    if !legacy_init(scope, args.this(), &args) {
        return;
    }
    let Some(view) = conv_window(scope, args.get(3), &format!("{pre}: parameter 4")) else {
        return;
    };
    let detail_n = args.get(4).number_value(scope).unwrap_or(f64::NAN);
    let vk = istr(scope, b"view");
    let dk = istr(scope, b"detail");
    s.set(scope, vk.into(), view);
    s.set(
        scope,
        dk.into(),
        v8::Number::new(scope, wrap_int(detail_n, 32, true)).into(),
    );
});

webidl_cb!(fn cb_uievent_init_mouse(scope, args) {
    let pre = "Failed to execute 'initMouseEvent' on 'MouseEvent'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(s) = get_slot(scope, args.this().into()) else {
        return;
    };
    if !legacy_init(scope, args.this(), &args) {
        return;
    }
    let Some(view) = conv_window(scope, args.get(3), &format!("{pre}: parameter 4")) else {
        return;
    };
    let detail_n = args.get(4).number_value(scope).unwrap_or(f64::NAN);
    let trunc_or_0 = |v: Local<v8::Value>, sc: &mut v8::PinScope<'_, '_>| -> f64 {
        let n = v.number_value(sc).unwrap_or(0.0);
        if n == 0.0 || n.is_nan() {
            0.0
        } else {
            let t = n.trunc();
            if t == 0.0 {
                0.0
            } else {
                t
            }
        }
    };
    let sx = trunc_or_0(args.get(5), scope);
    let sy = trunc_or_0(args.get(6), scope);
    let cx = trunc_or_0(args.get(7), scope);
    let cy = trunc_or_0(args.get(8), scope);
    let btn = wrap_int(
        args.get(13).number_value(scope).unwrap_or(f64::NAN),
        16,
        true,
    );
    let Some(rt) = conv_event_target(scope, args.get(14), &format!("{pre}: parameter 15")) else {
        return;
    };
    let set_num = |sc: &mut v8::PinScope<'_, '_>, k: &str, n: f64| {
        let sk = v8::String::new(sc, k).unwrap();
        let nv: Local<v8::Value> = v8::Number::new(sc, n).into();
        s.set(sc, sk.into(), nv);
    };
    let set_bool = |sc: &mut v8::PinScope<'_, '_>, k: &str, b: bool| {
        let sk = v8::String::new(sc, k).unwrap();
        let bv: Local<v8::Value> = v8::Boolean::new(sc, b).into();
        s.set(sc, sk.into(), bv);
    };
    let vk = istr(scope, b"view");
    s.set(scope, vk.into(), view);
    set_num(scope, "detail", wrap_int(detail_n, 32, true));
    set_num(scope, "screenX", sx);
    set_num(scope, "screenY", sy);
    set_num(scope, "clientX", cx);
    set_num(scope, "clientY", cy);
    let b9 = args.get(9).boolean_value(scope);
    let b10 = args.get(10).boolean_value(scope);
    let b11 = args.get(11).boolean_value(scope);
    let b12 = args.get(12).boolean_value(scope);
    set_bool(scope, "ctrlKey", b9);
    set_bool(scope, "altKey", b10);
    set_bool(scope, "shiftKey", b11);
    set_bool(scope, "metaKey", b12);
    set_num(scope, "button", btn);
    let rtk = istr(scope, b"relatedTarget");
    s.set(scope, rtk.into(), rt);
});

webidl_cb!(fn cb_uievent_init_key(scope, args) {
    let pre = "Failed to execute 'initKeyboardEvent' on 'KeyboardEvent'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(s) = get_slot(scope, args.this().into()) else {
        return;
    };
    if !legacy_init(scope, args.this(), &args) {
        return;
    }
    let Some(view) = conv_window(scope, args.get(3), &format!("{pre}: parameter 4")) else {
        return;
    };
    let loc = wrap_int(
        args.get(5).number_value(scope).unwrap_or(f64::NAN),
        32,
        false,
    );
    let set_bool = |sc: &mut v8::PinScope<'_, '_>, k: &str, b: bool| {
        let sk = v8::String::new(sc, k).unwrap();
        let bv: Local<v8::Value> = v8::Boolean::new(sc, b).into();
        s.set(sc, sk.into(), bv);
    };
    let vk = istr(scope, b"view");
    s.set(scope, vk.into(), view);
    let lk = istr(scope, b"location");
    let lv: Local<v8::Value> = v8::Number::new(scope, loc).into();
    s.set(scope, lk.into(), lv);
    let b6 = args.get(6).boolean_value(scope);
    let b7 = args.get(7).boolean_value(scope);
    let b8 = args.get(8).boolean_value(scope);
    let b9 = args.get(9).boolean_value(scope);
    set_bool(scope, "ctrlKey", b6);
    set_bool(scope, "altKey", b7);
    set_bool(scope, "shiftKey", b8);
    set_bool(scope, "metaKey", b9);
});

webidl_cb!(fn cb_uievent_init_comp(scope, args) {
    let pre = "Failed to execute 'initCompositionEvent' on 'CompositionEvent'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(s) = get_slot(scope, args.this().into()) else {
        return;
    };
    if !legacy_init(scope, args.this(), &args) {
        return;
    }
    let Some(view) = conv_window(scope, args.get(3), &format!("{pre}: parameter 4")) else {
        return;
    };
    let data = if args.get(4).is_undefined() {
        String::new()
    } else {
        let Some(d) = dom_string(scope, args.get(4), "") else {
            return;
        };
        d
    };
    let vk = istr(scope, b"view");
    let dk = istr(scope, b"data");
    s.set(scope, vk.into(), view);
    s.set(
        scope,
        dk.into(),
        v8::String::new(scope, &data).unwrap().into(),
    );
});

webidl_cb!(fn cb_uievent_set_offset(scope, args) {
    if let Some(s) = priv_get_val_obj(scope, args.get(0), PRIV_UIEVENT_SLOT) {
        let oxk = istr(scope, b"offX");
        let oyk = istr(scope, b"offY");
        s.set(scope, oxk.into(), args.get(1));
        s.set(scope, oyk.into(), args.get(2));
    }
});

// ---------------------------------------------------------------------------
// Installer helpers
// ---------------------------------------------------------------------------

fn def_getter_raw<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    h: &super::finalize::ObjHelpers<'_>,
    proto: Local<v8::Object>,
    prop: &str,
    cb: RawCb,
    data: Option<Local<'s, v8::Value>>,
) {
    let gname = format!("get {prop}");
    if let Some(g) = make_native_fn(scope, cb, &gname, 0, data) {
        let k: Local<Name> = v8::String::new(scope, prop).unwrap().into();
        define_accessor(scope, h, proto, k, Some(g), None, true, true);
    }
}

fn def_slot_getter(
    scope: &mut v8::PinScope<'_, '_>,
    h: &super::finalize::ObjHelpers<'_>,
    proto: Local<v8::Object>,
    prop: &str,
    slot_field: &str,
) {
    let fk: Local<v8::Value> = v8::String::new(scope, slot_field).unwrap().into();
    def_getter_raw(scope, h, proto, prop, cb_uievent_slot_getter, Some(fk));
}

fn def_derived_getter(
    scope: &mut v8::PinScope<'_, '_>,
    h: &super::finalize::ObjHelpers<'_>,
    proto: Local<v8::Object>,
    prop: &str,
    tag: i32,
) {
    let tv: Local<v8::Value> = v8::Integer::new(scope, tag).into();
    def_getter_raw(scope, h, proto, prop, cb_uievent_derived_getter, Some(tv));
}

fn def_const(
    scope: &mut v8::PinScope<'_, '_>,
    ctor: Local<v8::Object>,
    proto: Local<v8::Object>,
    name: &str,
    val: i32,
) {
    let k = v8::String::new(scope, name).unwrap();
    let v: Local<v8::Value> = v8::Integer::new(scope, val).into();
    let _ = ctor.define_own_property(
        scope,
        k.into(),
        v,
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
    );
    let _ = proto.define_own_property(
        scope,
        k.into(),
        v,
        PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_DELETE,
    );
}

fn build_ui_class<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    cls_id: usize,
    parent_name: &str,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let d: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, cls_id as u32).into();
    build_sub_iface(
        scope,
        global,
        CLS_NAMES[cls_id],
        1,
        parent_name,
        cb_uievent_ctor,
        Some(d),
    )
}

pub fn install_uievent_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let ek = istr(scope, b"Event");
    let pk = istr(scope, b"prototype");
    let Some(ev_ctor) = global.get(scope, ek.into()).and_then(as_obj) else {
        return;
    };
    priv_set(scope, global, PRIV_UIEVENT_EV_CTOR, ev_ctor.into());

    // Snapshot OLD prototypes BEFORE build_sub_iface overwrites globalThis[name].
    let mut old_protos: Vec<Option<Local<v8::Object>>> = Vec::with_capacity(8);
    for &name in CLS_NAMES {
        let k = v8::String::new(scope, name).unwrap();
        let op = global
            .get(scope, k.into())
            .and_then(as_obj)
            .and_then(|c| c.get(scope, pk.into()))
            .and_then(as_obj);
        old_protos.push(op);
    }

    // 0: UIEvent
    let Some((ui_ctor, uip)) = build_ui_class(scope, global, 0, "Event") else {
        return;
    };
    for f in ["view", "detail", "sourceCapabilities"] {
        def_slot_getter(scope, &h, uip, f, f);
    }
    def_getter_raw(scope, &h, uip, "which", cb_uievent_which_getter, None);
    define_method_on(scope, uip, "initUIEvent", 1, cb_uievent_init_ui, None);
    def_getter_raw(scope, &h, uip, "pseudoTarget", cb_uievent_null_getter, None);
    seal_iface(scope, ui_ctor, uip);

    // 1: MouseEvent
    let Some((m_ctor, mp)) = build_ui_class(scope, global, 1, "UIEvent") else {
        return;
    };
    for f in [
        "screenX",
        "screenY",
        "clientX",
        "clientY",
        "ctrlKey",
        "shiftKey",
        "altKey",
        "metaKey",
        "button",
        "buttons",
        "relatedTarget",
    ] {
        def_slot_getter(scope, &h, mp, f, f);
    }
    def_derived_getter(scope, &h, mp, "pageX", 0);
    def_derived_getter(scope, &h, mp, "pageY", 1);
    def_slot_getter(scope, &h, mp, "x", "clientX");
    def_slot_getter(scope, &h, mp, "y", "clientY");
    def_derived_getter(scope, &h, mp, "offsetX", 2);
    def_derived_getter(scope, &h, mp, "offsetY", 3);
    def_slot_getter(scope, &h, mp, "movementX", "movementX");
    def_slot_getter(scope, &h, mp, "movementY", "movementY");
    def_getter_raw(scope, &h, mp, "fromElement", cb_uievent_null_getter, None);
    def_getter_raw(scope, &h, mp, "toElement", cb_uievent_null_getter, None);
    def_derived_getter(scope, &h, mp, "layerX", 2);
    def_derived_getter(scope, &h, mp, "layerY", 3);
    {
        let tag0: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        define_method_on(
            scope,
            mp,
            "getModifierState",
            1,
            cb_uievent_get_mod_state,
            Some(tag0),
        );
    }
    define_method_on(scope, mp, "initMouseEvent", 1, cb_uievent_init_mouse, None);
    seal_iface(scope, m_ctor, mp);

    // 2: WheelEvent
    let Some((w_ctor, wp)) = build_ui_class(scope, global, 2, "MouseEvent") else {
        return;
    };
    for f in ["deltaX", "deltaY", "deltaZ", "deltaMode"] {
        def_slot_getter(scope, &h, wp, f, f);
    }
    def_derived_getter(scope, &h, wp, "wheelDeltaX", 4);
    def_derived_getter(scope, &h, wp, "wheelDeltaY", 5);
    def_derived_getter(scope, &h, wp, "wheelDelta", 6);
    def_const(scope, w_ctor, wp, "DOM_DELTA_PIXEL", 0);
    def_const(scope, w_ctor, wp, "DOM_DELTA_LINE", 1);
    def_const(scope, w_ctor, wp, "DOM_DELTA_PAGE", 2);
    def_slot_getter(scope, &h, wp, "momentum", "momentum");
    seal_iface(scope, w_ctor, wp);

    // 3: KeyboardEvent
    let Some((k_ctor, kp)) = build_ui_class(scope, global, 3, "UIEvent") else {
        return;
    };
    for f in [
        "key",
        "code",
        "location",
        "ctrlKey",
        "shiftKey",
        "altKey",
        "metaKey",
        "repeat",
        "isComposing",
        "charCode",
        "keyCode",
    ] {
        def_slot_getter(scope, &h, kp, f, f);
    }
    def_const(scope, k_ctor, kp, "DOM_KEY_LOCATION_STANDARD", 0);
    def_const(scope, k_ctor, kp, "DOM_KEY_LOCATION_LEFT", 1);
    def_const(scope, k_ctor, kp, "DOM_KEY_LOCATION_RIGHT", 2);
    def_const(scope, k_ctor, kp, "DOM_KEY_LOCATION_NUMPAD", 3);
    {
        let tag1: Local<v8::Value> = v8::Integer::new(scope, 1).into();
        define_method_on(
            scope,
            kp,
            "getModifierState",
            1,
            cb_uievent_get_mod_state,
            Some(tag1),
        );
    }
    define_method_on(scope, kp, "initKeyboardEvent", 1, cb_uievent_init_key, None);
    seal_iface(scope, k_ctor, kp);

    // 4: InputEvent
    let Some((i_ctor, ip)) = build_ui_class(scope, global, 4, "UIEvent") else {
        return;
    };
    for f in ["data", "isComposing", "inputType", "dataTransfer"] {
        def_slot_getter(scope, &h, ip, f, f);
    }
    define_method_on(
        scope,
        ip,
        "getTargetRanges",
        0,
        cb_uievent_empty_array,
        None,
    );
    seal_iface(scope, i_ctor, ip);

    // 5: FocusEvent
    let Some((f_ctor, fp)) = build_ui_class(scope, global, 5, "UIEvent") else {
        return;
    };
    def_slot_getter(scope, &h, fp, "relatedTarget", "relatedTarget");
    seal_iface(scope, f_ctor, fp);

    // 6: CompositionEvent
    let Some((c_ctor, cp)) = build_ui_class(scope, global, 6, "UIEvent") else {
        return;
    };
    def_slot_getter(scope, &h, cp, "data", "data");
    define_method_on(
        scope,
        cp,
        "initCompositionEvent",
        1,
        cb_uievent_init_comp,
        None,
    );
    seal_iface(scope, c_ctor, cp);

    // 7: PointerEvent (`constructor` mid-list, `getCoalescedEvents` after seal)
    let Some((p_ctor, pp)) = build_ui_class(scope, global, 7, "MouseEvent") else {
        return;
    };
    for f in [
        "pointerId",
        "width",
        "height",
        "pressure",
        "tiltX",
        "tiltY",
        "azimuthAngle",
        "altitudeAngle",
        "tangentialPressure",
        "twist",
        "pointerType",
        "isPrimary",
    ] {
        def_slot_getter(scope, &h, pp, f, f);
    }
    define_method_on(
        scope,
        pp,
        "getPredictedEvents",
        0,
        cb_uievent_empty_array,
        None,
    );
    def_slot_getter(scope, &h, pp, "persistentDeviceId", "persistentDeviceId");
    seal_iface(scope, p_ctor, pp);
    define_method_on(
        scope,
        pp,
        "getCoalescedEvents",
        0,
        cb_uievent_empty_array,
        None,
    );

    // Re-parent existing subclasses (TouchEvent, DragEvent, ...) onto new prototypes.
    let new_ctors: [(Local<v8::Object>, Local<v8::Object>); 8] = [
        (ui_ctor, uip),
        (m_ctor, mp),
        (w_ctor, wp),
        (k_ctor, kp),
        (i_ctor, ip),
        (f_ctor, fp),
        (c_ctor, cp),
        (p_ctor, pp),
    ];
    if let Some(names) = h
        .gopn
        .call(scope, h.object.into(), &[global.into()])
        .and_then(as_arr)
    {
        for i in 0..names.length() {
            let Some(key) = names.get_index(scope, i) else {
                continue;
            };
            let tc = std::pin::pin!(v8::TryCatch::new(scope));
            let tc = tc.init();
            let Some(cv) = global.get(&tc, key) else {
                continue;
            };
            if !cv.is_function() || new_ctors.iter().any(|(nc, _)| nc.strict_equals(cv)) {
                continue;
            }
            let Some(cf) = as_obj(cv) else {
                continue;
            };
            let Some(cp_o) = cf.get(&tc, pk.into()).and_then(as_obj) else {
                continue;
            };
            let Some(proto_of_cp) = cp_o.get_prototype(&tc) else {
                continue;
            };
            for (idx, &(nc, np)) in new_ctors.iter().enumerate() {
                if let Some(op) = old_protos[idx] {
                    if proto_of_cp.strict_equals(op.into()) {
                        let _ = cp_o.set_prototype(&tc, np.into());
                        let _ = cf.set_prototype(&tc, nc.into());
                    }
                }
            }
        }
    }

    // __diting_uiOffset hidden hook
    if let Some(off_fn) = make_native_fn(scope, cb_uievent_set_offset, "__diting_uiOffset", 3, None)
    {
        let k = istr(scope, b"__diting_uiOffset");
        let _ = global.define_own_property(
            scope,
            k.into(),
            off_fn.into(),
            PropertyAttribute::DONT_ENUM,
        );
        push_hide_list(scope, global, "__diting_uiOffset");
    }
}

pub(crate) fn internal_uievent_related_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    ev_obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let slot = priv_get_obj(scope, ev_obj, PRIV_UIEVENT_SLOT)?;
    let rtk = istr(scope, b"relatedTarget");
    slot.get(scope, rtk.into())
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj)
}

pub(crate) fn set_internal_uievent_related_target(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    ev_obj: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let Some(slot) = priv_get_obj(scope, ev_obj, PRIV_UIEVENT_SLOT) else {
        return;
    };
    let rtk = istr(scope, b"relatedTarget");
    let _ = slot.set(scope, rtk.into(), val);
}
