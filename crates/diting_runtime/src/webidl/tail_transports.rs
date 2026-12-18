//! Native Rust implementation of `tail_members.js` statics & transports (Phase D1b):
//! `HTMLScriptElement.supports`, `BluetoothUUID`, `IdentityProvider`, `MediaSource`,
//! `RestrictionTarget`, WebRTC/WebTransport/GPU/ViewTransition/XHR, `AudioPlaybackStats`,
//! plus shared branded constant & WeakMap getter callbacks.

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::convert::{
    illegal_invocation as illegal, new_dom_exception, throw_dom_exception, throw_type_error as fail,
};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::htmlelement_api::has_own;
use super::tail_dom_canvas::{
    alloc_pair_slot, alloc_patch_slot, alloc_tuple_slot, as_obj, cb_enter, cb_noop, check_brand,
    check_obj, def_m_i32, def_ro_const_unchecked, def_ro_i32, define_method_on,
    ensure_to_string_tag, get_fn, install_ro_const, new_wm, obj_create_proto, proto_of,
    reject_type_err, require_args, seat_ctor_last, wm_get_obj,
};
use super::tail_media_css::def_slot_lazy;
use super::v8_util::{ctx_obj, read_slot_arr, read_slot_obj, rejected_promise};
use super::value_families::is_instance_of_global;
use v8::{FunctionCallbackInfo, Local};

pub(crate) fn tail_transports_external_refs() -> [RawCb; 6] {
    [
        cb_brand_ro_const,
        cb_wm_get,
        cb_bt_uuid,
        cb_tail_static,
        cb_transport_misc,
        cb_aps_op,
    ]
}

// ---------------------------------------------------------------------------
// Shared branded constant & WeakMap slot getters (used across tail_*.rs)
// ---------------------------------------------------------------------------

pub(super) fn def_brand_ro_const(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    cn: &str,
    name: &str,
    val: Local<v8::Value>,
) {
    if let Some(p) = proto_of(scope, global, cn) {
        let cns = v8_str(scope, cn);
        let slot = alloc_pair_slot(scope, global, cns.into(), val);
        def_ro_i32(scope, p, name, cb_brand_ro_const, slot);
    }
}

pub(super) fn def_brand_method_const(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    cn: &str,
    name: &str,
    len: i32,
    val: Local<v8::Value>,
) {
    if let Some(p) = proto_of(scope, global, cn) {
        let cns = v8_str(scope, cn);
        let slot = alloc_pair_slot(scope, global, cns.into(), val);
        def_m_i32(scope, p, name, len, cb_brand_ro_const, slot);
    }
}

pub(super) fn def_wm_ro(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    proto: Local<v8::Object>,
    name: &str,
    wm: Local<v8::Object>,
    key: Option<&str>,
    brand: Option<&str>,
) {
    let kv: Local<v8::Value> = match key {
        Some(k) => v8_str(scope, k).into(),
        None => v8::null(scope).into(),
    };
    let bv: Local<v8::Value> = match brand {
        Some(b) => v8_str(scope, b).into(),
        None => v8::null(scope).into(),
    };
    let slot = alloc_tuple_slot(scope, global, &[wm.into(), kv, bv]);
    def_ro_i32(scope, proto, name, cb_wm_get, slot);
}

unsafe extern "C" fn cb_brand_ro_const(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let Some(pair) = read_slot_arr(scope, global, idx) else {
        return;
    };
    let cn = pair
        .get_index(scope, 0)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if check_brand(scope, global, args.this().into(), &cn) {
        if let Some(val) = pair.get_index(scope, 1) {
            rv.set(val);
        }
    }
}

unsafe extern "C" fn cb_wm_get(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let idx = args.data().int32_value(scope).unwrap_or(-1);
    let Some(cfg) = read_slot_arr(scope, global, idx) else {
        illegal(scope);
        return;
    };
    if let Some(brand) = cfg.get_index(scope, 2).filter(|v| v.is_string()) {
        let bstr = brand.to_rust_string_lossy(scope);
        if !check_brand(scope, global, args.this().into(), &bstr) {
            return;
        }
    }
    let Some(val) = ctx_obj(scope, cfg, 0)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .filter(|v| !v.is_undefined())
    else {
        illegal(scope);
        return;
    };
    if let Some(key) = cfg.get_index(scope, 1).filter(|v| v.is_string()) {
        let Some(rec) = as_obj(val) else {
            illegal(scope);
            return;
        };
        if let Some(out) = rec.get(scope, key) {
            rv.set(out);
        }
    } else {
        rv.set(val);
    }
}

// ---------------------------------------------------------------------------
// 1. Statics (HTMLScriptElement, BluetoothUUID, IdentityProvider, RestrictionTarget)
// ---------------------------------------------------------------------------

fn is_lower_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, &c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_digit() || (b'a'..=b'f').contains(&c)
            }
        })
}

const BT_METHODS: [&str; 4] = [
    "canonicalUUID",
    "getService",
    "getCharacteristic",
    "getDescriptor",
];

unsafe extern "C" fn cb_bt_uuid(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv);
    let kind = args.data().int32_value(scope).unwrap_or(0) as usize;
    let m = BT_METHODS.get(kind).copied().unwrap_or("canonicalUUID");
    if !require_args(scope, &args, 1, m, "BluetoothUUID") {
        return;
    }
    let alias = args.get(0);
    let numeric = if kind == 0 {
        let n = alias.number_value(scope).unwrap_or(f64::NAN);
        (n.is_finite() && n >= 0.0 && n <= f64::from(u32::MAX) && n.fract() == 0.0)
            .then_some(n as u32)
    } else if alias.is_number() {
        let n = alias.number_value(scope).unwrap_or(0.0);
        Some(if n.is_finite() {
            (n.trunc() as i64) as u32
        } else {
            0
        })
    } else {
        None
    };
    if let Some(u) = numeric {
        rv.set(v8_str(scope, &format!("{u:08x}-0000-1000-8000-00805f9b34fb")).into());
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

// 0=HTMLScriptElement.supports, 1=IdentityProvider.getUserInfo,
// 2=IdentityProvider.resolve, 3=RestrictionTarget.fromElement
unsafe extern "C" fn cb_tail_static(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    match args.data().int32_value(scope).unwrap_or(-1) {
        0 => {
            if !require_args(scope, &args, 1, "supports", "HTMLScriptElement") {
                return;
            }
            if let Some(ts) = args.get(0).to_string(scope) {
                let ok = matches!(
                    ts.to_rust_string_lossy(scope).as_str(),
                    "classic" | "module" | "importmap" | "speculationrules"
                );
                rv.set(v8::Boolean::new(scope, ok).into());
            }
        }
        1 => {
            let p = if args.length() < 1 {
                reject_type_err(
                    scope,
                    "Failed to execute 'getUserInfo' on 'IdentityProvider': 1 argument required, but only 0 present.",
                )
            } else {
                let exc = new_dom_exception(
                    scope,
                    "Failed to execute getUserInfo: not signed in",
                    "NetworkError",
                );
                rejected_promise(scope, exc)
            };
            if let Some(p) = p {
                rv.set(p);
            }
        }
        2 => {
            let _ = require_args(scope, &args, 1, "resolve", "IdentityProvider");
        }
        3 => {
            let p = if args.length() < 1 {
                reject_type_err(
                    scope,
                    "Failed to execute 'fromElement' on 'RestrictionTarget': 1 argument required, but only 0 present.",
                )
            } else if is_instance_of_global(scope, global, args.get(0), "Element") {
                let Some(resolver) = v8::PromiseResolver::new(scope) else {
                    return;
                };
                let inst = proto_of(scope, global, "RestrictionTarget")
                    .and_then(|p| obj_create_proto(scope, p))
                    .unwrap_or_else(|| v8::Object::new(scope));
                resolver.resolve(scope, inst.into());
                Some(resolver.get_promise(scope).into())
            } else {
                reject_type_err(
                    scope,
                    "Failed to execute 'fromElement' on 'RestrictionTarget': parameter 1 is not of type 'Element'.",
                )
            };
            if let Some(p) = p {
                rv.set(p);
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// 2. Transports, Misc Prototypes & AudioPlaybackStats
// ---------------------------------------------------------------------------

const ITER_NAMES: [&str; 3] = ["entries", "keys", "values"];

// 0=[], 1={}, 2=Object.toString, 3..=5=RTCStatsReport iterators,
// 6=RTCPeerConnectionIceEvent.candidate, 7=noop_obj, 8=ViewTransition.waitUntil,
// 9/10=XMLHttpRequest.{setAttributionReporting,setPrivateToken}
unsafe extern "C" fn cb_transport_misc(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let this = args.this();
    if !check_obj(scope, this.into()) {
        return;
    }
    let kind = args.data().int32_value(scope).unwrap_or(-1);
    match kind {
        0 => rv.set(v8::Array::new(scope, 0).into()),
        1 => rv.set(v8::Object::new(scope).into()),
        2 => {
            if let Some(s) = proto_of(scope, global, "Object")
                .and_then(|op| get_fn(scope, op, "toString"))
                .and_then(|tf| tf.call(scope, this.into(), &[]))
            {
                rv.set(s);
            }
        }
        3..=5 => {
            let name = ITER_NAMES[(kind - 3) as usize];
            let res = if is_instance_of_global(scope, global, this.into(), "Map") {
                proto_of(scope, global, "Map")
                    .and_then(|mp| get_fn(scope, mp, name))
                    .and_then(|f| f.call(scope, this.into(), &[]))
            } else {
                let arr = v8::Array::new(scope, 0);
                call_method(scope, arr.into(), name, &[])
            };
            if let Some(res) = res {
                rv.set(res);
            }
        }
        6 => {
            let val = get_prop(scope, this, "_candidate")
                .filter(|v| !v.is_undefined())
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(val);
        }
        7 => {}
        8 => {
            let _ = require_args(scope, &args, 1, "waitUntil", "ViewTransition");
        }
        9 | 10 => {
            let n = if kind == 9 {
                "setAttributionReporting"
            } else {
                "setPrivateToken"
            };
            if !require_args(scope, &args, 1, n, "XMLHttpRequest") {
                return;
            }
            if get_prop(scope, this, "readyState")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1)
                != 1
            {
                throw_dom_exception(
                    scope,
                    &format!("Failed to execute '{n}' on 'XMLHttpRequest': The object's state must be OPENED."),
                    "InvalidStateError",
                );
            }
        }
        _ => {}
    }
}

const APS_KEYS: [&str; 6] = [
    "underrunDuration",
    "underrunEvents",
    "totalDuration",
    "averageLatency",
    "minimumLatency",
    "maximumLatency",
];

// Data = (slot << 4) | op:
// 0..=5 AudioPlaybackStats getters, 6 resetLatency, 7 toJSON, 8 AudioContext.playbackStats
unsafe extern "C" fn cb_aps_op(info: *const FunctionCallbackInfo) {
    cb_enter!(info => scope, args, rv, global);
    let packed = args.data().int32_value(scope).unwrap_or(-1);
    let slot = packed >> 4;
    let op = (packed & 0xf) as usize;
    let this = args.this();
    if op == 8 {
        if !check_brand(scope, global, this.into(), "AudioContext") {
            return;
        }
        let Some(pair) = read_slot_arr(scope, global, slot) else {
            return;
        };
        let (Some(slots_wm), Some(ctx_wm)) = (ctx_obj(scope, pair, 0), ctx_obj(scope, pair, 1))
        else {
            return;
        };
        if let Some(existing) = wm_get(scope, ctx_wm, this.into()).filter(|v| !v.is_undefined()) {
            rv.set(existing);
            return;
        }
        let Some(obj) =
            proto_of(scope, global, "AudioPlaybackStats").and_then(|p| obj_create_proto(scope, p))
        else {
            return;
        };
        let rec = v8::Object::new(scope);
        let z = v8::Integer::new(scope, 0);
        for key in APS_KEYS {
            set_prop(scope, rec, key, z.into());
        }
        wm_set(scope, slots_wm, obj.into(), rec.into());
        wm_set(scope, ctx_wm, this.into(), obj.into());
        rv.set(obj.into());
        return;
    }
    let Some(rec) =
        read_slot_obj(scope, global, slot).and_then(|wm| wm_get_obj(scope, wm, this.into()))
    else {
        illegal(scope);
        return;
    };
    match op {
        0..=5 => {
            if let Some(v) = get_prop(scope, rec, APS_KEYS[op]) {
                rv.set(v);
            }
        }
        6 => {
            let z = v8::Integer::new(scope, 0);
            for key in &APS_KEYS[3..6] {
                set_prop(scope, rec, key, z.into());
            }
        }
        7 => {
            let out = v8::Object::new(scope);
            for key in APS_KEYS {
                if let Some(v) = get_prop(scope, rec, key) {
                    set_prop(scope, out, key, v);
                }
            }
            rv.set(out.into());
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Installer
// ---------------------------------------------------------------------------

pub(super) fn install_tail_transports(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    wm: Local<v8::Object>,
) {
    let wm_slot = alloc_patch_slot(scope, global, wm.into());

    for (i, m) in BT_METHODS.iter().enumerate() {
        if let Some(c) = get_fn(scope, global, "BluetoothUUID") {
            let co: Local<v8::Object> = c.into();
            if !has_own(scope, co, m) {
                let d = v8::Integer::new(scope, i as i32);
                define_method_on(scope, co, m, cb_bt_uuid, 1, Some(d.into()));
            }
        }
    }
    for &(cn, name, len, cb, data) in &[
        (
            "HTMLScriptElement",
            "supports",
            1,
            cb_tail_static as RawCb,
            Some(0),
        ),
        ("IdentityProvider", "close", 0, cb_noop as RawCb, None),
        (
            "IdentityProvider",
            "getUserInfo",
            1,
            cb_tail_static as RawCb,
            Some(1),
        ),
        (
            "IdentityProvider",
            "resolve",
            1,
            cb_tail_static as RawCb,
            Some(2),
        ),
        (
            "RestrictionTarget",
            "fromElement",
            1,
            cb_tail_static as RawCb,
            Some(3),
        ),
    ] {
        if let Some(c) = get_fn(scope, global, cn) {
            let co: Local<v8::Object> = c.into();
            if !has_own(scope, co, name) {
                let d = data.map(|i| v8::Integer::new(scope, i).into());
                define_method_on(scope, co, name, cb, len, d);
            }
        }
    }
    if let Some(c) = get_fn(scope, global, "MediaSource") {
        let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
        def_ro_const_unchecked(scope, global, c.into(), "canConstructInDedicatedWorker", tv);
    }

    let nv: Local<v8::Value> = v8::null(scope).into();
    let empty: Local<v8::Value> = v8::String::empty(scope).into();
    for &(cn, name, is_empty) in &[
        ("RTCDtlsTransport", "iceTransport", false),
        ("RTCSctpTransport", "transport", false),
        ("RTCSctpTransport", "maxChannels", false),
        ("WebTransport", "protocol", true),
        ("ViewTransition", "transitionRoot", false),
        ("ToggleEvent", "source", false),
    ] {
        if let Some(p) = proto_of(scope, global, cn) {
            install_ro_const(scope, global, p, name, if is_empty { empty } else { nv });
        }
    }
    for &(cn, name, kind) in &[
        ("WebTransport", "incomingUnidirectionalStreams", 1),
        ("WebTransport", "incomingBidirectionalStreams", 2),
        ("GPUAdapter", "features", 3),
        ("GPUAdapter", "limits", 4),
        ("GPUAdapter", "info", 5),
        ("WritableStreamDefaultController", "signal", 6),
        ("ViewTransition", "types", 7),
    ] {
        if let Some(p) = proto_of(scope, global, cn) {
            def_slot_lazy(scope, p, name, wm_slot, kind);
        }
    }
    for &(cn, name, len, kind) in &[
        ("RTCDtlsTransport", "getRemoteCertificates", 0, 0),
        ("RTCEncodedAudioFrame", "getMetadata", 0, 1),
        ("RTCEncodedAudioFrame", "toString", 0, 2),
        ("RTCStatsReport", "entries", 0, 3),
        ("RTCStatsReport", "keys", 0, 4),
        ("RTCStatsReport", "values", 0, 5),
        ("ServiceWorkerContainer", "startMessages", 0, 7),
        ("ViewTransition", "waitUntil", 1, 8),
        ("XMLHttpRequest", "setAttributionReporting", 1, 9),
        ("XMLHttpRequest", "setPrivateToken", 1, 10),
    ] {
        if let Some(p) = proto_of(scope, global, cn) {
            def_m_i32(scope, p, name, len, cb_transport_misc, kind);
        }
    }
    if let Some(p) = proto_of(scope, global, "RTCPeerConnectionIceEvent") {
        def_ro_i32(scope, p, "candidate", cb_transport_misc, 6);
    }

    if let (Some(aps_p), Some(ac_p)) = (
        proto_of(scope, global, "AudioPlaybackStats"),
        proto_of(scope, global, "AudioContext"),
    ) {
        if let (Some(slots_wm), Some(ctx_wm)) = (new_wm(scope, global), new_wm(scope, global)) {
            let slots_idx = alloc_patch_slot(scope, global, slots_wm.into());
            for (i, key) in APS_KEYS.iter().enumerate() {
                def_ro_i32(scope, aps_p, key, cb_aps_op, (slots_idx << 4) | i as i32);
            }
            for (op, name) in [(6, "resetLatency"), (7, "toJSON")] {
                def_m_i32(scope, aps_p, name, 0, cb_aps_op, (slots_idx << 4) | op);
            }
            seat_ctor_last(scope, global, aps_p);
            ensure_to_string_tag(scope, aps_p, "AudioPlaybackStats");
            let pair_idx = alloc_pair_slot(scope, global, slots_wm.into(), ctx_wm.into());
            def_ro_i32(scope, ac_p, "playbackStats", cb_aps_op, (pair_idx << 4) | 8);
        }
    }
}
