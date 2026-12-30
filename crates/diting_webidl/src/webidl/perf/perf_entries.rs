//! Native PerformanceEntry hierarchy, EventCounts, and PerformanceObserver
//! (`performance.js` part 1).
//!
//! All per-instance state is stored in `v8::Private` slots so instances have
//! zero own properties (`Object.getOwnPropertyNames(entry) === []`) without relying on
//! `INTERNAL_NAMES` hiding.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, priv_get_val_obj, priv_set, prop_arr, prop_bool, prop_f64, prop_i32,
    prop_obj, prop_str, prop_u32, set_prop_f64, set_prop_str, webidl_cb,
};
use crate::webidl::core::value_families::{build_iface, build_sub_iface, seal_iface};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot};
use crate::webidl::media::audio_nodes::def_acc_on;
use v8::{FunctionCallbackArguments, Local, PropertyAttribute};

const PRIV_PERF_ENTRY_BAG: &[u8] = b"diting#perf_entry_bag";

pub(crate) const ST_PO_LIVE: u32 = 3;
pub(crate) const ST_PO_SCHED: u32 = 4;
pub(crate) const ST_PO_KICK_FN: u32 = 5;
pub(crate) const ST_RT_TOKEN: u32 = 6;
pub(crate) const ST_PERF_LAST: u32 = 7;
pub(crate) const ST_PERF_NOISE: u32 = 8;
pub(crate) const ST_PERF_INIT: u32 = 9;
pub(crate) const ST_SUPPORTED_TYPES: u32 = 10;
pub(crate) const ST_DROPPED_MAP: u32 = 11;
pub(crate) const ST_LEN: i32 = 13;

#[rustfmt::skip]
pub(crate) const RESERVED_TIMING_ATTRS: [&str; 21] = [
    "navigationStart", "unloadEventStart", "unloadEventEnd", "redirectStart", "redirectEnd",
    "fetchStart", "domainLookupStart", "domainLookupEnd", "connectStart", "connectEnd",
    "secureConnectionStart", "requestStart", "responseStart", "responseEnd", "domLoading",
    "domInteractive", "domContentLoadedEventStart", "domContentLoadedEventEnd", "domComplete",
    "loadEventStart", "loadEventEnd",
];

pub(crate) fn is_window_global(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> bool {
    get_prop(scope, global, "Window").is_some_and(|v| v.is_function())
        && get_prop(scope, global, "window").is_some_and(|w| w.strict_equals(global.into()))
}

pub(crate) fn bump_dropped_count(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    etype: &str,
    delta: u32,
) {
    if delta == 0 {
        return;
    }
    let Some(map) = idx_obj(scope, st, ST_DROPPED_MAP) else {
        return;
    };
    let cur = prop_u32(scope, map, etype).unwrap_or(0);
    let next = v8::Integer::new_from_unsigned(scope, cur.saturating_add(delta));
    set_prop(scope, map, etype, next.into());
}

pub(crate) fn get_dropped_count(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    etype: &str,
) -> u32 {
    idx_obj(scope, st, ST_DROPPED_MAP)
        .and_then(|map| get_prop(scope, map, etype))
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
}

pub(crate) fn parse_mark_options<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    opts_val: Local<'_, v8::Value>,
    default_start: f64,
    ctx_msg: &str,
) -> Option<(f64, Option<Local<'s, v8::Value>>)> {
    if is_window_global(scope, global) && RESERVED_TIMING_ATTRS.contains(&name) {
        crate::webidl::core::convert::throw_dom_exception(
            scope,
            &format!(
                "{ctx_msg}: '{name}' is part of the PerformanceTiming interface, and cannot be used as a mark name."
            ),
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
        let opts = as_obj(opts_val)?;
        let st_v = { get_prop(scope, opts, "startTime")? };
        if !st_v.is_undefined() {
            let n = crate::webidl::core::convert::double(scope, st_v, ctx_msg)?;
            if n < 0.0 {
                throw_type_err(
                    scope,
                    &format!("{ctx_msg}: PerformanceMark startTime cannot be negative."),
                );
                return None;
            }
            start_t = n;
        }
        let det_v = { get_prop(scope, opts, "detail")? };
        if !det_v.is_undefined() {
            let cloned =
                crate::webidl::worker::clone_worker::structured_clone_value(scope, global, det_v)?;
            detail = Some(cloned);
        }
    }
    Some((start_t, detail))
}

#[rustfmt::skip]
pub(crate) const SUPPORTED_ENTRY_TYPES: [&str; 15] = [
    "element", "event", "first-input", "interaction-contentful-paint",
    "largest-contentful-paint", "layout-shift", "long-animation-frame", "longtask", "mark",
    "measure", "navigation", "paint", "resource", "soft-navigation", "visibility-state",
];

crate::webidl::core::v8_util::ext_refs!(=>
    cb_pe_ctor, cb_pe_acc, cb_pe_to_json, cb_prt_ctor, cb_prt_acc, cb_prt_to_json,
    cb_pmark_ctor, cb_pmeas_ctor, cb_ppaint_ctor, cb_pnav_ctor, cb_pnav_acc, cb_pnav_to_json,
);

pub(crate) fn read_st<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    slot_val: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Array>> {
    let v = read_patch_slot(scope, slot_val)?;
    as_arr(v)
}

pub(crate) fn read_op_st<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    data: Local<'_, v8::Value>,
) -> Option<(Local<'s, v8::Array>, i32)> {
    let pair = read_patch_slot(scope, data).and_then(as_arr)?;
    let st_slot = pair.get_index(scope, 0)?;
    let op = pair.get_index(scope, 1)?.int32_value(scope)?;
    let st = read_st(scope, global, st_slot)?;
    Some((st, op))
}

pub(crate) use crate::webidl::core::v8_util::mk_op;

pub(crate) use crate::webidl::core::convert::throw_type_error as throw_type_err;

pub(crate) fn throw_illegal_ctor(
    scope: &mut v8::PinScope<'_, '_>,
    args: &FunctionCallbackArguments<'_>,
    fallback: &str,
) {
    let nt = args.new_target();
    let name = if let Some(obj) = as_obj(nt) {
        prop_str(scope, obj, "name")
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

fn entry_bag<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _st: Local<'_, v8::Array>,
    this: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    priv_get_val_obj(scope, this, PRIV_PERF_ENTRY_BAG)
}

#[allow(clippy::too_many_arguments)] // internal PerformanceEntry bag initializer across 5 subclasses
fn store_entry_bag(
    scope: &mut v8::PinScope<'_, '_>,
    _st: Local<'_, v8::Array>,
    obj: Local<'_, v8::Object>,
    name: Local<'_, v8::Value>,
    entry_type: &str,
    start_time: f64,
    duration: f64,
    detail: Option<Local<'_, v8::Value>>,
    prt: Option<Local<'_, v8::Object>>,
) {
    let bag = v8::Object::new(scope);
    set_prop(scope, bag, "name", name);
    set_prop_str(scope, bag, "entryType", entry_type);
    set_prop_f64(scope, bag, "startTime", start_time);
    set_prop_f64(scope, bag, "duration", duration);
    let det = detail.unwrap_or_else(|| v8::null(scope).into());
    set_prop(scope, bag, "detail", det);
    if let Some(rec) = prt {
        set_prop(scope, bag, "prt", rec.into());
    }
    priv_set(scope, obj, PRIV_PERF_ENTRY_BAG, bag.into());
}

pub(crate) fn object_create_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    iface: &str,
) -> Option<Local<'s, v8::Object>> {
    let proto = prop_obj(scope, global, iface).and_then(|c| get_prop(scope, c, "prototype"))?;
    let oc = prop_obj(scope, global, "Object")?;
    call_method(scope, oc, "create", &[proto]).and_then(as_obj)
}

pub(crate) fn mint_mark<'s>(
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

pub(crate) fn mint_measure<'s>(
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

pub(crate) fn mint_paint<'s>(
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

pub(crate) fn mint_resource<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    rec: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let obj = object_create_proto(scope, global, "PerformanceResourceTiming")?;
    let name = get_prop(scope, rec, "name").unwrap_or_else(|| v8_str(scope, "").into());
    let start = prop_f64(scope, rec, "startTime").unwrap_or(0.0);
    let dur = prop_f64(scope, rec, "duration").unwrap_or(0.0);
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

pub(crate) fn mint_nav<'s>(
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
    set_prop_f64(scope, rec, "startTime", 0.0);
    set_prop_f64(scope, rec, "duration", duration);
    set_prop_str(scope, rec, "initiatorType", "navigation");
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

webidl_cb!(fn cb_pe_ctor(scope, args) {
    if !args.is_construct_call() {
        throw_type_err(
            scope,
            "Failed to construct 'PerformanceEntry': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    throw_illegal_ctor(scope, &args, "PerformanceEntry");
});

fn live_nav_duration(scope: &mut v8::PinScope<'_, '_>, bag: Local<'_, v8::Object>) -> Option<f64> {
    if prop_str(scope, bag, "entryType").as_deref() != Some("navigation") {
        return None;
    }
    let prt = prop_obj(scope, bag, "prt")?;
    let t = prop_obj(scope, prt, "_liveTiming")?;
    let nav0 = prop_f64(scope, prt, "_liveNav0").unwrap_or(0.0);
    let load_end = get_prop(scope, t, "loadEventEnd")
        .filter(|v| v.is_number())
        .and_then(|v| v.number_value(scope))?;
    (load_end > 0.0).then(|| (load_end - nav0).max(0.0))
}

webidl_cb!(fn cb_pe_acc(scope, global, args, mut rv) -> Option<()> {
    let (st, op) = read_op_st(scope, global, args.data())?;
    let Some(bag) = entry_bag(scope, st, args.this().into()) else {
        throw_type_err(scope, "Illegal invocation");
        return None;
    };
    if op == 4 {
        let nid = if is_window_global(scope, global) {
            1
        } else {
            0
        };
        rv.set_int32(nid);
        return None;
    }
    if op == 3 && let Some(dur) = live_nav_duration(scope, bag) {
        rv.set_double(dur);
        return None;
    }
    let key = match op {
        0 => "name",
        1 => "entryType",
        2 => "startTime",
        3 => "duration",
        5 => "detail",
        _ => return None,
    };
    rv_opt(&mut rv, get_prop(scope, bag, key));
});

fn pe_to_json_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let o = v8::Object::new(scope);
    let bag = entry_bag(scope, st, this.into());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    for k in ["name", "entryType", "startTime", "duration"] {
        let v = if k == "duration"
            && let Some(b) = bag
            && let Some(dur) = live_nav_duration(scope, b)
        {
            v8::Number::new(scope, dur).into()
        } else {
            bag.and_then(|b| get_prop(scope, b, k)).unwrap_or(undef)
        };
        set_prop(scope, o, k, v);
    }
    let nid =
        get_prop(scope, this, "navigationId").unwrap_or_else(|| v8::Integer::new(scope, 1).into());
    set_prop(scope, o, "navigationId", nid);
    if let Some(b) = bag
        && let Some(det) = get_prop(scope, b, "detail")
        && !det.is_null()
    {
        set_prop(scope, o, "detail", det);
    }
    o
}

webidl_cb!(fn cb_pe_to_json(scope, global, args, mut rv) -> Option<()> {
    let st = read_st(scope, global, args.data())?;
    if entry_bag(scope, st, args.this().into()).is_none() {
        throw_type_err(scope, "Illegal invocation");
        return None;
    }
    rv.set(pe_to_json_obj(scope, st, args.this()).into());
});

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
    let pe_start = prop_f64(scope, bag, "startTime").unwrap_or(0.0);
    if let Some(prt) = prop_obj(scope, bag, "prt") {
        prt_num(scope, prt, "fetchStart", pe_start)
    } else {
        pe_start
    }
}

webidl_cb!(fn cb_prt_ctor(scope, global, args) -> Option<()> {
    let st = read_st(scope, global, args.data())?;
    let tok = st.get_index(scope, ST_RT_TOKEN);
    if !tok.is_some_and(|t| args.get(1).strict_equals(t)) {
        throw_illegal_ctor(scope, &args, "PerformanceResourceTiming");
        return None;
    }
    let rec = as_obj(args.get(0))?;
    let name = get_prop(scope, rec, "name").unwrap_or_else(|| v8_str(scope, "").into());
    let start = prop_f64(scope, rec, "startTime").unwrap_or(0.0);
    let dur = prop_f64(scope, rec, "duration").unwrap_or(0.0);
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
});

webidl_cb!(fn cb_prt_acc(scope, global, args, mut rv) -> Option<()> {
    let (st, op) = read_op_st(scope, global, args.data())?;
    let Some(bag) = entry_bag(scope, st, args.this().into()) else {
        throw_type_err(scope, "Illegal invocation");
        return None;
    };
    let Some(prt) = prop_obj(scope, bag, "prt") else {
        throw_type_err(scope, "Illegal invocation");
        return None;
    };
    match op {
        3 => {
            let s = prop_str(scope, prt, "deliveryType").unwrap_or_else(|| {
                if prop_bool(scope, prt, "fromCache") {
                    "cache".to_string()
                } else {
                    String::new()
                }
            });
            rv.set(v8_str(scope, &s).into());
            return None;
        }
        17 => {
            if let Some(cached) = prop_arr(scope, prt, "_stFrozen") {
                rv.set(cached.into());
                return None;
            }
            let out = v8::Array::new(scope, 0);
            let mut oi = 0u32;
            if let Some(raw_arr) = prop_arr(scope, prt, "serverTiming") {
                for i in 0..raw_arr.length() {
                    if let Some(item) = idx_obj(scope, raw_arr, i) {
                        let n = prop_str(scope, item, "name").unwrap_or_default();
                        let d = prop_f64(scope, item, "duration")
                            .filter(|x| x.is_finite())
                            .unwrap_or(0.0);
                        let desc = prop_str(scope, item, "description").unwrap_or_default();
                        if let Some(pst) = super::perf_observer::mint_server_timing(
                            scope, global, st, &n, d, &desc,
                        ) {
                            out.set_index(scope, oi, pst.into());
                            oi += 1;
                        }
                    }
                }
            }
            if let Some(oc) = prop_obj(scope, global, "Object") {
                let _ = call_method(scope, oc, "freeze", &[out.into()]);
            }
            set_prop(scope, prt, "_stFrozen", out.into());
            rv.set(out.into());
            return None;
        }
        20 | 21 => {
            rv.set_int32(0);
            return None;
        }
        22 | 23 => {
            rv.set(v8_str(scope, "").into());
            return None;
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
                let name_s = prop_str(scope, bag, "name").unwrap_or_default();
                let st_code = prop_i32(scope, prt, "responseStatus").unwrap_or(0);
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
            let rb = prop_bool(scope, prt, "renderBlocking");
            let s = if rb { "blocking" } else { "non-blocking" };
            rv.set(v8_str(scope, s).into());
        }
        4 => {
            let v = prt_num(scope, prt, "workerStart", 0.0);
            rv.set_double(v);
        }
        5 => {
            let v = prt_num(scope, prt, "redirectStart", 0.0);
            rv.set_double(v);
        }
        6 => {
            let v = prt_num(scope, prt, "redirectEnd", 0.0);
            rv.set_double(v);
        }
        7 => {
            let fs = prt_fetch_start(scope, bag);
            rv.set_double(fs);
        }
        8 => {
            let fs = prt_fetch_start(scope, bag);
            let v = prt_num(scope, prt, "domainLookupStart", fs);
            rv.set_double(v);
        }
        9 => {
            let fs = prt_fetch_start(scope, bag);
            let v = prt_num(scope, prt, "domainLookupEnd", fs);
            rv.set_double(v);
        }
        10 => {
            let fs = prt_fetch_start(scope, bag);
            let v = prt_num(scope, prt, "connectStart", fs);
            rv.set_double(v);
        }
        11 => {
            let fs = prt_fetch_start(scope, bag);
            let v = prt_num(scope, prt, "connectEnd", fs);
            rv.set_double(v);
        }
        12 => {
            let v = prt_num(scope, prt, "secureConnectionStart", 0.0);
            rv.set_double(v);
        }
        13 => {
            let fs = prt_fetch_start(scope, bag);
            let v = prt_num(scope, prt, "requestStart", fs);
            rv.set_double(v);
        }
        14 => {
            let fs = prt_fetch_start(scope, bag);
            let v = prt_num(scope, prt, "responseStart", fs);
            rv.set_double(v);
        }
        15 => {
            let st0 = prop_f64(scope, bag, "startTime").unwrap_or(0.0);
            let dur = prop_f64(scope, bag, "duration").unwrap_or(0.0);
            let v = prt_num(scope, prt, "responseEnd", st0 + dur);
            rv.set_double(v);
        }
        16 => {
            let v = get_prop(scope, prt, "transferSize")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            rv.set_double(v);
        }
        18 => {
            let v = get_prop(scope, prt, "encodedBodySize")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            rv.set_double(v);
        }
        19 => {
            let v = get_prop(scope, prt, "decodedBodySize")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            rv.set_double(v);
        }
        24 => {
            let v = get_prop(scope, prt, "responseStatus")
                .filter(|v| v.boolean_value(scope))
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            rv.set_double(v);
        }
        25 => {
            let v = prt_num(scope, prt, "finalResponseHeadersStart", 0.0);
            rv.set_double(v);
        }
        26 => {
            let v = prt_num(scope, prt, "firstInterimResponseStart", 0.0);
            rv.set_double(v);
        }
        27 => {
            let s = get_prop(scope, prt, "contentEncoding")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            rv.set(v8_str(scope, &s).into());
        }
        28 => {
            let s = prop_str(scope, prt, "contentType").unwrap_or_default();
            rv.set(v8_str(scope, &s).into());
        }
        29 => {
            let s = prop_str(scope, prt, "initiatorUrl").unwrap_or_default();
            rv.set(v8_str(scope, &s).into());
        }
        _ => {}
    }
});

fn prt_to_json_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let o = pe_to_json_obj(scope, st, this);
    #[rustfmt::skip]
    const PRT_JSON_KEYS: &[&str] = &[
        "initiatorType", "deliveryType", "nextHopProtocol", "workerStart", "redirectStart",
        "redirectEnd", "fetchStart", "domainLookupStart", "domainLookupEnd", "connectStart",
        "connectEnd", "secureConnectionStart", "requestStart", "responseStart", "responseEnd",
        "transferSize", "encodedBodySize", "decodedBodySize", "serverTiming",
        "workerRouterEvaluationStart", "workerCacheLookupStart", "workerMatchedSourceType",
        "workerFinalSourceType", "workerMatchedRouterSource", "workerFinalRouterSource",
        "renderBlockingStatus", "responseStatus", "firstInterimResponseStart",
        "finalResponseHeadersStart", "contentEncoding", "contentType", "initiatorUrl",
    ];
    for &k in PRT_JSON_KEYS {
        if let Some(v) = get_prop(scope, this, k) {
            set_prop(scope, o, k, v);
        }
    }
    o
}

webidl_cb!(fn cb_prt_to_json(scope, global, args, mut rv) -> Option<()> {
    let st = read_st(scope, global, args.data())?;
    let Some(bag) = entry_bag(scope, st, args.this().into()) else {
        throw_type_err(scope, "Illegal invocation");
        return None;
    };
    if prop_obj(scope, bag, "prt").is_none() {
        throw_type_err(scope, "Illegal invocation");
        return None;
    }
    rv.set(prt_to_json_obj(scope, st, args.this()).into());
});

webidl_cb!(fn cb_pmark_ctor(scope, args) -> Option<()> {
    const PRE: &str = "Failed to construct 'PerformanceMark'";
    if !args.is_construct_call() {
        throw_type_err(
            scope,
            "Failed to construct 'PerformanceMark': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    if args.length() < 1 {
        throw_type_err(
            scope,
            "Failed to construct 'PerformanceMark': 1 argument required, but only 0 present.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let st = read_st(scope, global, args.data())?;
    let name_s = crate::webidl::core::convert::dom_string(scope, args.get(0), PRE)?;
    let default_start = prop_obj(scope, global, "performance")
        .and_then(|p| call_method(scope, p, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let (start_t, detail) = parse_mark_options(scope, global, &name_s, args.get(1), default_start, PRE)?;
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
});

webidl_cb!(fn cb_pmeas_ctor(scope, global, args) -> Option<()> {
    let st = read_st(scope, global, args.data())?;
    let tok = st.get_index(scope, ST_RT_TOKEN);
    if !tok.is_some_and(|t| args.get(3).strict_equals(t)) {
        throw_illegal_ctor(scope, &args, "PerformanceMeasure");
        return None;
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
});

webidl_cb!(fn cb_ppaint_ctor(scope, global, args) -> Option<()> {
    let st = read_st(scope, global, args.data())?;
    let tok = st.get_index(scope, ST_RT_TOKEN);
    if !tok.is_some_and(|t| args.get(2).strict_equals(t)) {
        throw_illegal_ctor(scope, &args, "PerformancePaintTiming");
        return None;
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
});

webidl_cb!(fn cb_pnav_ctor(scope, global, args) -> Option<()> {
    let st = read_st(scope, global, args.data())?;
    let tok = st.get_index(scope, ST_RT_TOKEN);
    if !tok.is_some_and(|t| args.get(3).strict_equals(t)) {
        throw_illegal_ctor(scope, &args, "PerformanceNavigationTiming");
        return None;
    }
    let name_s = args.get(0).to_rust_string_lossy(scope);
    let nv = v8_str(scope, &name_s);
    let dur = args.get(1).number_value(scope).unwrap_or(0.0);
    let rec = Local::<v8::Object>::try_from(args.get(2)).unwrap_or_else(|_| v8::Object::new(scope));
    set_prop(scope, rec, "name", nv.into());
    set_prop_f64(scope, rec, "startTime", 0.0);
    set_prop_f64(scope, rec, "duration", dur);
    set_prop_str(scope, rec, "initiatorType", "navigation");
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
});

webidl_cb!(fn cb_pnav_acc(scope, global, args, mut rv) -> Option<()> {
    let (st, op) = read_op_st(scope, global, args.data())?;
    let Some(bag) = entry_bag(scope, st, args.this().into()) else {
        throw_type_err(scope, "Illegal invocation");
        return None;
    };
    let is_nav = get_prop(scope, bag, "entryType")
        .map(|v| v.to_rust_string_lossy(scope) == "navigation")
        .unwrap_or(false);
    let Some(prt) = get_prop(scope, bag, "prt")
        .filter(|_| is_nav)
        .and_then(as_obj)
    else {
        throw_type_err(scope, "Illegal invocation");
        return None;
    };
    match op {
        10 | 11 => {
            rv.set_int32(0);
            return None;
        }
        12 | 13 => {
            rv.set_null();
            return None;
        }
        _ => {}
    }
    if op == 8 {
        let s = get_prop(scope, prt, "type")
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "navigate".to_string());
        rv.set(v8_str(scope, &s).into());
        return None;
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
        _ => return None,
    };
    let live_v = if (2..=7).contains(&op) {
        prop_obj(scope, prt, "_liveTiming").and_then(|t| {
            let nav0 = prop_f64(scope, prt, "_liveNav0").unwrap_or(0.0);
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
    rv.set_double(v);
});

webidl_cb!(fn cb_pnav_to_json(scope, global, args, mut rv) -> Option<()> {
    let st = read_st(scope, global, args.data())?;
    let Some(bag) = entry_bag(scope, st, args.this().into()) else {
        throw_type_err(scope, "Illegal invocation");
        return None;
    };
    if !get_prop(scope, bag, "entryType")
        .map(|v| v.to_rust_string_lossy(scope) == "navigation")
        .unwrap_or(false)
    {
        throw_type_err(scope, "Illegal invocation");
        return None;
    }
    let this = args.this();
    let o = prt_to_json_obj(scope, st, this);
    #[rustfmt::skip]
    const PNAV_JSON_KEYS: &[&str] = &[
        "unloadEventStart", "unloadEventEnd", "domInteractive", "domContentLoadedEventStart",
        "domContentLoadedEventEnd", "domComplete", "loadEventStart", "loadEventEnd", "type",
        "redirectCount", "criticalCHRestart", "activationStart", "notRestoredReasons",
    ];
    for &k in PNAV_JSON_KEYS {
        if let Some(v) = get_prop(scope, this, k) {
            set_prop(scope, o, k, v);
        }
    }
    rv.set(o.into());
});

pub(crate) fn install_perf_entries<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let st = v8::Array::new(scope, ST_LEN);
    let live = v8::Array::new(scope, 0);
    st.set_index(scope, ST_PO_LIVE, live.into());
    let f = v8::Boolean::new(scope, false);
    st.set_index(scope, ST_PO_SCHED, f.into());
    let tok = v8::Symbol::new(scope, None);
    st.set_index(scope, ST_RT_TOKEN, tok.into());
    let neg_inf = v8::Number::new(scope, f64::NEG_INFINITY);
    st.set_index(scope, ST_PERF_LAST, neg_inf.into());
    let noise_n = prop_obj(scope, global, "Math")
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

    super::perf_observer::install_perf_observers(scope, global, st, slot);
    Some(slot)
}

/// Real navigation network measurements collected by `Page::navigate_single`
/// (and iframe fetches) and stamped into `performance.timing` +
/// `PerformanceNavigationTiming`.
#[derive(Clone, Debug)]
pub struct NavigationNetworkTiming {
    pub nav_start_epoch_ms: f64,
    pub fetch_elapsed_ms: f64,
    pub is_http: bool,
    pub is_https: bool,
    pub from_cache: bool,
    pub redirect_count: u32,
    pub encoded_body_size: u64,
    pub decoded_body_size: u64,
    pub response_start_elapsed_ms: Option<f64>,
    pub redirect_end_elapsed_ms: Option<f64>,
    pub first_interim_elapsed_ms: Option<f64>,
    pub response_status: u16,
    pub nav_type: &'static str,
    pub next_hop_protocol: String,
    pub content_type: String,
    pub content_encoding: String,
}

impl Default for NavigationNetworkTiming {
    fn default() -> Self {
        Self {
            nav_start_epoch_ms: 0.0,
            fetch_elapsed_ms: 0.0,
            is_http: true,
            is_https: false,
            from_cache: false,
            redirect_count: 0,
            encoded_body_size: 0,
            decoded_body_size: 0,
            response_start_elapsed_ms: None,
            redirect_end_elapsed_ms: None,
            first_interim_elapsed_ms: None,
            response_status: 200,
            nav_type: "navigate",
            next_hop_protocol: String::new(),
            content_type: "text/html".to_string(),
            content_encoding: String::new(),
        }
    }
}

/// Initialize an iframe/worker `Performance._timing` backed by
/// `PerformanceTiming.prototype` + `liftSlot` with all 21 integer ms keys.
pub(crate) fn init_iframe_timing_obj(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ps: Local<'_, v8::Object>,
    clock_ms: f64,
) {
    let nav0 = clock_ms.floor().max(1.0);
    let has_proto = prop_obj(scope, global, "PerformanceTiming").is_some();
    let timing = object_create_proto(scope, global, "PerformanceTiming").unwrap_or_else(|| {
        prop_obj(scope, ps, "_timing").unwrap_or_else(|| v8::Object::new(scope))
    });
    let timing_store = crate::webidl::core::runtime_shims::ensure_lift_slot(scope, timing);
    for (i, &k) in RESERVED_TIMING_ATTRS.iter().enumerate() {
        let v = if i == 0 || ((5..=14).contains(&i) && i != 10) {
            nav0
        } else {
            0.0
        };
        set_prop_f64(scope, timing_store, k, v);
        if !has_proto {
            set_prop_f64(scope, timing, k, v);
        }
    }
    set_prop(scope, ps, "_timing", timing.into());
}

/// Stamp measured navigation start & network/local fetch timings onto a
/// specific `Performance` object (`window.performance` or an iframe's own
/// `performance`).
pub(crate) fn stamp_perf_network_timing_on(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    perf: Local<'_, v8::Object>,
    info: NavigationNetworkTiming,
    frame_url: Option<&str>,
) {
    let Some(ps) = super::perf_api::perf_slot(scope, global, perf) else {
        return;
    };
    let Some(timing) = prop_obj(scope, ps, "_timing") else {
        return;
    };
    let timing_store = crate::webidl::core::runtime_shims::ensure_lift_slot(scope, timing);
    let now_wall = crate::webidl::core::v8_util::date_now(scope, global);
    let now_floor = now_wall.floor();
    let dur = info.fetch_elapsed_ms.max(0.0);
    let nav_origin_raw = if info.nav_start_epoch_ms.is_finite() && info.nav_start_epoch_ms > 0.0 {
        info.nav_start_epoch_ms.min(now_wall)
    } else {
        (now_wall - dur).max(1.0)
    };
    let nav_origin = (nav_origin_raw * 8.0).floor() / 8.0;
    let nav0 = nav_origin.floor();
    let resp_end = (nav0 + dur).round().max(nav0).min(now_floor.max(nav0));
    set_prop_f64(scope, ps, "_timeOrigin", nav_origin);
    set_prop_f64(scope, ps, "_lastNow", f64::NEG_INFINITY);
    super::perf_api::sync_perf_clock_time_origin(scope, perf, nav_origin);
    if prop_obj(scope, global, "performance").is_some_and(|p| p == perf) {
        let _ = crate::realm_state::with_active_realm_ref(scope, |st| {
            st.perf_time_origin.set(nav_origin);
            st.perf_last_now.set(f64::NEG_INFINITY);
        });
    }
    if let Some(u) = frame_url {
        set_prop_str(scope, ps, "_navUrl", u);
    }

    let mut redir_s = 0.0;
    let mut redir_e = 0.0;
    let mut fetch_s = nav0;
    let (mut dns_s, mut dns_e, mut conn_s, mut tls_s, mut conn_e, mut req_s, mut resp_s) =
        (nav0, nav0, nav0, 0.0, nav0, nav0, nav0);
    let mut dom_loading = resp_end;
    let mut final_hdr_rel = 0.0;
    let mut first_interim_rel = 0.0;
    let mut transfer = 0u64;
    let mut proto = "";
    let mut delivery = "";

    if info.is_http {
        if info.redirect_count > 0 {
            if let Some(off) = info
                .redirect_end_elapsed_ms
                .filter(|v| v.is_finite() && *v >= 0.0)
            {
                redir_s = nav0;
                redir_e = (nav0 + off).round().clamp(nav0, resp_end);
                fetch_s = redir_e;
            } else if resp_end > nav0 + 2.0 {
                redir_s = nav0;
                redir_e = (nav0 + ((resp_end - nav0) * 0.25).floor().max(1.0)).min(resp_end);
                fetch_s = redir_e;
            }
        } else if !info.from_cache {
            let cap = info
                .response_start_elapsed_ms
                .filter(|v| v.is_finite() && *v >= 0.0)
                .map(|off| (nav0 + off).round().clamp(nav0, resp_end))
                .unwrap_or(resp_end);
            fetch_s = (nav0 + ((cap - nav0) * 0.02).floor().min(2.0)).min(cap);
        }
        (dns_s, dns_e, conn_s, tls_s, conn_e, req_s) =
            (fetch_s, fetch_s, fetch_s, 0.0, fetch_s, fetch_s);
        let rs_meas = info
            .response_start_elapsed_ms
            .filter(|v| v.is_finite() && *v >= 0.0);
        let (final_hdr_abs, first_int_abs, span, use_synth_ttfb) = if let Some(rs_off) = rs_meas {
            let fh = (nav0 + rs_off).round().clamp(fetch_s, resp_end);
            let fi = info
                .first_interim_elapsed_ms
                .filter(|v| v.is_finite() && *v > 0.0)
                .map(|off| (nav0 + off).round().clamp(fetch_s, fh));
            resp_s = fi.unwrap_or(fh);
            (fh, fi, (resp_s - fetch_s).max(0.0), false)
        } else {
            let net_dur = (resp_end - fetch_s).max(0.0);
            resp_s = if info.from_cache {
                fetch_s
            } else {
                (fetch_s + (net_dur * 0.5).floor()).min(resp_end)
            };
            (resp_s, None, net_dur, true)
        };
        if !info.from_cache && span >= 1.0 {
            let cap = if use_synth_ttfb { resp_end } else { resp_s };
            let dns_f = 0.06 + super::navigator_subs::fp_rand(scope, global, 701) * 0.08;
            let tcp_f = 0.10 + super::navigator_subs::fp_rand(scope, global, 702) * 0.10;
            let tls_f = if info.is_https {
                0.14 + super::navigator_subs::fp_rand(scope, global, 703) * 0.12
            } else {
                0.0
            };
            dns_e = (fetch_s + (span * dns_f).round()).min(cap);
            conn_s = dns_e;
            let tcp_e = (conn_s + (span * tcp_f).round()).min(cap);
            (tls_s, conn_e) = if info.is_https {
                (tcp_e, (tcp_e + (span * tls_f).round()).min(cap))
            } else {
                (0.0, tcp_e)
            };
            req_s = conn_e;
            if use_synth_ttfb {
                let ttfb_f = 0.35 + super::navigator_subs::fp_rand(scope, global, 704) * 0.20;
                resp_s = (req_s + (span * ttfb_f).round()).max(req_s).min(resp_end);
            }
        }
        let final_hdr_eff = if use_synth_ttfb {
            resp_s
        } else {
            final_hdr_abs
        };
        dom_loading = resp_s.max(fetch_s).min(resp_end);
        final_hdr_rel = (final_hdr_eff - nav0).max(0.0);
        first_interim_rel = first_int_abs.map_or(0.0, |v| (v - nav0).max(0.0));
        transfer = if info.from_cache {
            0
        } else {
            info.encoded_body_size.saturating_add(300)
        };
        proto = if !info.next_hop_protocol.is_empty() {
            info.next_hop_protocol.as_str()
        } else if info.from_cache {
            ""
        } else if info.is_https {
            "h2"
        } else {
            "http/1.1"
        };
        if info.from_cache {
            delivery = "cache";
        }
    }
    for (k, v) in [
        ("navigationStart", nav0),
        ("unloadEventStart", 0.0),
        ("unloadEventEnd", 0.0),
        ("redirectStart", redir_s),
        ("redirectEnd", redir_e),
        ("fetchStart", fetch_s),
        ("domainLookupStart", dns_s),
        ("domainLookupEnd", dns_e),
        ("connectStart", conn_s),
        ("secureConnectionStart", tls_s),
        ("connectEnd", conn_e),
        ("requestStart", req_s),
        ("responseStart", resp_s),
        ("responseEnd", resp_end),
        ("domLoading", dom_loading),
    ] {
        set_prop_f64(scope, timing_store, k, v);
    }
    let mut prev_floor = resp_end;
    for &k in &RESERVED_TIMING_ATTRS[15..] {
        if let Some(cur) = prop_f64(scope, timing_store, k).filter(|v| v.is_finite() && *v > 0.0) {
            let clamped = cur.max(prev_floor);
            set_prop_f64(scope, timing_store, k, clamped);
            prev_floor = clamped;
        }
    }
    let nav_type_str = match info.nav_type {
        "reload" | "back_forward" | "prerender" => info.nav_type,
        _ => "navigate",
    };
    let nav_type_code: u32 = match nav_type_str {
        "reload" => 1,
        "back_forward" => 2,
        _ => 0,
    };
    if let Some(nav_obj) = prop_obj(scope, ps, "_navigation") {
        let rc: Local<v8::Value> =
            v8::Integer::new_from_unsigned(scope, info.redirect_count).into();
        let tc: Local<v8::Value> = v8::Integer::new_from_unsigned(scope, nav_type_code).into();
        let nav_store = crate::webidl::core::runtime_shims::ensure_lift_slot(scope, nav_obj);
        set_prop(scope, nav_store, "redirectCount", rc);
        set_prop(scope, nav_store, "type", tc);
        let k_rc = v8_str(scope, "redirectCount");
        if nav_obj.has_own_property(scope, k_rc.into()) == Some(true) {
            set_prop(scope, nav_obj, "redirectCount", rc);
            set_prop(scope, nav_obj, "type", tc);
        }
    }
    let meta = v8::Object::new(scope);
    for (k, v) in [
        ("redirectCount", f64::from(info.redirect_count)),
        ("transferSize", transfer as f64),
        ("encodedBodySize", info.encoded_body_size as f64),
        ("decodedBodySize", info.decoded_body_size as f64),
        ("responseStatus", f64::from(info.response_status)),
        ("finalResponseHeadersStart", final_hdr_rel),
        ("firstInterimResponseStart", first_interim_rel),
    ] {
        set_prop_f64(scope, meta, k, v);
    }
    let ct = if info.content_type.is_empty() {
        "text/html"
    } else {
        info.content_type.as_str()
    };
    for (k, v) in [
        ("nextHopProtocol", proto),
        ("deliveryType", delivery),
        ("contentType", ct),
        ("contentEncoding", info.content_encoding.as_str()),
        ("type", nav_type_str),
    ] {
        set_prop_str(scope, meta, k, v);
    }
    set_prop(scope, ps, "_navMeta", meta.into());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    set_prop(scope, ps, "_navEntry", undef);
}

/// Stamp measured navigation start & HTTP fetch timings onto the realm's
/// `performance.timing` / `performance.timeOrigin` / `PerformanceNavigationTiming`.
pub fn stamp_navigation_network_timing(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    info: NavigationNetworkTiming,
) {
    if let Some(perf) = prop_obj(scope, global, "performance") {
        stamp_perf_network_timing_on(scope, global, perf, info, None);
    }
}

/// Stamp measured navigation timing onto an iframe's own `Performance` object.
pub(crate) fn stamp_iframe_network_timing(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    perf: Local<'_, v8::Object>,
    info: NavigationNetworkTiming,
    frame_url: &str,
) {
    stamp_perf_network_timing_on(scope, global, perf, info, Some(frame_url));
}
