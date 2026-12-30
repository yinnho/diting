//! Pure-native V8 158 Fast API getters for `UIEvent`, `MouseEvent`,
//! `KeyboardEvent`, `WheelEvent`, and `PointerEvent`.
//!
//! Every callback reads directly from the Oilpan `v8::cppgc` [`UiEventCppObj`]
//! linked off `EventCppObj.ui` (zero JS fallback, zero V8 heap allocation,
//! 100% lazy-deopt safe) and throws `TypeError("Illegal invocation")` on any
//! non-matching receiver.

use std::ffi::c_void;

use v8::Local;

use super::super::uievent_defs::{
    MOD_ALT, MOD_CTRL, MOD_META, MOD_SHIFT, MouseData, PointerData, UiEventCppObj, WheelData,
};
use crate::webidl::finalize::finalize_window::{
    RawCb, SyncCFunction, SyncCFunctionInfo, push_fast_cfunc_refs,
};

#[inline]
fn throw_illegal_fast(scope: &mut v8::PinScope<'_, '_>) {
    let m = v8::String::new_from_one_byte(
        scope,
        b"Illegal invocation",
        v8::NewStringType::Internalized,
    )
    .unwrap();
    let e = v8::Exception::type_error(scope, m);
    scope.throw_exception(e);
}

#[inline]
fn ui_ptr_from_val(
    scope: &mut v8::PinScope<'_, '_>,
    recv: Local<'_, v8::Value>,
) -> Option<v8::cppgc::UnsafePtr<UiEventCppObj>> {
    let obj = Local::<v8::Object>::try_from(recv).ok()?;
    let st = crate::native::event::state_of(scope, obj)?;
    st.ui_ptr()
}

#[inline]
fn with_ui_fast<R: Copy>(
    recv: Local<v8::Value>,
    options: *mut v8::fast_api::FastApiCallbackOptions,
    default: R,
    f: impl FnOnce(&UiEventCppObj) -> Option<R>,
) -> R {
    diting_runtime::op_reg::guard_v8_boundary(default, || {
        // SAFETY: `options` is valid for the duration of this V8 Fast API call.
        let opts = unsafe { &*options };
        // SAFETY: `opts` originates from an active V8 Fast API callback on this thread.
        v8::callback_scope!(unsafe scope, opts);
        if let Some(ui_ptr) = ui_ptr_from_val(scope, recv) {
            // SAFETY: `ui_ptr` stays stack-pinned while `recv` is rooted.
            let ui = unsafe { ui_ptr.as_ref() };
            if let Some(res) = f(ui) {
                return res;
            }
        }
        throw_illegal_fast(scope);
        default
    })
}

const fn ui_cfunc_info(ret: v8::fast_api::Type) -> SyncCFunctionInfo {
    SyncCFunctionInfo(v8::fast_api::CFunctionInfo::new(
        ret.as_info(),
        ARGS_0,
        v8::fast_api::Int64Representation::Number,
    ))
}

const ARGS_0: &[v8::fast_api::CTypeInfo] = &[
    v8::fast_api::Type::V8Value.as_info(),
    v8::fast_api::Type::CallbackOptions.as_info(),
];

static INFO_I32: SyncCFunctionInfo = ui_cfunc_info(v8::fast_api::Type::Int32);
static INFO_U32: SyncCFunctionInfo = ui_cfunc_info(v8::fast_api::Type::Uint32);
static INFO_F64: SyncCFunctionInfo = ui_cfunc_info(v8::fast_api::Type::Float64);
static INFO_BOOL: SyncCFunctionInfo = ui_cfunc_info(v8::fast_api::Type::Bool);

macro_rules! def_ui_fast {
    ($($fn_name:ident => $stat_name:ident ($ret:ty, $info:ident, $def:expr, |$ui:ident| $body:expr)),* $(,)?) => {
        $(
            unsafe extern "C" fn $fn_name(
                recv: Local<v8::Value>,
                options: *mut v8::fast_api::FastApiCallbackOptions,
            ) -> $ret {
                with_ui_fast(recv, options, $def, |$ui| $body)
            }
            pub(super) static $stat_name: SyncCFunction =
                SyncCFunction::new($fn_name as *const c_void, &$info);
        )*
    };
}

// ---- UIEvent.prototype ---------------------------------------------------
def_ui_fast!(
    fast_ui_detail => FAST_UI_DETAIL (i32, INFO_I32, 0, |ui| Some(ui.detail.get())),
    fast_ui_which => FAST_UI_WHICH (i32, INFO_I32, 0, |ui| Some(ui.which_i32())),
);

// ---- MouseEvent.prototype ------------------------------------------------
def_ui_fast!(
    fast_mouse_client_x => FAST_MOUSE_CLIENT_X (f64, INFO_F64, 0.0, |ui| ui.mouse_data().map(|m: &MouseData| m.client_x.get())),
    fast_mouse_client_y => FAST_MOUSE_CLIENT_Y (f64, INFO_F64, 0.0, |ui| ui.mouse_data().map(|m: &MouseData| m.client_y.get())),
    fast_mouse_screen_x => FAST_MOUSE_SCREEN_X (f64, INFO_F64, 0.0, |ui| ui.mouse_data().map(|m: &MouseData| m.screen_x.get())),
    fast_mouse_screen_y => FAST_MOUSE_SCREEN_Y (f64, INFO_F64, 0.0, |ui| ui.mouse_data().map(|m: &MouseData| m.screen_y.get())),
    fast_mouse_movement_x => FAST_MOUSE_MOVEMENT_X (f64, INFO_F64, 0.0, |ui| ui.mouse_data().map(|m: &MouseData| f64::from(m.movement_x.get()))),
    fast_mouse_movement_y => FAST_MOUSE_MOVEMENT_Y (f64, INFO_F64, 0.0, |ui| ui.mouse_data().map(|m: &MouseData| f64::from(m.movement_y.get()))),
    fast_mouse_button => FAST_MOUSE_BUTTON (i32, INFO_I32, 0, |ui| ui.mouse_data().map(|m: &MouseData| i32::from(m.button.get()))),
    fast_mouse_buttons => FAST_MOUSE_BUTTONS (i32, INFO_I32, 0, |ui| ui.mouse_data().map(|m: &MouseData| i32::from(m.buttons.get()))),
    fast_mouse_ctrl => FAST_MOUSE_CTRL (bool, INFO_BOOL, false, |ui| ui.is_mouse().then(|| ui.mod_bit(MOD_CTRL))),
    fast_mouse_shift => FAST_MOUSE_SHIFT (bool, INFO_BOOL, false, |ui| ui.is_mouse().then(|| ui.mod_bit(MOD_SHIFT))),
    fast_mouse_alt => FAST_MOUSE_ALT (bool, INFO_BOOL, false, |ui| ui.is_mouse().then(|| ui.mod_bit(MOD_ALT))),
    fast_mouse_meta => FAST_MOUSE_META (bool, INFO_BOOL, false, |ui| ui.is_mouse().then(|| ui.mod_bit(MOD_META))),
);

// ---- KeyboardEvent.prototype ---------------------------------------------
def_ui_fast!(
    fast_key_key_code => FAST_KEY_KEY_CODE (i32, INFO_I32, 0, |ui| ui.keyboard_data().map(|k| k.key_code.get())),
    fast_key_char_code => FAST_KEY_CHAR_CODE (i32, INFO_I32, 0, |ui| ui.keyboard_data().map(|k| k.char_code.get())),
    fast_key_location => FAST_KEY_LOCATION (u32, INFO_U32, 0, |ui| ui.keyboard_data().map(|k| k.location.get())),
    fast_key_repeat => FAST_KEY_REPEAT (bool, INFO_BOOL, false, |ui| ui.keyboard_data().map(|k| k.repeat.get())),
    fast_key_is_composing => FAST_KEY_IS_COMPOSING (bool, INFO_BOOL, false, |ui| ui.keyboard_data().map(|k| k.is_composing.get())),
    fast_key_ctrl => FAST_KEY_CTRL (bool, INFO_BOOL, false, |ui| ui.is_keyboard().then(|| ui.mod_bit(MOD_CTRL))),
    fast_key_shift => FAST_KEY_SHIFT (bool, INFO_BOOL, false, |ui| ui.is_keyboard().then(|| ui.mod_bit(MOD_SHIFT))),
    fast_key_alt => FAST_KEY_ALT (bool, INFO_BOOL, false, |ui| ui.is_keyboard().then(|| ui.mod_bit(MOD_ALT))),
    fast_key_meta => FAST_KEY_META (bool, INFO_BOOL, false, |ui| ui.is_keyboard().then(|| ui.mod_bit(MOD_META))),
);

// ---- WheelEvent.prototype ------------------------------------------------
def_ui_fast!(
    fast_wheel_delta_x => FAST_WHEEL_DELTA_X (f64, INFO_F64, 0.0, |ui| ui.wheel_data().map(|w: &WheelData| w.delta_x.get())),
    fast_wheel_delta_y => FAST_WHEEL_DELTA_Y (f64, INFO_F64, 0.0, |ui| ui.wheel_data().map(|w: &WheelData| w.delta_y.get())),
    fast_wheel_delta_z => FAST_WHEEL_DELTA_Z (f64, INFO_F64, 0.0, |ui| ui.wheel_data().map(|w: &WheelData| w.delta_z.get())),
    fast_wheel_delta_mode => FAST_WHEEL_DELTA_MODE (u32, INFO_U32, 0, |ui| ui.wheel_data().map(|w: &WheelData| w.delta_mode.get())),
    fast_wheel_momentum => FAST_WHEEL_MOMENTUM (bool, INFO_BOOL, false, |ui| ui.wheel_data().map(|w: &WheelData| w.momentum.get())),
);

// ---- PointerEvent.prototype ----------------------------------------------
def_ui_fast!(
    fast_ptr_id => FAST_PTR_ID (i32, INFO_I32, 0, |ui| ui.pointer_data().map(|p: &PointerData| p.pointer_id.get())),
    fast_ptr_tilt_x => FAST_PTR_TILT_X (i32, INFO_I32, 0, |ui| ui.pointer_data().map(|p: &PointerData| p.tilt_x.get())),
    fast_ptr_tilt_y => FAST_PTR_TILT_Y (i32, INFO_I32, 0, |ui| ui.pointer_data().map(|p: &PointerData| p.tilt_y.get())),
    fast_ptr_twist => FAST_PTR_TWIST (i32, INFO_I32, 0, |ui| ui.pointer_data().map(|p: &PointerData| p.twist.get())),
    fast_ptr_persist_dev_id => FAST_PTR_PERSIST_DEV_ID (i32, INFO_I32, 0, |ui| ui.pointer_data().map(|p: &PointerData| p.persistent_device_id.get())),
    fast_ptr_width => FAST_PTR_WIDTH (f64, INFO_F64, 0.0, |ui| ui.pointer_data().map(|p: &PointerData| p.width.get())),
    fast_ptr_height => FAST_PTR_HEIGHT (f64, INFO_F64, 0.0, |ui| ui.pointer_data().map(|p: &PointerData| p.height.get())),
    fast_ptr_pressure => FAST_PTR_PRESSURE (f64, INFO_F64, 0.0, |ui| ui.pointer_data().map(|p: &PointerData| p.pressure.get())),
    fast_ptr_tang_pressure => FAST_PTR_TANG_PRESSURE (f64, INFO_F64, 0.0, |ui| ui.pointer_data().map(|p: &PointerData| p.tangential_pressure.get())),
    fast_ptr_az_angle => FAST_PTR_AZ_ANGLE (f64, INFO_F64, 0.0, |ui| ui.pointer_data().map(|p: &PointerData| p.azimuth_angle.get())),
    fast_ptr_alt_angle => FAST_PTR_ALT_ANGLE (f64, INFO_F64, 0.0, |ui| ui.pointer_data().map(|p: &PointerData| p.altitude_angle.get())),
    fast_ptr_is_primary => FAST_PTR_IS_PRIMARY (bool, INFO_BOOL, false, |ui| ui.pointer_data().map(|p: &PointerData| p.is_primary.get())),
);

/// Register all UIEvent-family Fast API `SyncCFunction` references into the
/// snapshot external-references table (invoked via
/// `crate::native::event::push_event_fast_api_refs`).
pub(crate) fn push_uievent_fast_api_refs(refs: &mut Vec<RawCb>) {
    for cf in [
        &FAST_UI_DETAIL,
        &FAST_UI_WHICH,
        &FAST_MOUSE_CLIENT_X,
        &FAST_MOUSE_CLIENT_Y,
        &FAST_MOUSE_SCREEN_X,
        &FAST_MOUSE_SCREEN_Y,
        &FAST_MOUSE_MOVEMENT_X,
        &FAST_MOUSE_MOVEMENT_Y,
        &FAST_MOUSE_BUTTON,
        &FAST_MOUSE_BUTTONS,
        &FAST_MOUSE_CTRL,
        &FAST_MOUSE_SHIFT,
        &FAST_MOUSE_ALT,
        &FAST_MOUSE_META,
        &FAST_KEY_KEY_CODE,
        &FAST_KEY_CHAR_CODE,
        &FAST_KEY_LOCATION,
        &FAST_KEY_REPEAT,
        &FAST_KEY_IS_COMPOSING,
        &FAST_KEY_CTRL,
        &FAST_KEY_SHIFT,
        &FAST_KEY_ALT,
        &FAST_KEY_META,
        &FAST_WHEEL_DELTA_X,
        &FAST_WHEEL_DELTA_Y,
        &FAST_WHEEL_DELTA_Z,
        &FAST_WHEEL_DELTA_MODE,
        &FAST_WHEEL_MOMENTUM,
        &FAST_PTR_ID,
        &FAST_PTR_TILT_X,
        &FAST_PTR_TILT_Y,
        &FAST_PTR_TWIST,
        &FAST_PTR_PERSIST_DEV_ID,
        &FAST_PTR_WIDTH,
        &FAST_PTR_HEIGHT,
        &FAST_PTR_PRESSURE,
        &FAST_PTR_TANG_PRESSURE,
        &FAST_PTR_AZ_ANGLE,
        &FAST_PTR_ALT_ANGLE,
        &FAST_PTR_IS_PRIMARY,
    ] {
        push_fast_cfunc_refs(refs, cf);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn uievent_family_fast_api_15k_turbofan_adversarial_subclass_and_gc_stress() {
        let mut vm = diting_runtime::Vm::new();
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let wk = v8::String::new(scope, "window").unwrap();
            let _ = global.set(scope, wk.into(), global.into());
            crate::native::install(scope, global);
            super::super::install_uievent_api(scope, global);
        });

        let res = vm
            .eval_string(
                r#"
                (() => {
                    'use strict';

                    // 1) Own property names contract: ONLY ["isTrusted"]
                    for (const ev of [
                        new Event('e'),
                        new CustomEvent('c', { detail: { ok: 1 } }),
                        new UIEvent('u', { detail: 3 }),
                        new MouseEvent('m', { clientX: 10, clientY: 20 }),
                        new WheelEvent('w', { deltaY: 120, deltaMode: 1 }),
                        new KeyboardEvent('k', { key: 'Enter', code: 'Enter', keyCode: 13 }),
                        new InputEvent('i', { data: 'a', inputType: 'insertText' }),
                        new FocusEvent('f'),
                        new CompositionEvent('cp', { data: 'hi' }),
                        new PointerEvent('p', { pointerId: 5, pressure: 0.5, isPrimary: true }),
                    ]) {
                        const own = Object.getOwnPropertyNames(ev);
                        if (own.length !== 1 || own[0] !== 'isTrusted') {
                            throw new Error('own props mismatch: ' + JSON.stringify(own));
                        }
                    }

                    // 2) Construct rich instances + ES6 subclasses
                    class MyUI extends UIEvent {}
                    class MyMouse extends MouseEvent {}
                    class MyWheel extends WheelEvent {}
                    class MyKey extends KeyboardEvent {}
                    class MyPtr extends PointerEvent {}

                    const ui = new MyUI('u', { detail: 7 });
                    const me = new MyMouse('click', {
                        bubbles: true, cancelable: true, detail: 2,
                        clientX: 10.9, clientY: 20.8, screenX: 100.5, screenY: 200.5,
                        movementX: -3, movementY: 4, button: 2, buttons: 5,
                        ctrlKey: true, shiftKey: false, altKey: true, metaKey: false,
                    });
                    const we = new MyWheel('wheel', {
                        clientX: 5, clientY: 6,
                        deltaX: 1.5, deltaY: -2.5, deltaZ: 0.25, deltaMode: 2, momentum: true,
                    });
                    const ke = new MyKey('keydown', {
                        key: 'a', code: 'KeyA', keyCode: 65, charCode: 97, location: 3,
                        repeat: true, isComposing: true,
                        ctrlKey: false, shiftKey: true, altKey: false, metaKey: true,
                    });
                    const pe = new MyPtr('pointermove', {
                        clientX: 12.25, clientY: 34.75,
                        pointerId: 9, width: 2.5, height: 3.5, pressure: 0.5,
                        tangentialPressure: 0.25, tiltX: 15, tiltY: -10, twist: 45,
                        persistentDeviceId: 11, isPrimary: true, pointerType: 'pen',
                    });

                    // Verify PointerEvent spherical <-> tilt math
                    const peAng = new PointerEvent('pointermove', {
                        altitudeAngle: Math.PI / 4,
                        azimuthAngle: 0,
                    });
                    if (peAng.tiltX !== 45 || peAng.tiltY !== 0) {
                        throw new Error('spherical->tilt mismatch: ' + peAng.tiltX + ',' + peAng.tiltY);
                    }
                    if (Math.abs(pe.altitudeAngle) <= 0 || !Number.isFinite(pe.azimuthAngle)) {
                        throw new Error('tilt->spherical mismatch');
                    }

                    // Verify MouseEvent truncates clientX/Y while PointerEvent keeps fractions
                    if (me.clientX !== 10 || me.clientY !== 20) throw new Error('MouseEvent trunc failed');
                    if (pe.clientX !== 12.25 || pe.clientY !== 34.75) throw new Error('PointerEvent frac failed');

                    // Verify KeyboardEvent/WheelEvent unsigned long high-bit location/deltaMode
                    const keHi = new KeyboardEvent('keydown', { location: 0x80000005 });
                    if (keHi.location !== 0x80000005) throw new Error('location u32=' + keHi.location);
                    const weHi = new WheelEvent('wheel', { deltaMode: 0x80000001 });
                    if (weHi.deltaMode !== 0x80000001) throw new Error('deltaMode u32=' + weHi.deltaMode);

                    // 3) 15,000-iteration TurboFan hot loop across ALL UIEvent-family Fast API getters
                    function hotUiLoop(n) {
                        let sum = 0;
                        for (let i = 0; i < n; i++) {
                            // UIEvent
                            sum += ui.detail + ui.which;
                            // MouseEvent (+ x/y + inherited detail/which)
                            sum += me.detail + me.which;
                            sum += me.clientX + me.clientY + me.x + me.y;
                            sum += me.screenX + me.screenY + me.movementX + me.movementY;
                            sum += me.button + me.buttons;
                            sum += (me.ctrlKey ? 1 : 0) + (me.shiftKey ? 10 : 0)
                                 + (me.altKey ? 1 : 0) + (me.metaKey ? 10 : 0);
                            // WheelEvent (+ inherited MouseEvent clientX/Y)
                            sum += we.deltaX + we.deltaY + we.deltaZ + we.deltaMode + (we.momentum ? 1 : 0);
                            sum += we.clientX + we.clientY;
                            // KeyboardEvent (+ inherited which === keyCode)
                            sum += ke.keyCode + ke.charCode + ke.location + ke.which;
                            sum += (ke.repeat ? 1 : 0) + (ke.isComposing ? 1 : 0);
                            sum += (ke.ctrlKey ? 10 : 0) + (ke.shiftKey ? 1 : 0)
                                 + (ke.altKey ? 10 : 0) + (ke.metaKey ? 1 : 0);
                            // PointerEvent (+ inherited MouseEvent)
                            sum += pe.pointerId + pe.tiltX + pe.tiltY + pe.twist + pe.persistentDeviceId;
                            sum += pe.width + pe.height + pe.pressure + pe.tangentialPressure;
                            sum += pe.isPrimary ? 1 : 0;
                            sum += pe.clientX + pe.clientY;
                            // Event.timeStamp Fast API
                            sum += (me.timeStamp >= 0 ? 1 : 0);
                        }
                        return sum;
                    }
                    const oneIter =
                        (7 + 0) +
                        (2 + 3 + 10 + 20 + 10 + 20 + 100 + 200 - 3 + 4 + 2 + 5 + 1 + 0 + 1 + 0) +
                        (1.5 - 2.5 + 0.25 + 2 + 1 + 5 + 6) +
                        (65 + 97 + 3 + 65 + 1 + 1 + 0 + 1 + 0 + 1) +
                        (9 + 15 - 10 + 45 + 11 + 2.5 + 3.5 + 0.5 + 0.25 + 1 + 12.25 + 34.75) +
                        1;
                    const got = hotUiLoop(15000);
                    if (Math.abs(got - oneIter * 15000) > 1e-6) {
                        throw new Error('hotUiLoop mismatch: got=' + got + ' expected=' + (oneIter * 15000));
                    }

                    // 4) Adversarial bad receivers + cross-class receivers + Proxy / revoked Proxy
                    //    15,000 iterations verifying zero Proxy traps and zero deopt crashes
                    const getDesc = (p, k) => Object.getOwnPropertyDescriptor(p, k).get;
                    const uiGetters = [
                        [getDesc(UIEvent.prototype, 'detail'), ui],
                        [getDesc(UIEvent.prototype, 'which'), me],
                        [getDesc(MouseEvent.prototype, 'clientX'), me],
                        [getDesc(MouseEvent.prototype, 'clientY'), me],
                        [getDesc(MouseEvent.prototype, 'screenX'), me],
                        [getDesc(MouseEvent.prototype, 'screenY'), me],
                        [getDesc(MouseEvent.prototype, 'movementX'), me],
                        [getDesc(MouseEvent.prototype, 'movementY'), me],
                        [getDesc(MouseEvent.prototype, 'button'), me],
                        [getDesc(MouseEvent.prototype, 'buttons'), me],
                        [getDesc(MouseEvent.prototype, 'ctrlKey'), me],
                        [getDesc(MouseEvent.prototype, 'shiftKey'), me],
                        [getDesc(MouseEvent.prototype, 'altKey'), me],
                        [getDesc(MouseEvent.prototype, 'metaKey'), me],
                        [getDesc(KeyboardEvent.prototype, 'keyCode'), ke],
                        [getDesc(KeyboardEvent.prototype, 'charCode'), ke],
                        [getDesc(KeyboardEvent.prototype, 'location'), ke],
                        [getDesc(KeyboardEvent.prototype, 'repeat'), ke],
                        [getDesc(KeyboardEvent.prototype, 'isComposing'), ke],
                        [getDesc(KeyboardEvent.prototype, 'ctrlKey'), ke],
                        [getDesc(KeyboardEvent.prototype, 'shiftKey'), ke],
                        [getDesc(KeyboardEvent.prototype, 'altKey'), ke],
                        [getDesc(KeyboardEvent.prototype, 'metaKey'), ke],
                        [getDesc(WheelEvent.prototype, 'deltaX'), we],
                        [getDesc(WheelEvent.prototype, 'deltaY'), we],
                        [getDesc(WheelEvent.prototype, 'deltaZ'), we],
                        [getDesc(WheelEvent.prototype, 'deltaMode'), we],
                        [getDesc(PointerEvent.prototype, 'pointerId'), pe],
                        [getDesc(PointerEvent.prototype, 'tiltX'), pe],
                        [getDesc(PointerEvent.prototype, 'tiltY'), pe],
                        [getDesc(PointerEvent.prototype, 'twist'), pe],
                        [getDesc(PointerEvent.prototype, 'width'), pe],
                        [getDesc(PointerEvent.prototype, 'height'), pe],
                        [getDesc(PointerEvent.prototype, 'pressure'), pe],
                        [getDesc(PointerEvent.prototype, 'tangentialPressure'), pe],
                        [getDesc(PointerEvent.prototype, 'isPrimary'), pe],
                    ];

                    // Warm up each getter on valid receiver first to tier up to TurboFan
                    for (const [fn, okRecv] of uiGetters) {
                        for (let i = 0; i < 600; i++) fn.call(okRecv);
                    }

                    let proxyTraps = 0;
                    const trapProxy = new Proxy(pe, {
                        get() { proxyTraps++; return 0; },
                        getPrototypeOf() { proxyTraps++; return PointerEvent.prototype; },
                    });
                    const rev = Proxy.revocable(me, {});
                    rev.revoke();
                    const plainEv = new Event('plain');
                    const bads = [
                        {},
                        Object.create(PointerEvent.prototype),
                        plainEv,
                        null,
                        undefined,
                        123,
                        'abc',
                        trapProxy,
                        rev.proxy,
                    ];

                    for (let i = 0; i < 15000; i++) {
                        const [fn] = uiGetters[i % uiGetters.length];
                        const bad = bads[i % bads.length];
                        let threw = false;
                        try {
                            fn.call(bad);
                        } catch (e) {
                            threw = e instanceof TypeError;
                        }
                        if (!threw) throw new Error('expected TypeError at i=' + i);
                    }
                    // Cross-class rejection: MouseEvent getter on KeyboardEvent, KeyboardEvent getter on MouseEvent,
                    // PointerEvent getter on MouseEvent, WheelEvent getter on PointerEvent
                    for (const [fn, wrong] of [
                        [getDesc(MouseEvent.prototype, 'clientX'), ke],
                        [getDesc(MouseEvent.prototype, 'ctrlKey'), ke],
                        [getDesc(KeyboardEvent.prototype, 'keyCode'), me],
                        [getDesc(KeyboardEvent.prototype, 'ctrlKey'), me],
                        [getDesc(WheelEvent.prototype, 'deltaY'), pe],
                        [getDesc(PointerEvent.prototype, 'pointerId'), me],
                        [getDesc(PointerEvent.prototype, 'pointerId'), we],
                    ]) {
                        let threw = false;
                        try { fn.call(wrong); } catch (e) { threw = e instanceof TypeError; }
                        if (!threw) throw new Error('expected cross-class TypeError');
                    }
                    if (proxyTraps !== 0) throw new Error('proxyTraps=' + proxyTraps);

                    // 5) initUIEvent / initMouseEvent / initKeyboardEvent / initCompositionEvent
                    const m2 = new MouseEvent('x');
                    m2.initMouseEvent('dblclick', true, true, window, 4, 11, 22, 33, 44, true, false, true, false, 1, null);
                    if (m2.type !== 'dblclick' || !m2.bubbles || !m2.cancelable || m2.view !== window
                        || m2.detail !== 4 || m2.screenX !== 11 || m2.screenY !== 22
                        || m2.clientX !== 33 || m2.clientY !== 44
                        || !m2.ctrlKey || m2.altKey || !m2.shiftKey || m2.metaKey || m2.button !== 1) {
                        throw new Error('initMouseEvent failed');
                    }
                    const k2 = new KeyboardEvent('x');
                    k2.initKeyboardEvent('keyup', true, false, window, 'A', 2, false, true, false, true);
                    if (k2.type !== 'keyup' || k2.location !== 2 || k2.ctrlKey || !k2.altKey || k2.shiftKey || !k2.metaKey) {
                        throw new Error('initKeyboardEvent failed');
                    }
                    const c2 = new CompositionEvent('x');
                    c2.initCompositionEvent('compositionupdate', true, true, window, '你好');
                    if (c2.type !== 'compositionupdate' || c2.data !== '你好' || c2.view !== window) {
                        throw new Error('initCompositionEvent failed');
                    }

                    // 6) GC cycle stress: allocate 4000 cyclic CustomEvent + MouseEvent + PointerEvent objects
                    for (let i = 0; i < 1000; i++) {
                        const ce = new CustomEvent('cyc', { detail: null });
                        ce.initCustomEvent('cyc', true, true, { back: ce, n: i });
                        const et = new EventTarget();
                        const mm = new MouseEvent('m', { relatedTarget: et });
                        et._back = mm;
                        const pp = new PointerEvent('p', { relatedTarget: et, pointerType: 'touch' });
                        et._back2 = pp;
                    }
                    return 'ok';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "ok");

        // Trigger multiple full GC sweeps — cyclic CppHeap Event + UiEvent objects must collect cleanly!
        for _ in 0..4 {
            vm.shrink_heap();
        }
        assert_eq!(
            vm.eval_string("new MouseEvent('ok', { clientX: 7 }).clientX")
                .unwrap(),
            "7"
        );

        // Verify direct Rust fast constructors (`create_native_event_direct`,
        // `create_click_mouse_event_direct`, `create_focus_event_direct`) produce
        // real Oilpan CppHeap API wrappers with identical WebIDL semantics.
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let ty_ev = v8::String::new(scope, "synthetic").unwrap();
            let ev = crate::native::event::create_native_event_direct(
                scope, global, ty_ev, true, false, true, true,
            )
            .expect("create_native_event_direct");
            assert!(ev.is_api_wrapper());
            let k_ev = v8::String::new(scope, "__directEv").unwrap();
            let _ = global.set(scope, k_ev.into(), ev.into());

            let click_ev = super::super::create_click_mouse_event_direct(scope, global)
                .expect("create_click_mouse_event_direct");
            assert!(click_ev.is_api_wrapper());
            let k_click = v8::String::new(scope, "__directClick").unwrap();
            let _ = global.set(scope, k_click.into(), click_ev.into());

            let null_v: v8::Local<v8::Value> = v8::null(scope).into();
            let focus_ev = super::super::create_focus_event_direct(
                scope, global, b"focus", false, true, null_v,
            )
            .expect("create_focus_event_direct");
            assert!(focus_ev.is_api_wrapper());
            let k_focus = v8::String::new(scope, "__directFocus").unwrap();
            let _ = global.set(scope, k_focus.into(), focus_ev.into());
        });
        assert_eq!(
            vm.eval_string(
                r#"
                (() => {
                    if (!(__directEv instanceof Event) || __directEv.type !== 'synthetic'
                        || !__directEv.bubbles || __directEv.cancelable || !__directEv.composed
                        || !__directEv.isTrusted) throw new Error('directEv mismatch');
                    if (!(__directClick instanceof MouseEvent) || __directClick.type !== 'click'
                        || !__directClick.bubbles || !__directClick.cancelable || __directClick.isTrusted
                        || __directClick.clientX !== 0 || __directClick.which !== 1) {
                        throw new Error('directClick mismatch');
                    }
                    if (!(__directFocus instanceof FocusEvent) || __directFocus.type !== 'focus'
                        || __directFocus.bubbles || !__directFocus.composed || __directFocus.relatedTarget !== null) {
                        throw new Error('directFocus mismatch');
                    }
                    for (const e of [__directEv, __directClick, __directFocus]) {
                        const own = Object.getOwnPropertyNames(e);
                        if (own.length !== 1 || own[0] !== 'isTrusted') {
                            throw new Error('direct own props: ' + JSON.stringify(own));
                        }
                    }
                    return 'ok';
                })()
                "#,
            )
            .unwrap(),
            "ok"
        );
    }
}
