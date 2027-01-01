//! Native WebIDL UIEvent family (`UIEvent`, `MouseEvent`, `WheelEvent`,
//! `KeyboardEvent`, `InputEvent`, `FocusEvent`, `CompositionEvent`,
//! `PointerEvent`, and `__diting_uiOffset`) backed by V8 158 `v8::cppgc`
//! [`UiEventCppObj`] (zero V8 JS `Array` allocations) + pure-native V8 Fast APIs.

#[path = "uievent_fast.rs"]
mod uievent_fast;

pub(crate) use uievent_fast::push_uievent_fast_api_refs;

use super::uievent_defs::{
    CLS_COMP, CLS_FOCUS, CLS_INPUT, CLS_KEY, CLS_MOUSE, CLS_NAMES, CLS_POINTER, CLS_UI, CLS_WHEEL,
    G_COMP_DATA, G_FOCUS_RELATED_TARGET, G_INPUT_DATA, G_INPUT_DATA_TRANSFER, G_INPUT_IS_COMPOSING,
    G_INPUT_TYPE, G_KEY_ALT, G_KEY_CHAR_CODE, G_KEY_CODE, G_KEY_CTRL, G_KEY_IS_COMPOSING,
    G_KEY_KEY, G_KEY_KEY_CODE, G_KEY_LOCATION, G_KEY_META, G_KEY_REPEAT, G_KEY_SHIFT, G_MOUSE_ALT,
    G_MOUSE_BUTTON, G_MOUSE_BUTTONS, G_MOUSE_CLIENT_X, G_MOUSE_CLIENT_Y, G_MOUSE_CTRL,
    G_MOUSE_META, G_MOUSE_MOVEMENT_X, G_MOUSE_MOVEMENT_Y, G_MOUSE_RELATED_TARGET, G_MOUSE_SCREEN_X,
    G_MOUSE_SCREEN_Y, G_MOUSE_SHIFT, G_PTR_ALT_ANGLE, G_PTR_AZ_ANGLE, G_PTR_HEIGHT, G_PTR_ID,
    G_PTR_IS_PRIMARY, G_PTR_PERSIST_DEV_ID, G_PTR_PRESSURE, G_PTR_TANG_PRESSURE, G_PTR_TILT_X,
    G_PTR_TILT_Y, G_PTR_TWIST, G_PTR_TYPE, G_PTR_WIDTH, G_UI_DETAIL, G_UI_SOURCE_CAPS, G_UI_VIEW,
    G_WHEEL_DELTA_MODE, G_WHEEL_DELTA_X, G_WHEEL_DELTA_Y, G_WHEEL_DELTA_Z, G_WHEEL_MOMENTUM,
    MOD_ALT, MOD_ALT_GRAPH, MOD_CAPS_LOCK, MOD_CTRL, MOD_FN, MOD_FN_LOCK, MOD_HYPER, MOD_META,
    MOD_NUM_LOCK, MOD_SCROLL_LOCK, MOD_SHIFT, MOD_SUPER, MOD_SYMBOL, MOD_SYMBOL_LOCK,
    UiEventCppObj, chain_for, conv_event_target, conv_window, dom_string_val, spherical_to_tilt,
    tilt_to_spherical, wrap_i16, wrap_i32, wrap_u32,
};
use super::uievent_scroll::{
    OBJ_PROTO_CLEAN_KEY_COUNT, apply_ui_dict_chain, scan_plain_dict_snap, scroll_offset_for_event,
};
use crate::webidl::core::convert::{dom_string, fail, illegal_invocation};
use crate::webidl::core::v8_helpers::priv_set_fn;
use crate::webidl::core::v8_util::{as_arr, as_obj, istr, priv_key_bytes, priv_set, webidl_cb};
use crate::webidl::core::value_families::{
    build_sub_iface, call_method, define_method_on, require_args, require_new, seal_iface,
};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::{
    RawCb, SyncCFunction, define_accessor, make_native_fn, make_native_fn_fast,
};
use v8::{FunctionCallbackArguments, Local, Name, PropertyAttribute};

const PRIV_UIEVENT_MOUSE_CTOR: &[u8] = b"diting#uievent_mouse_ctor";
const PRIV_UIEVENT_MOUSE_PROTO: &[u8] = b"diting#uievent_mouse_proto";
const PRIV_UIEVENT_FOCUS_CTOR: &[u8] = b"diting#uievent_focus_ctor";
const PRIV_UIEVENT_FOCUS_PROTO: &[u8] = b"diting#uievent_focus_proto";
const PRIV_UIEVENT_CTORS: &[u8] = b"diting#uievent_ctors";

/// Resolve the native UIEvent subclass ID (`CLS_UI..=CLS_POINTER`, `0..=7`)
/// when `host_fn` is one of the 8 unpatched native UIEvent constructors.
pub(crate) fn native_uievent_cls_id(
    scope: &mut v8::PinScope<'_, '_>,
    host_global: Local<'_, v8::Object>,
    host_fn: Local<'_, v8::Value>,
) -> Option<usize> {
    let pk = priv_key_bytes(scope, PRIV_UIEVENT_CTORS);
    let arr = host_global.get_private(scope, pk).and_then(as_arr)?;
    for i in 0..arr.length().min(8) {
        if arr
            .get_index(scope, i)
            .is_some_and(|c| c.strict_equals(host_fn))
        {
            return Some(i as usize);
        }
    }
    None
}

crate::webidl::core::v8_util::ext_refs!(=>
    cb_uievent_ctor, cb_uievent_slot_getter, cb_uievent_derived_getter,
    cb_uievent_get_mod_state, cb_uievent_empty_array, cb_uievent_init_ui, cb_uievent_init_mouse,
    cb_uievent_init_key, cb_uievent_init_comp, cb_uievent_set_offset, cb_uievent_null_getter,
    cb_uievent_which_getter,
);

#[inline]
fn get_ui_opt(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
) -> Option<v8::cppgc::UnsafePtr<UiEventCppObj>> {
    crate::native::event::state_of(scope, obj)?.ui_ptr()
}

#[inline]
fn get_ui(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Value>,
) -> Option<v8::cppgc::UnsafePtr<UiEventCppObj>> {
    if let Some(o) = as_obj(this)
        && let Some(ui) = get_ui_opt(scope, o)
    {
        return Some(ui);
    }
    illegal_invocation(scope);
    None
}

fn legacy_init<'a>(
    scope: &mut v8::PinScope<'a, '_>,
    ev: Local<'a, v8::Object>,
    args: &FunctionCallbackArguments<'_>,
) -> bool {
    if let Some(st) = crate::native::event::state_of(scope, ev) {
        if st.phase() != 0 {
            return false;
        }
    } else {
        let epk = istr(scope, b"eventPhase");
        if ev
            .get(scope, epk.into())
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0)
            != 0
        {
            return false;
        }
    }
    let a0 = args.get(0);
    let t_js: Local<v8::Value> = if a0.is_string() {
        a0
    } else {
        let Some(t) = dom_string(scope, a0, "") else {
            return false;
        };
        v8::String::new(scope, &t).unwrap().into()
    };
    let b: Local<v8::Value> = v8::Boolean::new(scope, args.get(1).boolean_value(scope)).into();
    let c: Local<v8::Value> = v8::Boolean::new(scope, args.get(2).boolean_value(scope)).into();
    call_method(scope, ev, "initEvent", &[t_js, b, c]);
    true
}

// ---------------------------------------------------------------------------
// Callbacks
// ---------------------------------------------------------------------------

/// Core UIEvent family initializer shared between `cb_uievent_ctor` and
/// `iframe_win_native::try_fast_construct_iframe_uievent`.
#[inline]
pub(crate) fn init_uievent_on_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    this: Local<'s, v8::Object>,
    cls_id: usize,
    a0: Local<'s, v8::Value>,
    init: Local<'s, v8::Value>,
) -> Option<()> {
    let name = CLS_NAMES[cls_id];
    let ty_js: Local<v8::String> = if let Ok(s) = Local::<v8::String>::try_from(a0) {
        s
    } else {
        let pre = format!("Failed to construct '{name}'");
        let ev_type = dom_string(scope, a0, &pre)?;
        v8::String::new(scope, &ev_type).unwrap()
    };
    let chain = chain_for(cls_id);
    let init_obj = if init.is_undefined() || init.is_null() {
        None
    } else if init.is_object() || init.is_function() {
        as_obj(init)
    } else {
        let pre = format!("Failed to construct '{name}'");
        let last_dict = chain[chain.len() - 1].dict_name;
        fail(
            scope,
            &format!("The provided value is not of type '{last_dict}'."),
            Some(&pre),
        );
        return None;
    };

    // Single own-key scan shared across `EventInit` and `apply_ui_dict_chain`
    // so plain object literals (`{ bubbles: true, cancelable: true }`) skip all
    // absent dictionary property probes (`LookupInRegularHolder`).
    let mut plain_snap = init_obj.and_then(|io| scan_plain_dict_snap(scope, io, chain));

    // Brand `this` with Oilpan `EventCppObj` directly in Rust (zero
    // `Reflect.construct` bounce and zero `v8::Array` allocation).
    let ev_st = crate::native::event::init_event_from_dict_on_obj(
        scope,
        this,
        ty_js,
        init_obj,
        &mut plain_snap,
    )?;

    // Allocate & link `UiEventCppObj` onto `EventCppObj.ui` BEFORE reading
    // dictionary getters so any GC triggered inside a user getter traces all
    // already-read `TracedSlot`s cleanly via `this -> EventCppObj -> UiEventCppObj`.
    let ui_ptr =
        diting_runtime::vm::cppgc_bridge::alloc(scope, UiEventCppObj::new_default(cls_id))?;
    ev_st.as_ref().set_ui(scope, &ui_ptr);

    if let Some(io) = init_obj {
        let mut mod_bits: u32 = 0;
        let mut ptr_tx: Option<i32> = None;
        let mut ptr_ty: Option<i32> = None;
        let mut ptr_alt: Option<f64> = None;
        let mut ptr_az: Option<f64> = None;
        // SAFETY: `ui_ptr` is rooted via `this -> EventCppObj -> ui`.
        let ui = unsafe { ui_ptr.as_ref() };
        apply_ui_dict_chain(
            scope,
            ui,
            name,
            chain,
            io,
            plain_snap,
            &mut mod_bits,
            &mut ptr_tx,
            &mut ptr_ty,
            &mut ptr_alt,
            &mut ptr_az,
        )?;
        if mod_bits != 0 {
            ui.mod_bits.set(mod_bits);
        }
        if cls_id == CLS_POINTER
            && let Some(p) = ui.pointer_data()
        {
            let has_tilt = ptr_tx.is_some() || ptr_ty.is_some();
            let has_ang = ptr_alt.is_some() || ptr_az.is_some();
            if has_ang && !has_tilt {
                let (ntx, nty) = spherical_to_tilt(
                    ptr_alt.unwrap_or(std::f64::consts::FRAC_PI_2),
                    ptr_az.unwrap_or(0.0),
                );
                ptr_tx = Some(ntx as i32);
                ptr_ty = Some(nty as i32);
            }
            let tx_i = ptr_tx.unwrap_or(0);
            let ty_i = ptr_ty.unwrap_or(0);
            p.tilt_x.set(tx_i);
            p.tilt_y.set(ty_i);
            if !has_ang || ptr_alt.is_none() || ptr_az.is_none() {
                let (nalt, naz) = tilt_to_spherical(f64::from(tx_i), f64::from(ty_i));
                if ptr_alt.is_none() {
                    ptr_alt = Some(nalt);
                }
                if ptr_az.is_none() {
                    ptr_az = Some(naz);
                }
            }
            p.altitude_angle.set(ptr_alt.unwrap_or(0.0));
            p.azimuth_angle.set(ptr_az.unwrap_or(0.0));
        }
    }
    Some(())
}

webidl_cb!(fn cb_uievent_ctor(scope, args, mut rv) -> Option<()> {
    let cls_id = args.data().uint32_value(scope).unwrap_or(0) as usize;
    if !args.is_construct_call() {
        let pre = format!("Failed to construct '{}'", CLS_NAMES[cls_id]);
        require_new(scope, &args, &pre);
        return None;
    }
    if args.length() < 1 {
        let pre = format!("Failed to construct '{}'", CLS_NAMES[cls_id]);
        require_args(scope, args.length(), 1, &pre);
        return None;
    }
    let this = args.this();
    init_uievent_on_obj(scope, this, cls_id, args.get(0), args.get(1))?;
    rv.set(this.into());
});

#[inline]
fn traced_or_null<'s>(
    scope: &v8::PinScope<'s, '_>,
    slot: &diting_runtime::vm::cppgc_bridge::TracedSlot<v8::Value>,
) -> Local<'s, v8::Value> {
    slot.get(scope).unwrap_or_else(|| v8::null(scope).into())
}

#[inline]
fn traced_or_empty<'s>(
    scope: &v8::PinScope<'s, '_>,
    slot: &diting_runtime::vm::cppgc_bridge::TracedSlot<v8::Value>,
) -> Local<'s, v8::Value> {
    slot.get(scope)
        .unwrap_or_else(|| v8::String::empty(scope).into())
}

webidl_cb!(fn cb_uievent_slot_getter(scope, args, mut rv) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let ui_ptr = get_ui(scope, this.into())?;
    // SAFETY: `ui_ptr` stays stack-pinned while `this` is rooted.
    let ui = unsafe { ui_ptr.as_ref() };

    macro_rules! need {
        ($opt:expr) => {{
            let Some(x) = $opt else {
                illegal_invocation(scope);
                return None;
            };
            x
        }};
    }

    match tag {
        // UIEvent base
        G_UI_VIEW => rv.set(traced_or_null(scope, &ui.view)),
        G_UI_DETAIL => rv.set_int32(ui.detail.get()),
        G_UI_SOURCE_CAPS => rv.set(traced_or_null(scope, &ui.source_caps)),

        // MouseEvent
        G_MOUSE_SCREEN_X => rv.set_double(need!(ui.mouse_data()).screen_x.get()),
        G_MOUSE_SCREEN_Y => rv.set_double(need!(ui.mouse_data()).screen_y.get()),
        G_MOUSE_CLIENT_X => rv.set_double(need!(ui.mouse_data()).client_x.get()),
        G_MOUSE_CLIENT_Y => rv.set_double(need!(ui.mouse_data()).client_y.get()),
        G_MOUSE_BUTTON => rv.set_int32(i32::from(need!(ui.mouse_data()).button.get())),
        G_MOUSE_BUTTONS => rv.set_int32(i32::from(need!(ui.mouse_data()).buttons.get())),
        G_MOUSE_MOVEMENT_X => rv.set_double(f64::from(need!(ui.mouse_data()).movement_x.get())),
        G_MOUSE_MOVEMENT_Y => rv.set_double(f64::from(need!(ui.mouse_data()).movement_y.get())),
        G_MOUSE_RELATED_TARGET => {
            need!(ui.is_mouse().then_some(()));
            let raw = traced_or_null(scope, &ui.related_target);
            rv.set(super::event_hooks::retarget_value_for_event(scope, this, raw));
        }
        G_MOUSE_CTRL => {
            need!(ui.is_mouse().then_some(()));
            rv.set_bool(ui.mod_bit(MOD_CTRL));
        }
        G_MOUSE_SHIFT => {
            need!(ui.is_mouse().then_some(()));
            rv.set_bool(ui.mod_bit(MOD_SHIFT));
        }
        G_MOUSE_ALT => {
            need!(ui.is_mouse().then_some(()));
            rv.set_bool(ui.mod_bit(MOD_ALT));
        }
        G_MOUSE_META => {
            need!(ui.is_mouse().then_some(()));
            rv.set_bool(ui.mod_bit(MOD_META));
        }

        // WheelEvent
        G_WHEEL_DELTA_X => rv.set_double(need!(ui.wheel_data()).delta_x.get()),
        G_WHEEL_DELTA_Y => rv.set_double(need!(ui.wheel_data()).delta_y.get()),
        G_WHEEL_DELTA_Z => rv.set_double(need!(ui.wheel_data()).delta_z.get()),
        G_WHEEL_DELTA_MODE => rv.set_uint32(need!(ui.wheel_data()).delta_mode.get()),
        G_WHEEL_MOMENTUM => rv.set_bool(need!(ui.wheel_data()).momentum.get()),

        // KeyboardEvent
        G_KEY_KEY => rv.set(traced_or_empty(scope, &need!(ui.keyboard_data()).key)),
        G_KEY_CODE => rv.set(traced_or_empty(scope, &need!(ui.keyboard_data()).code)),
        G_KEY_LOCATION => rv.set_uint32(need!(ui.keyboard_data()).location.get()),
        G_KEY_REPEAT => rv.set_bool(need!(ui.keyboard_data()).repeat.get()),
        G_KEY_IS_COMPOSING => rv.set_bool(need!(ui.keyboard_data()).is_composing.get()),
        G_KEY_CHAR_CODE => rv.set_int32(need!(ui.keyboard_data()).char_code.get()),
        G_KEY_KEY_CODE => rv.set_int32(need!(ui.keyboard_data()).key_code.get()),
        G_KEY_CTRL => {
            need!(ui.is_keyboard().then_some(()));
            rv.set_bool(ui.mod_bit(MOD_CTRL));
        }
        G_KEY_SHIFT => {
            need!(ui.is_keyboard().then_some(()));
            rv.set_bool(ui.mod_bit(MOD_SHIFT));
        }
        G_KEY_ALT => {
            need!(ui.is_keyboard().then_some(()));
            rv.set_bool(ui.mod_bit(MOD_ALT));
        }
        G_KEY_META => {
            need!(ui.is_keyboard().then_some(()));
            rv.set_bool(ui.mod_bit(MOD_META));
        }

        // InputEvent
        G_INPUT_DATA => rv.set(traced_or_null(scope, &need!(ui.input_data()).data)),
        G_INPUT_IS_COMPOSING => rv.set_bool(need!(ui.input_data()).is_composing.get()),
        G_INPUT_TYPE => rv.set(traced_or_empty(scope, &need!(ui.input_data()).input_type)),
        G_INPUT_DATA_TRANSFER => rv.set(traced_or_null(scope, &need!(ui.input_data()).data_transfer)),

        // FocusEvent
        G_FOCUS_RELATED_TARGET => {
            need!(ui.is_focus().then_some(()));
            let raw = traced_or_null(scope, &ui.related_target);
            rv.set(super::event_hooks::retarget_value_for_event(scope, this, raw));
        }

        // CompositionEvent
        G_COMP_DATA => rv.set(traced_or_empty(scope, &need!(ui.comp_data()).data)),

        // PointerEvent
        G_PTR_ID => rv.set_int32(need!(ui.pointer_data()).pointer_id.get()),
        G_PTR_WIDTH => rv.set_double(need!(ui.pointer_data()).width.get()),
        G_PTR_HEIGHT => rv.set_double(need!(ui.pointer_data()).height.get()),
        G_PTR_PRESSURE => rv.set_double(need!(ui.pointer_data()).pressure.get()),
        G_PTR_TILT_X => rv.set_int32(need!(ui.pointer_data()).tilt_x.get()),
        G_PTR_TILT_Y => rv.set_int32(need!(ui.pointer_data()).tilt_y.get()),
        G_PTR_AZ_ANGLE => rv.set_double(need!(ui.pointer_data()).azimuth_angle.get()),
        G_PTR_ALT_ANGLE => rv.set_double(need!(ui.pointer_data()).altitude_angle.get()),
        G_PTR_TANG_PRESSURE => rv.set_double(need!(ui.pointer_data()).tangential_pressure.get()),
        G_PTR_TWIST => rv.set_int32(need!(ui.pointer_data()).twist.get()),
        G_PTR_TYPE => rv.set(traced_or_empty(scope, &need!(ui.pointer_data()).pointer_type)),
        G_PTR_IS_PRIMARY => rv.set_bool(need!(ui.pointer_data()).is_primary.get()),
        G_PTR_PERSIST_DEV_ID => rv.set_int32(need!(ui.pointer_data()).persistent_device_id.get()),
        _ => {}
    }
});

webidl_cb!(fn cb_uievent_null_getter(scope, args, mut rv) {
    if get_ui(scope, args.this().into()).is_none() {
        return;
    }
    rv.set_null();
});

webidl_cb!(fn cb_uievent_which_getter(scope, args, mut rv) -> Option<()> {
    let ui_ptr = get_ui(scope, args.this().into())?;
    let ui = unsafe { ui_ptr.as_ref() };
    rv.set_int32(ui.which_i32());
});

webidl_cb!(fn cb_uievent_derived_getter(scope, args, mut rv) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(-1);
    let this = args.this();
    let ui_ptr = get_ui(scope, this.into())?;
    let ui = unsafe { ui_ptr.as_ref() };
    let out = match tag {
        0 => {
            let Some(m) = ui.mouse_data() else {
                illegal_invocation(scope);
                return None;
            };
            m.client_x.get() + scroll_offset_for_event(scope, this, ui, true)
        }
        1 => {
            let Some(m) = ui.mouse_data() else {
                illegal_invocation(scope);
                return None;
            };
            m.client_y.get() + scroll_offset_for_event(scope, this, ui, false)
        }
        2 | 3 => {
            let Some(m) = ui.mouse_data() else {
                illegal_invocation(scope);
                return None;
            };
            if ui.has_off.get() {
                rv.set_double(if tag == 2 {
                    ui.off_x.get()
                } else {
                    ui.off_y.get()
                });
                return None;
            }
            let lazy_nid = ui.lazy_off_nid.get();
            let mut cached_scroll: Option<(f64, f64)> = None;
            if lazy_nid >= 0 {
                // Consume the lazy origin thunk once so subsequent reads never
                // re-run layout even if `event_offset` returns None.
                ui.lazy_off_nid.set(-1);
                let cx = m.client_x.get();
                let cy = m.client_y.get();
                let sx = scroll_offset_for_event(scope, this, ui, true);
                let sy = scroll_offset_for_event(scope, this, ui, false);
                cached_scroll = Some((sx, sy));
                if let Some([ox, oy]) = crate::layout_host::with_layout_host_ref(scope, |h| {
                    h.event_offset(lazy_nid, (cx + sx) as f32, (cy + sy) as f32)
                })
                .flatten()
                    && ox.is_finite()
                    && oy.is_finite()
                {
                    ui.set_offset(ox, oy);
                    rv.set_double(if tag == 2 { ox } else { oy });
                    return None;
                }
            }
            if tag == 2 {
                let sx = cached_scroll
                    .map_or_else(|| scroll_offset_for_event(scope, this, ui, true), |(sx, _)| sx);
                m.client_x.get() + sx
            } else {
                let sy = cached_scroll
                    .map_or_else(|| scroll_offset_for_event(scope, this, ui, false), |(_, sy)| sy);
                m.client_y.get() + sy
            }
        }
        4 => {
            let Some(w) = ui.wheel_data() else {
                illegal_invocation(scope);
                return None;
            };
            let t = w.delta_x.get().trunc();
            if t == 0.0 { 0.0 } else { t }
        }
        5 => {
            let Some(w) = ui.wheel_data() else {
                illegal_invocation(scope);
                return None;
            };
            let t = w.delta_y.get().trunc();
            if t == 0.0 { 0.0 } else { t }
        }
        6 => {
            let Some(w) = ui.wheel_data() else {
                illegal_invocation(scope);
                return None;
            };
            let dy = w.delta_y.get().trunc();
            let dx = w.delta_x.get().trunc();
            let r = if dy != 0.0 { dy } else { dx };
            if r == 0.0 { 0.0 } else { r }
        }
        _ => 0.0,
    };
    rv.set_double(out);
});

webidl_cb!(fn cb_uievent_get_mod_state(scope, args, mut rv) -> Option<()> {
    let tag = args.data().int32_value(scope).unwrap_or(0);
    let cls = if tag == 0 {
        "MouseEvent"
    } else {
        "KeyboardEvent"
    };
    let pre = format!("Failed to execute 'getModifierState' on '{cls}'");
    let ui_ptr = get_ui(scope, args.this().into())?;
    let ui = unsafe { ui_ptr.as_ref() };
    if (tag == 0 && !ui.is_mouse()) || (tag != 0 && !ui.is_keyboard()) {
        illegal_invocation(scope);
        return None;
    }
    if !require_args(scope, args.length(), 1, &pre) {
        return None;
    }
    let k = dom_string(scope, args.get(0), &pre)?;
    let bit = match k.as_str() {
        "Control" => Some(MOD_CTRL),
        "Shift" => Some(MOD_SHIFT),
        "Alt" => Some(MOD_ALT),
        "Meta" => Some(MOD_META),
        "AltGraph" => Some(MOD_ALT_GRAPH),
        "CapsLock" => Some(MOD_CAPS_LOCK),
        "Fn" => Some(MOD_FN),
        "FnLock" => Some(MOD_FN_LOCK),
        "Hyper" => Some(MOD_HYPER),
        "NumLock" => Some(MOD_NUM_LOCK),
        "ScrollLock" => Some(MOD_SCROLL_LOCK),
        "Super" => Some(MOD_SUPER),
        "Symbol" => Some(MOD_SYMBOL),
        "SymbolLock" => Some(MOD_SYMBOL_LOCK),
        _ => None,
    };
    rv.set_bool(bit.is_some_and(|b| ui.mod_bit(b)));
});

webidl_cb!(fn cb_uievent_empty_array(scope, args, mut rv) {
    if get_ui(scope, args.this().into()).is_none() {
        return;
    }
    rv.set(v8::Array::new(scope, 0).into());
});

webidl_cb!(fn cb_uievent_init_ui(scope, args) -> Option<()> {
    let pre = "Failed to execute 'initUIEvent' on 'UIEvent'";
    if !require_args(scope, args.length(), 1, pre) {
        return None;
    }
    let ui_ptr = get_ui(scope, args.this().into())?;
    if !legacy_init(scope, args.this(), &args) {
        return None;
    }
    let view = conv_window(scope, args.get(3), &format!("{pre}: parameter 4"))?;
    let detail_n = args.get(4).number_value(scope).unwrap_or(f64::NAN);
    let ui = unsafe { ui_ptr.as_ref() };
    ui.view.set(scope, view);
    ui.detail.set(wrap_i32(detail_n));
});

webidl_cb!(fn cb_uievent_init_mouse(scope, args) -> Option<()> {
    let pre = "Failed to execute 'initMouseEvent' on 'MouseEvent'";
    if !require_args(scope, args.length(), 1, pre) {
        return None;
    }
    let ui_ptr = get_ui(scope, args.this().into())?;
    if !unsafe { ui_ptr.as_ref() }.is_mouse() {
        illegal_invocation(scope);
        return None;
    }
    if !legacy_init(scope, args.this(), &args) {
        return None;
    }
    let view = conv_window(scope, args.get(3), &format!("{pre}: parameter 4"))?;
    let detail_n = args.get(4).number_value(scope).unwrap_or(f64::NAN);
    let trunc_or_0 = |v: Local<v8::Value>, sc: &mut v8::PinScope<'_, '_>| -> f64 {
        let n = v.number_value(sc).unwrap_or(0.0);
        if n == 0.0 || n.is_nan() {
            0.0
        } else {
            let t = n.trunc();
            if t == 0.0 { 0.0 } else { t }
        }
    };
    let sx = trunc_or_0(args.get(5), scope);
    let sy = trunc_or_0(args.get(6), scope);
    let cx = trunc_or_0(args.get(7), scope);
    let cy = trunc_or_0(args.get(8), scope);
    let btn = wrap_i16(args.get(13).number_value(scope).unwrap_or(f64::NAN));
    let rt = conv_event_target(scope, args.get(14), &format!("{pre}: parameter 15"))?;
    let ui = unsafe { ui_ptr.as_ref() };
    let mut bits = ui.mod_bits.get();
    bits &= !((1u32 << MOD_CTRL) | (1u32 << MOD_ALT) | (1u32 << MOD_SHIFT) | (1u32 << MOD_META));
    if args.get(9).boolean_value(scope) {
        bits |= 1u32 << MOD_CTRL;
    }
    if args.get(10).boolean_value(scope) {
        bits |= 1u32 << MOD_ALT;
    }
    if args.get(11).boolean_value(scope) {
        bits |= 1u32 << MOD_SHIFT;
    }
    if args.get(12).boolean_value(scope) {
        bits |= 1u32 << MOD_META;
    }
    ui.view.set(scope, view);
    ui.detail.set(wrap_i32(detail_n));
    ui.mod_bits.set(bits);
    ui.related_target.set(scope, rt);
    ui.clear_offset();
    ui.lazy_off_nid.set(-1);
    if let Some(m) = ui.mouse_data() {
        m.screen_x.set(sx);
        m.screen_y.set(sy);
        m.client_x.set(cx);
        m.client_y.set(cy);
        m.button.set(btn);
    }
});

webidl_cb!(fn cb_uievent_init_key(scope, args) -> Option<()> {
    let pre = "Failed to execute 'initKeyboardEvent' on 'KeyboardEvent'";
    if !require_args(scope, args.length(), 1, pre) {
        return None;
    }
    let ui_ptr = get_ui(scope, args.this().into())?;
    if !unsafe { ui_ptr.as_ref() }.is_keyboard() {
        illegal_invocation(scope);
        return None;
    }
    if !legacy_init(scope, args.this(), &args) {
        return None;
    }
    let view = conv_window(scope, args.get(3), &format!("{pre}: parameter 4"))?;
    let loc = wrap_u32(args.get(5).number_value(scope).unwrap_or(f64::NAN));
    let ui = unsafe { ui_ptr.as_ref() };
    let mut bits = ui.mod_bits.get();
    bits &= !((1u32 << MOD_CTRL) | (1u32 << MOD_ALT) | (1u32 << MOD_SHIFT) | (1u32 << MOD_META));
    if args.get(6).boolean_value(scope) {
        bits |= 1u32 << MOD_CTRL;
    }
    if args.get(7).boolean_value(scope) {
        bits |= 1u32 << MOD_ALT;
    }
    if args.get(8).boolean_value(scope) {
        bits |= 1u32 << MOD_SHIFT;
    }
    if args.get(9).boolean_value(scope) {
        bits |= 1u32 << MOD_META;
    }
    ui.view.set(scope, view);
    ui.mod_bits.set(bits);
    if let Some(k) = ui.keyboard_data() {
        k.location.set(loc);
    }
});

webidl_cb!(fn cb_uievent_init_comp(scope, args) -> Option<()> {
    let pre = "Failed to execute 'initCompositionEvent' on 'CompositionEvent'";
    if !require_args(scope, args.length(), 1, pre) {
        return None;
    }
    let ui_ptr = get_ui(scope, args.this().into())?;
    if !unsafe { ui_ptr.as_ref() }.is_composition() {
        illegal_invocation(scope);
        return None;
    }
    if !legacy_init(scope, args.this(), &args) {
        return None;
    }
    let view = conv_window(scope, args.get(3), &format!("{pre}: parameter 4"))?;
    let data = if args.get(4).is_undefined() {
        None
    } else {
        Some(dom_string_val(scope, args.get(4), "")?)
    };
    let ui = unsafe { ui_ptr.as_ref() };
    ui.view.set(scope, view);
    if let Some(c) = ui.comp_data() {
        c.data.set(scope, data);
    }
});

webidl_cb!(fn cb_uievent_set_offset(scope, args) {
    if let Some(o) = as_obj(args.get(0))
        && let Some(ui_ptr) = get_ui_opt(scope, o)
    {
        let ui = unsafe { ui_ptr.as_ref() };
        let a1 = args.get(1);
        let a2 = args.get(2);
        if a1.is_undefined() || a2.is_undefined() {
            ui.clear_offset();
        } else {
            ui.set_offset(
                a1.number_value(scope).unwrap_or(0.0),
                a2.number_value(scope).unwrap_or(0.0),
            );
        }
        ui.lazy_off_nid.set(-1);
    }
});

/// Record lazy `offsetX`/`offsetY` dispatch origin on a `MouseEvent` (or
/// subclass) without forcing a synchronous layout flush during `dispatchEvent`.
#[inline]
pub(crate) fn set_lazy_offset_origin(
    scope: &mut v8::PinScope<'_, '_>,
    ev_obj: Local<'_, v8::Object>,
    target_nid: i32,
) -> bool {
    let Some(ui_ptr) = get_ui_opt(scope, ev_obj) else {
        return false;
    };
    let ui = unsafe { ui_ptr.as_ref() };
    if !ui.is_mouse() {
        return false;
    }
    ui.clear_offset();
    ui.lazy_off_nid.set(target_nid);
    true
}

/// Fast O(1) check whether `ev` is a native `MouseEvent` (or subclass `WheelEvent`,
/// `PointerEvent`, `DragEvent`).
#[inline]
pub(crate) fn is_mouse_event_fast(
    scope: &mut v8::PinScope<'_, '_>,
    ev: Local<'_, v8::Object>,
) -> bool {
    get_ui_opt(scope, ev).is_some_and(|p| unsafe { p.as_ref() }.is_mouse())
}

/// Fast direct `KeyboardEvent.key` lookup from `UiEventCppObj`.
#[inline]
pub(crate) fn keyboard_event_key_fast(
    scope: &mut v8::PinScope<'_, '_>,
    ev_obj: Local<'_, v8::Object>,
) -> Option<String> {
    let ui_ptr = get_ui_opt(scope, ev_obj)?;
    let k = unsafe { ui_ptr.as_ref() }.keyboard_data()?;
    Some(
        k.key
            .get(scope)
            .map_or_else(String::new, |v| v.to_rust_string_lossy(scope)),
    )
}

/// Context-embedder slot caching `[mouse_ctor, mouse_proto, focus_ctor, focus_proto]`
/// directly on `global`'s `v8::Context` (GC-traced, zero `GlobalHandles`, zero
/// `global.get_private` `LookupInRegularHolder` on every `el.click()` / `el.focus()`).
const CTX_EMBEDDER_SLOT_UIEV_CACHE: i32 = 5;

struct UiEvCtxCacheMarker;

#[inline]
fn cached_uiev_ctor_and_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    is_mouse: bool,
) -> Option<(Local<'s, v8::Value>, Local<'s, v8::Value>)> {
    let cur = scope.get_current_context();
    let ctx_opt = if cur.global(scope).strict_equals(global.into()) {
        Some(cur)
    } else {
        global
            .get_creation_context(scope)
            .filter(|c| c.global(scope).strict_equals(global.into()))
    };
    let (ci, pi) = if is_mouse { (0u32, 1u32) } else { (2u32, 3u32) };
    if let Some(ctx) = ctx_opt
        && ctx.get_slot::<UiEvCtxCacheMarker>().is_some()
        && let Some(arr) = ctx
            .get_embedder_data(scope, CTX_EMBEDDER_SLOT_UIEV_CACHE)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        && let (Some(c), Some(p)) = (arr.get_index(scope, ci), arr.get_index(scope, pi))
        && !c.is_undefined()
        && !p.is_undefined()
    {
        return Some((c, p));
    }
    let pk_mc = priv_key_bytes(scope, PRIV_UIEVENT_MOUSE_CTOR);
    let pk_mp = priv_key_bytes(scope, PRIV_UIEVENT_MOUSE_PROTO);
    let pk_fc = priv_key_bytes(scope, PRIV_UIEVENT_FOCUS_CTOR);
    let pk_fp = priv_key_bytes(scope, PRIV_UIEVENT_FOCUS_PROTO);
    let mc = global.get_private(scope, pk_mc);
    let mp = global.get_private(scope, pk_mp);
    let fc = global.get_private(scope, pk_fc);
    let fp = global.get_private(scope, pk_fp);
    if let (Some(ctx), Some(mc_v), Some(mp_v), Some(fc_v), Some(fp_v)) = (ctx_opt, mc, mp, fc, fp)
        && crate::dom_wrapper::fast_ptrs_from_iso(scope).is_some()
    {
        let populate = |sc: &mut v8::PinScope<'_, '_>| {
            let arr = v8::Array::new(sc, 4);
            arr.set_index(sc, 0, mc_v);
            arr.set_index(sc, 1, mp_v);
            arr.set_index(sc, 2, fc_v);
            arr.set_index(sc, 3, fp_v);
            ctx.set_embedder_data(CTX_EMBEDDER_SLOT_UIEV_CACHE, arr.into());
        };
        if ctx == cur {
            populate(scope);
        } else {
            let cs = &mut v8::ContextScope::new(scope, ctx);
            populate(cs);
        }
        ctx.set_slot(std::rc::Rc::new(UiEvCtxCacheMarker));
    }
    if is_mouse {
        Some((mc?, mp?))
    } else {
        Some((fc?, fp?))
    }
}

/// Fast direct Rust constructor for `el.click()`'s `new MouseEvent("click", { bubbles: true, cancelable: true })`,
/// bypassing `init` allocation, `MouseEvent` JS call, `global.get_private`, `ev.set_private`
/// (preserving `MouseEvent`'s pristine V8 Map), and the 28-field dictionary scan whenever
/// `globalThis.MouseEvent` is unpatched.
pub(crate) fn create_click_mouse_event_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let mk = istr(scope, b"MouseEvent");
    let live_ctor = global.get(scope, mk.into())?;
    let (stashed_ctor, proto) = cached_uiev_ctor_and_proto(scope, global, true)?;
    if !live_ctor.strict_equals(stashed_ctor) {
        return None;
    }
    let ev = crate::native::event::new_event_wrapper(scope, proto)?;
    let ct = istr(scope, b"click");
    let ev_st =
        crate::native::event::init_event_on_obj(scope, ev, ct, true, true, false, None, false)?;
    let ui_ptr =
        diting_runtime::vm::cppgc_bridge::alloc(scope, UiEventCppObj::new_default(CLS_MOUSE))?;
    ev_st.as_ref().set_ui(scope, &ui_ptr);
    Some(ev)
}

/// Fast direct Rust constructor for `new FocusEvent(type, { bubbles, composed, relatedTarget })`
/// whenever `globalThis.FocusEvent` is unpatched.
pub(crate) fn create_focus_event_direct<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    ev_type: &[u8],
    bubbles: bool,
    composed: bool,
    related_target: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let fk = istr(scope, b"FocusEvent");
    let live_ctor = global.get(scope, fk.into())?;
    let (stashed_ctor, proto) = cached_uiev_ctor_and_proto(scope, global, false)?;
    if !live_ctor.strict_equals(stashed_ctor) {
        return None;
    }
    let ev = crate::native::event::new_event_wrapper(scope, proto)?;
    let ty = istr(scope, ev_type);
    let ev_st = crate::native::event::init_event_on_obj(
        scope, ev, ty, bubbles, false, composed, None, false,
    )?;
    let ui_ptr =
        diting_runtime::vm::cppgc_bridge::alloc(scope, UiEventCppObj::new_default(CLS_FOCUS))?;
    ev_st.as_ref().set_ui(scope, &ui_ptr);
    if !related_target.is_null_or_undefined() {
        unsafe { ui_ptr.as_ref() }
            .related_target
            .set(scope, Some(related_target));
    }
    Some(ev)
}

// ---------------------------------------------------------------------------
// Installer helpers
// ---------------------------------------------------------------------------

fn def_getter_raw<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    h: &crate::webidl::finalize::finalize_core::ObjHelpers<'_>,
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

fn def_getter_fast<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    h: &crate::webidl::finalize::finalize_core::ObjHelpers<'_>,
    proto: Local<v8::Object>,
    prop: &str,
    cb: RawCb,
    fast: &'static SyncCFunction,
    data: Option<Local<'s, v8::Value>>,
) {
    let gname = format!("get {prop}");
    if let Some(g) = make_native_fn_fast(scope, cb, fast.as_slice(), &gname, 0, data) {
        let k: Local<Name> = v8::String::new(scope, prop).unwrap().into();
        define_accessor(scope, h, proto, k, Some(g), None, true, true);
    }
}

fn def_slot_getter(
    scope: &mut v8::PinScope<'_, '_>,
    h: &crate::webidl::finalize::finalize_core::ObjHelpers<'_>,
    proto: Local<v8::Object>,
    prop: &str,
    tag: i32,
) {
    let tv: Local<v8::Value> = v8::Integer::new(scope, tag).into();
    def_getter_raw(scope, h, proto, prop, cb_uievent_slot_getter, Some(tv));
}

fn def_slot_getter_fast(
    scope: &mut v8::PinScope<'_, '_>,
    h: &crate::webidl::finalize::finalize_core::ObjHelpers<'_>,
    proto: Local<v8::Object>,
    prop: &str,
    tag: i32,
    fast: &'static SyncCFunction,
) {
    let tv: Local<v8::Value> = v8::Integer::new(scope, tag).into();
    def_getter_fast(
        scope,
        h,
        proto,
        prop,
        cb_uievent_slot_getter,
        fast,
        Some(tv),
    );
}

fn def_derived_getter(
    scope: &mut v8::PinScope<'_, '_>,
    h: &crate::webidl::finalize::finalize_core::ObjHelpers<'_>,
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
    if global.get(scope, ek.into()).and_then(as_obj).is_none() {
        return;
    }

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
    let Some((ui_ctor, uip)) = build_ui_class(scope, global, CLS_UI, "Event") else {
        return;
    };
    def_slot_getter(scope, &h, uip, "view", G_UI_VIEW);
    def_slot_getter_fast(
        scope,
        &h,
        uip,
        "detail",
        G_UI_DETAIL,
        &uievent_fast::FAST_UI_DETAIL,
    );
    def_slot_getter(scope, &h, uip, "sourceCapabilities", G_UI_SOURCE_CAPS);
    def_getter_fast(
        scope,
        &h,
        uip,
        "which",
        cb_uievent_which_getter,
        &uievent_fast::FAST_UI_WHICH,
        None,
    );
    define_method_on(scope, uip, "initUIEvent", 1, cb_uievent_init_ui, None);
    def_getter_raw(scope, &h, uip, "pseudoTarget", cb_uievent_null_getter, None);
    seal_iface(scope, ui_ctor, uip);

    // 1: MouseEvent
    let Some((m_ctor, mp)) = build_ui_class(scope, global, CLS_MOUSE, "UIEvent") else {
        return;
    };
    priv_set(scope, global, PRIV_UIEVENT_MOUSE_CTOR, m_ctor.into());
    priv_set(scope, global, PRIV_UIEVENT_MOUSE_PROTO, mp.into());
    for (f, tag, fast) in [
        (
            "screenX",
            G_MOUSE_SCREEN_X,
            &uievent_fast::FAST_MOUSE_SCREEN_X,
        ),
        (
            "screenY",
            G_MOUSE_SCREEN_Y,
            &uievent_fast::FAST_MOUSE_SCREEN_Y,
        ),
        (
            "clientX",
            G_MOUSE_CLIENT_X,
            &uievent_fast::FAST_MOUSE_CLIENT_X,
        ),
        (
            "clientY",
            G_MOUSE_CLIENT_Y,
            &uievent_fast::FAST_MOUSE_CLIENT_Y,
        ),
        ("ctrlKey", G_MOUSE_CTRL, &uievent_fast::FAST_MOUSE_CTRL),
        ("shiftKey", G_MOUSE_SHIFT, &uievent_fast::FAST_MOUSE_SHIFT),
        ("altKey", G_MOUSE_ALT, &uievent_fast::FAST_MOUSE_ALT),
        ("metaKey", G_MOUSE_META, &uievent_fast::FAST_MOUSE_META),
        ("button", G_MOUSE_BUTTON, &uievent_fast::FAST_MOUSE_BUTTON),
        (
            "buttons",
            G_MOUSE_BUTTONS,
            &uievent_fast::FAST_MOUSE_BUTTONS,
        ),
    ] {
        def_slot_getter_fast(scope, &h, mp, f, tag, fast);
    }
    def_slot_getter(scope, &h, mp, "relatedTarget", G_MOUSE_RELATED_TARGET);
    def_derived_getter(scope, &h, mp, "pageX", 0);
    def_derived_getter(scope, &h, mp, "pageY", 1);
    def_slot_getter_fast(
        scope,
        &h,
        mp,
        "x",
        G_MOUSE_CLIENT_X,
        &uievent_fast::FAST_MOUSE_CLIENT_X,
    );
    def_slot_getter_fast(
        scope,
        &h,
        mp,
        "y",
        G_MOUSE_CLIENT_Y,
        &uievent_fast::FAST_MOUSE_CLIENT_Y,
    );
    def_derived_getter(scope, &h, mp, "offsetX", 2);
    def_derived_getter(scope, &h, mp, "offsetY", 3);
    def_slot_getter_fast(
        scope,
        &h,
        mp,
        "movementX",
        G_MOUSE_MOVEMENT_X,
        &uievent_fast::FAST_MOUSE_MOVEMENT_X,
    );
    def_slot_getter_fast(
        scope,
        &h,
        mp,
        "movementY",
        G_MOUSE_MOVEMENT_Y,
        &uievent_fast::FAST_MOUSE_MOVEMENT_Y,
    );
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
    let Some((w_ctor, wp)) = build_ui_class(scope, global, CLS_WHEEL, "MouseEvent") else {
        return;
    };
    for (f, tag, fast) in [
        ("deltaX", G_WHEEL_DELTA_X, &uievent_fast::FAST_WHEEL_DELTA_X),
        ("deltaY", G_WHEEL_DELTA_Y, &uievent_fast::FAST_WHEEL_DELTA_Y),
        ("deltaZ", G_WHEEL_DELTA_Z, &uievent_fast::FAST_WHEEL_DELTA_Z),
        (
            "deltaMode",
            G_WHEEL_DELTA_MODE,
            &uievent_fast::FAST_WHEEL_DELTA_MODE,
        ),
    ] {
        def_slot_getter_fast(scope, &h, wp, f, tag, fast);
    }
    def_derived_getter(scope, &h, wp, "wheelDeltaX", 4);
    def_derived_getter(scope, &h, wp, "wheelDeltaY", 5);
    def_derived_getter(scope, &h, wp, "wheelDelta", 6);
    def_const(scope, w_ctor, wp, "DOM_DELTA_PIXEL", 0);
    def_const(scope, w_ctor, wp, "DOM_DELTA_LINE", 1);
    def_const(scope, w_ctor, wp, "DOM_DELTA_PAGE", 2);
    def_slot_getter_fast(
        scope,
        &h,
        wp,
        "momentum",
        G_WHEEL_MOMENTUM,
        &uievent_fast::FAST_WHEEL_MOMENTUM,
    );
    seal_iface(scope, w_ctor, wp);

    // 3: KeyboardEvent
    let Some((k_ctor, kp)) = build_ui_class(scope, global, CLS_KEY, "UIEvent") else {
        return;
    };
    def_slot_getter(scope, &h, kp, "key", G_KEY_KEY);
    def_slot_getter(scope, &h, kp, "code", G_KEY_CODE);
    for (f, tag, fast) in [
        ("location", G_KEY_LOCATION, &uievent_fast::FAST_KEY_LOCATION),
        ("ctrlKey", G_KEY_CTRL, &uievent_fast::FAST_KEY_CTRL),
        ("shiftKey", G_KEY_SHIFT, &uievent_fast::FAST_KEY_SHIFT),
        ("altKey", G_KEY_ALT, &uievent_fast::FAST_KEY_ALT),
        ("metaKey", G_KEY_META, &uievent_fast::FAST_KEY_META),
        ("repeat", G_KEY_REPEAT, &uievent_fast::FAST_KEY_REPEAT),
        (
            "isComposing",
            G_KEY_IS_COMPOSING,
            &uievent_fast::FAST_KEY_IS_COMPOSING,
        ),
        (
            "charCode",
            G_KEY_CHAR_CODE,
            &uievent_fast::FAST_KEY_CHAR_CODE,
        ),
        ("keyCode", G_KEY_KEY_CODE, &uievent_fast::FAST_KEY_KEY_CODE),
    ] {
        def_slot_getter_fast(scope, &h, kp, f, tag, fast);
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
    let Some((i_ctor, ip)) = build_ui_class(scope, global, CLS_INPUT, "UIEvent") else {
        return;
    };
    for (f, tag) in [
        ("data", G_INPUT_DATA),
        ("isComposing", G_INPUT_IS_COMPOSING),
        ("inputType", G_INPUT_TYPE),
        ("dataTransfer", G_INPUT_DATA_TRANSFER),
    ] {
        def_slot_getter(scope, &h, ip, f, tag);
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
    let Some((f_ctor, fp)) = build_ui_class(scope, global, CLS_FOCUS, "UIEvent") else {
        return;
    };
    priv_set(scope, global, PRIV_UIEVENT_FOCUS_CTOR, f_ctor.into());
    priv_set(scope, global, PRIV_UIEVENT_FOCUS_PROTO, fp.into());
    def_slot_getter(scope, &h, fp, "relatedTarget", G_FOCUS_RELATED_TARGET);
    seal_iface(scope, f_ctor, fp);

    // 6: CompositionEvent
    let Some((c_ctor, cp)) = build_ui_class(scope, global, CLS_COMP, "UIEvent") else {
        return;
    };
    def_slot_getter(scope, &h, cp, "data", G_COMP_DATA);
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
    let Some((p_ctor, pp)) = build_ui_class(scope, global, CLS_POINTER, "MouseEvent") else {
        return;
    };
    for (f, tag, fast) in [
        ("pointerId", G_PTR_ID, &uievent_fast::FAST_PTR_ID),
        ("width", G_PTR_WIDTH, &uievent_fast::FAST_PTR_WIDTH),
        ("height", G_PTR_HEIGHT, &uievent_fast::FAST_PTR_HEIGHT),
        ("pressure", G_PTR_PRESSURE, &uievent_fast::FAST_PTR_PRESSURE),
        ("tiltX", G_PTR_TILT_X, &uievent_fast::FAST_PTR_TILT_X),
        ("tiltY", G_PTR_TILT_Y, &uievent_fast::FAST_PTR_TILT_Y),
        (
            "azimuthAngle",
            G_PTR_AZ_ANGLE,
            &uievent_fast::FAST_PTR_AZ_ANGLE,
        ),
        (
            "altitudeAngle",
            G_PTR_ALT_ANGLE,
            &uievent_fast::FAST_PTR_ALT_ANGLE,
        ),
        (
            "tangentialPressure",
            G_PTR_TANG_PRESSURE,
            &uievent_fast::FAST_PTR_TANG_PRESSURE,
        ),
        ("twist", G_PTR_TWIST, &uievent_fast::FAST_PTR_TWIST),
    ] {
        def_slot_getter_fast(scope, &h, pp, f, tag, fast);
    }
    def_slot_getter(scope, &h, pp, "pointerType", G_PTR_TYPE);
    def_slot_getter_fast(
        scope,
        &h,
        pp,
        "isPrimary",
        G_PTR_IS_PRIMARY,
        &uievent_fast::FAST_PTR_IS_PRIMARY,
    );
    define_method_on(
        scope,
        pp,
        "getPredictedEvents",
        0,
        cb_uievent_empty_array,
        None,
    );
    def_slot_getter_fast(
        scope,
        &h,
        pp,
        "persistentDeviceId",
        G_PTR_PERSIST_DEV_ID,
        &uievent_fast::FAST_PTR_PERSIST_DEV_ID,
    );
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
    let ctors_arr = v8::Array::new(scope, 8);
    for (idx, &(nc, _)) in new_ctors.iter().enumerate() {
        ctors_arr.set_index(scope, idx as u32, nc.into());
    }
    priv_set(scope, global, PRIV_UIEVENT_CTORS, ctors_arr.into());
    if OBJ_PROTO_CLEAN_KEY_COUNT.load(std::sync::atomic::Ordering::Relaxed) == 0
        && let Some(op) = h.object.get(scope, pk.into()).and_then(as_obj)
    {
        let all_args = v8::GetPropertyNamesArgs {
            mode: v8::KeyCollectionMode::OwnOnly,
            property_filter: v8::PropertyFilter::SKIP_SYMBOLS,
            index_filter: v8::IndexFilter::SkipIndices,
            key_conversion: v8::KeyConversionMode::KeepNumbers,
        };
        if let Some(names) = op.get_own_property_names(scope, all_args) {
            OBJ_PROTO_CLEAN_KEY_COUNT.store(names.length(), std::sync::atomic::Ordering::Relaxed);
        }
    }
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
                if let Some(op) = old_protos[idx]
                    && proto_of_cp.strict_equals(op.into())
                {
                    let _ = cp_o.set_prototype(&tc, np.into());
                    let _ = cf.set_prototype(&tc, nc.into());
                }
            }
        }
    }

    // hidden UIEvent offset hook on v8::Private
    priv_set_fn(
        scope,
        global,
        b"diting#g:uiOffset",
        "uiOffset",
        3,
        cb_uievent_set_offset,
    );
}

pub(crate) fn internal_uievent_related_target<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    ev_obj: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let ui_ptr = get_ui_opt(scope, ev_obj)?;
    let ui = unsafe { ui_ptr.as_ref() };
    if !ui.has_related_target() {
        return None;
    }
    ui.related_target
        .get(scope)
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj)
}

pub(crate) fn set_internal_uievent_related_target(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    ev_obj: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let Some(ui_ptr) = get_ui_opt(scope, ev_obj) else {
        return;
    };
    let ui = unsafe { ui_ptr.as_ref() };
    if !ui.has_related_target() {
        return;
    }
    if val.is_null_or_undefined() {
        ui.related_target.clear(scope);
    } else {
        ui.related_target.set(scope, Some(val));
    }
}
