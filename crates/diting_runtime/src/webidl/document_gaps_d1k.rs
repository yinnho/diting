//! Phase D1k: Document 24 missing Chrome 157 members, PermissionsPolicy/FeaturePolicy, and body setter.
//!
//! Replaces: `document_gaps.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::dom_wrap_sel_d1h::{def_acc_data, mk_fn};
use super::finalize_window::{make_native_fn, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, read_patch_slot};

pub(crate) fn document_gaps_d1k_external_refs() -> [RawCb; 12] {
    [
        cb_dg_prop_get,
        cb_dg_prop_set,
        cb_dg_on_get,
        cb_dg_on_set,
        cb_dg_fp_method,
        cb_dg_svt,
        cb_dg_avt_clear,
        cb_dg_caret_range,
        cb_dg_webkit_exit_fs,
        cb_dg_browsing_topics,
        cb_dg_aria_notify,
        cb_dg_body_acc,
    ]
}

const ON_NAMES: [&str; 7] = [
    "onreadystatechange",
    "onpointerlockchange",
    "onpointerlockerror",
    "onfreeze",
    "onprerenderingchange",
    "onresume",
    "onvisibilitychange",
];

const FP_ALLOWED: &[&str] = &[
    "geolocation",
    "ch-ua-full-version-list",
    "cross-origin-isolated",
    "screen-wake-lock",
    "on-device-speech-recognition",
    "translator",
    "publickey-credentials-get",
    "ch-ua-arch",
    "bluetooth",
    "compute-pressure",
    "ch-prefers-reduced-transparency",
    "deferred-fetch",
    "usb",
    "ch-save-data",
    "publickey-credentials-create",
    "deferred-fetch-minimal",
    "ch-downlink",
    "ch-ua-form-factors",
    "otp-credentials",
    "payment",
    "ch-ua",
    "ch-ua-model",
    "ch-ect",
    "autoplay",
    "camera",
    "language-detector",
    "private-state-token-issuance",
    "digital-credentials-get",
    "accelerometer",
    "ch-ua-platform-version",
    "idle-detection",
    "language-model",
    "speaker-selection",
    "interest-cohort",
    "ch-viewport-height",
    "captured-surface-control",
    "local-fonts",
    "ch-ua-platform",
    "midi",
    "ch-ua-full-version",
    "xr-spatial-tracking",
    "clipboard-read",
    "gamepad",
    "display-capture",
    "keyboard-map",
    "aria-notify",
    "local-network",
    "ch-ua-high-entropy-values",
    "ch-width",
    "ch-prefers-reduced-motion",
    "browsing-topics",
    "encrypted-media",
    "local-network-access",
    "gyroscope",
    "serial",
    "ch-rtt",
    "ch-ua-mobile",
    "window-management",
    "unload",
    "ch-dpr",
    "ch-prefers-color-scheme",
    "ch-ua-wow64",
    "fullscreen",
    "identity-credentials-get",
    "private-state-token-redemption",
    "hid",
    "summarizer",
    "ch-ua-bitness",
    "digital-credentials-create",
    "storage-access",
    "sync-xhr",
    "ch-device-memory",
    "ch-viewport-width",
    "picture-in-picture",
    "loopback-network",
    "magnetometer",
    "clipboard-write",
    "media-playback-while-not-visible",
    "microphone",
];

// State slot Array(10):
// 0: _xmlVersion (null | "1.0")
// 1: _xmlStandalone (bool)
// 2: gVis (Function | null)
// 3: gHid (Function | null)
// 4: gFsEn (Function | null)
// 5: gFsEl (Function | null)
// 6: _fp (FeaturePolicy instance | null)
// 7: _avt (ViewTransition | null)
// 8: _svtOrig (Function | null)
// 9: _bodyGetOrig (Function | null)

fn dg_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Array>> {
    read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

unsafe extern "C" fn cb_dg_prop_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 4, packed & 15);
    let global = scope.get_current_context().global(scope);
    let Some(st) = dg_state(scope, global, slot) else {
        return;
    };
    let this = args.this();
    match kind {
        0 => rv.set(v8::null(scope).into()),
        1 => rv.set(
            st.get_index(scope, 0)
                .unwrap_or_else(|| v8::null(scope).into()),
        ),
        2 => rv.set(
            st.get_index(scope, 1)
                .unwrap_or_else(|| v8::Boolean::new(scope, false).into()),
        ),
        3 => {
            if let Some(f) = st
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(v) = f.call(scope, this.into(), &[]) {
                    rv.set(v);
                    return;
                }
            }
            rv.set(v8_str(scope, "visible").into());
        }
        4 => {
            if let Some(f) = st
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(v) = f.call(scope, this.into(), &[]) {
                    rv.set(v);
                    return;
                }
            }
            rv.set(v8::Boolean::new(scope, false).into());
        }
        5 => rv.set(v8::Boolean::new(scope, false).into()),
        6 => rv.set(v8::null(scope).into()),
        7 => {
            if let Some(f) = st
                .get_index(scope, 4)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(v) = f.call(scope, this.into(), &[]) {
                    rv.set(v);
                    return;
                }
            }
            rv.set(v8::Boolean::new(scope, false).into());
        }
        8 => {
            if let Some(f) = st
                .get_index(scope, 5)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(v) = f.call(scope, this.into(), &[]) {
                    rv.set(v);
                    return;
                }
            }
            rv.set(v8::null(scope).into());
        }
        9 => {
            let cur = st
                .get_index(scope, 6)
                .unwrap_or_else(|| v8::null(scope).into());
            if !cur.is_null() {
                rv.set(cur);
                return;
            }
            if let Some(fp_proto) = get_prop(scope, global, "FeaturePolicy")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .filter(|c| c.is_function())
                .and_then(|c| get_prop(scope, c, "prototype"))
            {
                let inst = v8::Object::new(scope);
                inst.set_prototype(scope, fp_proto);
                st.set_index(scope, 6, inst.into());
                rv.set(inst.into());
                return;
            }
            rv.set(v8::null(scope).into());
        }
        10 => rv.set(
            st.get_index(scope, 7)
                .unwrap_or_else(|| v8::null(scope).into()),
        ),
        _ => {}
    }
}

unsafe extern "C" fn cb_dg_prop_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 4, packed & 15);
    let global = scope.get_current_context().global(scope);
    let Some(st) = dg_state(scope, global, slot) else {
        return;
    };
    let val = args.get(0);
    if kind == 1 {
        let s = if val.is_null() {
            String::new()
        } else {
            val.to_rust_string_lossy(scope)
        };
        if s != "1.0" {
            let msg = format!(
                "Failed to set the 'xmlVersion' property on 'Document': This document does not support the XML version '{s}'."
            );
            throw_dom_exception(scope, &msg, "NotSupportedError");
            return;
        }
        let v10 = v8_str(scope, "1.0");
        st.set_index(scope, 0, v10.into());
    } else if kind == 2 {
        let b = val.boolean_value(scope);
        let bv = v8::Boolean::new(scope, b);
        st.set_index(scope, 1, bv.into());
    }
}

unsafe extern "C" fn cb_dg_on_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let Some(&name) = ON_NAMES.get(idx) else {
        rv.set(v8::null(scope).into());
        return;
    };
    if let Some(store) = get_prop(scope, args.this(), "__onHandlers")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let ks = v8_str(scope, name);
        if store.has_own_property(scope, ks.into()).unwrap_or(false) {
            if let Some(v) = store.get(scope, ks.into()) {
                rv.set(v);
                return;
            }
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_dg_on_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let Some(&name) = ON_NAMES.get(idx) else {
        return;
    };
    let this = args.this();
    let val: Local<v8::Value> = if args.get(0).is_function() {
        crate::native::event_target::stamp_incumbent_on_handler(scope, args.get(0));
        args.get(0)
    } else {
        v8::null(scope).into()
    };
    let store = get_prop(scope, this, "__onHandlers")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or_else(|| {
            let s = v8::Object::new(scope);
            set_prop(scope, this, "__onHandlers", s.into());
            s
        });
    set_prop(scope, store, name, val);
    if let Some(ev_name) = name.strip_prefix("on") {
        crate::native::event_target::sync_on_handler_listener(scope, this, ev_name, val);
    }
}

fn fp_ok(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> bool {
    let Some(fpp) = get_prop(scope, global, "FeaturePolicy")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    if this.strict_equals(fpp.into()) {
        return false;
    }
    let mut cur = this.get_prototype(scope);
    for _ in 0..16 {
        let Some(p) = cur else { break };
        if p.strict_equals(fpp.into()) {
            return true;
        }
        let Ok(po) = Local::<v8::Object>::try_from(p) else {
            break;
        };
        if po.is_null() {
            break;
        }
        cur = po.get_prototype(scope);
    }
    false
}

unsafe extern "C" fn cb_dg_fp_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    if !fp_ok(scope, global, args.this()) {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    match kind {
        0 | 2 => {
            let arr = v8::Array::new(scope, FP_ALLOWED.len() as i32);
            for (i, f) in FP_ALLOWED.iter().enumerate() {
                let s = v8_str(scope, f);
                arr.set_index(scope, i as u32, s.into());
            }
            rv.set(arr.into());
        }
        1 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'allowsFeature' on 'PermissionsPolicy': 1 argument required, but only 0 present.",
                );
                return;
            }
            let f = args.get(0).to_rust_string_lossy(scope);
            rv.set(v8::Boolean::new(scope, FP_ALLOWED.contains(&f.as_str())).into());
        }
        3 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'getAllowlistForFeature' on 'PermissionsPolicy': 1 argument required, but only 0 present.",
                );
                return;
            }
            let f = args.get(0).to_rust_string_lossy(scope);
            if !FP_ALLOWED.contains(&f.as_str()) {
                rv.set(v8::Array::new(scope, 0).into());
                return;
            }
            let origin = get_prop(scope, global, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|l| get_prop(scope, l, "origin"))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "undefined".to_string());
            let arr = v8::Array::new(scope, 1);
            let ov = v8_str(scope, &origin);
            arr.set_index(scope, 0, ov.into());
            rv.set(arr.into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_dg_avt_clear(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let slot = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let Some(vt) = ctx.get_index(scope, 1) else {
        return;
    };
    if let Some(st) = dg_state(scope, global, slot) {
        if st
            .get_index(scope, 7)
            .is_some_and(|cur| cur.strict_equals(vt))
        {
            let nv = v8::null(scope);
            st.set_index(scope, 7, nv.into());
        }
    }
}

unsafe extern "C" fn cb_dg_svt(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(st) = dg_state(scope, global, slot) else {
        return;
    };
    let Some(orig) = st
        .get_index(scope, 8)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(vt) = orig.call(scope, args.this().into(), &[args.get(0)]) else {
        return;
    };
    st.set_index(scope, 7, vt);
    if let Ok(vto) = Local::<v8::Object>::try_from(vt) {
        if let Some(fin) =
            get_prop(scope, vto, "finished").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if get_prop(scope, fin, "then").is_some_and(|v| v.is_function()) {
                let ctx = v8::Array::new(scope, 2);
                let sv = v8::Integer::new(scope, slot);
                ctx.set_index(scope, 0, sv.into());
                ctx.set_index(scope, 1, vt);
                let clr = mk_fn(scope, cb_dg_avt_clear, "", 0, ctx.into());
                let _ = call_method(scope, fin, "then", &[clr.into(), clr.into()]);
            }
        }
    }
    rv.set(vt);
}

unsafe extern "C" fn cb_dg_caret_range(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let x = args.get(0).number_value(scope).unwrap_or(f64::NAN);
    let y = args.get(1).number_value(scope).unwrap_or(f64::NAN);
    let vx = v8::Number::new(scope, x);
    let vy = v8::Number::new(scope, y);
    let this = args.this();
    let Some(el) = call_method(scope, this, "elementFromPoint", &[vx.into(), vy.into()])
        .filter(|v| v.boolean_value(scope))
    else {
        rv.set(v8::null(scope).into());
        return;
    };
    let Some(r) = call_method(scope, this, "createRange", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let z = v8::Integer::new(scope, 0);
    let _ = call_method(scope, r, "setStart", &[el, z.into()]);
    let _ = call_method(scope, r, "setEnd", &[el, z.into()]);
    rv.set(r.into());
}

unsafe extern "C" fn cb_dg_webkit_exit_fs(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if get_prop(scope, this, "exitFullscreen").is_some_and(|v| v.is_function()) {
        let _ = call_method(scope, this, "exitFullscreen", &[]);
    }
}

unsafe extern "C" fn cb_dg_browsing_topics(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(pctor) =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let empty = v8::Array::new(scope, 0);
        if let Some(p) = call_method(scope, pctor, "resolve", &[empty.into()]) {
            rv.set(p);
        }
    }
}

unsafe extern "C" fn cb_dg_aria_notify(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'ariaNotify' on 'Document': 1 argument required, but only 0 present.",
        );
        return;
    }
    if args.length() > 1 {
        let o = args.get(1);
        if !o.is_null_or_undefined() && !o.is_object() {
            throw_type_error(
                scope,
                "Failed to execute 'ariaNotify' on 'Document': The provided value is not of type 'AriaNotificationOptions'.",
            );
        }
    }
}

unsafe extern "C" fn cb_dg_body_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, is_set) = (packed >> 1, (packed & 1) != 0);
    let global = scope.get_current_context().global(scope);
    let Some(st) = dg_state(scope, global, slot) else {
        return;
    };
    let this = args.this();
    fn get_cur<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        st: Local<'_, v8::Array>,
        this: Local<'_, v8::Object>,
    ) -> Local<'s, v8::Value> {
        if let Some(orig) = st
            .get_index(sc, 9)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(v) = orig.call(sc, this.into(), &[]) {
                if v.boolean_value(sc) {
                    return v;
                }
            }
        }
        let fs = v8_str(sc, "frameset");
        call_method(sc, this, "querySelector", &[fs.into()]).unwrap_or_else(|| v8::null(sc).into())
    }
    if !is_set {
        let cur = get_cur(scope, st, this);
        rv.set(cur);
        return;
    }
    let val = args.get(0);
    if val.is_null() {
        throw_dom_exception(
            scope,
            "Failed to set the 'body' property on 'Document': The 1st argument provided is either null, or an invalid HTMLElement object.",
            "HierarchyRequestError",
        );
        return;
    }
    let Ok(vo) = Local::<v8::Object>::try_from(val) else {
        throw_type_error(
            scope,
            "Failed to set the 'body' property on 'Document': Failed to convert value to 'HTMLElement'.",
        );
        return;
    };
    if vo.is_function()
        || get_prop(scope, vo, "nodeType").and_then(|v| v.int32_value(scope)) != Some(1)
    {
        throw_type_error(
            scope,
            "Failed to set the 'body' property on 'Document': Failed to convert value to 'HTMLElement'.",
        );
        return;
    }
    let tag = get_prop(scope, vo, "nodeName")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if tag != "BODY" && tag != "FRAMESET" {
        let msg = format!(
            "Failed to set the 'body' property on 'Document': The new body element is of type '{tag}'. It must be either a 'BODY' or 'FRAMESET' element."
        );
        throw_dom_exception(scope, &msg, "HierarchyRequestError");
        return;
    }
    let cur = get_cur(scope, st, this);
    if cur.strict_equals(val) {
        return;
    }
    if let Some(de) =
        get_prop(scope, this, "documentElement").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, de, "replaceChild", &[val, cur]);
    }
}

fn def_ecw_method(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    oc: Local<'_, v8::Object>,
    proto: Local<'_, v8::Object>,
    name: &str,
    f: Local<'_, v8::Function>,
) {
    let _ = call_global(scope, global, "_markNative", &[f.into()]);
    let desc = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    set_prop(scope, desc, "value", f.into());
    set_prop(scope, desc, "writable", tv.into());
    set_prop(scope, desc, "enumerable", tv.into());
    set_prop(scope, desc, "configurable", tv.into());
    let ks = v8_str(scope, name);
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[proto.into(), ks.into(), desc.into()],
    );
}

pub fn install_document_gaps(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(dp) = get_prop(scope, global, "Document")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };

    fn get_std<'s>(
        sc: &mut v8::PinScope<'s, '_>,
        oc: Local<'_, v8::Object>,
        dp: Local<'_, v8::Object>,
        prop: &str,
    ) -> Local<'s, v8::Value> {
        let pk = v8_str(sc, prop);
        call_method(sc, oc, "getOwnPropertyDescriptor", &[dp.into(), pk.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|d| get_prop(sc, d, "get"))
            .filter(|v| v.is_function())
            .unwrap_or_else(|| v8::null(sc).into())
    }
    let g_vis = get_std(scope, oc, dp, "visibilityState");
    let g_hid = get_std(scope, oc, dp, "hidden");
    let g_fs_en = get_std(scope, oc, dp, "fullscreenEnabled");
    let g_fs_el = get_std(scope, oc, dp, "fullscreenElement");
    let svt_orig = get_prop(scope, dp, "startViewTransition")
        .filter(|v| v.is_function())
        .unwrap_or_else(|| v8::null(scope).into());
    let body_k = v8_str(scope, "body");
    let body_desc = call_method(
        scope,
        oc,
        "getOwnPropertyDescriptor",
        &[dp.into(), body_k.into()],
    )
    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let body_get_orig = body_desc
        .filter(|d| {
            get_prop(scope, *d, "get").is_some_and(|v| v.is_function())
                && get_prop(scope, *d, "set").is_none_or(|v| v.is_undefined())
        })
        .and_then(|d| get_prop(scope, d, "get"));

    let st = v8::Array::new(scope, 10);
    let nv = v8::null(scope);
    let fv = v8::Boolean::new(scope, false);
    st.set_index(scope, 0, nv.into());
    st.set_index(scope, 1, fv.into());
    st.set_index(scope, 2, g_vis);
    st.set_index(scope, 3, g_hid);
    st.set_index(scope, 4, g_fs_en);
    st.set_index(scope, 5, g_fs_el);
    st.set_index(scope, 6, nv.into());
    st.set_index(scope, 7, nv.into());
    st.set_index(scope, 8, svt_orig);
    st.set_index(scope, 9, body_get_orig.unwrap_or(nv.into()));
    let slot = alloc_patch_slot(scope, global, st.into());

    let accs: [(&str, i32, bool); 11] = [
        ("xmlEncoding", 0, false),
        ("xmlVersion", 1, true),
        ("xmlStandalone", 2, true),
        ("webkitVisibilityState", 3, false),
        ("webkitHidden", 4, false),
        ("webkitIsFullScreen", 5, false),
        ("webkitCurrentFullScreenElement", 6, false),
        ("webkitFullscreenEnabled", 7, false),
        ("webkitFullscreenElement", 8, false),
        ("featurePolicy", 9, false),
        ("activeViewTransition", 10, false),
    ];
    for (name, kind, has_set) in accs {
        let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 4) | kind).into();
        def_acc_data(
            scope,
            dp,
            name,
            cb_dg_prop_get,
            if has_set { Some(cb_dg_prop_set) } else { None },
            Some(d),
        );
    }

    for (i, name) in ON_NAMES.iter().enumerate() {
        let d: Local<v8::Value> = v8::Integer::new(scope, i as i32).into();
        def_acc_data(scope, dp, name, cb_dg_on_get, Some(cb_dg_on_set), Some(d));
    }

    if let Some(pp) = get_prop(scope, global, "PermissionsPolicy").filter(|v| v.is_function()) {
        set_prop(scope, global, "FeaturePolicy", pp);
    }
    if let Some(fpp) = get_prop(scope, global, "FeaturePolicy")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .filter(|c| c.is_function())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        {
            let tag_sym = v8::Symbol::get_to_string_tag(scope);
            let desc = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            let s = v8_str(scope, "PermissionsPolicy");
            set_prop(scope, desc, "value", s.into());
            set_prop(scope, desc, "configurable", tv.into());
            v8::tc_scope!(let tc, scope);
            let _ = call_method(
                tc,
                oc,
                "defineProperty",
                &[fpp.into(), tag_sym.into(), desc.into()],
            );
        }
        for (name, len, kind) in [
            ("allowedFeatures", 0, 0),
            ("allowsFeature", 1, 1),
            ("features", 0, 2),
            ("getAllowlistForFeature", 1, 3),
        ] {
            let d: Local<v8::Value> = v8::Integer::new(scope, kind).into();
            let f = mk_fn(scope, cb_dg_fp_method, name, len, d);
            def_ecw_method(scope, global, oc, fpp, name, f);
        }
    }

    if !svt_orig.is_null() {
        let d: Local<v8::Value> = v8::Integer::new(scope, slot).into();
        let f = mk_fn(scope, cb_dg_svt, "startViewTransition", 1, d);
        def_ecw_method(scope, global, oc, dp, "startViewTransition", f);
    }

    let f_cr = make_native_fn(scope, cb_dg_caret_range, "caretRangeFromPoint", 0, None).unwrap();
    def_ecw_method(scope, global, oc, dp, "caretRangeFromPoint", f_cr);
    let f_wc = make_native_fn(
        scope,
        cb_dg_webkit_exit_fs,
        "webkitCancelFullScreen",
        0,
        None,
    )
    .unwrap();
    def_ecw_method(scope, global, oc, dp, "webkitCancelFullScreen", f_wc);
    let f_we =
        make_native_fn(scope, cb_dg_webkit_exit_fs, "webkitExitFullscreen", 0, None).unwrap();
    def_ecw_method(scope, global, oc, dp, "webkitExitFullscreen", f_we);
    let f_bt = make_native_fn(scope, cb_dg_browsing_topics, "browsingTopics", 0, None).unwrap();
    def_ecw_method(scope, global, oc, dp, "browsingTopics", f_bt);
    let f_an = make_native_fn(scope, cb_dg_aria_notify, "ariaNotify", 1, None).unwrap();
    def_ecw_method(scope, global, oc, dp, "ariaNotify", f_an);

    if body_get_orig.is_some() {
        let dg: Local<v8::Value> = v8::Integer::new(scope, slot << 1).into();
        let ds: Local<v8::Value> = v8::Integer::new(scope, (slot << 1) | 1).into();
        let gf = mk_fn(scope, cb_dg_body_acc, "get body", 0, dg);
        let sf = mk_fn(scope, cb_dg_body_acc, "set body", 1, ds);
        let _ = call_global(scope, global, "_markNative", &[gf.into()]);
        let _ = call_global(scope, global, "_markNative", &[sf.into()]);
        let desc = v8::Object::new(scope);
        let tv = v8::Boolean::new(scope, true);
        set_prop(scope, desc, "enumerable", tv.into());
        set_prop(scope, desc, "configurable", tv.into());
        set_prop(scope, desc, "get", gf.into());
        set_prop(scope, desc, "set", sf.into());
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[dp.into(), body_k.into(), desc.into()],
        );
    }
}
