//! Native Rust implementation of `tail_members.js` statics & transports (Phase D1b):
//! `HTMLScriptElement.supports`, `BluetoothUUID`, `IdentityProvider`, `MediaSource`,
//! `RestrictionTarget`, WebRTC/WebTransport/GPU/ViewTransition/XHR, and `AudioPlaybackStats`.

use super::convert::{
    illegal_invocation as illegal, throw_dom_exception, throw_type_error as fail,
};
use super::finalize::obj_helpers;
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::htmlelement_api::{get_own_desc, has_own};
use super::tail_dom_canvas::{
    alloc_pair_slot, alloc_patch_slot, check_obj, def_method_if_missing, def_ro_if_missing,
    define_method_on, install_ro_const, new_wm, obj_create_proto, proto_of, read_patch_slot,
    require_args,
};
use super::tail_media_css::cb_slot_lazy_get;
use super::value_families::is_instance_of_global;
use v8::{
    FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, PropertyAttribute, ReturnValue,
};

pub(crate) fn tail_transports_external_refs() -> [RawCb; 19] {
    [
        cb_script_supports,
        cb_bt_uuid,
        cb_idp_close,
        cb_idp_get_user_info,
        cb_idp_resolve,
        cb_ms_can_construct_worker,
        cb_rt_from_element,
        cb_ret_empty_arr,
        cb_ret_empty_obj,
        cb_obj_to_string,
        cb_rtc_stats_iter,
        cb_rtc_ice_candidate_get,
        cb_noop_obj,
        cb_aps_get,
        cb_aps_reset_latency,
        cb_aps_to_json,
        cb_ac_playback_stats,
        cb_vt_wait_until,
        cb_xhr_opened_stub,
    ]
}

// 3. Statics (HTMLScriptElement, BluetoothUUID, IdentityProvider, MediaSource, RestrictionTarget)
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_script_supports(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !require_args(scope, &args, 1, "supports", "HTMLScriptElement") {
        return;
    }
    let Some(ts) = args.get(0).to_string(scope) else {
        return;
    };
    let ok = matches!(
        ts.to_rust_string_lossy(scope).as_str(),
        "classic" | "module" | "importmap" | "speculationrules"
    );
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, ok).into());
}

fn is_lower_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 36 {
        return false;
    }
    for (i, &c) in b.iter().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if c != b'-' {
                return false;
            }
        } else if !(c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) {
            return false;
        }
    }
    true
}

const BT_METHODS: [&str; 4] = [
    "canonicalUUID",
    "getService",
    "getCharacteristic",
    "getDescriptor",
];

unsafe extern "C" fn cb_bt_uuid(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.data().int32_value(scope).unwrap_or(0) as usize;
    let m = BT_METHODS.get(kind).copied().unwrap_or("canonicalUUID");
    if !require_args(scope, &args, 1, m, "BluetoothUUID") {
        return;
    }
    let alias = args.get(0);
    let numeric = if kind == 0 {
        // canonicalUUID: Number(alias) >>> 0 === Number(alias)
        let n = alias.number_value(scope).unwrap_or(f64::NAN);
        if n.is_finite() && n >= 0.0 && n <= f64::from(u32::MAX) && n.fract() == 0.0 {
            Some(n as u32)
        } else {
            None
        }
    } else if alias.is_number() {
        let n = alias.number_value(scope).unwrap_or(0.0);
        let u = if n.is_finite() {
            (n.trunc() as i64) as u32
        } else {
            0
        };
        Some(u)
    } else {
        None
    };
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(u) = numeric {
        let out = format!("{u:08x}-0000-1000-8000-00805f9b34fb");
        let s = v8::String::new(scope, &out).unwrap();
        rv.set(s.into());
        return;
    }
    let Some(ss) = alias.to_string(scope) else {
        return;
    };
    let s = ss.to_rust_string_lossy(scope);
    if is_lower_uuid(&s) {
        rv.set(ss.into());
    } else {
        fail(
            scope,
            &format!("Failed to execute '{m}' on 'BluetoothUUID': Invalid UUID: '{s}'."),
        );
    }
}

unsafe extern "C" fn cb_idp_close(_info: *const FunctionCallbackInfo) {}

unsafe extern "C" fn cb_idp_get_user_info(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let promise = resolver.get_promise(scope);
    if args.length() < 1 {
        let msg = v8::String::new(
            scope,
            "Failed to execute 'getUserInfo' on 'IdentityProvider': 1 argument required, but only 0 present.",
        )
        .unwrap();
        let err = v8::Exception::type_error(scope, msg);
        resolver.reject(scope, err);
    } else {
        let exc = super::convert::new_dom_exception(
            scope,
            "Failed to execute getUserInfo: not signed in",
            "NetworkError",
        );
        resolver.reject(scope, exc);
    }
    ReturnValue::from_function_callback_info(info).set(promise.into());
}

unsafe extern "C" fn cb_idp_resolve(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let _ = require_args(scope, &args, 1, "resolve", "IdentityProvider");
}

unsafe extern "C" fn cb_ms_can_construct_worker(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    ReturnValue::from_function_callback_info(info).set(v8::Boolean::new(scope, true).into());
}

unsafe extern "C" fn cb_rt_from_element(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(resolver) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let promise = resolver.get_promise(scope);
    if args.length() < 1 {
        let msg = v8::String::new(
            scope,
            "Failed to execute 'fromElement' on 'RestrictionTarget': 1 argument required, but only 0 present.",
        )
        .unwrap();
        let err = v8::Exception::type_error(scope, msg);
        resolver.reject(scope, err);
    } else {
        let global = scope.get_current_context().global(scope);
        if is_instance_of_global(scope, global, args.get(0), "Element") {
            let inst = proto_of(scope, global, "RestrictionTarget")
                .and_then(|p| obj_create_proto(scope, p))
                .unwrap_or_else(|| v8::Object::new(scope));
            resolver.resolve(scope, inst.into());
        } else {
            let msg = v8::String::new(
                scope,
                "Failed to execute 'fromElement' on 'RestrictionTarget': parameter 1 is not of type 'Element'.",
            )
            .unwrap();
            let err = v8::Exception::type_error(scope, msg);
            resolver.reject(scope, err);
        }
    }
    ReturnValue::from_function_callback_info(info).set(promise.into());
}

// ---------------------------------------------------------------------------
// 4. Transports & AudioPlaybackStats
// ---------------------------------------------------------------------------

unsafe extern "C" fn cb_ret_empty_arr(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !check_obj(scope, args.this().into()) {
        return;
    }
    ReturnValue::from_function_callback_info(info).set(v8::Array::new(scope, 0).into());
}

unsafe extern "C" fn cb_ret_empty_obj(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !check_obj(scope, args.this().into()) {
        return;
    }
    ReturnValue::from_function_callback_info(info).set(v8::Object::new(scope).into());
}

unsafe extern "C" fn cb_obj_to_string(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    if let Some(op) = proto_of(scope, global, "Object") {
        let tk = v8::String::new(scope, "toString").unwrap();
        if let Some(tf) = op
            .get(scope, tk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(s) = tf.call(scope, this.into(), &[]) {
                ReturnValue::from_function_callback_info(info).set(s);
            }
        }
    }
}

const ITER_NAMES: [&str; 3] = ["entries", "keys", "values"];

unsafe extern "C" fn cb_rtc_stats_iter(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let kind = args.data().int32_value(scope).unwrap_or(0) as usize;
    let name = ITER_NAMES.get(kind).copied().unwrap_or("values");
    let global = scope.get_current_context().global(scope);
    let nk = v8::String::new(scope, name).unwrap();
    if is_instance_of_global(scope, global, this.into(), "Map") {
        if let Some(mp) = proto_of(scope, global, "Map") {
            if let Some(f) = mp
                .get(scope, nk.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                if let Some(res) = f.call(scope, this.into(), &[]) {
                    ReturnValue::from_function_callback_info(info).set(res);
                }
            }
        }
    } else {
        let arr = v8::Array::new(scope, 0);
        if let Some(f) = arr
            .get(scope, nk.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            if let Some(res) = f.call(scope, arr.into(), &[]) {
                ReturnValue::from_function_callback_info(info).set(res);
            }
        }
    }
}

unsafe extern "C" fn cb_rtc_ice_candidate_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let ck = v8::String::new(scope, "_candidate").unwrap();
    let mut rv = ReturnValue::from_function_callback_info(info);
    match this.get(scope, ck.into()) {
        Some(v) if !v.is_undefined() => rv.set(v),
        _ => rv.set(v8::null(scope).into()),
    }
}

unsafe extern "C" fn cb_noop_obj(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let _ = check_obj(scope, args.this().into());
}

const APS_KEYS: [&str; 6] = [
    "underrunDuration",
    "underrunEvents",
    "totalDuration",
    "averageLatency",
    "minimumLatency",
    "maximumLatency",
];

unsafe extern "C" fn cb_aps_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot_idx = packed >> 4;
    let key_idx = (packed & 0xf) as usize;
    let global = scope.get_current_context().global(scope);
    let Some(wm) = read_patch_slot(scope, global, slot_idx)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let Some(rec) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let Some(&key) = APS_KEYS.get(key_idx) else {
        return;
    };
    let kk = v8::String::new(scope, key).unwrap();
    if let Some(v) = rec.get(scope, kk.into()) {
        ReturnValue::from_function_callback_info(info).set(v);
    }
}

unsafe extern "C" fn cb_aps_reset_latency(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot_idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(wm) = read_patch_slot(scope, global, slot_idx)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let Some(rec) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let z = v8::Integer::new(scope, 0);
    for key in ["averageLatency", "minimumLatency", "maximumLatency"] {
        let kk = v8::String::new(scope, key).unwrap();
        rec.set(scope, kk.into(), z.into());
    }
}

unsafe extern "C" fn cb_aps_to_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot_idx = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(wm) = read_patch_slot(scope, global, slot_idx)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let Some(rec) =
        wm_get(scope, wm, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        illegal(scope);
        return;
    };
    let out = v8::Object::new(scope);
    for key in APS_KEYS {
        let kk = v8::String::new(scope, key).unwrap();
        if let Some(v) = rec.get(scope, kk.into()) {
            out.set(scope, kk.into(), v);
        }
    }
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_ac_playback_stats(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let this = args.this();
    if !is_instance_of_global(scope, global, this.into(), "AudioContext") {
        illegal(scope);
        return;
    }
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let Some(pair) =
        read_patch_slot(scope, global, idx).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(slots_wm) = pair
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(ctx_wm) = pair
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(existing) = wm_get(scope, ctx_wm, this.into()) {
        if !existing.is_undefined() {
            ReturnValue::from_function_callback_info(info).set(existing);
            return;
        }
    }
    let Some(p) = proto_of(scope, global, "AudioPlaybackStats") else {
        return;
    };
    let Some(obj) = obj_create_proto(scope, p) else {
        return;
    };
    let rec = v8::Object::new(scope);
    let z = v8::Integer::new(scope, 0);
    for key in APS_KEYS {
        let kk = v8::String::new(scope, key).unwrap();
        rec.set(scope, kk.into(), z.into());
    }
    wm_set(scope, slots_wm, obj.into(), rec.into());
    wm_set(scope, ctx_wm, this.into(), obj.into());
    ReturnValue::from_function_callback_info(info).set(obj.into());
}

unsafe extern "C" fn cb_vt_wait_until(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !check_obj(scope, args.this().into()) {
        return;
    }
    let _ = require_args(scope, &args, 1, "waitUntil", "ViewTransition");
}

unsafe extern "C" fn cb_xhr_opened_stub(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let n = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "setAttributionReporting"
    } else {
        "setPrivateToken"
    };
    if !require_args(scope, &args, 1, n, "XMLHttpRequest") {
        return;
    }
    let rk = v8::String::new(scope, "readyState").unwrap();
    let rs = this
        .get(scope, rk.into())
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    if rs != 1 {
        throw_dom_exception(
            scope,
            &format!(
                "Failed to execute '{n}' on 'XMLHttpRequest': The object's state must be OPENED."
            ),
            "InvalidStateError",
        );
    }
}

// ---------------------------------------------------------------------------

pub(super) fn install_tail_transports(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    wm: Local<v8::Object>,
) {
    let wm_slot = alloc_patch_slot(scope, global, wm.into());
    // 5. Statics
    let def_static_fn = |sc: &mut v8::PinScope<'_, '_>,
                         cn: &str,
                         name: &str,
                         len: i32,
                         cb: RawCb,
                         data_i32: Option<i32>| {
        let ck = v8::String::new(sc, cn).unwrap();
        let Some(c) = global
            .get(sc, ck.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            return;
        };
        let co: Local<v8::Object> = c.into();
        if !has_own(sc, co, name) {
            let d = data_i32.map(|i| v8::Integer::new(sc, i).into());
            define_method_on(sc, co, name, cb, len, d);
        }
    };
    def_static_fn(
        scope,
        "HTMLScriptElement",
        "supports",
        1,
        cb_script_supports,
        None,
    );
    for (i, m) in BT_METHODS.iter().enumerate() {
        def_static_fn(scope, "BluetoothUUID", m, 1, cb_bt_uuid, Some(i as i32));
    }
    def_static_fn(scope, "IdentityProvider", "close", 0, cb_idp_close, None);
    def_static_fn(
        scope,
        "IdentityProvider",
        "getUserInfo",
        1,
        cb_idp_get_user_info,
        None,
    );
    def_static_fn(
        scope,
        "IdentityProvider",
        "resolve",
        1,
        cb_idp_resolve,
        None,
    );
    {
        let ck = v8::String::new(scope, "MediaSource").unwrap();
        if let Some(c) = global
            .get(scope, ck.into())
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let co: Local<v8::Object> = c.into();
            def_ro_if_missing(
                scope,
                co,
                "canConstructInDedicatedWorker",
                cb_ms_can_construct_worker,
                None,
            );
        }
    }
    def_static_fn(
        scope,
        "RestrictionTarget",
        "fromElement",
        1,
        cb_rt_from_element,
        None,
    );

    // 6. Transports
    let nv = v8::null(scope);
    let empty = v8::String::empty(scope);
    if let Some(p) = proto_of(scope, global, "RTCDtlsTransport") {
        install_ro_const(scope, global, p, "iceTransport", nv.into());
        def_method_if_missing(scope, p, "getRemoteCertificates", 0, cb_ret_empty_arr, None);
    }
    if let Some(p) = proto_of(scope, global, "RTCSctpTransport") {
        install_ro_const(scope, global, p, "transport", nv.into());
        install_ro_const(scope, global, p, "maxChannels", nv.into());
    }
    if let Some(p) = proto_of(scope, global, "RTCEncodedAudioFrame") {
        def_method_if_missing(scope, p, "getMetadata", 0, cb_ret_empty_obj, None);
        def_method_if_missing(scope, p, "toString", 0, cb_obj_to_string, None);
    }
    if let Some(p) = proto_of(scope, global, "RTCStatsReport") {
        for (i, n) in ITER_NAMES.iter().enumerate() {
            let d = v8::Integer::new(scope, i as i32);
            def_method_if_missing(scope, p, n, 0, cb_rtc_stats_iter, Some(d.into()));
        }
    }
    if let Some(p) = proto_of(scope, global, "RTCPeerConnectionIceEvent") {
        def_ro_if_missing(scope, p, "candidate", cb_rtc_ice_candidate_get, None);
    }
    if let Some(p) = proto_of(scope, global, "ServiceWorkerContainer") {
        def_method_if_missing(scope, p, "startMessages", 0, cb_noop_obj, None);
    }
    if let Some(p) = proto_of(scope, global, "WebTransport") {
        install_ro_const(scope, global, p, "protocol", empty.into());
        let d1 = v8::Integer::new(scope, (wm_slot << 4) | 1);
        let d2 = v8::Integer::new(scope, (wm_slot << 4) | 2);
        def_ro_if_missing(
            scope,
            p,
            "incomingUnidirectionalStreams",
            cb_slot_lazy_get,
            Some(d1.into()),
        );
        def_ro_if_missing(
            scope,
            p,
            "incomingBidirectionalStreams",
            cb_slot_lazy_get,
            Some(d2.into()),
        );
    }
    if let Some(p) = proto_of(scope, global, "GPUAdapter") {
        for (kind, name) in [(3, "features"), (4, "limits"), (5, "info")] {
            let d = v8::Integer::new(scope, (wm_slot << 4) | kind);
            def_ro_if_missing(scope, p, name, cb_slot_lazy_get, Some(d.into()));
        }
    }
    if let Some(p) = proto_of(scope, global, "WritableStreamDefaultController") {
        let d = v8::Integer::new(scope, (wm_slot << 4) | 6);
        def_ro_if_missing(scope, p, "signal", cb_slot_lazy_get, Some(d.into()));
    }
    if let Some(p) = proto_of(scope, global, "ViewTransition") {
        let d = v8::Integer::new(scope, (wm_slot << 4) | 7);
        def_ro_if_missing(scope, p, "types", cb_slot_lazy_get, Some(d.into()));
        install_ro_const(scope, global, p, "transitionRoot", nv.into());
        def_method_if_missing(scope, p, "waitUntil", 1, cb_vt_wait_until, None);
    }

    // AudioPlaybackStats / AudioContext.playbackStats
    if let (Some(aps_p), Some(ac_p)) = (
        proto_of(scope, global, "AudioPlaybackStats"),
        proto_of(scope, global, "AudioContext"),
    ) {
        if let (Some(slots_wm), Some(ctx_wm)) = (new_wm(scope, global), new_wm(scope, global)) {
            let slots_idx = alloc_patch_slot(scope, global, slots_wm.into());
            for (i, key) in APS_KEYS.iter().enumerate() {
                let d = v8::Integer::new(scope, (slots_idx << 4) | i as i32);
                def_ro_if_missing(scope, aps_p, key, cb_aps_get, Some(d.into()));
            }
            let s_smi = v8::Integer::new(scope, slots_idx);
            def_method_if_missing(
                scope,
                aps_p,
                "resetLatency",
                0,
                cb_aps_reset_latency,
                Some(s_smi.into()),
            );
            def_method_if_missing(
                scope,
                aps_p,
                "toJSON",
                0,
                cb_aps_to_json,
                Some(s_smi.into()),
            );
            if let Some(helpers) = obj_helpers(scope, global) {
                let ck: Local<Name> = v8::String::new(scope, "constructor").unwrap().into();
                if let Some(cdesc) = get_own_desc(scope, &helpers, aps_p, "constructor") {
                    let cfgk = v8::String::new(scope, "configurable").unwrap();
                    if cdesc
                        .get(scope, cfgk.into())
                        .map(|v| v.boolean_value(scope))
                        .unwrap_or(false)
                    {
                        let _ = aps_p.delete(scope, ck.into());
                        let _ = helpers.def.call(
                            scope,
                            helpers.object.into(),
                            &[aps_p.into(), ck.into(), cdesc.into()],
                        );
                    }
                }
            }
            let tag_sym = v8::Symbol::get_to_string_tag(scope);
            if aps_p.has_own_property(scope, tag_sym.into()) != Some(true) {
                let tv = v8::String::new(scope, "AudioPlaybackStats").unwrap();
                let _ = aps_p.define_own_property(
                    scope,
                    tag_sym.into(),
                    tv.into(),
                    PropertyAttribute::READ_ONLY | PropertyAttribute::DONT_ENUM,
                );
            }
            let pair_idx = alloc_pair_slot(scope, global, slots_wm.into(), ctx_wm.into());
            let pair_smi = v8::Integer::new(scope, pair_idx);
            def_ro_if_missing(
                scope,
                ac_p,
                "playbackStats",
                cb_ac_playback_stats,
                Some(pair_smi.into()),
            );
        }
    }

    if let Some(p) = proto_of(scope, global, "ToggleEvent") {
        install_ro_const(scope, global, p, "source", nv.into());
    }
    if let Some(p) = proto_of(scope, global, "XMLHttpRequest") {
        let d0 = v8::Integer::new(scope, 0);
        let d1 = v8::Integer::new(scope, 1);
        def_method_if_missing(
            scope,
            p,
            "setAttributionReporting",
            1,
            cb_xhr_opened_stub,
            Some(d0.into()),
        );
        def_method_if_missing(
            scope,
            p,
            "setPrivateToken",
            1,
            cb_xhr_opened_stub,
            Some(d1.into()),
        );
    }
}
