//! Native Rust implementations of core runtime & window shims (Phase D1a).
//!
//! Retires 10 top-level JS files:
//! - `secure_context.js` (`globalThis.isSecureContext`)
//! - `lift_slot.js` (`globalThis.__diting_liftSlots`, `globalThis.__diting_liftSlot`)
//! - `error_face.js` (Error prototype `.name` normalization + memoized `.stack`)
//! - `swc_urlpattern.js` (`ServiceWorkerContainer` fallback stub)
//! - `networkinformation.js` (`NetworkInformation` interface)
//! - `btoa_atob.js` (spec-exact Latin1 base64 `btoa` / `atob`)
//! - `idle_callbacks.js` (`requestIdleCallback` / `cancelIdleCallback`)
//! - `node_filter.js` (`NodeFilter` constant table)
//! - `raf.js` (`__diting_raf` / `__diting_caf`)
//! - `response_methods.js` (dead fallback superseded by native `fetchapi_api`)

use super::convert::{fail, throw_dom_exception};
use super::finalize::obj_helpers;
use super::finalize_window::{
    alloc_patch_slot, define_accessor, make_native_fn, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::htmlelement_api::{get_own_desc, reseat_proto};
use super::value_families::{build_sub_iface, define_method_on, seal_iface};
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn runtime_shims_external_refs() -> [RawCb; 20] {
    [
        cb_is_secure_context,
        cb_lift_slot,
        cb_error_stack_get,
        cb_swc_ctor,
        cb_swc_register,
        cb_swc_get_regs,
        cb_netinfo_ctor,
        cb_netinfo_onchange_get,
        cb_netinfo_onchange_set,
        cb_netinfo_const_get,
        cb_btoa,
        cb_atob,
        cb_ric,
        cb_ric_fire,
        cb_ric_time_remaining,
        cb_cic,
        cb_raf,
        cb_caf,
        cb_raf_frame,
        cb_raf_clear_ts,
    ]
}

use super::v8_util::new_wm;

fn object_create_null<'s>(scope: &mut v8::PinScope<'s, '_>) -> Option<Local<'s, v8::Object>> {
    let global = scope.get_current_context().global(scope);
    let ok = v8::String::new(scope, "Object").unwrap();
    let ck = v8::String::new(scope, "create").unwrap();
    let oc = Local::<v8::Object>::try_from(global.get(scope, ok.into())?).ok()?;
    let cf = Local::<v8::Function>::try_from(oc.get(scope, ck.into())?).ok()?;
    let nv = v8::null(scope);
    Local::<v8::Object>::try_from(cf.call(scope, oc.into(), &[nv.into()])?).ok()
}

// ---------------------------------------------------------------------------
// 1. isSecureContext (secure_context.js)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_is_secure_context(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let ck = v8::String::new(scope, "__currentUrl").unwrap();
    let raw_url = global
        .get(scope, ck.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|f| f.call(scope, global.into(), &[]))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let secure = match url::Url::parse(&raw_url) {
        Ok(u) => match u.scheme() {
            "https" | "wss" | "data" | "file" => true,
            "blob" => raw_url
                .strip_prefix("blob:")
                .and_then(|inner| url::Url::parse(inner).ok())
                .map(|iu| iu.scheme() == "https")
                .unwrap_or(false),
            "http" | "ws" => {
                let h = u.host_str().unwrap_or("");
                h == "localhost"
                    || h.ends_with(".localhost")
                    || h == "::1"
                    || h == "[::1]"
                    || h.starts_with("127.")
            }
            _ => false,
        },
        Err(_) => false,
    };
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, secure).into());
}

pub fn install_secure_context(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let g = make_native_fn(scope, cb_is_secure_context, "get isSecureContext", 0, None);
    let k: Local<Name> = v8::String::new(scope, "isSecureContext").unwrap().into();
    define_accessor(scope, &h, global, k, g, None, true, true);
}

// ---------------------------------------------------------------------------
// 2. lift_slot (lift_slot.js)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_lift_slot(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let sk = v8::String::new(scope, "__diting_liftSlots").unwrap();
    let Some(wm) = global
        .get(scope, sk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let o = args.get(0);
    if let Some(s) = wm_get(scope, wm, o) {
        if !s.is_undefined() {
            ReturnValue::from_function_callback_info(info).set(s);
            return;
        }
    }
    if let Some(s) = object_create_null(scope) {
        wm_set(scope, wm, o, s.into());
        ReturnValue::from_function_callback_info(info).set(s.into());
    }
}

pub fn install_lift_slot(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    if let Some(wm) = new_wm(scope, global) {
        let k = v8::String::new(scope, "__diting_liftSlots").unwrap();
        global.set(scope, k.into(), wm.into());
    }
    if let Some(f) = make_native_fn(scope, cb_lift_slot, "__diting_liftSlot", 1, None) {
        let k = v8::String::new(scope, "__diting_liftSlot").unwrap();
        global.set(scope, k.into(), f.into());
    }
}

// ---------------------------------------------------------------------------
// 3. error_face (error_face.js)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_error_stack_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(pair) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(orig_get) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(cache) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    let hk = v8::String::new(scope, "has").unwrap();
    let has = cache
        .get(scope, hk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|f| f.call(scope, cache.into(), &[this.into()]))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !has {
        let Some(val) = orig_get.call(scope, this.into(), &[]) else {
            return;
        };
        wm_set(scope, cache, this.into(), val);
        ReturnValue::from_function_callback_info(info).set(val);
        return;
    }
    if let Some(val) = wm_get(scope, cache, this.into()) {
        ReturnValue::from_function_callback_info(info).set(val);
    }
}

pub fn install_error_face(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let pk = v8::String::new(scope, "prototype").unwrap();
    let nk = v8::String::new(scope, "name").unwrap();
    for ename in [
        "Error",
        "TypeError",
        "ReferenceError",
        "SyntaxError",
        "RangeError",
        "URIError",
        "EvalError",
    ] {
        let ek = v8::String::new(scope, ename).unwrap();
        let Some(ctor) = global
            .get(scope, ek.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(proto) = ctor
            .get(scope, pk.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let _ =
            proto.define_own_property(scope, nk.into(), ek.into(), PropertyAttribute::DONT_ENUM);
    }

    let ek = v8::String::new(scope, "Error").unwrap();
    let Some(err_proto) = global
        .get(scope, ek.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| c.get(scope, pk.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(d) = get_own_desc(scope, &h, err_proto, "stack") else {
        return;
    };
    let gk = v8::String::new(scope, "get").unwrap();
    let Some(orig_get) = d
        .get(scope, gk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(cache) = new_wm(scope, global) else {
        return;
    };
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, orig_get.into());
    pair.set_index(scope, 1, cache.into());
    let slot = alloc_patch_slot(scope, global, pair.into());
    let g = make_native_fn(scope, cb_error_stack_get, "get stack", 0, Some(slot));
    let sk: Local<Name> = v8::String::new(scope, "stack").unwrap().into();
    define_accessor(scope, &h, err_proto, sk, g, None, false, false);
}

// ---------------------------------------------------------------------------
// 4. ServiceWorkerContainer fallback (swc_urlpattern.js)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_swc_ctor(_info: *const FunctionCallbackInfo) {}

unsafe extern "C" fn cb_swc_register(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    if let Some(r) = v8::PromiseResolver::new(scope) {
        let u = v8::undefined(scope);
        r.resolve(scope, u.into());
        ReturnValue::from_function_callback_info(info).set(r.get_promise(scope).into());
    }
}

unsafe extern "C" fn cb_swc_get_regs(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    if let Some(r) = v8::PromiseResolver::new(scope) {
        let a = v8::Array::new(scope, 0);
        r.resolve(scope, a.into());
        ReturnValue::from_function_callback_info(info).set(r.get_promise(scope).into());
    }
}

pub fn install_swc_stub(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let k = v8::String::new(scope, "ServiceWorkerContainer").unwrap();
    if global
        .get(scope, k.into())
        .map(|v| !v.is_undefined())
        .unwrap_or(false)
    {
        return;
    }
    let ft = v8::FunctionTemplate::builder_raw(cb_swc_ctor).build(scope);
    ft.set_class_name(k);
    let Some(ctor) = ft.get_function(scope) else {
        return;
    };
    let pk = v8::String::new(scope, "prototype").unwrap();
    if let Some(proto) = ctor
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(f) = make_native_fn(scope, cb_swc_register, "register", 0, None) {
            let rk = v8::String::new(scope, "register").unwrap();
            let _ =
                proto.define_own_property(scope, rk.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
        if let Some(f) = make_native_fn(scope, cb_swc_get_regs, "getRegistrations", 0, None) {
            let gk = v8::String::new(scope, "getRegistrations").unwrap();
            let _ =
                proto.define_own_property(scope, gk.into(), f.into(), PropertyAttribute::DONT_ENUM);
        }
    }
    global.set(scope, k.into(), ctor.into());
}

// ---------------------------------------------------------------------------
// 5. NetworkInformation (networkinformation.js)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_netinfo_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    fail(
        scope,
        "Illegal constructor",
        Some("Failed to construct 'NetworkInformation'"),
    );
}

unsafe extern "C" fn cb_netinfo_onchange_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let k = v8::String::new(scope, "_onchange").unwrap();
    let v = args
        .this()
        .get(scope, k.into())
        .filter(|x| !x.is_null_or_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    ReturnValue::from_function_callback_info(info).set(v);
}

unsafe extern "C" fn cb_netinfo_onchange_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let v = args.get(0);
    let val: Local<v8::Value> = if v.is_function() {
        v
    } else {
        v8::null(scope).into()
    };
    let k = v8::String::new(scope, "_onchange").unwrap();
    args.this().set(scope, k.into(), val);
}

// 0='4g', 1=50, 2=10, 3=false
unsafe extern "C" fn cb_netinfo_const_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let v: Local<v8::Value> = match args.data().int32_value(scope).unwrap_or(0) {
        0 => v8::String::new(scope, "4g").unwrap().into(),
        1 => v8::Integer::new(scope, 50).into(),
        2 => v8::Integer::new(scope, 10).into(),
        _ => v8::Boolean::new(scope, false).into(),
    };
    ReturnValue::from_function_callback_info(info).set(v);
}

pub fn install_network_information(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(h) = obj_helpers(scope, global) else {
        return;
    };
    let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "NetworkInformation",
        0,
        "EventTarget",
        cb_netinfo_ctor,
        None,
    ) else {
        return;
    };
    let g = make_native_fn(scope, cb_netinfo_onchange_get, "get onchange", 0, None);
    let s = make_native_fn(scope, cb_netinfo_onchange_set, "set onchange", 1, None);
    let ok: Local<Name> = v8::String::new(scope, "onchange").unwrap().into();
    define_accessor(scope, &h, proto, ok, g, s, true, true);
    for (name, tag) in [
        ("effectiveType", 0),
        ("rtt", 1),
        ("downlink", 2),
        ("saveData", 3),
    ] {
        let d: Local<v8::Value> = v8::Integer::new(scope, tag).into();
        let gf = make_native_fn(
            scope,
            cb_netinfo_const_get,
            &format!("get {name}"),
            0,
            Some(d),
        );
        let k: Local<Name> = v8::String::new(scope, name).unwrap().into();
        define_accessor(scope, &h, proto, k, gf, None, true, true);
    }
    seal_iface(scope, ctor, proto);
    reseat_proto(
        scope,
        &h,
        proto,
        &[
            "onchange",
            "effectiveType",
            "rtt",
            "downlink",
            "saveData",
            "constructor",
        ],
    );
}

// ---------------------------------------------------------------------------
// 6. btoa / atob (btoa_atob.js)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_btoa(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Window", "btoa") {
        return;
    }
    let Some(s) = args.get(0).to_string(scope) else {
        return;
    };
    let rs = s.to_rust_string_lossy(scope);
    let mut bytes = Vec::with_capacity(rs.len());
    for c in rs.chars() {
        let cp = c as u32;
        if cp > 0xFF {
            throw_dom_exception(
                scope,
                "Failed to execute 'btoa' on 'Window': The string to be encoded contains characters outside of the Latin1 range.",
                "InvalidCharacterError",
            );
            return;
        }
        bytes.push(cp as u8);
    }
    let encoded = super::fetch_helpers_d1j::encode_base64(&bytes);
    if let Some(vs) =
        v8::String::new_from_one_byte(scope, encoded.as_bytes(), v8::NewStringType::Normal)
    {
        ReturnValue::from_function_callback_info(info).set(vs.into());
    }
}

fn b64_val(b: u8) -> Option<u8> {
    match b {
        b'A'..=b'Z' => Some(b - b'A'),
        b'a'..=b'z' => Some(b - b'a' + 26),
        b'0'..=b'9' => Some(b - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

unsafe extern "C" fn cb_atob(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(scope, args.length(), 1, "Window", "atob") {
        return;
    }
    let Some(s) = args.get(0).to_string(scope) else {
        return;
    };
    let rs = s.to_rust_string_lossy(scope);
    let bad = |sc: &mut v8::PinScope<'_, '_>| {
        throw_dom_exception(
            sc,
            "Failed to execute 'atob' on 'Window': The string to be decoded is not correctly encoded.",
            "InvalidCharacterError",
        );
    };
    let mut clean: Vec<u8> = Vec::with_capacity(rs.len());
    for c in rs.chars() {
        if matches!(c, ' ' | '\t' | '\n' | '\x0c' | '\r') {
            continue;
        }
        let cp = c as u32;
        if cp > 0x7F {
            bad(scope);
            return;
        }
        clean.push(cp as u8);
    }
    if clean.len().is_multiple_of(4) {
        if clean.ends_with(b"=") {
            clean.pop();
        }
        if clean.ends_with(b"=") {
            clean.pop();
        }
    }
    if clean.contains(&b'=') || clean.len() % 4 == 1 {
        bad(scope);
        return;
    }
    let mut vals = Vec::with_capacity(clean.len());
    for &b in &clean {
        let Some(x) = b64_val(b) else {
            bad(scope);
            return;
        };
        vals.push(x);
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    let mut i = 0;
    while i < vals.len() {
        let a = vals[i];
        let b = vals[i + 1];
        out.push((a << 2) | (b >> 4));
        if i + 2 < vals.len() {
            let c = vals[i + 2];
            out.push(((b & 15) << 4) | (c >> 2));
            if i + 3 < vals.len() {
                let d = vals[i + 3];
                out.push(((c & 3) << 6) | d);
            }
        }
        i += 4;
    }
    if let Some(vs) = v8::String::new_from_one_byte(scope, &out, v8::NewStringType::Normal) {
        ReturnValue::from_function_callback_info(info).set(vs.into());
    }
}

pub fn install_btoa_atob(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    for (name, cb) in [("btoa", cb_btoa as RawCb), ("atob", cb_atob as RawCb)] {
        let k = v8::String::new(scope, name).unwrap();
        let exists = global
            .get(scope, k.into())
            .map(|v| !v.is_undefined() && !v.is_null())
            .unwrap_or(false);
        if !exists {
            if let Some(f) = make_native_fn(scope, cb, name, 1, None) {
                global.set(scope, k.into(), f.into());
                super::finalize_ladders::mark_self_arity(scope, f, "Window", name, 1, false);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 7. requestIdleCallback / cancelIdleCallback (idle_callbacks.js)
// ---------------------------------------------------------------------------

fn date_now(scope: &mut v8::PinScope<'_, '_>) -> f64 {
    let global = scope.get_current_context().global(scope);
    let dk = v8::String::new(scope, "Date").unwrap();
    let nk = v8::String::new(scope, "now").unwrap();
    global
        .get(scope, dk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| {
            d.get(scope, nk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|f| f.call(scope, d.into(), &[]))
        })
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

unsafe extern "C" fn cb_ric_time_remaining(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let start = args.data().number_value(scope).unwrap_or(0.0);
    let rem = (50.0 - (date_now(scope) - start)).max(0.0);
    ReturnValue::from_function_callback_info(info).set(v8::Number::new(scope, rem).into());
}

unsafe extern "C" fn cb_ric_fire(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(pair) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(cb) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let start_v = pair
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let deadline = v8::Object::new(scope);
    let dk = v8::String::new(scope, "didTimeout").unwrap();
    let fv: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    deadline.set(scope, dk.into(), fv);
    define_method_on(
        scope,
        deadline,
        "timeRemaining",
        0,
        cb_ric_time_remaining,
        Some(start_v),
    );
    let global = scope.get_current_context().global(scope);
    let _ = cb.call(scope, global.into(), &[deadline.into()]);
}

unsafe extern "C" fn cb_ric(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "Window",
        "requestIdleCallback",
    ) {
        return;
    }
    let start = date_now(scope);
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, args.get(0));
    let sv: Local<v8::Value> = v8::Number::new(scope, start).into();
    pair.set_index(scope, 1, sv);
    let Some(fire) = make_native_fn(scope, cb_ric_fire, "", 0, Some(pair.into())) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let stk = v8::String::new(scope, "setTimeout").unwrap();
    if let Some(st) = global
        .get(scope, stk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let one: Local<v8::Value> = v8::Integer::new(scope, 1).into();
        if let Some(id) = st.call(scope, global.into(), &[fire.into(), one]) {
            ReturnValue::from_function_callback_info(info).set(id);
        }
    }
}

unsafe extern "C" fn cb_cic(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !super::finalize_ladders::check_min_args(
        scope,
        args.length(),
        1,
        "Window",
        "cancelIdleCallback",
    ) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let ctk = v8::String::new(scope, "clearTimeout").unwrap();
    if let Some(ct) = global
        .get(scope, ctk.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let _ = ct.call(scope, global.into(), &[args.get(0)]);
    }
}

pub fn install_idle_callbacks(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let rk = v8::String::new(scope, "requestIdleCallback").unwrap();
    if !global
        .get(scope, rk.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        if let Some(f) = make_native_fn(scope, cb_ric, "requestIdleCallback", 1, None) {
            global.set(scope, rk.into(), f.into());
            super::finalize_ladders::mark_self_arity(
                scope,
                f,
                "Window",
                "requestIdleCallback",
                1,
                false,
            );
        }
    }
    let ck = v8::String::new(scope, "cancelIdleCallback").unwrap();
    if !global
        .get(scope, ck.into())
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        if let Some(f) = make_native_fn(scope, cb_cic, "cancelIdleCallback", 1, None) {
            global.set(scope, ck.into(), f.into());
            super::finalize_ladders::mark_self_arity(
                scope,
                f,
                "Window",
                "cancelIdleCallback",
                1,
                false,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// 8. NodeFilter (node_filter.js)
// ---------------------------------------------------------------------------

pub fn install_node_filter(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let nf = v8::Object::new(scope);
    let entries: &[(&str, f64)] = &[
        ("SHOW_ALL", 0xFFFF_FFFFu32 as f64),
        ("SHOW_ELEMENT", 0x1 as f64),
        ("SHOW_ATTRIBUTE", 0x2 as f64),
        ("SHOW_TEXT", 0x4 as f64),
        ("SHOW_CDATA_SECTION", 0x8 as f64),
        ("SHOW_ENTITY_REFERENCE", 0x10 as f64),
        ("SHOW_ENTITY", 0x20 as f64),
        ("SHOW_PROCESSING_INSTRUCTION", 0x40 as f64),
        ("SHOW_COMMENT", 0x80 as f64),
        ("SHOW_DOCUMENT", 0x100 as f64),
        ("SHOW_DOCUMENT_TYPE", 0x200 as f64),
        ("SHOW_DOCUMENT_FRAGMENT", 0x400 as f64),
        ("SHOW_NOTATION", 0x800 as f64),
        ("FILTER_ACCEPT", 1.0),
        ("FILTER_REJECT", 2.0),
        ("FILTER_SKIP", 3.0),
    ];
    for &(name, val) in entries {
        let k = v8::String::new(scope, name).unwrap();
        let v: Local<v8::Value> = v8::Number::new(scope, val).into();
        nf.set(scope, k.into(), v);
    }
    let k = v8::String::new(scope, "NodeFilter").unwrap();
    global.set(scope, k.into(), nf.into());
}

// ---------------------------------------------------------------------------
// 9. __diting_raf / __diting_caf (raf.js)
// ---------------------------------------------------------------------------
// rctx layout: [0]=nextId (i32), [1]=timer (i32), [2]=pending (Map), [3]=frameFn

unsafe extern "C" fn cb_raf_clear_ts(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let raf_ts_k = v8::String::new(scope, "diting:raf_ts").unwrap();
    let raf_ts_sym = v8::Private::for_api(scope, Some(raf_ts_k));
    let undef_v: Local<v8::Value> = v8::undefined(scope).into();
    let _ = global.set_private(scope, raf_ts_sym, undef_v);
}

unsafe extern "C" fn cb_raf_frame(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(rctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let zv: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    rctx.set_index(scope, 1, zv);
    let global = scope.get_current_context().global(scope);
    let pk = v8::String::new(scope, "performance").unwrap();
    let nk = v8::String::new(scope, "now").unwrap();
    let ts = global
        .get(scope, pk.into())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| {
            p.get(scope, nk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|f| f.call(scope, p.into(), &[]))
        })
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let Some(pending) = rctx
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let flat = pending.as_array(scope);
    let count = flat.length() / 2;
    let mut fns = Vec::with_capacity(count as usize);
    for i in 0..count {
        if let Some(f) = flat
            .get_index(scope, i * 2 + 1)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            fns.push(f);
        }
    }
    pending.clear();
    let rk = v8::String::new(scope, "__diting_reportUncaughtError").unwrap();
    let raf_ts_k = v8::String::new(scope, "diting:raf_ts").unwrap();
    let raf_ts_sym = v8::Private::for_api(scope, Some(raf_ts_k));
    let _ = global.set_private(scope, raf_ts_sym, ts);
    for f in fns {
        let tc = std::pin::pin!(v8::TryCatch::new(scope));
        let mut tc = tc.init();
        let _ = f.call(&tc, global.into(), &[ts]);
        if tc.has_caught() {
            let exc = tc.exception();
            tc.reset();
            if let Some(e) = exc {
                if let Some(rf) = global
                    .get(&tc, rk.into())
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let _ = rf.call(&tc, global.into(), &[e]);
                }
            }
        }
    }
    if let Some(clear_fn) = rctx
        .get_index(scope, 4)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        scope.enqueue_microtask(clear_fn);
    } else {
        let undef_v: Local<v8::Value> = v8::undefined(scope).into();
        let _ = global.set_private(scope, raf_ts_sym, undef_v);
    }
}

unsafe extern "C" fn cb_raf(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(rctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let cb = args.get(0);
    if !cb.is_function() {
        fail(
            scope,
            "The callback provided as parameter 1 is not a function.",
            Some("Failed to execute 'requestAnimationFrame' on 'Window'"),
        );
        return;
    }
    let next_id = rctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        + 1;
    let id_v: Local<v8::Value> = v8::Integer::new(scope, next_id).into();
    rctx.set_index(scope, 0, id_v);
    if let Some(pending) = rctx
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let _ = pending.set(scope, id_v, cb);
    }
    let timer = rctx
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if timer == 0 {
        let global = scope.get_current_context().global(scope);
        let stk = v8::String::new(scope, "setTimeout").unwrap();
        if let (Some(st), Some(frame_fn)) = (
            global
                .get(scope, stk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            rctx.get_index(scope, 3),
        ) {
            let ms: Local<v8::Value> = v8::Integer::new(scope, 16).into();
            if let Some(tid) = st.call(scope, global.into(), &[frame_fn, ms]) {
                rctx.set_index(scope, 1, tid);
            }
        }
    }
    ReturnValue::from_function_callback_info(info).set(id_v);
}

unsafe extern "C" fn cb_caf(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(rctx) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(pending) = rctx
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let n = args.get(0).number_value(scope).unwrap_or(f64::NAN);
    let nv: Local<v8::Value> = v8::Number::new(scope, n).into();
    let _ = pending.delete(scope, nv);
}

pub fn install_raf(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let rctx = v8::Array::new(scope, 5);
    let zv: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let pending = v8::Map::new(scope);
    rctx.set_index(scope, 0, zv);
    rctx.set_index(scope, 1, zv);
    rctx.set_index(scope, 2, pending.into());
    let slot = alloc_patch_slot(scope, global, rctx.into());
    if let Some(frame_fn) = make_native_fn(scope, cb_raf_frame, "", 0, Some(slot)) {
        rctx.set_index(scope, 3, frame_fn.into());
    }
    if let Some(clear_fn) = make_native_fn(scope, cb_raf_clear_ts, "", 0, None) {
        rctx.set_index(scope, 4, clear_fn.into());
    }
    if let Some(f) = make_native_fn(scope, cb_raf, "__diting_raf", 1, Some(slot)) {
        let k = v8::String::new(scope, "__diting_raf").unwrap();
        global.set(scope, k.into(), f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_caf, "__diting_caf", 1, Some(slot)) {
        let k = v8::String::new(scope, "__diting_caf").unwrap();
        global.set(scope, k.into(), f.into());
    }
}
