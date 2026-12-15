//! Native WebIDL UIEvent family (`UIEvent`, `MouseEvent`, `WheelEvent`,
//! `KeyboardEvent`, `InputEvent`, `FocusEvent`, `CompositionEvent`,
//! `PointerEvent`, and `__diting_uiOffset`) (Phase C3c-2).
//! Replaces `platform/uievent.impl.js`.

use super::convert::{dom_string, fail, illegal_invocation};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, new_weak_map, read_patch_slot, wm_get,
    wm_set, RawCb,
};
use super::uievent_defs::{
    chain_for, conv_event_target, conv_window, convert_ui_val, default_to_js, kind_for,
    spherical_to_tilt, tilt_to_spherical, wrap_int, CLS_NAMES,
};
use super::value_families::{
    build_sub_iface, call_method, define_method_on, push_hide_list, require_args, require_new,
    seal_iface,
};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn uievent_external_refs() -> [RawCb; 12] {
    [
        cb_uievent_ctor,
        cb_uievent_slot_getter,
        cb_uievent_derived_getter,
        cb_uievent_get_mod_state,
        cb_uievent_empty_array,
        cb_uievent_init_ui,
        cb_uievent_init_mouse,
        cb_uievent_init_key,
        cb_uievent_init_comp,
        cb_uievent_set_offset,
        cb_uievent_null_getter,
        cb_uievent_which_getter,
    ]
}

fn ctx_slots<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    Local::<v8::Object>::try_from(ctx.get_index(scope, 0)?).ok()
}

fn get_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ctx: Local<'_, v8::Array>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    if this.is_object() {
        if let Some(s) = ctx_slots(scope, ctx)
            .and_then(|wm| wm_get(scope, wm, this))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return Some(s);
        }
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
    let epk = v8::String::new(scope, "eventPhase").unwrap();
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

unsafe extern "C" fn cb_uievent_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);

    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let cls_id = pair
        .get_index(scope, 0)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0) as usize;
    let Some(ctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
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
        Local::<v8::Object>::try_from(init).ok()
    } else {
        fail(
            scope,
            &format!("The provided value is not of type '{last_dict}'."),
            Some(&pre),
        );
        return;
    };

    let Some(native_event) = ctx.get_index(scope, 1) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let rk = v8::String::new(scope, "Reflect").unwrap();
    let Some(refl) = global
        .get(scope, rk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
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
    let kk = v8::String::new(scope, "_kind").unwrap();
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
        let txk = v8::String::new(scope, "tiltX").unwrap();
        let tyk = v8::String::new(scope, "tiltY").unwrap();
        let altk = v8::String::new(scope, "altitudeAngle").unwrap();
        let azk = v8::String::new(scope, "azimuthAngle").unwrap();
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

    let oxk = v8::String::new(scope, "offX").unwrap();
    let oyk = v8::String::new(scope, "offY").unwrap();
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    s.set(scope, oxk.into(), undef);
    s.set(scope, oyk.into(), undef);

    if let Some(wm) = ctx_slots(scope, ctx) {
        wm_set(scope, wm, ev, s.into());
    }
    rv.set(ev);
}

unsafe extern "C" fn cb_uievent_slot_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(fk) = pair.get_index(scope, 0) else {
        return;
    };
    let Some(ctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(s) = get_slot(scope, ctx, args.this().into()) else {
        return;
    };
    if let Some(v) = s.get(scope, fk) {
        let out = if fk.to_rust_string_lossy(scope) == "relatedTarget" {
            super::event_hooks_d1j::retarget_value_for_event(scope, args.this(), v)
        } else {
            v
        };
        ReturnValue::from_function_callback_info(info).set(out);
    }
}

unsafe extern "C" fn cb_uievent_null_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    if get_slot(scope, ctx, args.this().into()).is_none() {
        return;
    }
    ReturnValue::from_function_callback_info(info).set(v8::null(scope).into());
}

unsafe extern "C" fn cb_uievent_which_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(s) = get_slot(scope, ctx, args.this().into()) else {
        return;
    };
    let kk = v8::String::new(scope, "_kind").unwrap();
    let kind = s
        .get(scope, kk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let val = match kind {
        1 => {
            let bk = v8::String::new(scope, "button").unwrap();
            s.get(scope, bk.into())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0)
                + 1.0
        }
        2 => {
            let kck = v8::String::new(scope, "keyCode").unwrap();
            s.get(scope, kck.into())
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0)
        }
        _ => 0.0,
    };
    ReturnValue::from_function_callback_info(info).set(v8::Number::new(scope, val).into());
}

unsafe extern "C" fn cb_uievent_derived_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(ctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(s) = get_slot(scope, ctx, args.this().into()) else {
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
            let oxk = v8::String::new(scope, "offX").unwrap();
            if let Some(v) = s.get(scope, oxk.into()).filter(|v| !v.is_undefined()) {
                rv.set(v);
                return;
            }
            read_f(scope, "clientX") + scroll_offset(scope, true)
        }
        3 => {
            let oyk = v8::String::new(scope, "offY").unwrap();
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
}

unsafe extern "C" fn cb_uievent_get_mod_state(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let tag = pair
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(ctx) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let cls = if tag == 0 {
        "MouseEvent"
    } else {
        "KeyboardEvent"
    };
    let pre = format!("Failed to execute 'getModifierState' on '{cls}'");
    let Some(s) = get_slot(scope, ctx, args.this().into()) else {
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
}

unsafe extern "C" fn cb_uievent_empty_array(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    if get_slot(scope, ctx, args.this().into()).is_none() {
        return;
    }
    ReturnValue::from_function_callback_info(info).set(v8::Array::new(scope, 0).into());
}

unsafe extern "C" fn cb_uievent_init_ui(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let pre = "Failed to execute 'initUIEvent' on 'UIEvent'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(s) = get_slot(scope, ctx, args.this().into()) else {
        return;
    };
    if !legacy_init(scope, args.this(), &args) {
        return;
    }
    let Some(view) = conv_window(scope, args.get(3), &format!("{pre}: parameter 4")) else {
        return;
    };
    let detail_n = args.get(4).number_value(scope).unwrap_or(f64::NAN);
    let vk = v8::String::new(scope, "view").unwrap();
    let dk = v8::String::new(scope, "detail").unwrap();
    s.set(scope, vk.into(), view);
    s.set(
        scope,
        dk.into(),
        v8::Number::new(scope, wrap_int(detail_n, 32, true)).into(),
    );
}

unsafe extern "C" fn cb_uievent_init_mouse(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let pre = "Failed to execute 'initMouseEvent' on 'MouseEvent'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(s) = get_slot(scope, ctx, args.this().into()) else {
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
    let vk = v8::String::new(scope, "view").unwrap();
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
    let rtk = v8::String::new(scope, "relatedTarget").unwrap();
    s.set(scope, rtk.into(), rt);
}

unsafe extern "C" fn cb_uievent_init_key(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let pre = "Failed to execute 'initKeyboardEvent' on 'KeyboardEvent'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(s) = get_slot(scope, ctx, args.this().into()) else {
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
    let vk = v8::String::new(scope, "view").unwrap();
    s.set(scope, vk.into(), view);
    let lk = v8::String::new(scope, "location").unwrap();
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
}

unsafe extern "C" fn cb_uievent_init_comp(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let pre = "Failed to execute 'initCompositionEvent' on 'CompositionEvent'";
    if !require_args(scope, args.length(), 1, pre) {
        return;
    }
    let Some(s) = get_slot(scope, ctx, args.this().into()) else {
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
    let vk = v8::String::new(scope, "view").unwrap();
    let dk = v8::String::new(scope, "data").unwrap();
    s.set(scope, vk.into(), view);
    s.set(
        scope,
        dk.into(),
        v8::String::new(scope, &data).unwrap().into(),
    );
}

unsafe extern "C" fn cb_uievent_set_offset(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(ctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(wm) = ctx_slots(scope, ctx) else {
        return;
    };
    if let Some(sv) = wm_get(scope, wm, args.get(0)) {
        if let Ok(s) = Local::<v8::Object>::try_from(sv) {
            let oxk = v8::String::new(scope, "offX").unwrap();
            let oyk = v8::String::new(scope, "offY").unwrap();
            s.set(scope, oxk.into(), args.get(1));
            s.set(scope, oyk.into(), args.get(2));
        }
    }
}

// ---------------------------------------------------------------------------
// Installer helpers
// ---------------------------------------------------------------------------

fn def_getter_raw<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    h: &super::finalize::ObjHelpers<'_>,
    proto: Local<v8::Object>,
    prop: &str,
    cb: RawCb,
    data: Local<'s, v8::Value>,
) {
    let gname = format!("get {prop}");
    if let Some(g) = make_native_fn(scope, cb, &gname, 0, Some(data)) {
        let k: Local<Name> = v8::String::new(scope, prop).unwrap().into();
        define_accessor(scope, h, proto, k, Some(g), None, true, true);
    }
}

fn def_slot_getter(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &super::finalize::ObjHelpers<'_>,
    proto: Local<v8::Object>,
    ctx: Local<v8::Array>,
    prop: &str,
    slot_field: &str,
) {
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, v8::String::new(scope, slot_field).unwrap().into());
    pair.set_index(scope, 1, ctx.into());
    let pslot = alloc_patch_slot(scope, global, pair.into());
    def_getter_raw(scope, h, proto, prop, cb_uievent_slot_getter, pslot);
}

fn def_derived_getter(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    h: &super::finalize::ObjHelpers<'_>,
    proto: Local<v8::Object>,
    ctx: Local<v8::Array>,
    prop: &str,
    tag: i32,
) {
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, v8::Integer::new(scope, tag).into());
    pair.set_index(scope, 1, ctx.into());
    let pslot = alloc_patch_slot(scope, global, pair.into());
    def_getter_raw(scope, h, proto, prop, cb_uievent_derived_getter, pslot);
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
    ctx: Local<'_, v8::Array>,
    cls_id: usize,
    parent_name: &str,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let pair = v8::Array::new(scope, 2);
    pair.set_index(
        scope,
        0,
        v8::Integer::new_from_unsigned(scope, cls_id as u32).into(),
    );
    pair.set_index(scope, 1, ctx.into());
    let pslot = alloc_patch_slot(scope, global, pair.into());
    build_sub_iface(
        scope,
        global,
        CLS_NAMES[cls_id],
        1,
        parent_name,
        cb_uievent_ctor,
        Some(pslot),
    )
}

pub fn install_uievent_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let ek = v8::String::new(scope, "Event").unwrap();
    let pk = v8::String::new(scope, "prototype").unwrap();
    let Some(ev_ctor) = global
        .get(scope, ek.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(slots_wm) = new_weak_map(scope, global) else {
        return;
    };
    let priv_k = v8::String::new(scope, "__diting_uievent_slots").unwrap();
    let priv_sym = v8::Private::for_api(scope, Some(priv_k));
    let _ = global.set_private(scope, priv_sym, slots_wm.into());

    // Snapshot OLD prototypes BEFORE build_sub_iface overwrites globalThis[name].
    let mut old_protos: Vec<Option<Local<v8::Object>>> = Vec::with_capacity(8);
    for &name in CLS_NAMES {
        let k = v8::String::new(scope, name).unwrap();
        let op = global
            .get(scope, k.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| c.get(scope, pk.into()))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        old_protos.push(op);
    }

    let ctx = v8::Array::new(scope, 2);
    ctx.set_index(scope, 0, slots_wm.into());
    ctx.set_index(scope, 1, ev_ctor.into());
    let ctx_slot = alloc_patch_slot(scope, global, ctx.into());

    // 0: UIEvent
    let Some((ui_ctor, uip)) = build_ui_class(scope, global, ctx, 0, "Event") else {
        return;
    };
    for f in ["view", "detail", "sourceCapabilities"] {
        def_slot_getter(scope, global, &h, uip, ctx, f, f);
    }
    def_getter_raw(scope, &h, uip, "which", cb_uievent_which_getter, ctx_slot);
    define_method_on(
        scope,
        uip,
        "initUIEvent",
        1,
        cb_uievent_init_ui,
        Some(ctx_slot),
    );
    def_getter_raw(
        scope,
        &h,
        uip,
        "pseudoTarget",
        cb_uievent_null_getter,
        ctx_slot,
    );
    seal_iface(scope, ui_ctor, uip);

    // 1: MouseEvent
    let Some((m_ctor, mp)) = build_ui_class(scope, global, ctx, 1, "UIEvent") else {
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
        def_slot_getter(scope, global, &h, mp, ctx, f, f);
    }
    def_derived_getter(scope, global, &h, mp, ctx, "pageX", 0);
    def_derived_getter(scope, global, &h, mp, ctx, "pageY", 1);
    def_slot_getter(scope, global, &h, mp, ctx, "x", "clientX");
    def_slot_getter(scope, global, &h, mp, ctx, "y", "clientY");
    def_derived_getter(scope, global, &h, mp, ctx, "offsetX", 2);
    def_derived_getter(scope, global, &h, mp, ctx, "offsetY", 3);
    def_slot_getter(scope, global, &h, mp, ctx, "movementX", "movementX");
    def_slot_getter(scope, global, &h, mp, ctx, "movementY", "movementY");
    def_getter_raw(
        scope,
        &h,
        mp,
        "fromElement",
        cb_uievent_null_getter,
        ctx_slot,
    );
    def_getter_raw(scope, &h, mp, "toElement", cb_uievent_null_getter, ctx_slot);
    def_derived_getter(scope, global, &h, mp, ctx, "layerX", 2);
    def_derived_getter(scope, global, &h, mp, ctx, "layerY", 3);
    {
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, v8::Integer::new(scope, 0).into());
        pair.set_index(scope, 1, ctx.into());
        let pslot = alloc_patch_slot(scope, global, pair.into());
        define_method_on(
            scope,
            mp,
            "getModifierState",
            1,
            cb_uievent_get_mod_state,
            Some(pslot),
        );
    }
    define_method_on(
        scope,
        mp,
        "initMouseEvent",
        1,
        cb_uievent_init_mouse,
        Some(ctx_slot),
    );
    seal_iface(scope, m_ctor, mp);

    // 2: WheelEvent
    let Some((w_ctor, wp)) = build_ui_class(scope, global, ctx, 2, "MouseEvent") else {
        return;
    };
    for f in ["deltaX", "deltaY", "deltaZ", "deltaMode"] {
        def_slot_getter(scope, global, &h, wp, ctx, f, f);
    }
    def_derived_getter(scope, global, &h, wp, ctx, "wheelDeltaX", 4);
    def_derived_getter(scope, global, &h, wp, ctx, "wheelDeltaY", 5);
    def_derived_getter(scope, global, &h, wp, ctx, "wheelDelta", 6);
    def_const(scope, w_ctor, wp, "DOM_DELTA_PIXEL", 0);
    def_const(scope, w_ctor, wp, "DOM_DELTA_LINE", 1);
    def_const(scope, w_ctor, wp, "DOM_DELTA_PAGE", 2);
    def_slot_getter(scope, global, &h, wp, ctx, "momentum", "momentum");
    seal_iface(scope, w_ctor, wp);

    // 3: KeyboardEvent
    let Some((k_ctor, kp)) = build_ui_class(scope, global, ctx, 3, "UIEvent") else {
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
        def_slot_getter(scope, global, &h, kp, ctx, f, f);
    }
    def_const(scope, k_ctor, kp, "DOM_KEY_LOCATION_STANDARD", 0);
    def_const(scope, k_ctor, kp, "DOM_KEY_LOCATION_LEFT", 1);
    def_const(scope, k_ctor, kp, "DOM_KEY_LOCATION_RIGHT", 2);
    def_const(scope, k_ctor, kp, "DOM_KEY_LOCATION_NUMPAD", 3);
    {
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, v8::Integer::new(scope, 1).into());
        pair.set_index(scope, 1, ctx.into());
        let pslot = alloc_patch_slot(scope, global, pair.into());
        define_method_on(
            scope,
            kp,
            "getModifierState",
            1,
            cb_uievent_get_mod_state,
            Some(pslot),
        );
    }
    define_method_on(
        scope,
        kp,
        "initKeyboardEvent",
        1,
        cb_uievent_init_key,
        Some(ctx_slot),
    );
    seal_iface(scope, k_ctor, kp);

    // 4: InputEvent
    let Some((i_ctor, ip)) = build_ui_class(scope, global, ctx, 4, "UIEvent") else {
        return;
    };
    for f in ["data", "isComposing", "inputType", "dataTransfer"] {
        def_slot_getter(scope, global, &h, ip, ctx, f, f);
    }
    define_method_on(
        scope,
        ip,
        "getTargetRanges",
        0,
        cb_uievent_empty_array,
        Some(ctx_slot),
    );
    seal_iface(scope, i_ctor, ip);

    // 5: FocusEvent
    let Some((f_ctor, fp)) = build_ui_class(scope, global, ctx, 5, "UIEvent") else {
        return;
    };
    def_slot_getter(scope, global, &h, fp, ctx, "relatedTarget", "relatedTarget");
    seal_iface(scope, f_ctor, fp);

    // 6: CompositionEvent
    let Some((c_ctor, cp)) = build_ui_class(scope, global, ctx, 6, "UIEvent") else {
        return;
    };
    def_slot_getter(scope, global, &h, cp, ctx, "data", "data");
    define_method_on(
        scope,
        cp,
        "initCompositionEvent",
        1,
        cb_uievent_init_comp,
        Some(ctx_slot),
    );
    seal_iface(scope, c_ctor, cp);

    // 7: PointerEvent (`constructor` mid-list, `getCoalescedEvents` after seal)
    let Some((p_ctor, pp)) = build_ui_class(scope, global, ctx, 7, "MouseEvent") else {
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
        def_slot_getter(scope, global, &h, pp, ctx, f, f);
    }
    define_method_on(
        scope,
        pp,
        "getPredictedEvents",
        0,
        cb_uievent_empty_array,
        Some(ctx_slot),
    );
    def_slot_getter(
        scope,
        global,
        &h,
        pp,
        ctx,
        "persistentDeviceId",
        "persistentDeviceId",
    );
    seal_iface(scope, p_ctor, pp);
    define_method_on(
        scope,
        pp,
        "getCoalescedEvents",
        0,
        cb_uievent_empty_array,
        Some(ctx_slot),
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
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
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
            let Ok(cf) = Local::<v8::Object>::try_from(cv) else {
                continue;
            };
            let Some(cp_o) = cf
                .get(&tc, pk.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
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
    if let Some(off_fn) = make_native_fn(
        scope,
        cb_uievent_set_offset,
        "__diting_uiOffset",
        3,
        Some(ctx_slot),
    ) {
        let k = v8::String::new(scope, "__diting_uiOffset").unwrap();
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
    global: Local<'_, v8::Object>,
    ev_obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let priv_k = v8::String::new(scope, "__diting_uievent_slots").unwrap();
    let priv_sym = v8::Private::for_api(scope, Some(priv_k));
    let slots_wm = global
        .get_private(scope, priv_sym)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let slot = wm_get(scope, slots_wm, ev_obj.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let rtk = v8::String::new(scope, "relatedTarget").unwrap();
    slot.get(scope, rtk.into())
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(crate) fn set_internal_uievent_related_target(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ev_obj: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let priv_k = v8::String::new(scope, "__diting_uievent_slots").unwrap();
    let priv_sym = v8::Private::for_api(scope, Some(priv_k));
    let Some(slots_wm) = global
        .get_private(scope, priv_sym)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(slot) =
        wm_get(scope, slots_wm, ev_obj.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let rtk = v8::String::new(scope, "relatedTarget").unwrap();
    let _ = slot.set(scope, rtk.into(), val);
}
