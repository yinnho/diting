//! Phase D1n-3a: Native PerformanceEntry hierarchy, EventCounts, and PerformanceObserver
//! (`performance.js` part 1).
//!
//! All per-instance state is stored in WeakMaps in `__diting_patch_slots` so instances have
//! zero own properties (`Object.getOwnPropertyNames(entry) === []`) without relying on
//! `INTERNAL_NAMES` hiding.

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::{
    alloc_patch_slot, make_native_fn, new_weak_map, read_patch_slot, wm_get, wm_set, RawCb,
};
use super::value_families::{build_iface, build_sub_iface, seal_iface};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(super) const ST_ENTRY_WM: u32 = 0;
pub(super) const ST_POEL_WM: u32 = 1;
pub(super) const ST_PO_WM: u32 = 2;
pub(super) const ST_PO_LIVE: u32 = 3;
pub(super) const ST_PO_SCHED: u32 = 4;
pub(super) const ST_PO_KICK_FN: u32 = 5;
pub(super) const ST_RT_TOKEN: u32 = 6;
pub(super) const ST_PERF_LAST: u32 = 7;
pub(super) const ST_PERF_NOISE: u32 = 8;
pub(super) const ST_PERF_INIT: u32 = 9;
pub(super) const ST_SUPPORTED_TYPES: u32 = 10;
pub(super) const ST_DROPPED_MAP: u32 = 11;
pub(super) const ST_PST_WM: u32 = 12;
pub(super) const ST_LEN: i32 = 13;

pub(super) const RESERVED_TIMING_ATTRS: [&str; 21] = [
    "navigationStart",
    "unloadEventStart",
    "unloadEventEnd",
    "redirectStart",
    "redirectEnd",
    "fetchStart",
    "domainLookupStart",
    "domainLookupEnd",
    "connectStart",
    "connectEnd",
    "secureConnectionStart",
    "requestStart",
    "responseStart",
    "responseEnd",
    "domLoading",
    "domInteractive",
    "domContentLoadedEventStart",
    "domContentLoadedEventEnd",
    "domComplete",
    "loadEventStart",
    "loadEventEnd",
];

pub(super) fn is_window_global(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    get_prop(scope, global, "Window").is_some_and(|v| v.is_function())
        && get_prop(scope, global, "window").is_some_and(|w| w.strict_equals(global.into()))
}

pub(super) fn bump_dropped_count(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    etype: &str,
    delta: u32,
) {
    if delta == 0 {
        return;
    }
    let Some(map) = st
        .get_index(scope, ST_DROPPED_MAP)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let cur = get_prop(scope, map, etype)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let next = v8::Integer::new_from_unsigned(scope, cur.saturating_add(delta));
    set_prop(scope, map, etype, next.into());
}

pub(super) fn get_dropped_count(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    etype: &str,
) -> u32 {
    st.get_index(scope, ST_DROPPED_MAP)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|map| get_prop(scope, map, etype))
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
}

pub(super) fn parse_mark_options<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    opts_val: Local<'_, v8::Value>,
    default_start: f64,
    ctx_msg: &str,
) -> Option<(f64, Option<Local<'s, v8::Value>>)> {
    if is_window_global(scope, global) && RESERVED_TIMING_ATTRS.contains(&name) {
        super::convert::throw_dom_exception(
            scope,
            &format!("{ctx_msg}: '{name}' is part of the PerformanceTiming interface, and cannot be used as a mark name."),
            "SyntaxError",
        );
        return None;
    }
    let mut start_t = default_start;
    let mut detail: Option<Local<'s, v8::Value>> = None;
    if !opts_val.is_null_or_undefined() {
        if !opts_val.is_object() && !opts_val.is_function() {
            throw_type_err(
                scope,
                &format!("{ctx_msg}: The provided value is not of type 'PerformanceMarkOptions'."),
            );
            return None;
        }
        let opts = Local::<v8::Object>::try_from(opts_val).ok()?;
        let st_v = {
            let k = v8_str(scope, "startTime");
            opts.get(scope, k.into())?
        };
        if !st_v.is_undefined() {
            let n = super::convert::double(scope, st_v, ctx_msg)?;
            if n < 0.0 {
                throw_type_err(
                    scope,
                    &format!("{ctx_msg}: PerformanceMark startTime cannot be negative."),
                );
                return None;
            }
            start_t = n;
        }
        let det_v = {
            let k = v8_str(scope, "detail");
            opts.get(scope, k.into())?
        };
        if !det_v.is_undefined() {
            let cloned = super::clone_worker_d1h::structured_clone_value(scope, global, det_v)?;
            detail = Some(cloned);
        }
    }
    Some((start_t, detail))
}

pub(crate) const SUPPORTED_ENTRY_TYPES: [&str; 15] = [
    "element",
    "event",
    "first-input",
    "interaction-contentful-paint",
    "largest-contentful-paint",
    "layout-shift",
    "long-animation-frame",
    "longtask",
    "mark",
    "measure",
    "navigation",
    "paint",
    "resource",
    "soft-navigation",
    "visibility-state",
];

pub(crate) fn perf_entries_external_refs() -> [RawCb; 12] {
    [
        cb_pe_ctor,
        cb_pe_acc,
        cb_pe_to_json,
        cb_prt_ctor,
        cb_prt_acc,
        cb_prt_to_json,
        cb_pmark_ctor,
        cb_pmeas_ctor,
        cb_ppaint_ctor,
        cb_pnav_ctor,
        cb_pnav_acc,
        cb_pnav_to_json,
    ]
}

pub(super) fn read_st<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    slot_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    let v = read_patch_slot(scope, slot_val)?;
    Local::<v8::Array>::try_from(v).ok()
}

pub(super) fn read_op_st<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    data: Local<'_, v8::Value>,
) -> Option<(Local<'s, v8::Array>, i32)> {
    let pair = read_patch_slot(scope, data).and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let st_slot = pair.get_index(scope, 0)?;
    let op = pair.get_index(scope, 1)?.int32_value(scope)?;
    let st = read_st(scope, global, st_slot)?;
    Some((st, op))
}

pub(super) use super::v8_util::mk_op;

pub(super) use super::convert::throw_type_error as throw_type_err;

pub(super) fn throw_illegal_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    args: &FunctionCallbackArguments<'_>,
    fallback: &str,
) {
    let nt = args.new_target();
    let name = if let Ok(obj) = Local::<v8::Object>::try_from(nt) {
        get_prop(scope, obj, "name")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| fallback.to_string())
    } else {
        "?".to_string()
    };
    throw_type_err(
        scope,
        &format!("Failed to construct '{name}': Illegal constructor"),
    );
}

fn entry_wm<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    st.get_index(scope, ST_ENTRY_WM)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn entry_bag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let wm = entry_wm(scope, st)?;
    wm_get(scope, wm, this).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

#[allow(clippy::too_many_arguments)] // internal PerformanceEntry bag initializer across 5 subclasses
fn store_entry_bag(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    obj: Local<'_, v8::Object>,
    name: Local<'_, v8::Value>,
    entry_type: &str,
    start_time: f64,
    duration: f64,
    detail: Option<Local<'_, v8::Value>>,
    prt: Option<Local<'_, v8::Object>>,
) {
    let Some(wm) = entry_wm(scope, st) else {
        return;
    };
    let bag = v8::Object::new(scope);
    set_prop(scope, bag, "name", name);
    let tv = v8_str(scope, entry_type);
    set_prop(scope, bag, "entryType", tv.into());
    let sv = v8::Number::new(scope, start_time);
    set_prop(scope, bag, "startTime", sv.into());
    let dv = v8::Number::new(scope, duration);
    set_prop(scope, bag, "duration", dv.into());
    let det = detail.unwrap_or_else(|| v8::null(scope).into());
    set_prop(scope, bag, "detail", det);
    if let Some(rec) = prt {
        set_prop(scope, bag, "prt", rec.into());
    }
    wm_set(scope, wm, obj.into(), bag.into());
}

pub(super) fn object_create_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    iface: &str,
) -> Option<Local<'s, v8::Object>> {
    let proto = get_prop(scope, global, iface)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))?;
    let oc =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    call_method(scope, oc, "create", &[proto]).and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn mint_mark<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    name: &str,
    start_time: f64,
    detail: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Object>> {
    let obj = object_create_proto(scope, global, "PerformanceMark")?;
    let nv = v8_str(scope, name);
    store_entry_bag(
        scope,
        st,
        obj,
        nv.into(),
        "mark",
        start_time,
        0.0,
        detail,
        None,
    );
    Some(obj)
}

pub(super) fn mint_measure<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    name: &str,
    start_time: f64,
    duration: f64,
    detail: Option<Local<'_, v8::Value>>,
) -> Option<Local<'s, v8::Object>> {
    let obj = object_create_proto(scope, global, "PerformanceMeasure")?;
    let nv = v8_str(scope, name);
    store_entry_bag(
        scope,
        st,
        obj,
        nv.into(),
        "measure",
        start_time,
        duration,
        detail,
        None,
    );
    Some(obj)
}

pub(super) fn mint_paint<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    name: &str,
    start_time: f64,
) -> Option<Local<'s, v8::Object>> {
    let obj = object_create_proto(scope, global, "PerformancePaintTiming")?;
    let nv = v8_str(scope, name);
    store_entry_bag(
        scope,
        st,
        obj,
        nv.into(),
        "paint",
        start_time,
        0.0,
        None,
        None,
    );
    Some(obj)
}

pub(super) fn mint_resource<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    rec: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let obj = object_create_proto(scope, global, "PerformanceResourceTiming")?;
    let name = get_prop(scope, rec, "name").unwrap_or_else(|| v8_str(scope, "").into());
    let start = get_prop(scope, rec, "startTime")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let dur = get_prop(scope, rec, "duration")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    store_entry_bag(
        scope,
        st,
        obj,
        name,
        "resource",
        start,
        dur,
        None,
        Some(rec),
    );
    Some(obj)
}

pub(super) fn mint_nav<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    name: &str,
    duration: f64,
    rec: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let obj = object_create_proto(scope, global, "PerformanceNavigationTiming")?;
    let nv = v8_str(scope, name);
    set_prop(scope, rec, "name", nv.into());
    let z = v8::Number::new(scope, 0.0);
    set_prop(scope, rec, "startTime", z.into());
    let dv = v8::Number::new(scope, duration);
    set_prop(scope, rec, "duration", dv.into());
    let it = v8_str(scope, "navigation");
    set_prop(scope, rec, "initiatorType", it.into());
    store_entry_bag(
        scope,
        st,
        obj,
        nv.into(),
        "navigation",
        0.0,
        duration,
        None,
        Some(rec),
    );
    Some(obj)
}

unsafe extern "C" fn cb_pe_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_err(
            scope,
            "Failed to construct 'PerformanceEntry': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    throw_illegal_ctor(scope, &args, "PerformanceEntry");
}

unsafe extern "C" fn cb_pe_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some((st, op)) = read_op_st(scope, global, args.data()) else {
        return;
    };
    let Some(bag) = entry_bag(scope, st, args.this().into()) else {
        throw_type_err(scope, "Illegal invocation");
        return;
    };
    if op == 4 {
        let nid = if is_window_global(scope, global) {
            1
        } else {
            0
        };
        rv.set(v8::Integer::new(scope, nid).into());
        return;
    }
    let key = match op {
        0 => "name",
        1 => "entryType",
        2 => "startTime",
        3 => "duration",
        5 => "detail",
        _ => return,
    };
    if let Some(v) = get_prop(scope, bag, key) {
        rv.set(v);
    }
}

fn pe_to_json_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    let bag = entry_bag(scope, st, this.into());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    for k in ["name", "entryType", "startTime", "duration"] {
        let v = bag.and_then(|b| get_prop(scope, b, k)).unwrap_or(undef);
        set_prop(scope, o, k, v);
    }
    let nid =
        get_prop(scope, this, "navigationId").unwrap_or_else(|| v8::Integer::new(scope, 1).into());
    set_prop(scope, o, "navigationId", nid);
    if let Some(b) = bag {
        if let Some(det) = get_prop(scope, b, "detail") {
            if !det.is_null() {
                set_prop(scope, o, "detail", det);
            }
        }
    }
    o
}

unsafe extern "C" fn cb_pe_to_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = read_st(scope, global, args.data()) else {
        return;
    };
    if entry_bag(scope, st, args.this().into()).is_none() {
        throw_type_err(scope, "Illegal invocation");
        return;
    }
    rv.set(pe_to_json_obj(scope, st, args.this()).into());
}

fn prt_num(
    scope: &mut v8::PinScope<'_, '_>,
    prt: Local<'_, v8::Object>,
    key: &str,
    default: f64,
) -> f64 {
    get_prop(scope, prt, key)
        .filter(|v| v.is_number())
        .and_then(|v| v.number_value(scope))
        .unwrap_or(default)
}

fn prt_fetch_start(scope: &mut v8::PinScope<'_, '_>, bag: Local<'_, v8::Object>) -> f64 {
    let pe_start = get_prop(scope, bag, "startTime")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    if let Some(prt) =
        get_prop(scope, bag, "prt").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        prt_num(scope, prt, "fetchStart", pe_start)
    } else {
        pe_start
    }
}

unsafe extern "C" fn cb_prt_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = read_st(scope, global, args.data()) else {
        return;
    };
    let tok = st.get_index(scope, ST_RT_TOKEN);
    if !tok.is_some_and(|t| args.get(1).strict_equals(t)) {
        throw_illegal_ctor(scope, &args, "PerformanceResourceTiming");
        return;
    }
    let Ok(rec) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let name = get_prop(scope, rec, "name").unwrap_or_else(|| v8_str(scope, "").into());
    let start = get_prop(scope, rec, "startTime")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let dur = get_prop(scope, rec, "duration")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    store_entry_bag(
        scope,
        st,
        args.this(),
        name,
        "resource",
        start,
        dur,
        None,
        Some(rec),
    );
}

unsafe extern "C" fn cb_prt_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some((st, op)) = read_op_st(scope, global, args.data()) else {
        return;
    };
    let Some(bag) = entry_bag(scope, st, args.this().into()) else {
        throw_type_err(scope, "Illegal invocation");
        return;
    };
    let Some(prt) = get_prop(scope, bag, "prt").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        throw_type_err(scope, "Illegal invocation");
        return;
    };
    match op {
        3 => {
            let s = get_prop(scope, prt, "deliveryType")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| {
                    if get_prop(scope, prt, "fromCache").is_some_and(|v| v.boolean_value(scope)) {
                        "cache".to_string()
                    } else {
                        String::new()
                    }
                });
            rv.set(v8_str(scope, &s).into());
            return;
        }
        17 => {
            if let Some(cached) =
                get_prop(scope, prt, "_stFrozen").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                rv.set(cached.into());
                return;
            }
            let out = v8::Array::new(scope, 0);
            let mut oi = 0u32;
            if let Some(raw_arr) = get_prop(scope, prt, "serverTiming")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                for i in 0..raw_arr.length() {
                    if let Some(item) = raw_arr
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let n = get_prop(scope, item, "name")
                            .filter(|v| v.is_string())
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        let d = get_prop(scope, item, "duration")
                            .and_then(|v| v.number_value(scope))
                            .filter(|x| x.is_finite())
                            .unwrap_or(0.0);
                        let desc = get_prop(scope, item, "description")
                            .filter(|v| v.is_string())
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        if let Some(pst) = super::perf_observer_d1n::mint_server_timing(
                            scope, global, st, &n, d, &desc,
                        ) {
                            out.set_index(scope, oi, pst.into());
                            oi += 1;
                        }
                    }
                }
            }
            if let Some(oc) = get_prop(scope, global, "Object")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(scope, oc, "freeze", &[out.into()]);
            }
            set_prop(scope, prt, "_stFrozen", out.into());
            rv.set(out.into());
            return;
        }
        20 | 21 => {
            rv.set(v8::Integer::new(scope, 0).into());
            return;
        }
        22 | 23 => {
            rv.set(v8_str(scope, "").into());
            return;
        }
        _ => {}
    }
    match op {
        0 => {
            let s = get_prop(scope, prt, "initiatorType")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "other".to_string());
            rv.set(v8_str(scope, &s).into());
        }
        1 => {
            let raw = get_prop(scope, prt, "nextHopProtocol");
            let s = if let Some(v) = raw.filter(|v| !v.is_undefined()) {
                if v.boolean_value(scope) {
                    v.to_rust_string_lossy(scope)
                } else {
                    String::new()
                }
            } else {
                let name_s = get_prop(scope, bag, "name")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let st_code = get_prop(scope, prt, "responseStatus")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                if (name_s.starts_with("http://") || name_s.starts_with("https://")) && st_code > 0
                {
                    "http/1.1".to_string()
                } else {
                    String::new()
                }
            };
            rv.set(v8_str(scope, &s).into());
        }
        2 => {
            let rb = get_prop(scope, prt, "renderBlocking").is_some_and(|v| v.boolean_value(scope));
            let s = if rb { "blocking" } else { "non-blocking" };
            rv.set(v8_str(scope, s).into());
        }
        4 => {
            let v = prt_num(scope, prt, "workerStart", 0.0);
            rv.set(v8::Number::new(scope, v).into());
        }
        5 => {
            let v = prt_num(scope, prt, "redirectStart", 0.0);
            rv.set(v8::Number::new(scope, v).into());
        }
        6 => {
            let v = prt_num(scope, prt, "redirectEnd", 0.0);
            rv.set(v8::Number::new(scope, v).into());
        }
        7 => {
            let fs = prt_fetch_start(scope, bag);
            rv.set(v8::Number::new(scope, fs).into());
        }
        8 => {
            let fs = prt_fetch_start(scope, bag);
            let v = prt_num(scope, prt, "domainLookupStart", fs);
            rv.set(v8::Number::new(scope, v).into());
        }
        9 => {
            let fs = prt_fetch_start(scope, bag);
            let v = prt_num(scope, prt, "domainLookupEnd", fs);
            rv.set(v8::Number::new(scope, v).into());
        }
        10 => {
            let fs = prt_fetch_start(scope, bag);
            let v = prt_num(scope, prt, "connectStart", fs);
            rv.set(v8::Number::new(scope, v).into());
        }
        11 => {
            let fs = prt_fetch_start(scope, bag);
            let v = prt_num(scope, prt, "connectEnd", fs);
            rv.set(v8::Number::new(scope, v).into());
        }
        12 => {
            let v = prt_num(scope, prt, "secureConnectionStart", 0.0);
            rv.set(v8::Number::new(scope, v).into());
        }
        13 => {
            let fs = prt_fetch_start(scope, bag);
            let v = prt_num(scope, prt, "requestStart", fs);
            rv.set(v8::Number::new(scope, v).into());
        }
        14 => {
            let fs = prt_fetch_start(scope, bag);
            let v = prt_num(scope, prt, "responseStart", fs);
            rv.set(v8::Number::new(scope, v).into());
        }
        15 => {
            let st0 = get_prop(scope, bag, "startTime")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let dur = get_prop(scope, bag, "duration")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            let v = prt_num(scope, prt, "responseEnd", st0 + dur);
            rv.set(v8::Number::new(scope, v).into());
        }
        16 => {
            let v = get_prop(scope, prt, "transferSize")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            rv.set(v8::Number::new(scope, v).into());
        }
        18 => {
            let v = get_prop(scope, prt, "encodedBodySize")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            rv.set(v8::Number::new(scope, v).into());
        }
        19 => {
            let v = get_prop(scope, prt, "decodedBodySize")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            rv.set(v8::Number::new(scope, v).into());
        }
        24 => {
            let v = get_prop(scope, prt, "responseStatus")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            rv.set(v8::Number::new(scope, v).into());
        }
        25 => {
            let v = prt_num(scope, prt, "finalResponseHeadersStart", 0.0);
            rv.set(v8::Number::new(scope, v).into());
        }
        26 => {
            let v = prt_num(scope, prt, "firstInterimResponseStart", 0.0);
            rv.set(v8::Number::new(scope, v).into());
        }
        27 => {
            let s = get_prop(scope, prt, "contentEncoding")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            rv.set(v8_str(scope, &s).into());
        }
        28 => {
            let s = get_prop(scope, prt, "contentType")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            rv.set(v8_str(scope, &s).into());
        }
        29 => {
            let s = get_prop(scope, prt, "initiatorUrl")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            rv.set(v8_str(scope, &s).into());
        }
        _ => {}
    }
}

fn prt_to_json_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let o = pe_to_json_obj(scope, st, this);
    for k in [
        "initiatorType",
        "deliveryType",
        "nextHopProtocol",
        "workerStart",
        "redirectStart",
        "redirectEnd",
        "fetchStart",
        "domainLookupStart",
        "domainLookupEnd",
        "connectStart",
        "connectEnd",
        "secureConnectionStart",
        "requestStart",
        "responseStart",
        "responseEnd",
        "transferSize",
        "encodedBodySize",
        "decodedBodySize",
        "serverTiming",
        "workerRouterEvaluationStart",
        "workerCacheLookupStart",
        "workerMatchedSourceType",
        "workerFinalSourceType",
        "workerMatchedRouterSource",
        "workerFinalRouterSource",
        "renderBlockingStatus",
        "responseStatus",
        "firstInterimResponseStart",
        "finalResponseHeadersStart",
        "contentEncoding",
        "contentType",
        "initiatorUrl",
    ] {
        if let Some(v) = get_prop(scope, this, k) {
            set_prop(scope, o, k, v);
        }
    }
    o
}

unsafe extern "C" fn cb_prt_to_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = read_st(scope, global, args.data()) else {
        return;
    };
    let Some(bag) = entry_bag(scope, st, args.this().into()) else {
        throw_type_err(scope, "Illegal invocation");
        return;
    };
    if get_prop(scope, bag, "prt")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_none()
    {
        throw_type_err(scope, "Illegal invocation");
        return;
    }
    rv.set(prt_to_json_obj(scope, st, args.this()).into());
}

unsafe extern "C" fn cb_pmark_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    const PRE: &str = "Failed to construct 'PerformanceMark'";
    if !args.is_construct_call() {
        throw_type_err(
            scope,
            "Failed to construct 'PerformanceMark': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    if args.length() < 1 {
        throw_type_err(
            scope,
            "Failed to construct 'PerformanceMark': 1 argument required, but only 0 present.",
        );
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(st) = read_st(scope, global, args.data()) else {
        return;
    };
    let Some(name_s) = super::convert::dom_string(scope, args.get(0), PRE) else {
        return;
    };
    let default_start = get_prop(scope, global, "performance")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| call_method(scope, p, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let Some((start_t, detail)) =
        parse_mark_options(scope, global, &name_s, args.get(1), default_start, PRE)
    else {
        return;
    };
    let nv = v8_str(scope, &name_s);
    store_entry_bag(
        scope,
        st,
        args.this(),
        nv.into(),
        "mark",
        start_t,
        0.0,
        detail,
        None,
    );
}

unsafe extern "C" fn cb_pmeas_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = read_st(scope, global, args.data()) else {
        return;
    };
    let tok = st.get_index(scope, ST_RT_TOKEN);
    if !tok.is_some_and(|t| args.get(3).strict_equals(t)) {
        throw_illegal_ctor(scope, &args, "PerformanceMeasure");
        return;
    }
    let name_s = args.get(0).to_rust_string_lossy(scope);
    let nv = v8_str(scope, &name_s);
    let start = args.get(1).number_value(scope).unwrap_or(0.0);
    let dur = args.get(2).number_value(scope).unwrap_or(0.0);
    store_entry_bag(
        scope,
        st,
        args.this(),
        nv.into(),
        "measure",
        start,
        dur,
        None,
        None,
    );
}

unsafe extern "C" fn cb_ppaint_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = read_st(scope, global, args.data()) else {
        return;
    };
    let tok = st.get_index(scope, ST_RT_TOKEN);
    if !tok.is_some_and(|t| args.get(2).strict_equals(t)) {
        throw_illegal_ctor(scope, &args, "PerformancePaintTiming");
        return;
    }
    let name_s = args.get(0).to_rust_string_lossy(scope);
    let nv = v8_str(scope, &name_s);
    let start = args.get(1).number_value(scope).unwrap_or(0.0);
    store_entry_bag(
        scope,
        st,
        args.this(),
        nv.into(),
        "paint",
        start,
        0.0,
        None,
        None,
    );
}

unsafe extern "C" fn cb_pnav_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = read_st(scope, global, args.data()) else {
        return;
    };
    let tok = st.get_index(scope, ST_RT_TOKEN);
    if !tok.is_some_and(|t| args.get(3).strict_equals(t)) {
        throw_illegal_ctor(scope, &args, "PerformanceNavigationTiming");
        return;
    }
    let name_s = args.get(0).to_rust_string_lossy(scope);
    let nv = v8_str(scope, &name_s);
    let dur = args.get(1).number_value(scope).unwrap_or(0.0);
    let rec = Local::<v8::Object>::try_from(args.get(2)).unwrap_or_else(|_| v8::Object::new(scope));
    set_prop(scope, rec, "name", nv.into());
    let z = v8::Number::new(scope, 0.0);
    set_prop(scope, rec, "startTime", z.into());
    let dv = v8::Number::new(scope, dur);
    set_prop(scope, rec, "duration", dv.into());
    let it = v8_str(scope, "navigation");
    set_prop(scope, rec, "initiatorType", it.into());
    store_entry_bag(
        scope,
        st,
        args.this(),
        nv.into(),
        "navigation",
        0.0,
        dur,
        None,
        Some(rec),
    );
}

unsafe extern "C" fn cb_pnav_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some((st, op)) = read_op_st(scope, global, args.data()) else {
        return;
    };
    let Some(bag) = entry_bag(scope, st, args.this().into()) else {
        throw_type_err(scope, "Illegal invocation");
        return;
    };
    let is_nav = get_prop(scope, bag, "entryType")
        .map(|v| v.to_rust_string_lossy(scope) == "navigation")
        .unwrap_or(false);
    let Some(prt) = get_prop(scope, bag, "prt")
        .filter(|_| is_nav)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        throw_type_err(scope, "Illegal invocation");
        return;
    };
    match op {
        10 | 11 => {
            rv.set(v8::Integer::new(scope, 0).into());
            return;
        }
        12 | 13 => {
            rv.set(v8::null(scope).into());
            return;
        }
        _ => {}
    }
    if op == 8 {
        let s = get_prop(scope, prt, "type")
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "navigate".to_string());
        rv.set(v8_str(scope, &s).into());
        return;
    }
    let key = match op {
        0 => "unloadEventStart",
        1 => "unloadEventEnd",
        2 => "domInteractive",
        3 => "domContentLoadedEventStart",
        4 => "domContentLoadedEventEnd",
        5 => "domComplete",
        6 => "loadEventStart",
        7 => "loadEventEnd",
        9 => "redirectCount",
        _ => return,
    };
    let live_v = if (2..=7).contains(&op) {
        get_prop(scope, prt, "_liveTiming")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|t| {
                let nav0 = get_prop(scope, prt, "_liveNav0")
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                let raw = get_prop(scope, t, key)
                    .filter(|v| v.is_number())
                    .and_then(|v| v.number_value(scope))?;
                Some(if raw > 0.0 {
                    (raw - nav0).max(0.0)
                } else {
                    0.0
                })
            })
    } else {
        None
    };
    let v = live_v.unwrap_or_else(|| prt_num(scope, prt, key, 0.0));
    rv.set(v8::Number::new(scope, v).into());
}

unsafe extern "C" fn cb_pnav_to_json(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = read_st(scope, global, args.data()) else {
        return;
    };
    let Some(bag) = entry_bag(scope, st, args.this().into()) else {
        throw_type_err(scope, "Illegal invocation");
        return;
    };
    if !get_prop(scope, bag, "entryType")
        .map(|v| v.to_rust_string_lossy(scope) == "navigation")
        .unwrap_or(false)
    {
        throw_type_err(scope, "Illegal invocation");
        return;
    }
    let this = args.this();
    let o = prt_to_json_obj(scope, st, this);
    for k in [
        "unloadEventStart",
        "unloadEventEnd",
        "domInteractive",
        "domContentLoadedEventStart",
        "domContentLoadedEventEnd",
        "domComplete",
        "loadEventStart",
        "loadEventEnd",
        "type",
        "redirectCount",
        "criticalCHRestart",
        "activationStart",
        "notRestoredReasons",
    ] {
        if let Some(v) = get_prop(scope, this, k) {
            set_prop(scope, o, k, v);
        }
    }
    rv.set(o.into());
}

pub(super) fn install_perf_entries<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let st = v8::Array::new(scope, ST_LEN);
    for idx in [ST_ENTRY_WM, ST_POEL_WM, ST_PO_WM, ST_PST_WM] {
        let wm = new_weak_map(scope, global)?;
        st.set_index(scope, idx, wm.into());
    }
    let live = v8::Array::new(scope, 0);
    st.set_index(scope, ST_PO_LIVE, live.into());
    let f = v8::Boolean::new(scope, false);
    st.set_index(scope, ST_PO_SCHED, f.into());
    let tok = v8::Symbol::new(scope, None);
    st.set_index(scope, ST_RT_TOKEN, tok.into());
    let neg_inf = v8::Number::new(scope, f64::NEG_INFINITY);
    st.set_index(scope, ST_PERF_LAST, neg_inf.into());
    let noise_n = get_prop(scope, global, "Math")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|m| call_method(scope, m, "random", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
        * 0.1;
    let noise = v8::Number::new(scope, noise_n);
    st.set_index(scope, ST_PERF_NOISE, noise.into());
    st.set_index(scope, ST_PERF_INIT, f.into());
    let undef_v: Local<v8::Value> = v8::undefined(scope).into();
    st.set_index(scope, ST_SUPPORTED_TYPES, undef_v);
    let dropped_map = v8::Object::new(scope);
    st.set_index(scope, ST_DROPPED_MAP, dropped_map.into());

    let slot = alloc_patch_slot(scope, global, st.into());

    // PerformanceEntry
    if let Some((ctor, proto)) =
        build_iface(scope, global, "PerformanceEntry", 4, cb_pe_ctor, Some(slot))
    {
        for (name, op) in [
            ("name", 0),
            ("entryType", 1),
            ("startTime", 2),
            ("duration", 3),
            ("navigationId", 4),
        ] {
            let os = mk_op(scope, global, slot, op);
            let gn = format!("get {name}");
            if let Some(gf) = make_native_fn(scope, cb_pe_acc, &gn, 0, Some(os)) {
                def_acc_on(scope, global, proto, name, gf, None);
            }
        }
        if let Some(tj) = make_native_fn(scope, cb_pe_to_json, "toJSON", 0, Some(slot)) {
            let k = v8_str(scope, "toJSON");
            let _ = proto.define_own_property(scope, k.into(), tj.into(), PropertyAttribute::NONE);
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    // PerformanceResourceTiming extends PerformanceEntry
    if let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "PerformanceResourceTiming",
        2,
        "PerformanceEntry",
        cb_prt_ctor,
        Some(slot),
    ) {
        let getters: [(&str, i32); 32] = [
            ("initiatorType", 0),
            ("nextHopProtocol", 1),
            ("renderBlockingStatus", 2),
            ("deliveryType", 3),
            ("workerStart", 4),
            ("redirectStart", 5),
            ("redirectEnd", 6),
            ("fetchStart", 7),
            ("domainLookupStart", 8),
            ("domainLookupEnd", 9),
            ("connectStart", 10),
            ("connectEnd", 11),
            ("secureConnectionStart", 12),
            ("requestStart", 13),
            ("responseStart", 14),
            ("responseEnd", 15),
            ("transferSize", 16),
            ("serverTiming", 17),
            ("encodedBodySize", 18),
            ("decodedBodySize", 19),
            ("workerRouterEvaluationStart", 20),
            ("workerCacheLookupStart", 21),
            ("workerMatchedSourceType", 22),
            ("workerFinalSourceType", 23),
            ("workerMatchedRouterSource", 22),
            ("workerFinalRouterSource", 23),
            ("responseStatus", 24),
            ("finalResponseHeadersStart", 25),
            ("firstInterimResponseStart", 26),
            ("contentEncoding", 27),
            ("contentType", 28),
            ("initiatorUrl", 29),
        ];
        for (name, op) in getters {
            let os = mk_op(scope, global, slot, op);
            let gn = format!("get {name}");
            if let Some(gf) = make_native_fn(scope, cb_prt_acc, &gn, 0, Some(os)) {
                def_acc_on(scope, global, proto, name, gf, None);
            }
        }
        if let Some(tj) = make_native_fn(scope, cb_prt_to_json, "toJSON", 0, Some(slot)) {
            let k = v8_str(scope, "toJSON");
            let _ = proto.define_own_property(scope, k.into(), tj.into(), PropertyAttribute::NONE);
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    // PerformanceMark extends PerformanceEntry
    if let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "PerformanceMark",
        1,
        "PerformanceEntry",
        cb_pmark_ctor,
        Some(slot),
    ) {
        let os = mk_op(scope, global, slot, 5);
        if let Some(gf) = make_native_fn(scope, cb_pe_acc, "get detail", 0, Some(os)) {
            def_acc_on(scope, global, proto, "detail", gf, None);
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    // PerformanceMeasure extends PerformanceEntry
    if let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "PerformanceMeasure",
        0,
        "PerformanceEntry",
        cb_pmeas_ctor,
        Some(slot),
    ) {
        let os = mk_op(scope, global, slot, 5);
        if let Some(gf) = make_native_fn(scope, cb_pe_acc, "get detail", 0, Some(os)) {
            def_acc_on(scope, global, proto, "detail", gf, None);
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    // PerformancePaintTiming extends PerformanceEntry
    if let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "PerformancePaintTiming",
        0,
        "PerformanceEntry",
        cb_ppaint_ctor,
        Some(slot),
    ) {
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    // PerformanceNavigationTiming extends PerformanceResourceTiming
    if let Some((ctor, proto)) = build_sub_iface(
        scope,
        global,
        "PerformanceNavigationTiming",
        0,
        "PerformanceResourceTiming",
        cb_pnav_ctor,
        Some(slot),
    ) {
        let getters: [(&str, i32); 14] = [
            ("unloadEventStart", 0),
            ("unloadEventEnd", 1),
            ("domInteractive", 2),
            ("domContentLoadedEventStart", 3),
            ("domContentLoadedEventEnd", 4),
            ("domComplete", 5),
            ("loadEventStart", 6),
            ("loadEventEnd", 7),
            ("type", 8),
            ("redirectCount", 9),
            ("criticalCHRestart", 10),
            ("activationStart", 11),
            ("confidence", 12),
            ("notRestoredReasons", 13),
        ];
        for (name, op) in getters {
            let os = mk_op(scope, global, slot, op);
            let gn = format!("get {name}");
            if let Some(gf) = make_native_fn(scope, cb_pnav_acc, &gn, 0, Some(os)) {
                def_acc_on(scope, global, proto, name, gf, None);
            }
        }
        if let Some(tj) = make_native_fn(scope, cb_pnav_to_json, "toJSON", 0, Some(slot)) {
            let k = v8_str(scope, "toJSON");
            let _ = proto.define_own_property(scope, k.into(), tj.into(), PropertyAttribute::NONE);
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    super::perf_observer_d1n::install_perf_observers(scope, global, st, slot);
    Some(slot)
}
