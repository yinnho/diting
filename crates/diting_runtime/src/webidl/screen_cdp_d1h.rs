//! Phase D1h: Screen/VisualViewport and CDP emulation knobs.
//!
//! Replaces `screen_viewport.js` and `cdp_emulation.js`.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm, read_patch_slot};

pub(crate) fn screen_cdp_d1h_external_refs() -> [RawCb; 16] {
    [
        cb_illegal_ctor,
        cb_scr_getter,
        cb_scr_orient_type_get,
        cb_scr_orient_angle_get,
        cb_scr_onchange_get,
        cb_scr_onchange_set,
        cb_screen_apply,
        cb_screen_override,
        cb_vv_slot_get,
        cb_vv_page_get,
        cb_make_visual_viewport,
        cb_vp_metric_get,
        cb_vp_metric_set,
        cb_install_vp_accessors,
        cb_cdp_set_persona,
        cb_cdp_emulation_dispatch,
    ]
}

fn read_slot_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Object>> {
    read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn define_hidden_live_accessor<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    get_cb: RawCb,
    set_cb: RawCb,
    data: Local<'s, v8::Value>,
) {
    let k = v8_str(scope, name);
    if global.has_own_property(scope, k.into()).unwrap_or(false) {
        return;
    }
    let g = mk_fn(scope, get_cb, &format!("get {name}"), 0, data);
    let s = mk_fn(scope, set_cb, &format!("set {name}"), 1, data);
    let mut desc = v8::PropertyDescriptor::new_from_get_set(g.into(), s.into());
    desc.set_enumerable(false);
    desc.set_configurable(true);
    let _ = global.define_property(scope, k.into(), &desc);
    if let Some(hl) = get_prop(scope, global, "__diting_hide_list")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let idx = hl.length();
        hl.set_index(scope, idx, k.into());
    }
}

// ============================================================================
// 2. screen_viewport.js
// ============================================================================

const SCR_KEYS: &[&str] = &[
    "width",
    "height",
    "availWidth",
    "availHeight",
    "colorDepth",
    "pixelDepth",
    "availTop",
    "availLeft",
    "isExtended",
    "orientation",
];

const VV_KEYS: &[&str] = &["offsetLeft", "offsetTop", "scale", "width", "height"];
const VP_METRIC_KEYS: &[&str] = &["__vpW", "__vpH", "__vpOW", "__vpOH"];

unsafe extern "C" fn cb_illegal_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let nt_name = Local::<v8::Object>::try_from(args.new_target())
        .ok()
        .and_then(|o| get_prop(scope, o, "name"))
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "?".to_string());
    throw_type_error(
        scope,
        &format!("Failed to construct '{nt_name}': Illegal constructor"),
    );
}

unsafe extern "C" fn cb_scr_getter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = packed >> 4;
    let idx = (packed & 0xF) as usize;
    let Some(&key) = SCR_KEYS.get(idx) else {
        return;
    };
    if let Some(store) = read_slot_obj(scope, global, slot)
        .and_then(|st| get_prop(scope, st, "store"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(val) = get_prop(scope, store, key) {
            ReturnValue::from_function_callback_info(info).set(val);
        }
    }
}

unsafe extern "C" fn cb_scr_orient_type_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let val = read_slot_obj(scope, global, slot)
        .and_then(|st| get_prop(scope, st, "store"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|store| get_prop(scope, store, "orientType"))
        .unwrap_or_else(|| v8_str(scope, "landscape-primary").into());
    ReturnValue::from_function_callback_info(info).set(val);
}

unsafe extern "C" fn cb_scr_orient_angle_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let val = read_slot_obj(scope, global, slot)
        .and_then(|st| get_prop(scope, st, "store"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|store| get_prop(scope, store, "orientAngle"))
        .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
    ReturnValue::from_function_callback_info(info).set(val);
}

unsafe extern "C" fn cb_scr_onchange_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let v = get_prop(scope, args.this(), "_onchange")
        .filter(|v| v.is_function())
        .unwrap_or_else(|| v8::null(scope).into());
    ReturnValue::from_function_callback_info(info).set(v);
}

unsafe extern "C" fn cb_scr_onchange_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let val = args.get(0);
    let coerced: Local<v8::Value> = if val.is_function() {
        val
    } else {
        v8::null(scope).into()
    };
    let k = v8_str(scope, "_onchange");
    let _ =
        args.this()
            .define_own_property(scope, k.into(), coerced, v8::PropertyAttribute::DONT_ENUM);
    crate::native::event_target::sync_on_handler_listener(scope, args.this(), "change", coerced);
}

fn scr_set_panel(
    scope: &mut v8::PinScope<'_, '_>,
    store: Local<'_, v8::Object>,
    w: f64,
    h: f64,
    free: f64,
) {
    let wv = v8::Number::new(scope, w);
    let hv = v8::Number::new(scope, h);
    let fv = v8::Number::new(scope, free);
    let z = v8::Integer::new(scope, 0);
    set_prop(scope, store, "width", wv.into());
    set_prop(scope, store, "height", hv.into());
    set_prop(scope, store, "availWidth", wv.into());
    set_prop(scope, store, "availHeight", fv.into());
    set_prop(scope, store, "availTop", z.into());
    set_prop(scope, store, "availLeft", z.into());
}

unsafe extern "C" fn cb_screen_apply(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let Some(store) =
        get_prop(scope, st, "store").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let sw = args.get(0).number_value(scope).unwrap_or(1920.0);
    let sh = args.get(1).number_value(scope).unwrap_or(1080.0);
    scr_set_panel(scope, store, sw, sh, sh - 40.0);
    let orient_s = if sw >= sh {
        "landscape-primary"
    } else {
        "portrait-primary"
    };
    let ov = v8_str(scope, orient_s);
    set_prop(scope, store, "orientType", ov.into());
    let z = v8::Integer::new(scope, 0);
    set_prop(scope, store, "orientAngle", z.into());
    set_prop(scope, st, "ownOrient", ov.into());
    let own = v8::Array::new(scope, 2);
    let sw_v = v8::Number::new(scope, sw);
    let sh_v = v8::Number::new(scope, sh);
    own.set_index(scope, 0, sw_v.into());
    own.set_index(scope, 1, sh_v.into());
    set_prop(scope, st, "own", own.into());
}

unsafe extern "C" fn cb_screen_override(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(st) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let Some(store) =
        get_prop(scope, st, "store").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if !args.get(0).is_undefined() {
        let w = args.get(0).number_value(scope).unwrap_or(0.0);
        let h = args.get(1).number_value(scope).unwrap_or(0.0);
        scr_set_panel(scope, store, w, h, h);
    } else if let Some(own) =
        get_prop(scope, st, "own").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let ow = own
            .get_index(scope, 0)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(1920.0);
        let oh = own
            .get_index(scope, 1)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(1080.0);
        scr_set_panel(scope, store, ow, oh, oh - 40.0);
    }
    let t_arg = args.get(2);
    let has_t = !t_arg.is_null_or_undefined() && t_arg.boolean_value(scope);
    let t_val = if has_t {
        t_arg
    } else {
        get_prop(scope, st, "ownOrient")
            .unwrap_or_else(|| v8_str(scope, "landscape-primary").into())
    };
    set_prop(scope, store, "orientType", t_val);
    let ang = if has_t {
        let a = args.get(3);
        if !a.is_null_or_undefined() && a.boolean_value(scope) {
            a
        } else {
            v8::Integer::new(scope, 0).into()
        }
    } else {
        v8::Integer::new(scope, 0).into()
    };
    set_prop(scope, store, "orientAngle", ang);
}

unsafe extern "C" fn cb_vv_slot_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let wm_slot = packed >> 4;
    let idx = (packed & 0xF) as usize;
    let Some(&key) = VV_KEYS.get(idx) else {
        return;
    };
    let default_num = if key == "scale" { 1.0 } else { 0.0 };
    let val = read_slot_obj(scope, global, wm_slot)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|st| get_prop(scope, st, key))
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .unwrap_or_else(|| v8::Number::new(scope, default_num).into());
    ReturnValue::from_function_callback_info(info).set(val);
}

unsafe extern "C" fn cb_vv_page_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let is_top = args.data().int32_value(scope).unwrap_or(0) != 0;
    let prop = if is_top { "scrollY" } else { "scrollX" };
    let val = get_prop(scope, global, prop)
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
    ReturnValue::from_function_callback_info(info).set(val);
}

fn make_vv_instance<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    wm_slot: i32,
    w: Local<'s, v8::Value>,
    h: Local<'s, v8::Value>,
) -> Local<'s, v8::Object> {
    let vv_proto = get_prop(scope, global, "VisualViewport")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"));
    let vv = v8::Object::new(scope);
    if let Some(p) = vv_proto {
        let _ = vv.set_prototype(scope, p);
    }
    if let Some(wm) = read_slot_obj(scope, global, wm_slot) {
        let st = v8::Object::new(scope);
        let z = v8::Integer::new(scope, 0);
        let one = v8::Integer::new(scope, 1);
        set_prop(scope, st, "width", w);
        set_prop(scope, st, "height", h);
        set_prop(scope, st, "offsetLeft", z.into());
        set_prop(scope, st, "offsetTop", z.into());
        set_prop(scope, st, "scale", one.into());
        wm_set(scope, wm, vv.into(), st.into());
    }
    vv
}

unsafe extern "C" fn cb_make_visual_viewport(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let wm_slot = args.data().int32_value(scope).unwrap_or(-1);
    let vv = make_vv_instance(scope, global, wm_slot, args.get(0), args.get(1));
    ReturnValue::from_function_callback_info(info).set(vv.into());
}

unsafe extern "C" fn cb_vp_metric_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = packed >> 4;
    let idx = (packed & 0xF) as usize;
    let Some(&key) = VP_METRIC_KEYS.get(idx) else {
        return;
    };
    if let Some(val) = read_slot_obj(scope, global, slot).and_then(|st| get_prop(scope, st, key)) {
        ReturnValue::from_function_callback_info(info).set(val);
    }
}

unsafe extern "C" fn cb_vp_metric_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = packed >> 4;
    let idx = (packed & 0xF) as usize;
    let Some(&key) = VP_METRIC_KEYS.get(idx) else {
        return;
    };
    if let Some(st) = read_slot_obj(scope, global, slot) {
        set_prop(scope, st, key, args.get(0));
    }
}

unsafe extern "C" fn cb_install_vp_accessors(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    for (idx, prop) in ["innerWidth", "innerHeight", "outerWidth", "outerHeight"]
        .iter()
        .enumerate()
    {
        v8::tc_scope!(let tc, scope);
        let packed = v8::Integer::new(tc, (slot << 4) | (idx as i32));
        let g = mk_fn(tc, cb_vp_metric_get, prop, 0, packed.into());
        let k = v8_str(tc, prop);
        let mut d = v8::PropertyDescriptor::new_from_get_set(g.into(), v8::undefined(tc).into());
        d.set_enumerable(true);
        d.set_configurable(true);
        let _ = global.define_property(tc, k.into(), &d);
        if tc.has_caught() {
            tc.reset();
        }
    }
}

pub fn install_screen_viewport(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    // Screen store
    let orient = v8::Object::new(scope);
    let lp = v8_str(scope, "landscape-primary");
    let z = v8::Integer::new(scope, 0);

    let store = v8::Object::new(scope);
    let n1920 = v8::Integer::new(scope, 1920);
    let n1080 = v8::Integer::new(scope, 1080);
    let n1040 = v8::Integer::new(scope, 1040);
    let n24 = v8::Integer::new(scope, 24);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, store, "width", n1920.into());
    set_prop(scope, store, "height", n1080.into());
    set_prop(scope, store, "availWidth", n1920.into());
    set_prop(scope, store, "availHeight", n1040.into());
    set_prop(scope, store, "colorDepth", n24.into());
    set_prop(scope, store, "pixelDepth", n24.into());
    set_prop(scope, store, "availTop", z.into());
    set_prop(scope, store, "availLeft", z.into());
    set_prop(scope, store, "isExtended", fl.into());
    set_prop(scope, store, "orientation", orient.into());
    set_prop(scope, store, "orientType", lp.into());
    set_prop(scope, store, "orientAngle", z.into());

    let scr_state = v8::Object::new(scope);
    let null_v = v8::null(scope);
    set_prop(scope, scr_state, "store", store.into());
    set_prop(scope, scr_state, "own", null_v.into());
    set_prop(scope, scr_state, "ownOrient", lp.into());
    let scr_slot = alloc_patch_slot(scope, global, scr_state.into());
    let scr_slot_v: Local<v8::Value> = v8::Integer::new(scope, scr_slot).into();

    let so_ctor = mk_ctor(scope, cb_illegal_ctor, "ScreenOrientation", 0, undef);
    if let Some(sop) = get_prop(scope, so_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        def_acc_data(
            scope,
            sop,
            "type",
            cb_scr_orient_type_get,
            None,
            Some(scr_slot_v),
        );
        def_acc_data(
            scope,
            sop,
            "angle",
            cb_scr_orient_angle_get,
            None,
            Some(scr_slot_v),
        );
        def_acc_data(
            scope,
            sop,
            "onchange",
            cb_scr_onchange_get,
            Some(cb_scr_onchange_set),
            None,
        );
        let _ = orient.set_prototype(scope, sop.into());
    }
    set_prop(scope, global, "ScreenOrientation", so_ctor.into());

    let scr_ctor = mk_ctor(scope, cb_illegal_ctor, "Screen", 0, undef);
    let scr_proto = get_prop(scope, scr_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(sp) = scr_proto {
        for (idx, k) in SCR_KEYS.iter().enumerate() {
            let packed: Local<v8::Value> =
                v8::Integer::new(scope, (scr_slot << 4) | (idx as i32)).into();
            def_acc_data(scope, sp, k, cb_scr_getter, None, Some(packed));
        }
        let tag_sym = v8::Symbol::get_to_string_tag(scope);
        let tag_v = v8_str(scope, "Screen");
        let _ = call_global(
            scope,
            global,
            "__def",
            &[sp.into(), tag_sym.into(), tag_v.into()],
        );
        // onchange + Chrome prototype order
        let oc_k = v8_str(scope, "onchange");
        if !sp.has_own_property(scope, oc_k.into()).unwrap_or(false) {
            def_acc_data(
                scope,
                sp,
                "onchange",
                cb_scr_onchange_get,
                Some(cb_scr_onchange_set),
                None,
            );
        }
        let order = v8::Array::new(scope, 12);
        for (i, name) in [
            "availWidth",
            "availHeight",
            "width",
            "height",
            "colorDepth",
            "pixelDepth",
            "availLeft",
            "availTop",
            "orientation",
            "constructor",
            "onchange",
            "isExtended",
        ]
        .iter()
        .enumerate()
        {
            let s = v8_str(scope, name);
            order.set_index(scope, i as u32, s.into());
        }
        let _ = call_global(
            scope,
            global,
            "__ditingReorderProto",
            &[sp.into(), order.into()],
        );
    }
    set_prop(scope, global, "Screen", scr_ctor.into());

    let screen_obj = v8::Object::new(scope);
    if let Some(sp) = scr_proto {
        let _ = screen_obj.set_prototype(scope, sp.into());
    }
    set_prop(scope, global, "screen", screen_obj.into());

    let f_apply = mk_fn(
        scope,
        cb_screen_apply,
        "__diting_screenApply",
        2,
        scr_slot_v,
    );
    let f_override = mk_fn(
        scope,
        cb_screen_override,
        "__diting_screenOverride",
        4,
        scr_slot_v,
    );
    set_prop(scope, global, "__diting_screenApply", f_apply.into());
    set_prop(scope, global, "__diting_screenOverride", f_override.into());

    // VisualViewport (WeakMap-backed — ZERO own properties on visualViewport!)
    let Some(vv_wm) = new_wm(scope, global) else {
        return;
    };
    let vv_wm_slot = alloc_patch_slot(scope, global, vv_wm.into());
    let vv_wm_v: Local<v8::Value> = v8::Integer::new(scope, vv_wm_slot).into();

    let vv_ctor = mk_ctor(scope, cb_illegal_ctor, "VisualViewport", 0, undef);
    if let Some(vp) = get_prop(scope, vv_ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        for (idx, key) in VV_KEYS.iter().enumerate() {
            let packed: Local<v8::Value> =
                v8::Integer::new(scope, (vv_wm_slot << 4) | (idx as i32)).into();
            def_acc_data(scope, vp, key, cb_vv_slot_get, None, Some(packed));
        }
        let d0: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        let d1: Local<v8::Value> = v8::Integer::new(scope, 1).into();
        def_acc_data(scope, vp, "pageLeft", cb_vv_page_get, None, Some(d0));
        def_acc_data(scope, vp, "pageTop", cb_vv_page_get, None, Some(d1));
    }
    set_prop(scope, global, "VisualViewport", vv_ctor.into());

    let f_mk_vv = mk_fn(
        scope,
        cb_make_visual_viewport,
        "__diting_makeVisualViewport",
        2,
        vv_wm_v,
    );
    set_prop(scope, global, "__diting_makeVisualViewport", f_mk_vv.into());

    let n1000 = v8::Integer::new(scope, 1000);
    let vv_inst = make_vv_instance(scope, global, vv_wm_slot, n1920.into(), n1000.into());
    set_prop(scope, global, "visualViewport", vv_inst.into());

    let one = v8::Integer::new(scope, 1);
    set_prop(scope, global, "devicePixelRatio", one.into());

    // Viewport metrics backing store + hidden live accessors + installViewportAccessors
    let vp_state = v8::Object::new(scope);
    set_prop(scope, vp_state, "__vpW", n1920.into());
    set_prop(scope, vp_state, "__vpH", n1000.into());
    set_prop(scope, vp_state, "__vpOW", n1920.into());
    set_prop(scope, vp_state, "__vpOH", n1080.into());
    let vp_slot = alloc_patch_slot(scope, global, vp_state.into());
    let vp_slot_v: Local<v8::Value> = v8::Integer::new(scope, vp_slot).into();

    for (idx, name) in VP_METRIC_KEYS.iter().enumerate() {
        let packed: Local<v8::Value> =
            v8::Integer::new(scope, (vp_slot << 4) | (idx as i32)).into();
        define_hidden_live_accessor(
            scope,
            global,
            name,
            cb_vp_metric_get,
            cb_vp_metric_set,
            packed,
        );
    }

    let f_inst_vp = mk_fn(
        scope,
        cb_install_vp_accessors,
        "__diting_installViewportAccessors",
        0,
        vp_slot_v,
    );
    set_prop(
        scope,
        global,
        "__diting_installViewportAccessors",
        f_inst_vp.into(),
    );

    set_prop(scope, global, "scrollX", z.into());
    set_prop(scope, global, "scrollY", z.into());
    set_prop(scope, global, "pageXOffset", z.into());
    set_prop(scope, global, "pageYOffset", z.into());
}

// ============================================================================
// 3. cdp_emulation.js
// ============================================================================

fn cdp_touch_max(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    if let Some(v) = get_prop(scope, global, "__diting_touch_points") {
        if v.is_number() {
            let n = v.number_value(scope).unwrap_or(0.0);
            if n > 0.0 {
                return n;
            }
        }
    }
    0.0
}

fn cdp_dispatch_resize_and_mq_flush(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    {
        v8::tc_scope!(let tc, scope);
        if let Some(ev_ctor) =
            get_prop(tc, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let rk = v8_str(tc, "resize");
            if let Some(ev) = ev_ctor.new_instance(tc, &[rk.into()]) {
                let _ = call_method(tc, global, "dispatchEvent", &[ev.into()]);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }
    {
        v8::tc_scope!(let tc, scope);
        let _ = call_global(tc, global, "__diting_mqFlush", &[]);
        if tc.has_caught() {
            tc.reset();
        }
    }
}

fn cdp_set_persona_impl(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let k_scr = v8_str(scope, "screen");
    let scr = call_global(scope, global, "_fp", &[k_scr.into()])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let sw = scr
        .and_then(|a| a.get_index(scope, 0))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(1920.0);
    let sh = scr
        .and_then(|a| a.get_index(scope, 1))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(1080.0);
    let sw_v = v8::Number::new(scope, sw);
    let sh_v = v8::Number::new(scope, sh);
    let sh80_v = v8::Number::new(scope, sh - 80.0);
    let _ = call_global(
        scope,
        global,
        "__diting_screenApply",
        &[sw_v.into(), sh_v.into()],
    );
    if let Some(vv) = call_global(
        scope,
        global,
        "__diting_makeVisualViewport",
        &[sw_v.into(), sh80_v.into()],
    ) {
        set_prop(scope, global, "visualViewport", vv);
    }
    let k_dpr = v8_str(scope, "dpr");
    let dpr_v = call_global(scope, global, "_fp", &[k_dpr.into()])
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .unwrap_or_else(|| v8::Integer::new(scope, if sw >= 2560.0 { 2 } else { 1 }).into());
    set_prop(scope, global, "devicePixelRatio", dpr_v);
    set_prop(scope, global, "__vpW", sw_v.into());
    set_prop(scope, global, "__vpH", sh80_v.into());
    set_prop(scope, global, "__vpOW", sw_v.into());
    set_prop(scope, global, "__vpOH", sh_v.into());
    {
        v8::tc_scope!(let tc, scope);
        let cmd = v8_str(tc, "set_viewport");
        let s1_str = sw_v.to_rust_string_lossy(tc);
        let s2_str = sh80_v.to_rust_string_lossy(tc);
        let s1 = v8_str(tc, &s1_str);
        let s2 = v8_str(tc, &s2_str);
        let _ = call_global(tc, global, "_domRaw", &[cmd.into(), s1.into(), s2.into()]);
        if tc.has_caught() {
            tc.reset();
        }
    }
    let plat = call_global(scope, global, "_fpPlatform", &[])
        .unwrap_or_else(|| v8::undefined(scope).into());
    let cur_hw = get_prop(scope, global, "__diting_hw");
    let cur_plat = get_prop(scope, global, "__diting_hw_plat");
    let need_draw = cur_hw.map(|v| v.is_undefined()).unwrap_or(true)
        || cur_plat.map(|p| !p.strict_equals(plat)).unwrap_or(true);
    if need_draw {
        let khw = v8_str(scope, "hw");
        let kmem = v8_str(scope, "mem");
        if let Some(hw) = call_global(scope, global, "_fp", &[khw.into()]) {
            set_prop(scope, global, "__diting_hw", hw);
        }
        if let Some(mem) = call_global(scope, global, "_fp", &[kmem.into()]) {
            set_prop(scope, global, "__diting_mem", mem);
        }
        set_prop(scope, global, "__diting_hw_plat", plat);
    }
    let hw_k = v8_str(scope, "hardwareConcurrency");
    let hw_v =
        get_prop(scope, global, "__diting_hw").unwrap_or_else(|| v8::undefined(scope).into());
    let _ = call_global(scope, global, "__diting_navSet", &[hw_k.into(), hw_v]);
    let mem_k = v8_str(scope, "deviceMemory");
    let mem_v =
        get_prop(scope, global, "__diting_mem").unwrap_or_else(|| v8::undefined(scope).into());
    let _ = call_global(scope, global, "__diting_navSet", &[mem_k.into(), mem_v]);
}

unsafe extern "C" fn cb_cdp_set_persona(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    cdp_set_persona_impl(scope, global);
}

// Dispatch tag in args.data(): 0=setViewport, 1=clearViewport, 2=setTouch, 3=setMediaFeatures, 4=setFpSeed
unsafe extern "C" fn cb_cdp_emulation_dispatch(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let kind = args.data().int32_value(scope).unwrap_or(-1);
    match kind {
        0 => {
            // __diting_setViewport(w, h, mobile, dpr)
            let w = args.get(0);
            let h = args.get(1);
            let mobile = args.get(2).boolean_value(scope);
            let dpr = args.get(3);
            set_prop(scope, global, "__vpW", w);
            set_prop(scope, global, "__vpH", h);
            set_prop(scope, global, "__vpOW", w);
            set_prop(scope, global, "__vpOH", h);
            if dpr.is_number() {
                let dv = dpr.number_value(scope).unwrap_or(0.0);
                if dv > 0.0 {
                    set_prop(scope, global, "devicePixelRatio", dpr);
                } else if dv == 0.0 {
                    let k_dpr = v8_str(scope, "dpr");
                    let sw = get_prop(scope, global, "screen")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|s| get_prop(scope, s, "width"))
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(1920.0);
                    let fallback = call_global(scope, global, "_fp", &[k_dpr.into()])
                        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                        .unwrap_or_else(|| {
                            v8::Integer::new(scope, if sw >= 2560.0 { 2 } else { 1 }).into()
                        });
                    set_prop(scope, global, "devicePixelRatio", fallback);
                }
            }
            if let Some(vv) = call_global(scope, global, "__diting_makeVisualViewport", &[w, h]) {
                set_prop(scope, global, "visualViewport", vv);
            }
            let mq_mob = if mobile {
                get_prop(scope, global, "_MQ_MOBILE_TABLE")
                    .unwrap_or_else(|| v8::null(scope).into())
            } else {
                v8::null(scope).into()
            };
            set_prop(scope, global, "__diting_mq_mobile", mq_mob);
            let _ = call_global(scope, global, "__diting_mqRecompute", &[]);
            let tm = cdp_touch_max(scope, global);
            let mtp = if tm > 0.0 {
                tm
            } else if mobile {
                5.0
            } else {
                0.0
            };
            let mtp_k = v8_str(scope, "maxTouchPoints");
            let mtp_v = v8::Number::new(scope, mtp);
            let _ = call_global(
                scope,
                global,
                "__diting_navSet",
                &[mtp_k.into(), mtp_v.into()],
            );
            {
                v8::tc_scope!(let tc, scope);
                let cmd = v8_str(tc, "set_viewport");
                let s1_str = w.to_rust_string_lossy(tc);
                let s2_str = h.to_rust_string_lossy(tc);
                let s1 = v8_str(tc, &s1_str);
                let s2 = v8_str(tc, &s2_str);
                let _ = call_global(tc, global, "_domRaw", &[cmd.into(), s1.into(), s2.into()]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
            cdp_dispatch_resize_and_mq_flush(scope, global);
        }
        1 => {
            // __diting_clearViewport()
            let null_v = v8::null(scope);
            set_prop(scope, global, "__diting_mq_mobile", null_v.into());
            let _ = call_global(scope, global, "__diting_mqRecompute", &[]);
            cdp_set_persona_impl(scope, global);
            let mtp_k = v8_str(scope, "maxTouchPoints");
            let tm = cdp_touch_max(scope, global);
            let mtp_v = v8::Number::new(scope, tm);
            let _ = call_global(
                scope,
                global,
                "__diting_navSet",
                &[mtp_k.into(), mtp_v.into()],
            );
            cdp_dispatch_resize_and_mq_flush(scope, global);
        }
        2 => {
            // __diting_setTouch(enabled, maxPoints)
            let enabled = args.get(0).boolean_value(scope);
            let max_pts = args.get(1).number_value(scope).unwrap_or(0.0);
            let mq_t = if enabled {
                get_prop(scope, global, "_MQ_TOUCH_TABLE").unwrap_or_else(|| v8::null(scope).into())
            } else {
                v8::null(scope).into()
            };
            set_prop(scope, global, "__diting_mq_touch", mq_t);
            let tp_val: Local<v8::Value> = if enabled {
                v8::Number::new(scope, if max_pts > 0.0 { max_pts } else { 1.0 }).into()
            } else {
                v8::null(scope).into()
            };
            set_prop(scope, global, "__diting_touch_points", tp_val);
            let _ = call_global(scope, global, "__diting_mqRecompute", &[]);
            let mtp_v: Local<v8::Value> = if enabled {
                tp_val
            } else {
                let is_mob = get_prop(scope, global, "__diting_mq_mobile")
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false);
                v8::Integer::new(scope, if is_mob { 5 } else { 0 }).into()
            };
            let mtp_k = v8_str(scope, "maxTouchPoints");
            let _ = call_global(scope, global, "__diting_navSet", &[mtp_k.into(), mtp_v]);
            v8::tc_scope!(let tc, scope);
            let _ = call_global(tc, global, "__diting_mqFlush", &[]);
            if tc.has_caught() {
                tc.reset();
            }
        }
        3 => {
            // __diting_setMediaFeatures(featuresJson, mediaType)
            let fj = args.get(0);
            let mt = args.get(1);
            let pairs_arr: Option<Local<v8::Array>> = {
                v8::tc_scope!(let tc, scope);
                let parsed = fj
                    .to_string(tc)
                    .and_then(|s| v8::json::parse(tc, s))
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok());
                if tc.has_caught() {
                    tc.reset();
                    None
                } else {
                    parsed
                }
            };
            let emu = v8::Object::new(scope);
            let mut count = 0usize;
            if let Some(pairs) = pairs_arr {
                for i in 0..pairs.length() {
                    let Some(pair) = pairs
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    else {
                        continue;
                    };
                    if pair.length() < 2 {
                        continue;
                    }
                    let name = pair
                        .get_index(scope, 0)
                        .map(|v| v.to_rust_string_lossy(scope).to_lowercase())
                        .unwrap_or_default();
                    let val = pair
                        .get_index(scope, 1)
                        .map(|v| v.to_rust_string_lossy(scope).to_lowercase())
                        .unwrap_or_default();
                    if name.is_empty() {
                        continue;
                    }
                    let inner = v8::Object::new(scope);
                    let tr = v8::Boolean::new(scope, true);
                    set_prop(scope, inner, &val, tr.into());
                    set_prop(scope, emu, &name, inner.into());
                    count += 1;
                }
            }
            let emu_v: Local<v8::Value> = if count > 0 {
                emu.into()
            } else {
                v8::null(scope).into()
            };
            set_prop(scope, global, "__diting_mq_emulated", emu_v);
            let mt_str = if mt.is_string() && mt.to_rust_string_lossy(scope) == "print" {
                "print"
            } else {
                "screen"
            };
            let mt_v = v8_str(scope, mt_str);
            set_prop(scope, global, "__diting_mq_media_type", mt_v.into());
            {
                v8::tc_scope!(let tc, scope);
                let cmd = v8_str(tc, "set_media_env");
                let _ = call_global(tc, global, "_domRaw", &[cmd.into(), fj, mt_v.into()]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
            let _ = call_global(scope, global, "__diting_mqRecompute", &[]);
            v8::tc_scope!(let tc, scope);
            let _ = call_global(tc, global, "__diting_mqFlush", &[]);
            if tc.has_caught() {
                tc.reset();
            }
        }
        4 => {
            // __diting_setFpSeed(s)
            let s = args.get(0).int32_value(scope).unwrap_or(0);
            let sv = v8::Integer::new(scope, s);
            let null_v = v8::null(scope);
            let undef = v8::undefined(scope);
            set_prop(scope, global, "_fpSeed", sv.into());
            set_prop(scope, global, "_fpCache", null_v.into());
            set_prop(scope, global, "__diting_hw", undef.into());
            set_prop(scope, global, "__diting_mem", undef.into());
            set_prop(scope, global, "__diting_hw_plat", undef.into());
            cdp_set_persona_impl(scope, global);
        }
        _ => {}
    }
}

pub fn install_cdp_emulation(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let f_persona = mk_fn(scope, cb_cdp_set_persona, "__diting_setPersona", 0, undef);
    set_prop(scope, global, "__diting_setPersona", f_persona.into());

    for (tag, name, len) in [
        (0, "__diting_setViewport", 4),
        (1, "__diting_clearViewport", 0),
        (2, "__diting_setTouch", 2),
        (3, "__diting_setMediaFeatures", 2),
        (4, "__diting_setFpSeed", 1),
    ] {
        let d: Local<v8::Value> = v8::Integer::new(scope, tag).into();
        let f = mk_fn(scope, cb_cdp_emulation_dispatch, name, len, d);
        set_prop(scope, global, name, f.into());
    }
}
