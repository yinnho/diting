//! Native WebIDL `navigator_persona` implementation.
//! Replaces `crates/diting_js/js/navigator_persona.js`.
//!
//! Covers:
//! - `Navigator` illegal constructor (subclassable) + Chrome 157 `Navigator.prototype` order
//! - `globalThis.navigator` singleton + `globalThis.__diting_navSet`
//! - `navigator.serviceWorker` (including P7 fetch-checked `register`), `geolocation`,
//!   `sendBeacon`, `locks`, `storage`, `permissions`, `getBattery`, `mediaDevices`, etc.
//! - `Symbol.toStringTag` on `Navigator.prototype` (`'Navigator'`) and `globalThis` (`'Window'`)

use super::navigator_subs::{
    cb_locks_then, cb_sub_method, cb_sw_reg_catch, cb_sw_reg_then, fp_rand, promise_reject,
    promise_resolve,
};
use crate::webidl::core::convert::{new_dom_exception, throw_type_error};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_obj, idx_str, idx_str_lossy, pack_data, priv_get, priv_set, prop_fn,
    prop_obj, prop_str_lossy, set_prop_str, unpack_op, unpack_slot, webidl_cb,
};
use crate::webidl::dom::dom_shims_core::install_hidden_val as def_hidden_prop;
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use v8::Local;

pub(crate) use crate::webidl::core::v8_util::alloc_slot;

pub(crate) use crate::webidl::core::v8_util::get_slot;

pub(crate) use crate::webidl::core::v8_util::mk_i32_fn as mk_fn;

// Anchor updated deterministically by `tools/apply_chrome_target.py` from `chrome-target.toml`.
const DEFAULT_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/157.0.0.0 Safari/537.36";

// State array inside slot:
// 0: __navStore (Object)
// 1: __navLangsKey (String or null)
// 2: __navLangsVal (frozen Array or null)
const ST_STORE: u32 = 0;
const ST_LANGS_KEY: u32 = 1;
const ST_LANGS_VAL: u32 = 2;

#[rustfmt::skip]
const NAV_ATTR_NAMES: &[&str] = &[
    "vendorSub", "productSub", "vendor", "maxTouchPoints", "scheduling", "userActivation",
    "geolocation", "doNotTrack", "webkitTemporaryStorage", "webkitPersistentStorage",
    "windowControlsOverlay", "hardwareConcurrency", "cpuPerformance", "cookieEnabled",
    "appCodeName", "appName", "appVersion", "platform", "product", "userAgent", "language",
    "languages", "onLine", "webdriver", "plugins", "mimeTypes", "pdfViewerEnabled",
    "connection", "bluetooth", "clipboard", "credentials", "keyboard", "managed",
    "mediaDevices", "serviceWorker", "virtualKeyboard", "wakeLock", "deviceMemory",
    "userAgentData", "locks", "storage", "gpu", "login", "ink", "mediaCapabilities",
    "permissions", "devicePosture", "hid", "mediaSession", "presentation", "serial", "usb",
    "xr", "storageBuckets",
];

#[rustfmt::skip]
const NAV_PROTO_ORDER: &[&str] = &[
    "vendorSub", "productSub", "vendor", "maxTouchPoints", "scheduling", "userActivation",
    "geolocation", "doNotTrack", "webkitTemporaryStorage", "webkitPersistentStorage",
    "windowControlsOverlay", "hardwareConcurrency", "cookieEnabled", "appCodeName", "appName",
    "appVersion", "platform", "product", "userAgent", "language", "languages", "onLine",
    "webdriver", "plugins", "mimeTypes", "pdfViewerEnabled", "connection", "getGamepads",
    "javaEnabled", "sendBeacon", "vibrate", "constructor", "cpuPerformance", "bluetooth",
    "clipboard", "credentials", "keyboard", "managed", "mediaDevices", "serviceWorker",
    "virtualKeyboard", "wakeLock", "deviceMemory", "userAgentData", "locks", "storage", "gpu",
    "login", "ink", "mediaCapabilities", "permissions", "devicePosture", "hid", "mediaSession",
    "presentation", "serial", "usb", "xr", "storageBuckets", "canShare", "share",
    "clearAppBadge", "getBattery", "getUserMedia", "requestMIDIAccess",
    "requestMediaKeySystemAccess", "setAppBadge", "webkitGetUserMedia",
    "getInstalledRelatedApps", "registerProtocolHandler", "unregisterProtocolHandler",
];

crate::webidl::core::v8_util::ext_refs!(=>
    cb_navigator_ctor, cb_nav_proto_get, cb_store_dynamic_get, cb_nav_set, cb_nav_method,
    cb_sub_method, cb_sw_reg_then, cb_sw_reg_catch, cb_locks_then,
);

fn is_instance_of(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    val: Local<v8::Value>,
    ctor_name: &str,
) -> bool {
    let Some(obj) = as_obj(val) else {
        return false;
    };
    let Some(ctor) = prop_obj(scope, global, ctor_name) else {
        return false;
    };
    let Some(proto) = prop_obj(scope, ctor, "prototype") else {
        return false;
    };
    let mut cur = obj.get_prototype(scope);
    while let Some(p) = cur {
        if p.is_null() {
            break;
        }
        if crate::webidl::iframe::iframe_proto::proto_matches(scope, p, proto.into()) {
            return true;
        }
        cur = as_obj(p).and_then(|o| o.get_prototype(scope));
    }
    false
}

webidl_cb!(fn cb_navigator_ctor(scope, args) {
    if !args.is_construct_call() {
        throw_type_error(
            scope,
            "Class constructor Navigator cannot be invoked without 'new'",
        );
        return;
    }
    let nt = args.new_target();
    let name = as_obj(nt)
        .and_then(|o| get_prop(scope, o, "name"))
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "?".to_string());
    throw_type_error(
        scope,
        &format!("Failed to construct '{name}': Illegal constructor"),
    );
});

webidl_cb!(fn cb_nav_proto_get(scope, global, args, mut rv) -> Option<()> {
    let nav = get_prop(scope, global, "navigator").unwrap_or_else(|| v8::undefined(scope).into());
    let this = args.this();
    let is_iframe_nav = priv_get(scope, this, b"diting:is_iframe_nav")
        .is_some_and(|v| v.boolean_value(scope));
    if !this.same_value(nav) && !is_iframe_nav {
        throw_type_error(scope, "Illegal invocation");
        return None;
    }
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let idx = unpack_op(packed) as usize;
    let name = NAV_ATTR_NAMES.get(idx)?;
    let st = get_slot(scope, global, slot).and_then(as_arr)?;
    let store = idx_obj(scope, st, ST_STORE)?;
    if *name == "serviceWorker" {
        crate::webidl::worker::service_worker::sync_sw_from_host(scope, global);
    }
    rv_opt(&mut rv, get_prop(scope, store, name));
});

// Dynamic getters installed on __navStore:
// 0: userActivation
// 1: cpuPerformance
// 2: appVersion
// 3: platform
// 4: userAgent
// 5: language
// 6: languages
// 7: webdriver
// 8: plugins
// 9: mimeTypes
// 10: keyboard
// 11: serviceWorker.ready
webidl_cb!(fn cb_store_dynamic_get(scope, args, mut rv) -> Option<()> {
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let slot = unpack_slot(packed);
    let kind = unpack_op(packed);
    let global = scope.get_current_context().global(scope);

    match kind {
        0 => {
            rv_opt(&mut rv, priv_get(scope, global, b"diting#g:userActivation"));
        }
        1 => {
            let n = get_slot(scope, global, slot)
                .and_then(as_arr)
                .and_then(|st| st.get_index(scope, ST_STORE))
                .and_then(as_obj)
                .and_then(|store| get_prop(scope, store, "hardwareConcurrency"))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(f64::NAN);
            let tier = if !n.is_finite() || n <= 0.0 {
                0
            } else if n < 2.0 {
                1
            } else if n <= 4.0 {
                2
            } else if n <= 10.0 {
                3
            } else {
                4
            };
            rv.set_int32(tier);
        }
        2 => {
            let ua = prop_str_lossy(scope, args.this(), "userAgent")
                .unwrap_or_else(|| DEFAULT_UA.to_string());
            let av = ua.replacen("Mozilla/", "", 1);
            rv.set(v8_str(scope, &av).into());
        }
        3 => {
            if let Some(ov) =
                priv_get(scope, global, b"diting#g:platform_override")
                && ov.boolean_value(scope) {
                    rv.set(ov);
                    return None;
                }
            rv_opt(&mut rv, call_global(scope, global, "__ditingPlatformFromUA", &[]));
        }
        4 => {
            if let Some(ua) = priv_get(scope, global, b"diting#g:ua")
                && ua.boolean_value(scope) {
                    rv.set(ua);
                    return None;
                }
            rv.set(v8_str(scope, DEFAULT_UA).into());
        }
        5 => {
            if let Some(list_v) = call_global(scope, global, "__ditingLangList", &[])
                && let Some(arr) = as_arr(list_v) {
                    rv_opt(&mut rv, arr.get_index(scope, 0));
                }
        }
        6 => {
            let st = get_slot(scope, global, slot).and_then(as_arr)?;
            let list_v = call_global(scope, global, "__ditingLangList", &[])?;
            let arr = as_arr(list_v)?;
            let len = arr.length().min(256);
            let mut key_parts = Vec::with_capacity((len as usize).min(32));
            for i in 0..len {
                if scope.is_execution_terminating() {
                    break;
                }
                let s = idx_str_lossy(scope, arr, i).unwrap_or_default();
                key_parts.push(s);
            }
            let key = key_parts.join(",");
            let prev_key = idx_str(scope, st, ST_LANGS_KEY);
            if prev_key.as_deref() != Some(key.as_str()) {
                let copy = v8::Array::new(scope, key_parts.len() as i32);
                for (i, s) in key_parts.iter().enumerate() {
                    let sv = v8_str(scope, s);
                    copy.set_index(scope, i as u32, sv.into());
                }
                if let Some(obj_ctor) = prop_obj(scope, global, "Object")
                    && let Some(freeze) = prop_fn(scope, obj_ctor, "freeze") {
                        let _ = freeze.call(scope, obj_ctor.into(), &[copy.into()]);
                    }
                let kv = v8_str(scope, &key);
                st.set_index(scope, ST_LANGS_KEY, kv.into());
                st.set_index(scope, ST_LANGS_VAL, copy.into());
                rv.set(copy.into());
            } else if let Some(val) = st.get_index(scope, ST_LANGS_VAL) {
                rv.set(val);
            }
        }
        7 => rv.set_bool(false),
        8 => {
            let _ = call_global(scope, global, "__ditingBuildPdfPersona", &[]);
            rv_opt(&mut rv, get_prop(scope, global, "_pluginsInst"));
        }
        9 => {
            let _ = call_global(scope, global, "__ditingBuildPdfPersona", &[]);
            rv_opt(&mut rv, get_prop(scope, global, "_mimeTypesInst"));
        }
        10 => {
            rv_opt(&mut rv, priv_get(scope, global, b"diting#g:keyboard"));
        }
        11 => {
            rv_opt(&mut rv, crate::webidl::worker::service_worker::sw_ready_promise(scope, global));
        }
        _ => {}
    }
});

webidl_cb!(fn cb_nav_set(scope, args) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(0);
    let global = scope.get_current_context().global(scope);
    let st = get_slot(scope, global, slot).and_then(as_arr)?;
    let store = idx_obj(scope, st, ST_STORE)?;
    let k = args.get(0);
    let v = args.get(1);
    if let Ok(kn) =
        Local::<v8::Name>::try_from(k).or_else(|_| k.to_string(scope).map(|s| s.into()).ok_or(()))
    {
        let mut desc = v8::PropertyDescriptor::new_from_value_writable(v, true);
        desc.set_configurable(true);
        desc.set_enumerable(true);
        let _ = store.define_property(scope, kn, &desc);
    }
});

// Top-level Navigator.prototype methods:
// 0: getGamepads() -> []
// 1: javaEnabled() / vibrate() / canShare() -> false
// 2: sendBeacon(url, data)
// 3: share() / getUserMedia() / requestMIDIAccess() -> reject NotAllowedError
// 4: clearAppBadge() / setAppBadge() -> resolve undefined
// 5: getBattery()
// 6: requestMediaKeySystemAccess() -> reject NotSupportedError
// 7: webkitGetUserMedia(cb, err)
// 8: getInstalledRelatedApps() -> resolve []
// 9: registerProtocolHandler() / unregisterProtocolHandler() -> undefined
webidl_cb!(fn cb_nav_method(scope, args, mut rv) {
    let kind = args.data().int32_value(scope).unwrap_or(0);
    let arity_spec: Option<(&str, i32, bool)> = match kind {
        2 => Some(("sendBeacon", 1, false)),
        6 => Some(("requestMediaKeySystemAccess", 2, true)),
        7 => Some(("webkitGetUserMedia", 3, false)),
        9 => Some(("registerProtocolHandler", 2, false)),
        10 => Some(("vibrate", 1, false)),
        11 => Some(("getUserMedia", 3, false)),
        12 => Some(("unregisterProtocolHandler", 2, false)),
        _ => None,
    };
    if let Some((m, min_args, is_promise)) = arity_spec {
        if is_promise {
            if !crate::webidl::finalize::finalize_ladders::check_min_args_promise(
                scope,
                &mut rv,
                args.length(),
                min_args,
                "Navigator",
                m,
            ) {
                return;
            }
        } else if !crate::webidl::finalize::finalize_ladders::check_min_args(
            scope,
            args.length(),
            min_args,
            "Navigator",
            m,
        ) {
            return;
        }
    }
    let global = scope.get_current_context().global(scope);

    match kind {
        0 => rv.set(v8::Array::new(scope, 0).into()),
        1 | 10 => rv.set_bool(false),
        2 => {
            let Some(url_js) = args.get(0).to_string(scope) else {
                return;
            };
            let url_raw = url_js.to_rust_string_lossy(scope);
            let win_opt = crate::webidl::iframe::iframe_win_native::current_realm_win(scope, global)
                .or_else(|| {
                    crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global)
                });
            let base_s = crate::webidl::iframe::iframe_nav::window_base_url(scope, global, win_opt);
            let parsed_abs: Option<(String, String)> = {
                v8::tc_scope!(let tc, scope);
                let uv = v8_str(tc, &url_raw);
                let bv = v8_str(tc, &base_s);
                let u_obj = prop_fn(tc, global, "URL").and_then(|u| {
                    if base_s.contains(':') {
                        u.new_instance(tc, &[uv.into(), bv.into()])
                    } else {
                        u.new_instance(tc, &[uv.into()])
                    }
                });
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                    None
                } else {
                    u_obj.and_then(|u| {
                        let href = get_prop(tc, u, "href")?.to_rust_string_lossy(tc);
                        let proto = get_prop(tc, u, "protocol")?.to_rust_string_lossy(tc);
                        Some((href, proto))
                    })
                }
            };
            let Some((abs_href, proto)) = parsed_abs else {
                throw_type_error(
                    scope,
                    &format!(
                        "Failed to execute 'sendBeacon' on 'Navigator': The URL argument '{url_raw}' is invalid."
                    ),
                );
                return;
            };
            if !proto.eq_ignore_ascii_case("http:") && !proto.eq_ignore_ascii_case("https:") {
                throw_type_error(
                    scope,
                    "Failed to execute 'sendBeacon' on 'Navigator': Beacons are only supported over HTTP(S).",
                );
                return;
            }
            let data = args.get(1);
            let mut body: Local<v8::Value> = if data.is_null_or_undefined() {
                v8_str(scope, "").into()
            } else {
                data
            };
            let mut ct_hdr: Option<&str> = None;
            if data.is_string() {
                ct_hdr = Some("text/plain;charset=UTF-8");
            } else if is_instance_of(scope, global, data, "Blob")
                || is_instance_of(scope, global, data, "URLSearchParams")
                || is_instance_of(scope, global, data, "FormData")
            {
                // fetch handles Content-Type
            } else if data.is_array_buffer() || data.is_array_buffer_view() {
                ct_hdr = Some("application/octet-stream");
            } else if !data.is_null_or_undefined() {
                let s = data.to_rust_string_lossy(scope);
                body = v8_str(scope, &s).into();
                ct_hdr = Some("text/plain;charset=UTF-8");
            } else {
                // data is null/undefined -> body is "" and hdrs is text/plain
                ct_hdr = Some("text/plain;charset=UTF-8");
            }
            let init = v8::Object::new(scope);
            let post_s = v8_str(scope, "POST");
            let nocors_s = v8_str(scope, "no-cors");
            let incl_s = v8_str(scope, "include");
            let true_v = v8::Boolean::new(scope, true);
            set_prop(scope, init, "method", post_s.into());
            set_prop(scope, init, "body", body);
            set_prop(scope, init, "mode", nocors_s.into());
            set_prop(scope, init, "credentials", incl_s.into());
            set_prop(scope, init, "keepalive", true_v.into());
            if let Some(ct) = ct_hdr {
                let hdrs = v8::Object::new(scope);
                set_prop_str(scope, hdrs, "content-type", ct);
                set_prop(scope, init, "headers", hdrs.into());
            }
            let av = v8_str(scope, &abs_href);
            set_prop_str(scope, global, "_initiatorHint", "beacon");
            let fp_opt = call_global(scope, global, "fetch", &[av.into(), init.into()]);
            crate::webidl::security::csp_report::flush_csp_violations(scope, global);
            let nv: Local<v8::Value> = v8::null(scope).into();
            set_prop(scope, global, "_initiatorHint", nv);
            if let Some(fp) = fp_opt
                && let Some(p) = promise_resolve(scope, global, fp)
                    && let Some(po) = as_obj(p)
                        && let Some(cf) = prop_fn(scope, po, "catch") {
                            let noop = mk_fn(scope, crate::webidl::core::v8_util::cb_noop, "", 0, 0);
                            let _ = cf.call(scope, po.into(), &[noop.into()]);
                        }
            rv.set_bool(true);
        }
        3 | 11 => {
            let err = new_dom_exception(scope, "Permission denied.", "NotAllowedError");
            rv_opt(&mut rv, promise_reject(scope, global, err));
        }
        4 => {
            let u = v8::undefined(scope);
            rv_opt(&mut rv, promise_resolve(scope, global, u.into()));
        }
        5 => {
            let proto = prop_obj(scope, global, "BatteryManager")
                .and_then(|c| get_prop(scope, c, "prototype"))
                .unwrap_or_else(|| v8::null(scope).into());
            let bm = v8::Object::with_prototype_and_properties(scope, proto, &[], &[]);
            let k_ch = v8_str(scope, "batteryCharging");
            let ch_v = call_global(scope, global, "_fp", &[k_ch.into()])
                .unwrap_or_else(|| v8::Boolean::new(scope, true).into());
            let is_ch = ch_v.boolean_value(scope);
            let k_lv = v8_str(scope, "batteryLevel");
            let lv_v = call_global(scope, global, "_fp", &[k_lv.into()])
                .unwrap_or_else(|| v8::Number::new(scope, 1.0).into());
            let lv = lv_v.number_value(scope).unwrap_or(1.0);
            let ch_time = if is_ch {
                if lv >= 1.0 {
                    0.0
                } else {
                    ((1.0 - lv) * 5400.0).round().max(60.0)
                }
            } else {
                f64::INFINITY
            };
            let dis_time = if is_ch {
                f64::INFINITY
            } else {
                (3600.0 + fp_rand(scope, global, 250) * 7200.0).floor()
            };
            let ct_v = v8::Number::new(scope, ch_time);
            let dt_v = v8::Number::new(scope, dis_time);
            set_prop(scope, bm, "_charging", ch_v);
            set_prop(scope, bm, "_chargingTime", ct_v.into());
            set_prop(scope, bm, "_dischargingTime", dt_v.into());
            set_prop(scope, bm, "_level", lv_v);
            rv_opt(&mut rv, promise_resolve(scope, global, bm.into()));
        }
        6 => {
            let err = new_dom_exception(scope, "Unsupported key system", "NotSupportedError");
            rv_opt(&mut rv, promise_reject(scope, global, err));
        }
        7 => {
            if let Some(err_cb) = as_fn(args.get(1)) {
                let err = new_dom_exception(scope, "Permission denied.", "NotAllowedError");
                let _ = err_cb.call(scope, global.into(), &[err]);
            }
        }
        8 => {
            let arr = v8::Array::new(scope, 0);
            rv_opt(&mut rv, promise_resolve(scope, global, arr.into()));
        }
        _ => {}
    }
});

fn def_store_getter(
    scope: &mut v8::PinScope<'_, '_>,
    store: Local<v8::Object>,
    name: &str,
    slot: i32,
    kind: i32,
) {
    let g = mk_fn(
        scope,
        cb_store_dynamic_get,
        &format!("get {name}"),
        0,
        pack_data(slot, kind),
    );
    let k = v8_str(scope, name);
    let mut desc = v8::PropertyDescriptor::new_from_get_set(g.into(), v8::undefined(scope).into());
    desc.set_enumerable(true);
    desc.set_configurable(true);
    let _ = store.define_property(scope, k.into(), &desc);
}

fn build_sub_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    methods: &[(&str, i32, i32)],
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    for &(m, arity, kind) in methods {
        let f = mk_fn(scope, cb_sub_method, m, arity, kind);
        set_prop(scope, o, m, f.into());
    }
    o
}

pub fn install_navigator_persona(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let store = v8::Object::new(scope);
    let st = v8::Array::new(scope, 3);
    st.set_index(scope, ST_STORE, store.into());
    let null_v = v8::null(scope);
    st.set_index(scope, ST_LANGS_KEY, null_v.into());
    st.set_index(scope, ST_LANGS_VAL, null_v.into());
    let slot = alloc_slot(scope, global, st.into());

    // Populate __navStore static & dynamic fields
    let empty_s = v8_str(scope, "");
    let psub = v8_str(scope, "20030107");
    let vend = v8_str(scope, "Google Inc.");
    let zero_v = v8::Integer::new(scope, 0);
    let eight_v = v8::Integer::new(scope, 8);
    let true_v = v8::Boolean::new(scope, true);
    let false_v = v8::Boolean::new(scope, false);
    let mozilla_s = v8_str(scope, "Mozilla");
    let netscape_s = v8_str(scope, "Netscape");
    let gecko_s = v8_str(scope, "Gecko");

    set_prop(scope, store, "vendorSub", empty_s.into());
    set_prop(scope, store, "productSub", psub.into());
    set_prop(scope, store, "vendor", vend.into());
    set_prop(scope, store, "maxTouchPoints", zero_v.into());

    let sched = build_sub_obj(scope, &[("isInputPending", 0, 3)]);
    set_prop(scope, store, "scheduling", sched.into());
    def_store_getter(scope, store, "userActivation", slot, 0);

    let geo = build_sub_obj(
        scope,
        &[
            ("getCurrentPosition", 2, 11),
            ("watchPosition", 2, 12),
            ("clearWatch", 0, 0),
        ],
    );
    set_prop(scope, store, "geolocation", geo.into());
    set_prop(scope, store, "doNotTrack", null_v.into());

    let wk_tmp = build_sub_obj(
        scope,
        &[("queryUsageAndQuota", 1, 13), ("requestQuota", 0, 0)],
    );
    let wk_per = build_sub_obj(
        scope,
        &[("queryUsageAndQuota", 1, 13), ("requestQuota", 0, 0)],
    );
    set_prop(scope, store, "webkitTemporaryStorage", wk_tmp.into());
    set_prop(scope, store, "webkitPersistentStorage", wk_per.into());

    let wco = build_sub_obj(
        scope,
        &[
            ("addEventListener", 0, 0),
            ("removeEventListener", 0, 0),
            ("dispatchEvent", 0, 3),
        ],
    );
    set_prop(scope, wco, "visible", false_v.into());
    set_prop(scope, wco, "ontitlebarchange", null_v.into());
    set_prop(scope, store, "windowControlsOverlay", wco.into());

    set_prop(scope, store, "hardwareConcurrency", eight_v.into());
    def_store_getter(scope, store, "cpuPerformance", slot, 1);
    set_prop(scope, store, "cookieEnabled", true_v.into());
    set_prop(scope, store, "appCodeName", mozilla_s.into());
    set_prop(scope, store, "appName", netscape_s.into());
    def_store_getter(scope, store, "appVersion", slot, 2);
    def_store_getter(scope, store, "platform", slot, 3);
    set_prop(scope, store, "product", gecko_s.into());
    def_store_getter(scope, store, "userAgent", slot, 4);
    def_store_getter(scope, store, "language", slot, 5);
    def_store_getter(scope, store, "languages", slot, 6);
    set_prop(scope, store, "onLine", true_v.into());
    def_store_getter(scope, store, "webdriver", slot, 7);
    def_store_getter(scope, store, "plugins", slot, 8);
    def_store_getter(scope, store, "mimeTypes", slot, 9);
    set_prop(scope, store, "pdfViewerEnabled", true_v.into());

    let ni_proto = prop_obj(scope, global, "NetworkInformation")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .unwrap_or_else(|| v8::null(scope).into());
    let conn = v8::Object::with_prototype_and_properties(scope, ni_proto, &[], &[]);
    set_prop(scope, store, "connection", conn.into());

    let bt = build_sub_obj(scope, &[("getAvailability", 0, 4), ("requestDevice", 0, 9)]);
    set_prop(scope, store, "bluetooth", bt.into());
    let clip = build_sub_obj(scope, &[("writeText", 0, 1), ("readText", 0, 6)]);
    set_prop(scope, store, "clipboard", clip.into());
    let creds = build_sub_obj(
        scope,
        &[
            ("get", 0, 5),
            ("create", 0, 5),
            ("store", 0, 1),
            ("preventSilentAccess", 0, 1),
        ],
    );
    set_prop(scope, store, "credentials", creds.into());
    def_store_getter(scope, store, "keyboard", slot, 10);
    let managed = build_sub_obj(scope, &[("getManagedConfiguration", 0, 7)]);
    set_prop(scope, store, "managed", managed.into());
    let md = build_sub_obj(
        scope,
        &[
            ("enumerateDevices", 0, 14),
            ("getUserMedia", 0, 10),
            ("getDisplayMedia", 0, 10),
        ],
    );
    set_prop(scope, store, "mediaDevices", md.into());

    // serviceWorker
    let sw = build_sub_obj(
        scope,
        &[
            ("register", 2, 15),
            ("getRegistrations", 0, 23),
            ("getRegistration", 0, 22),
        ],
    );
    def_store_getter(scope, sw, "ready", slot, 11);
    set_prop(scope, sw, "controller", null_v.into());
    set_prop(scope, store, "serviceWorker", sw.into());

    let vk = build_sub_obj(
        scope,
        &[
            ("show", 0, 0),
            ("hide", 0, 0),
            ("setBoundingRect", 0, 0),
            ("addEventListener", 0, 0),
            ("removeEventListener", 0, 0),
        ],
    );
    let br = v8::Object::new(scope);
    set_prop(scope, br, "x", zero_v.into());
    set_prop(scope, br, "y", zero_v.into());
    set_prop(scope, br, "width", zero_v.into());
    set_prop(scope, br, "height", zero_v.into());
    set_prop(scope, vk, "boundingRect", br.into());
    set_prop(scope, vk, "overlaysContent", false_v.into());
    set_prop(scope, store, "virtualKeyboard", vk.into());

    let wl = build_sub_obj(scope, &[("request", 0, 9)]);
    set_prop(scope, store, "wakeLock", wl.into());
    set_prop(scope, store, "deviceMemory", eight_v.into());

    let ua_proto = prop_obj(scope, global, "NavigatorUAData")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .unwrap_or_else(|| v8::null(scope).into());
    let uad = v8::Object::with_prototype_and_properties(scope, ua_proto, &[], &[]);
    set_prop(scope, store, "userAgentData", uad.into());

    let locks = build_sub_obj(scope, &[("request", 2, 16), ("query", 0, 17)]);
    set_prop(scope, store, "locks", locks.into());
    let stor = build_sub_obj(
        scope,
        &[("estimate", 0, 18), ("persist", 0, 4), ("persisted", 0, 4)],
    );
    set_prop(scope, store, "storage", stor.into());

    let gpu = build_sub_obj(
        scope,
        &[
            ("requestAdapter", 0, 5),
            ("getPreferredCanvasFormat", 0, 19),
        ],
    );
    let wgsl = build_sub_obj(scope, &[("has", 0, 3)]);
    set_prop(scope, wgsl, "size", zero_v.into());
    set_prop(scope, gpu, "wgslLanguageFeatures", wgsl.into());
    set_prop(scope, store, "gpu", gpu.into());

    let login = build_sub_obj(scope, &[("setStatus", 0, 1)]);
    set_prop_str(scope, login, "status", "logged-out");
    set_prop(scope, store, "login", login.into());

    let ink = build_sub_obj(
        scope,
        &[("requestPresenter", 0, 5), ("debouncePresenter", 0, 5)],
    );
    set_prop(scope, store, "ink", ink.into());

    let mc = build_sub_obj(scope, &[("decodingInfo", 0, 20), ("encodingInfo", 0, 20)]);
    set_prop(scope, store, "mediaCapabilities", mc.into());

    let perms = build_sub_obj(scope, &[("query", 1, 21)]);
    set_prop(scope, store, "permissions", perms.into());

    let dp = v8::Object::new(scope);
    set_prop_str(scope, dp, "type", "continuous");
    set_prop(scope, store, "devicePosture", dp.into());

    let hid = build_sub_obj(scope, &[("getDevices", 0, 8), ("requestDevice", 0, 9)]);
    set_prop(scope, store, "hid", hid.into());

    let ms = build_sub_obj(
        scope,
        &[
            ("setActionHandler", 0, 0),
            ("setPositionState", 0, 0),
            ("setCameraActive", 0, 0),
            ("setMicrophoneActive", 0, 0),
        ],
    );
    let none_s = v8_str(scope, "none");
    set_prop(scope, ms, "metadata", null_v.into());
    set_prop(scope, ms, "playbackState", none_s.into());
    set_prop(scope, store, "mediaSession", ms.into());

    let pres = v8::Object::new(scope);
    set_prop(scope, pres, "defaultRequest", null_v.into());
    set_prop(scope, pres, "receiver", null_v.into());
    set_prop(scope, store, "presentation", pres.into());

    let ser = build_sub_obj(scope, &[("getPorts", 0, 8), ("requestPort", 0, 9)]);
    set_prop(scope, store, "serial", ser.into());
    let usb = build_sub_obj(scope, &[("getDevices", 0, 8), ("requestDevice", 0, 9)]);
    set_prop(scope, store, "usb", usb.into());

    let xr = build_sub_obj(
        scope,
        &[
            ("isSessionSupported", 0, 4),
            ("addEventListener", 0, 0),
            ("removeEventListener", 0, 0),
        ],
    );
    set_prop(scope, xr, "ondevicechange", null_v.into());
    set_prop(scope, store, "xr", xr.into());

    let sb = build_sub_obj(
        scope,
        &[
            ("keys", 0, 8),
            ("open", 0, 5),
            ("delete", 0, 4),
            ("persist", 0, 4),
        ],
    );
    set_prop(scope, store, "storageBuckets", sb.into());

    // Construct globalThis.Navigator (subclassable illegal constructor)
    let Some(nav_ctor) = v8::Function::builder_raw(cb_navigator_ctor)
        .length(0)
        .build(scope)
    else {
        return;
    };
    let nname = v8_str(scope, "Navigator");
    nav_ctor.set_name(nname);
    set_prop(scope, global, "Navigator", nav_ctor.into());
    let Some(nav_proto) = prop_obj(scope, nav_ctor.into(), "prototype") else {
        return;
    };

    // Install attribute getters on Navigator.prototype
    for (idx, &attr) in NAV_ATTR_NAMES.iter().enumerate() {
        let g = mk_fn(
            scope,
            cb_nav_proto_get,
            &format!("get {attr}"),
            0,
            pack_data(slot, idx as i32),
        );
        let k = v8_str(scope, attr);
        let mut desc =
            v8::PropertyDescriptor::new_from_get_set(g.into(), v8::undefined(scope).into());
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let _ = nav_proto.define_property(scope, k.into(), &desc);
    }

    // Install methods on Navigator.prototype
    let methods: &[(&str, i32, i32)] = &[
        ("getGamepads", 0, 0),
        ("javaEnabled", 0, 1),
        ("sendBeacon", 2, 2),
        ("vibrate", 0, 10),
        ("canShare", 0, 1),
        ("share", 0, 3),
        ("clearAppBadge", 0, 4),
        ("getBattery", 0, 5),
        ("getUserMedia", 0, 11),
        ("requestMIDIAccess", 0, 3),
        ("requestMediaKeySystemAccess", 0, 6),
        ("setAppBadge", 0, 4),
        ("webkitGetUserMedia", 2, 7),
        ("getInstalledRelatedApps", 0, 8),
        ("registerProtocolHandler", 0, 9),
        ("unregisterProtocolHandler", 0, 12),
    ];
    for &(m, arity, kind) in methods {
        let f = mk_fn(scope, cb_nav_method, m, arity, kind);
        let k = v8_str(scope, m);
        let mut desc = v8::PropertyDescriptor::new_from_value_writable(f.into(), true);
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let _ = nav_proto.define_property(scope, k.into(), &desc);
    }

    // Symbol.toStringTag on Navigator.prototype and globalThis
    let sym_tag = v8::Symbol::get_to_string_tag(scope);
    let nav_tag = v8_str(scope, "Navigator");
    let win_tag = v8_str(scope, "Window");
    let _ = call_global(
        scope,
        global,
        "__def",
        &[nav_proto.into(), sym_tag.into(), nav_tag.into()],
    );
    let _ = call_global(
        scope,
        global,
        "__def",
        &[global.into(), sym_tag.into(), win_tag.into()],
    );

    // globalThis.navigator singleton + private navSet
    let nav_inst = v8::Object::with_prototype_and_properties(scope, nav_proto.into(), &[], &[]);
    set_prop(scope, global, "navigator", nav_inst.into());
    let nav_set_fn = mk_fn(scope, cb_nav_set, "navSet", 2, slot);
    priv_set(scope, global, b"diting#g:navSet", nav_set_fn.into());

    // Exact Chrome 157 prototype key order via __ditingReorderProto
    let order_arr = v8::Array::new(scope, NAV_PROTO_ORDER.len() as i32);
    for (i, &k) in NAV_PROTO_ORDER.iter().enumerate() {
        let kv = v8_str(scope, k);
        order_arr.set_index(scope, i as u32, kv.into());
    }
    let _ = call_global(
        scope,
        global,
        "__ditingReorderProto",
        &[nav_proto.into(), order_arr.into()],
    );

    // Mark native on the navigator cluster (matches navigator_persona.js lines 381-392)
    let mark_paths: &[&[&str]] = &[
        &["getBattery"],
        &["getGamepads"],
        &["sendBeacon"],
        &["javaEnabled"],
        &["geolocation", "getCurrentPosition"],
        &["geolocation", "watchPosition"],
        &["serviceWorker", "register"],
        &["serviceWorker", "addEventListener"],
        &["serviceWorker", "removeEventListener"],
        &["serviceWorker", "dispatchEvent"],
        &["serviceWorker", "getRegistration"],
        &["permissions", "query"],
        &["credentials", "get"],
        &["storage", "estimate"],
        &["storage", "persist"],
        &["storage", "persisted"],
    ];
    for path in mark_paths {
        let mut cur: Local<v8::Value> = nav_inst.into();
        for &seg in *path {
            let Some(obj) = as_obj(cur) else {
                cur = v8::undefined(scope).into();
                break;
            };
            cur = get_prop(scope, obj, seg).unwrap_or_else(|| v8::undefined(scope).into());
        }
        if cur.is_function() {
            let _ = crate::webidl::core::v8_util::priv_call(
                scope,
                global,
                b"diting#g:markNative",
                &[cur],
            );
        }
    }

    // Preserve `_markNative` hidden export if not already present on globalThis
    if let Some(mk) = crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:markNative")
    {
        def_hidden_prop(scope, global, "_markNative", mk);
    }
}
