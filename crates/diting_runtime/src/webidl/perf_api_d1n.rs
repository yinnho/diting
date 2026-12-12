//! Phase D1n-3a: Native `Performance` interface and `globalThis.performance` singleton
//! (`performance.js` part 2).
//!
//! All internal fields (`marks`, `measures`, `navEntry`, `paintEntries`, `resources`,
//! `resourceCap`, `rtSecondary`, `rtFullPending`, `timeOrigin`, `timing`, `navigation`,
//! `memory`, `noise`, `evtCounts`) live inside `__diting_liftSlot(this)` so `performance`
//! carries zero own properties.

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::{make_native_fn, RawCb};
use super::perf_entries_d1n::{
    install_perf_entries, mint_mark, mint_measure, mint_nav, mint_paint, mint_resource, mk_op,
    read_op_st, read_st, ST_PERF_INIT, ST_PERF_LAST, ST_PERF_NOISE,
};
use super::perf_observer_d1n::po_emit;
use super::value_families::{build_iface, seal_iface};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn perf_api_external_refs() -> [RawCb; 9] {
    [
        cb_perf_ctor,
        cb_perf_acc,
        cb_perf_method,
        cb_perf_buf_full_timer,
        cb_ready_state_get,
        cb_ready_state_set,
        cb_popups_get,
        cb_popups_set,
        cb_popups_wrap_open,
    ]
}

fn throw_type_err(scope: &mut v8::PinScope<'_, '_>, msg: &str) {
    let s = v8_str(scope, msg);
    let e = v8::Exception::type_error(scope, s);
    scope.throw_exception(e);
}

fn throw_syntax_err(scope: &mut v8::PinScope<'_, '_>, msg: &str) {
    let s = v8_str(scope, msg);
    let e = v8::Exception::syntax_error(scope, s);
    scope.throw_exception(e);
}

fn perf_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    call_global(scope, global, "__diting_liftSlot", &[this.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn perf_now(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
) -> f64 {
    let clock_ms = get_prop(scope, global, "_OPS")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ops| call_method(scope, ops, "op_clock_ms", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    let to = get_prop(scope, this, "timeOrigin")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    let mut ms = clock_ms - to;
    let slot_obj = perf_slot(scope, global, this);
    let last = slot_obj
        .and_then(|s| get_prop(scope, s, "_lastNow"))
        .and_then(|v| v.number_value(scope))
        .unwrap_or_else(|| {
            st.get_index(scope, ST_PERF_LAST)
                .and_then(|v| v.number_value(scope))
                .unwrap_or(f64::NEG_INFINITY)
        });
    if ms < last {
        ms = last;
    }
    let mv = v8::Number::new(scope, ms);
    if let Some(s) = slot_obj {
        set_prop(scope, s, "_lastNow", mv.into());
    } else {
        st.set_index(scope, ST_PERF_LAST, mv.into());
    }
    let slot_noise = slot_obj
        .and_then(|s| get_prop(scope, s, "_noise"))
        .filter(|v| !v.is_undefined())
        .and_then(|v| v.number_value(scope));
    let own_noise = get_prop(scope, this, "_noise")
        .filter(|v| !v.is_undefined())
        .and_then(|v| v.number_value(scope));
    let noise = slot_noise.or(own_noise).unwrap_or_else(|| {
        st.get_index(scope, ST_PERF_NOISE)
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0)
    });
    ((ms - noise) * 10.0).floor() / 10.0 + noise
}

fn fp_rand(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>, idx: i32) -> f64 {
    let iv = v8::Integer::new(scope, idx);
    call_global(scope, global, "_fpRand", &[iv.into()])
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.5)
}

fn nav_timing<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
    ps: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(cached) =
        get_prop(scope, ps, "_navEntry").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(cached);
    }
    let t = get_prop(scope, this, "timing").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let nav_start = t
        .and_then(|o| get_prop(scope, o, "navigationStart"))
        .and_then(|v| v.number_value(scope))
        .filter(|&n| n != 0.0 && !n.is_nan());
    let time_origin = get_prop(scope, this, "timeOrigin")
        .and_then(|v| v.number_value(scope))
        .filter(|&n| n != 0.0 && !n.is_nan());
    let nav0 = nav_start.or(time_origin)?;
    let read_rel = |sc: &mut v8::PinScope<'_, '_>, k: &str| -> f64 {
        t.and_then(|o| get_prop(sc, o, k))
            .filter(|v| v.is_number())
            .and_then(|v| v.number_value(sc))
            .filter(|&v| v > 0.0)
            .map(|v| (v - nav0).max(0.0))
            .unwrap_or(0.0)
    };
    let load_end = t
        .and_then(|o| get_prop(scope, o, "loadEventEnd"))
        .and_then(|v| v.number_value(scope))
        .filter(|&n| n != 0.0 && !n.is_nan())
        .or(nav_start)
        .unwrap_or(nav0);
    let extra = v8::Object::new(scope);
    let s_nav = v8_str(scope, "navigation");
    set_prop(scope, extra, "initiatorType", s_nav.into());
    let s_empty = v8_str(scope, "");
    set_prop(scope, extra, "nextHopProtocol", s_empty.into());
    let s_type = v8_str(scope, "navigate");
    set_prop(scope, extra, "type", s_type.into());
    let z = v8::Integer::new(scope, 0);
    for k in [
        "redirectCount",
        "unloadEventStart",
        "unloadEventEnd",
        "transferSize",
        "encodedBodySize",
        "decodedBodySize",
    ] {
        set_prop(scope, extra, k, z.into());
    }
    let fs_raw = read_rel(scope, "fetchStart");
    let fs = if fs_raw == 0.0 { 1.0 } else { fs_raw };
    let fsv = v8::Number::new(scope, fs);
    set_prop(scope, extra, "fetchStart", fsv.into());
    for k in [
        "domainLookupStart",
        "domainLookupEnd",
        "connectStart",
        "connectEnd",
        "secureConnectionStart",
        "requestStart",
        "responseStart",
        "responseEnd",
        "domInteractive",
        "domContentLoadedEventStart",
        "domContentLoadedEventEnd",
        "domComplete",
        "loadEventStart",
        "loadEventEnd",
    ] {
        let v = read_rel(scope, k);
        let nv = v8::Number::new(scope, v);
        set_prop(scope, extra, k, nv.into());
    }
    if let Some(t_obj) = t {
        set_prop(scope, extra, "_liveTiming", t_obj.into());
        let nav0_v = v8::Number::new(scope, nav0);
        set_prop(scope, extra, "_liveNav0", nav0_v.into());
    }
    let ct = v8_str(scope, "text/html");
    set_prop(scope, extra, "contentType", ct.into());
    let href = get_prop(scope, global, "location")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let e = mint_nav(scope, global, st, &href, (load_end - nav0).max(0.0), extra)?;
    set_prop(scope, ps, "_navEntry", e.into());
    Some(e)
}

fn paint_timings<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
    ps: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    if let Some(cached) =
        get_prop(scope, ps, "_paintEntries").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        return cached;
    }
    let t = get_prop(scope, this, "timing").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let nav0 = t
        .and_then(|o| get_prop(scope, o, "navigationStart"))
        .and_then(|v| v.number_value(scope))
        .filter(|&n| n != 0.0 && !n.is_nan());
    let dcl_end = t
        .and_then(|o| get_prop(scope, o, "domContentLoadedEventEnd"))
        .and_then(|v| v.number_value(scope))
        .filter(|&n| n != 0.0 && !n.is_nan());
    let dcl = match (nav0, dcl_end) {
        (Some(n0), Some(de)) => (de - n0).max(1.0),
        _ => 300.0,
    };
    let r1 = fp_rand(scope, global, 644);
    let r2 = fp_rand(scope, global, 645);
    let fp = (dcl * (0.55 + r1 * 0.25)).floor().max(1.0);
    let fcp = (dcl * (0.78 + r2 * 0.2)).floor().max(fp + 1.0);
    let arr = v8::Array::new(scope, 2);
    if let Some(p1) = mint_paint(scope, global, st, "first-paint", fp) {
        arr.set_index(scope, 0, p1.into());
    }
    if let Some(p2) = mint_paint(scope, global, st, "first-contentful-paint", fcp) {
        arr.set_index(scope, 1, p2.into());
    }
    set_prop(scope, ps, "_paintEntries", arr.into());
    arr
}

fn rust_resources<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut out = Vec::new();
    let raw_s = {
        v8::tc_scope!(let tc, scope);
        let cmd = v8_str(tc, "resource_timings");
        let emp = v8_str(tc, "");
        call_global(tc, global, "_domRaw", &[cmd.into(), emp.into(), emp.into()])
            .filter(|v| v.boolean_value(tc))
            .map(|v| v.to_rust_string_lossy(tc))
            .unwrap_or_else(|| "[]".to_string())
    };
    let parsed = {
        v8::tc_scope!(let tc, scope);
        let sv = v8_str(tc, &raw_s);
        v8::json::parse(tc, sv).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    };
    let Some(arr) = parsed else {
        return out;
    };
    let to = get_prop(scope, this, "timeOrigin")
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    for i in 0..arr.length() {
        let Some(r) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let rec = v8::Object::new(scope);
        let name = get_prop(scope, r, "name")
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let nv = v8_str(scope, &name);
        set_prop(scope, rec, "name", nv.into());
        let start_n = get_prop(scope, r, "start")
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        let st_v = v8::Number::new(scope, (start_n - to).max(0.0));
        set_prop(scope, rec, "startTime", st_v.into());
        let dur_n = get_prop(scope, r, "duration")
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0)
            .max(0.0);
        let dv = v8::Number::new(scope, dur_n);
        set_prop(scope, rec, "duration", dv.into());
        let init = get_prop(scope, r, "initiatorType")
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "other".to_string());
        let iv = v8_str(scope, &init);
        set_prop(scope, rec, "initiatorType", iv.into());
        let bsize = get_prop(scope, r, "bodySize")
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        let bsv = v8::Number::new(scope, bsize);
        set_prop(scope, rec, "transferSize", bsv.into());
        set_prop(scope, rec, "encodedBodySize", bsv.into());
        set_prop(scope, rec, "decodedBodySize", bsv.into());
        let status = get_prop(scope, r, "status")
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        let stsv = v8::Number::new(scope, status);
        set_prop(scope, rec, "responseStatus", stsv.into());
        let rb = get_prop(scope, r, "renderBlocking").is_some_and(|v| v.boolean_value(scope));
        let rbv = v8::Boolean::new(scope, rb);
        set_prop(scope, rec, "renderBlocking", rbv.into());
        if let Some(entry) = mint_resource(scope, global, st, rec) {
            out.push(entry);
        }
    }
    out
}

fn resources_all<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
    ps: Local<'_, v8::Object>,
) -> Vec<(f64, Local<'s, v8::Object>)> {
    let mut items: Vec<(f64, Local<'s, v8::Object>)> = Vec::new();
    if let Some(res) =
        get_prop(scope, ps, "_resources").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..res.length() {
            if let Some(e) = res
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let t = get_prop(scope, e, "startTime")
                    .and_then(|v| v.number_value(scope))
                    .unwrap_or(0.0);
                items.push((t, e));
            }
        }
    }
    for e in rust_resources(scope, global, st, this) {
        let t = get_prop(scope, e, "startTime")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        items.push((t, e));
    }
    items.sort_by(|a, b| a.0.total_cmp(&b.0));
    items
}

fn all_entries<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    this: Local<'_, v8::Object>,
    ps: Local<'_, v8::Object>,
) -> Vec<Local<'s, v8::Object>> {
    let mut items: Vec<(f64, Local<'s, v8::Object>)> = Vec::new();
    if let Some(n) = nav_timing(scope, global, st, this, ps) {
        let t = get_prop(scope, n, "startTime")
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        items.push((t, n));
    }
    let paints = paint_timings(scope, global, st, this, ps);
    for i in 0..paints.length() {
        if let Some(e) = paints
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let t = get_prop(scope, e, "startTime")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(0.0);
            items.push((t, e));
        }
    }
    items.extend(resources_all(scope, global, st, this, ps));
    for key in ["_marks", "_measures"] {
        if let Some(arr) =
            get_prop(scope, ps, key).and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            for i in 0..arr.length() {
                if let Some(e) = arr
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let t = get_prop(scope, e, "startTime")
                        .and_then(|v| v.number_value(scope))
                        .unwrap_or(0.0);
                    items.push((t, e));
                }
            }
        }
    }
    items.sort_by(|a, b| a.0.total_cmp(&b.0));
    items.into_iter().map(|(_, e)| e).collect()
}

fn resolve_time_ref(
    scope: &mut v8::PinScope<'_, '_>,
    this: Local<'_, v8::Object>,
    ps: Local<'_, v8::Object>,
    name: &str,
) -> Option<f64> {
    if let Some(marks) =
        get_prop(scope, ps, "_marks").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let mut i = marks.length();
        while i > 0 {
            i -= 1;
            if let Some(m) = marks
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let mn = get_prop(scope, m, "name")
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if mn == name {
                    return get_prop(scope, m, "startTime").and_then(|v| v.number_value(scope));
                }
            }
        }
    }
    let t = get_prop(scope, this, "timing").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let nk = v8_str(scope, name);
    if !t.has(scope, nk.into()).unwrap_or(false) {
        return None;
    }
    let tv = get_prop(scope, t, name)?;
    if !tv.is_number() {
        return None;
    }
    let t_num = tv.number_value(scope)?;
    let nav0 = get_prop(scope, t, "navigationStart")
        .and_then(|v| v.number_value(scope))
        .filter(|&n| n != 0.0 && !n.is_nan())
        .or_else(|| get_prop(scope, this, "timeOrigin").and_then(|v| v.number_value(scope)))
        .unwrap_or(0.0);
    Some((t_num - nav0).max(0.0))
}

unsafe extern "C" fn cb_perf_buf_full_timer(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(this) = Local::<v8::Object>::try_from(args.data()) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(ps) = perf_slot(scope, global, this) else {
        return;
    };
    let Some(sec) =
        get_prop(scope, ps, "_rtSecondary").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    while sec.length() > 0 {
        let cap = get_prop(scope, ps, "_resourceCap")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(250);
        let res_len = get_prop(scope, ps, "_resources")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .map(|a| a.length())
            .unwrap_or(0);
        if res_len >= cap {
            v8::tc_scope!(let tc, scope);
            if let Some(ev_ctor) =
                get_prop(tc, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let ev_name = v8_str(tc, "resourcetimingbufferfull");
                let init = v8::Object::new(tc);
                let t = v8::Boolean::new(tc, true);
                set_prop(tc, init, "bubbles", t.into());
                if let Some(ev) = ev_ctor.new_instance(tc, &[ev_name.into(), init.into()]) {
                    let _ = call_method(tc, this, "dispatchEvent", &[ev.into()]);
                }
            }
        }
        let cap2 = get_prop(scope, ps, "_resourceCap")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(250);
        let Some(res) =
            get_prop(scope, ps, "_resources").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            break;
        };
        let res_len2 = res.length();
        if res_len2 >= cap2 {
            break;
        }
        let room = cap2 - res_len2;
        let z = v8::Integer::new(scope, 0);
        let rv = v8::Integer::new(scope, room as i32);
        if let Some(moved) = call_method(scope, sec.into(), "splice", &[z.into(), rv.into()])
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let mut rl = res.length();
            for i in 0..moved.length() {
                if let Some(e) = moved.get_index(scope, i) {
                    res.set_index(scope, rl, e);
                    rl += 1;
                }
            }
        } else {
            break;
        }
    }
    let empty = v8::Array::new(scope, 0);
    set_prop(scope, ps, "_rtSecondary", empty.into());
    let f = v8::Boolean::new(scope, false);
    set_prop(scope, ps, "_rtFullPending", f.into());
}

unsafe extern "C" fn cb_perf_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = read_st(scope, global, args.data()) else {
        return;
    };
    if !st
        .get_index(scope, ST_PERF_INIT)
        .is_some_and(|v| v.boolean_value(scope))
    {
        throw_type_err(
            scope,
            "Failed to construct 'Performance': Illegal constructor",
        );
        return;
    }
    let Some(ps) = perf_slot(scope, global, args.this()) else {
        return;
    };
    let a1 = v8::Array::new(scope, 0);
    let a2 = v8::Array::new(scope, 0);
    let a3 = v8::Array::new(scope, 0);
    let a4 = v8::Array::new(scope, 0);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let cap = v8::Integer::new(scope, 250);
    let f = v8::Boolean::new(scope, false);
    let z = v8::Integer::new(scope, 0);
    set_prop(scope, ps, "_marks", a1.into());
    set_prop(scope, ps, "_measures", a2.into());
    set_prop(scope, ps, "_navEntry", null_v);
    set_prop(scope, ps, "_paintEntries", null_v);
    set_prop(scope, ps, "_resources", a3.into());
    set_prop(scope, ps, "_resourceCap", cap.into());
    set_prop(scope, ps, "_rtSecondary", a4.into());
    set_prop(scope, ps, "_rtFullPending", f.into());
    set_prop(scope, ps, "_timeOrigin", z.into());
    let timing = v8::Object::new(scope);
    set_prop(scope, timing, "navigationStart", z.into());
    set_prop(scope, timing, "domContentLoadedEventEnd", z.into());
    set_prop(scope, timing, "loadEventEnd", z.into());
    set_prop(scope, ps, "_timing", timing.into());
    let nav = v8::Object::new(scope);
    set_prop(scope, nav, "type", z.into());
    set_prop(scope, nav, "redirectCount", z.into());
    set_prop(scope, ps, "_navigation", nav.into());
    let mem = v8::Object::new(scope);
    let lim = v8::Number::new(scope, 2172649472.0);
    let tot = v8::Number::new(scope, 19321856.0);
    let used = v8::Number::new(scope, 16781520.0);
    set_prop(scope, mem, "jsHeapSizeLimit", lim.into());
    set_prop(scope, mem, "totalJSHeapSize", tot.into());
    set_prop(scope, mem, "usedJSHeapSize", used.into());
    set_prop(scope, ps, "_memory", mem.into());
}

unsafe extern "C" fn cb_perf_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(ps) = perf_slot(scope, global, args.this()) else {
        return;
    };
    let op = args.data().int32_value(scope).unwrap_or(-1);
    match op {
        0 => {
            if let Some(v) = get_prop(scope, ps, "_timeOrigin") {
                rv.set(v);
            }
        }
        1 => {
            if let Some(v) = get_prop(scope, ps, "_timing") {
                rv.set(v);
            }
        }
        2 => {
            if let Some(v) = get_prop(scope, ps, "_navigation") {
                rv.set(v);
            }
        }
        3 => {
            if let Some(v) = get_prop(scope, ps, "_memory") {
                rv.set(v);
            }
        }
        4 => {
            if let Some(ec) = get_prop(scope, ps, "_evtCounts").filter(|v| v.boolean_value(scope)) {
                rv.set(ec);
                return;
            }
            if let (Some(ec_proto), Some(oc)) = (
                get_prop(scope, global, "EventCounts")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|c| get_prop(scope, c, "prototype")),
                get_prop(scope, global, "Object")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) {
                if let Some(ec) = call_method(scope, oc, "create", &[ec_proto]) {
                    set_prop(scope, ps, "_evtCounts", ec);
                    rv.set(ec);
                }
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_perf_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some((st, op)) = read_op_st(scope, global, args.data()) else {
        return;
    };
    let this = args.this();
    let Some(ps) = perf_slot(scope, global, this) else {
        return;
    };
    match op {
        0 => {
            // now()
            let v = perf_now(scope, global, st, this);
            rv.set(v8::Number::new(scope, v).into());
        }
        1 => {
            // mark(name, options)
            const PRE: &str = "Failed to execute 'mark' on 'Performance'";
            if args.length() == 0 {
                throw_type_err(
                    scope,
                    "Failed to execute 'mark' on 'Performance': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Some(name) = super::convert::dom_string(scope, args.get(0), PRE) else {
                return;
            };
            let opts = Local::<v8::Object>::try_from(args.get(1)).ok();
            let t = opts
                .and_then(|o| get_prop(scope, o, "startTime"))
                .filter(|v| v.is_number())
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite())
                .unwrap_or_else(|| perf_now(scope, global, st, this));
            let detail = opts.and_then(|o| {
                let dk = v8_str(scope, "detail");
                if o.has(scope, dk.into()).unwrap_or(false) {
                    get_prop(scope, o, "detail")
                } else {
                    None
                }
            });
            if let Some(e) = mint_mark(scope, global, st, &name, t, detail) {
                if let Some(marks) =
                    get_prop(scope, ps, "_marks").and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    let len = marks.length();
                    marks.set_index(scope, len, e.into());
                    if marks.length() > 500 {
                        let _ = call_method(scope, marks.into(), "shift", &[]);
                    }
                }
                po_emit(scope, global, st, e);
                rv.set(e.into());
            }
        }
        2 => {
            // measure(name, start, end)
            const PRE: &str = "Failed to execute 'measure' on 'Performance'";
            if args.length() == 0 {
                throw_type_err(
                    scope,
                    "Failed to execute 'measure' on 'Performance': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Some(name) = super::convert::dom_string(scope, args.get(0), PRE) else {
                return;
            };
            let mut start_t = 0.0_f64;
            let mut end_t = perf_now(scope, global, st, this);
            let mut detail_v: Option<Local<v8::Value>> = None;
            let a_start = args.get(1);
            if a_start.is_object() {
                if let Ok(opts) = Local::<v8::Object>::try_from(a_start) {
                    if let Some(dv) = get_prop(scope, opts, "detail").filter(|v| !v.is_undefined())
                    {
                        detail_v = Some(dv);
                    }
                    let opt_start = get_prop(scope, opts, "start").filter(|v| !v.is_undefined());
                    let opt_end = get_prop(scope, opts, "end").filter(|v| !v.is_undefined());
                    let opt_dur = get_prop(scope, opts, "duration")
                        .filter(|v| !v.is_undefined())
                        .and_then(|v| v.number_value(scope))
                        .filter(|n| n.is_finite());
                    if let Some(sv) = opt_start {
                        if let Some(n) = sv
                            .is_number()
                            .then(|| sv.number_value(scope))
                            .flatten()
                            .filter(|n| n.is_finite())
                        {
                            start_t = n;
                        } else {
                            let Some(s) = super::convert::dom_string(scope, sv, PRE) else {
                                return;
                            };
                            let Some(t0) = resolve_time_ref(scope, this, ps, &s) else {
                                throw_syntax_err(
                                    scope,
                                    &format!("Failed to execute 'measure' on 'Performance': The mark '{s}' does not exist."),
                                );
                                return;
                            };
                            start_t = t0;
                        }
                    }
                    if let Some(ev) = opt_end {
                        if let Some(n) = ev
                            .is_number()
                            .then(|| ev.number_value(scope))
                            .flatten()
                            .filter(|n| n.is_finite())
                        {
                            end_t = n;
                        } else {
                            let Some(s) = super::convert::dom_string(scope, ev, PRE) else {
                                return;
                            };
                            let Some(t1) = resolve_time_ref(scope, this, ps, &s) else {
                                throw_syntax_err(
                                    scope,
                                    &format!("Failed to execute 'measure' on 'Performance': The mark '{s}' does not exist."),
                                );
                                return;
                            };
                            end_t = t1;
                        }
                    } else if let Some(d) = opt_dur {
                        end_t = start_t + d;
                    }
                    if opt_start.is_none() {
                        if let Some(d) = opt_dur {
                            start_t = end_t - d;
                        }
                    }
                }
            } else if !a_start.is_null_or_undefined() {
                if a_start.is_number() {
                    if let Some(n) = a_start.number_value(scope).filter(|n| n.is_finite()) {
                        start_t = n;
                    }
                } else {
                    let Some(s) = super::convert::dom_string(scope, a_start, PRE) else {
                        return;
                    };
                    let Some(t0) = resolve_time_ref(scope, this, ps, &s) else {
                        throw_syntax_err(
                            scope,
                            &format!(
                                "Failed to execute 'measure' on 'Performance': The mark '{s}' does not exist."
                            ),
                        );
                        return;
                    };
                    start_t = t0;
                }
            }
            let a_end = args.get(2);
            if !a_start.is_object() && !a_end.is_null_or_undefined() {
                if a_end.is_number() {
                    if let Some(n) = a_end.number_value(scope).filter(|n| n.is_finite()) {
                        end_t = n;
                    }
                } else {
                    let Some(s) = super::convert::dom_string(scope, a_end, PRE) else {
                        return;
                    };
                    let Some(t1) = resolve_time_ref(scope, this, ps, &s) else {
                        throw_syntax_err(
                            scope,
                            &format!(
                                "Failed to execute 'measure' on 'Performance': The mark '{s}' does not exist."
                            ),
                        );
                        return;
                    };
                    end_t = t1;
                }
            }
            if let Some(e) =
                mint_measure(scope, global, st, &name, start_t, end_t - start_t, detail_v)
            {
                if let Some(measures) = get_prop(scope, ps, "_measures")
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    let len = measures.length();
                    measures.set_index(scope, len, e.into());
                    if measures.length() > 500 {
                        let _ = call_method(scope, measures.into(), "shift", &[]);
                    }
                }
                po_emit(scope, global, st, e);
                rv.set(e.into());
            }
        }
        3 => {
            // getEntries()
            let list = all_entries(scope, global, st, this, ps);
            let out = v8::Array::new(scope, list.len() as i32);
            for (i, e) in list.into_iter().enumerate() {
                out.set_index(scope, i as u32, e.into());
            }
            rv.set(out.into());
        }
        4 => {
            // getEntriesByName(name, type)
            const PRE: &str = "Failed to execute 'getEntriesByName' on 'Performance'";
            if args.length() == 0 {
                throw_type_err(
                    scope,
                    "Failed to execute 'getEntriesByName' on 'Performance': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Some(want_name) = super::convert::dom_string(scope, args.get(0), PRE) else {
                return;
            };
            let want_type = if args.get(1).is_undefined() {
                None
            } else {
                let Some(t) = super::convert::dom_string(scope, args.get(1), PRE) else {
                    return;
                };
                Some(t)
            };
            let list = all_entries(scope, global, st, this, ps);
            let out = v8::Array::new(scope, 0);
            let mut oi = 0u32;
            for e in list {
                let en = get_prop(scope, e, "name")
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let et = get_prop(scope, e, "entryType")
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if en == want_name && want_type.as_deref().is_none_or(|t| t == et) {
                    out.set_index(scope, oi, e.into());
                    oi += 1;
                }
            }
            rv.set(out.into());
        }
        5 => {
            // getEntriesByType(type)
            const PRE: &str = "Failed to execute 'getEntriesByType' on 'Performance'";
            if args.length() == 0 {
                throw_type_err(
                    scope,
                    "Failed to execute 'getEntriesByType' on 'Performance': 1 argument required, but only 0 present.",
                );
                return;
            }
            let Some(want) = super::convert::dom_string(scope, args.get(0), PRE) else {
                return;
            };
            let out = v8::Array::new(scope, 0);
            match want.as_str() {
                "navigation" => {
                    if let Some(n) = nav_timing(scope, global, st, this, ps) {
                        out.set_index(scope, 0, n.into());
                    }
                }
                "paint" => {
                    let paints = paint_timings(scope, global, st, this, ps);
                    for i in 0..paints.length() {
                        if let Some(e) = paints.get_index(scope, i) {
                            out.set_index(scope, i, e);
                        }
                    }
                }
                "mark" => {
                    if let Some(arr) = get_prop(scope, ps, "_marks")
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        for i in 0..arr.length() {
                            if let Some(e) = arr.get_index(scope, i) {
                                out.set_index(scope, i, e);
                            }
                        }
                    }
                }
                "measure" => {
                    if let Some(arr) = get_prop(scope, ps, "_measures")
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        for i in 0..arr.length() {
                            if let Some(e) = arr.get_index(scope, i) {
                                out.set_index(scope, i, e);
                            }
                        }
                    }
                }
                "resource" => {
                    for (i, (_, e)) in resources_all(scope, global, st, this, ps)
                        .into_iter()
                        .enumerate()
                    {
                        out.set_index(scope, i as u32, e.into());
                    }
                }
                _ => {}
            }
            rv.set(out.into());
        }
        6 | 7 => {
            // clearMarks / clearMeasures
            let key = if op == 6 { "_marks" } else { "_measures" };
            let pre = if op == 6 {
                "Failed to execute 'clearMarks' on 'Performance'"
            } else {
                "Failed to execute 'clearMeasures' on 'Performance'"
            };
            if args.get(0).is_undefined() {
                let empty = v8::Array::new(scope, 0);
                set_prop(scope, ps, key, empty.into());
                return;
            }
            let Some(drop_name) = super::convert::dom_string(scope, args.get(0), pre) else {
                return;
            };
            let next = v8::Array::new(scope, 0);
            let mut ni = 0u32;
            if let Some(arr) =
                get_prop(scope, ps, key).and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                for i in 0..arr.length() {
                    if let Some(e) = arr
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let en = get_prop(scope, e, "name")
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        if en != drop_name {
                            next.set_index(scope, ni, e.into());
                            ni += 1;
                        }
                    }
                }
            }
            set_prop(scope, ps, key, next.into());
        }
        8 => {
            // setResourceTimingBufferSize(maxSize)
            if let Some(n) = args
                .get(0)
                .number_value(scope)
                .filter(|n| n.is_finite() && *n >= 0.0)
            {
                let cap = v8::Number::new(scope, n.floor());
                set_prop(scope, ps, "_resourceCap", cap.into());
            }
        }
        9 => {
            // clearResourceTimings()
            let empty = v8::Array::new(scope, 0);
            set_prop(scope, ps, "_resources", empty.into());
            v8::tc_scope!(let tc, scope);
            let cmd = v8_str(tc, "resource_timings_clear");
            let emp = v8_str(tc, "");
            let _ = call_global(tc, global, "_domRaw", &[cmd.into(), emp.into(), emp.into()]);
        }
        10 => {
            // _recordResource(o)
            let Ok(o) = Local::<v8::Object>::try_from(args.get(0)) else {
                return;
            };
            if !get_prop(scope, o, "name").is_some_and(|v| v.is_string()) {
                return;
            }
            let Some(re) = mint_resource(scope, global, st, o) else {
                return;
            };
            po_emit(scope, global, st, re);
            let cap = get_prop(scope, ps, "_resourceCap")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(250);
            let (Some(res), Some(sec)) = (
                get_prop(scope, ps, "_resources")
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
                get_prop(scope, ps, "_rtSecondary")
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
            ) else {
                return;
            };
            if res.length() < cap && sec.length() == 0 {
                let rl = res.length();
                res.set_index(scope, rl, re.into());
                return;
            }
            if sec.length() < cap.max(250) {
                let sl = sec.length();
                sec.set_index(scope, sl, re.into());
            }
            if !get_prop(scope, ps, "_rtFullPending").is_some_and(|v| v.boolean_value(scope)) {
                let t = v8::Boolean::new(scope, true);
                set_prop(scope, ps, "_rtFullPending", t.into());
                if let Some(cb) =
                    make_native_fn(scope, cb_perf_buf_full_timer, "", 0, Some(this.into()))
                {
                    let z = v8::Integer::new(scope, 0);
                    let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
                }
            }
        }
        11 => {
            // _resetDerived()
            let null_v: Local<v8::Value> = v8::null(scope).into();
            set_prop(scope, ps, "_navEntry", null_v);
            set_prop(scope, ps, "_paintEntries", null_v);
        }
        _ => {}
    }
}

pub fn install_performance(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let Some(slot) = install_perf_entries(scope, global) else {
        return;
    };
    let pk = priv_sym(scope, "diting:perf_slot");
    let _ = global.set_private(scope, pk, slot);
    let Some(st) = read_st(scope, global, slot) else {
        return;
    };

    if let Some((ctor, proto)) =
        build_iface(scope, global, "Performance", 0, cb_perf_ctor, Some(slot))
    {
        for (name, op) in [
            ("timeOrigin", 0),
            ("timing", 1),
            ("navigation", 2),
            ("memory", 3),
            ("eventCounts", 4),
        ] {
            let ov = v8::Integer::new(scope, op);
            let gn = format!("get {name}");
            if let Some(gf) = make_native_fn(scope, cb_perf_acc, &gn, 0, Some(ov.into())) {
                def_acc_on(scope, global, proto, name, gf, None);
            }
        }
        for (name, len, op, attr) in [
            ("now", 0, 0, PropertyAttribute::NONE),
            ("mark", 1, 1, PropertyAttribute::NONE),
            ("measure", 1, 2, PropertyAttribute::NONE),
            ("getEntries", 0, 3, PropertyAttribute::NONE),
            ("getEntriesByName", 1, 4, PropertyAttribute::NONE),
            ("getEntriesByType", 1, 5, PropertyAttribute::NONE),
            ("clearMarks", 0, 6, PropertyAttribute::NONE),
            ("clearMeasures", 0, 7, PropertyAttribute::NONE),
            ("setResourceTimingBufferSize", 1, 8, PropertyAttribute::NONE),
            ("clearResourceTimings", 0, 9, PropertyAttribute::NONE),
            ("_recordResource", 1, 10, PropertyAttribute::DONT_ENUM),
            ("_resetDerived", 0, 11, PropertyAttribute::DONT_ENUM),
        ] {
            let os = mk_op(scope, global, slot, op);
            if let Some(f) = make_native_fn(scope, cb_perf_method, name, len, Some(os)) {
                let k = v8_str(scope, name);
                let _ = proto.define_own_property(scope, k.into(), f.into(), attr);
            }
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);

        if !get_prop(scope, global, "performance").is_some_and(|v| v.boolean_value(scope)) {
            let t = v8::Boolean::new(scope, true);
            st.set_index(scope, ST_PERF_INIT, t.into());
            let inst = Local::<v8::Function>::try_from(ctor)
                .ok()
                .and_then(|f| f.new_instance(scope, &[]));
            let f = v8::Boolean::new(scope, false);
            st.set_index(scope, ST_PERF_INIT, f.into());
            if let Some(p) = inst {
                set_prop(scope, global, "performance", p.into());
            }
        }
    }
    // Hidden accessor on `globalThis.__documentReadyState__` so real page loads
    // (which transition loading -> interactive -> complete) update live
    // PerformanceNavigationTiming / performance.timing timestamps and run
    // parser-time `<details>` initialization without affecting standalone tests.
    if let (Some(gf), Some(sf)) = (
        make_native_fn(scope, cb_ready_state_get, "", 0, None),
        make_native_fn(scope, cb_ready_state_set, "", 1, None),
    ) {
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let k: Local<v8::Name> = v8_str(scope, "__documentReadyState__").into();
        let _ = global.define_property(scope, k, &desc);
    }
    // Hidden accessor on `globalThis.__diting_popups` to augment CDP popup
    // handles with retained `Array`, `performance`, and lazy `onload` timing
    // without modifying `window.open` on non-CDP realms.
    if let (Some(gf), Some(sf)) = (
        make_native_fn(scope, cb_popups_get, "", 0, None),
        make_native_fn(scope, cb_popups_set, "", 1, None),
    ) {
        let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        desc.set_enumerable(false);
        desc.set_configurable(true);
        let k: Local<v8::Name> = v8_str(scope, "__diting_popups").into();
        let _ = global.define_property(scope, k, &desc);
    }
}

fn priv_sym<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str) -> Local<'s, v8::Private> {
    let k = v8_str(scope, name);
    v8::Private::for_api(scope, Some(k))
}

pub(crate) fn set_lifecycle_flag(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    val: bool,
) {
    let sym = priv_sym(scope, name);
    let bv = v8::Boolean::new(scope, val);
    let _ = global.set_private(scope, sym, bv.into());
}

pub(crate) fn has_lifecycle_flag(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> bool {
    let sym = priv_sym(scope, name);
    global
        .get_private(scope, sym)
        .is_some_and(|v| v.boolean_value(scope))
}

pub(super) fn create_iframe_performance<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pk = priv_sym(scope, "diting:perf_slot");
    let slot = global.get_private(scope, pk)?;
    let st = read_st(scope, global, slot)?;
    let ctor = get_prop(scope, global, "Performance")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let tv = v8::Boolean::new(scope, true);
    st.set_index(scope, ST_PERF_INIT, tv.into());
    let inst = ctor.new_instance(scope, &[]);
    let fv = v8::Boolean::new(scope, false);
    st.set_index(scope, ST_PERF_INIT, fv.into());
    let perf = inst?;
    let clock_ms = get_prop(scope, global, "_OPS")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ops| call_method(scope, ops, "op_clock_ms", &[]))
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or_else(|| now_epoch_ms(scope, global));
    if let Some(ps) = perf_slot(scope, global, perf) {
        let to_v = v8::Number::new(scope, clock_ms);
        let zero = v8::Number::new(scope, 0.0);
        set_prop(scope, ps, "_timeOrigin", to_v.into());
        set_prop(scope, ps, "_noise", zero.into());
        if let Some(timing) =
            get_prop(scope, ps, "_timing").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            set_prop(scope, timing, "navigationStart", to_v.into());
        }
    }
    Some(perf)
}

pub(crate) fn take_lifecycle_flag(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
) -> bool {
    let had = has_lifecycle_flag(scope, global, name);
    if had {
        set_lifecycle_flag(scope, global, name, false);
    }
    had
}

fn now_epoch_ms(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    get_prop(scope, global, "Date")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| call_method(scope, d, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0)
}

pub(crate) fn stamp_page_lifecycle_timing(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    phase: &str,
) {
    let Some(perf) =
        get_prop(scope, global, "performance").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(ps) = perf_slot(scope, global, perf) else {
        return;
    };
    let Some(timing) =
        get_prop(scope, ps, "_timing").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let timing_store = call_global(scope, global, "__diting_liftSlot", &[timing.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or(timing);
    let nav0 = get_prop(scope, timing_store, "navigationStart")
        .and_then(|v| v.number_value(scope))
        .filter(|&n| n > 0.0 && n.is_finite())
        .or_else(|| {
            get_prop(scope, ps, "_timeOrigin")
                .and_then(|v| v.number_value(scope))
                .filter(|&n| n > 0.0 && n.is_finite())
        })
        .unwrap_or_else(|| now_epoch_ms(scope, global));
    let now = now_epoch_ms(scope, global).max(nav0 + 1.0);
    let z: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let nv: Local<v8::Value> = v8::Number::new(scope, now).into();
    match phase {
        "loading" => {
            for k in [
                "domInteractive",
                "domContentLoadedEventStart",
                "domContentLoadedEventEnd",
                "domComplete",
                "loadEventStart",
                "loadEventEnd",
            ] {
                set_prop(scope, timing_store, k, z);
            }
        }
        "interactive" => {
            set_prop(scope, timing_store, "domInteractive", nv);
            set_prop(scope, timing_store, "domContentLoadedEventStart", nv);
            set_prop(scope, timing_store, "domContentLoadedEventEnd", z);
            set_prop(scope, timing_store, "domComplete", z);
            set_prop(scope, timing_store, "loadEventStart", z);
            set_prop(scope, timing_store, "loadEventEnd", z);
        }
        "dcl-end" => {
            let dcl_start = get_prop(scope, timing_store, "domContentLoadedEventStart")
                .and_then(|v| v.number_value(scope))
                .unwrap_or(nav0 + 1.0);
            let end = now.max(dcl_start);
            let ev: Local<v8::Value> = v8::Number::new(scope, end).into();
            set_prop(scope, timing_store, "domContentLoadedEventEnd", ev);
        }
        "complete" => {
            let dcl_end = get_prop(scope, timing_store, "domContentLoadedEventEnd")
                .and_then(|v| v.number_value(scope))
                .filter(|&n| n > 0.0)
                .unwrap_or(now);
            let cur = now.max(dcl_end);
            let cv: Local<v8::Value> = v8::Number::new(scope, cur).into();
            set_prop(scope, timing_store, "domComplete", cv);
            set_prop(scope, timing_store, "loadEventStart", cv);
            set_prop(scope, timing_store, "loadEventEnd", z);
        }
        "load-end" => {
            let load_start = get_prop(scope, timing_store, "loadEventStart")
                .and_then(|v| v.number_value(scope))
                .filter(|&n| n > 0.0)
                .unwrap_or(now);
            let end = now.max(load_start);
            let ev: Local<v8::Value> = v8::Number::new(scope, end).into();
            set_prop(scope, timing_store, "loadEventEnd", ev);
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_ready_state_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let sym = priv_sym(scope, "__diting_readyState_val");
    if let Some(v) = global.get_private(scope, sym) {
        rv.set(v);
    } else {
        rv.set_undefined();
    }
}

unsafe extern "C" fn cb_ready_state_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let val = args.get(0);
    let sym = priv_sym(scope, "__diting_readyState_val");
    let _ = global.set_private(scope, sym, val);
    if !val.is_string() {
        return;
    }
    let state_str = val.to_rust_string_lossy(scope);
    match state_str.as_str() {
        "loading" => {
            stamp_page_lifecycle_timing(scope, global, "loading");
        }
        "interactive" => {
            stamp_page_lifecycle_timing(scope, global, "interactive");
            set_lifecycle_flag(scope, global, "_pendingDclLifecycle", true);
            super::dom_shims_d1d::run_details_parser_init(scope, global);
        }
        "complete" => {
            stamp_page_lifecycle_timing(scope, global, "complete");
            set_lifecycle_flag(scope, global, "_pendingPageLoadLifecycle", true);
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_popups_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let sym = priv_sym(scope, "__diting_popups_val");
    if let Some(v) = global.get_private(scope, sym) {
        rv.set(v);
    } else {
        rv.set_undefined();
    }
}

unsafe extern "C" fn cb_popups_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let val = args.get(0);
    let sym = priv_sym(scope, "__diting_popups_val");
    let _ = global.set_private(scope, sym, val);
    if val.is_object() {
        if let Some(resolver) = v8::PromiseResolver::new(scope) {
            let _ = resolver.resolve(scope, v8::undefined(scope).into());
            if let Some(cb) = make_native_fn(scope, cb_popups_wrap_open, "", 0, None) {
                let _ = resolver.get_promise(scope).then(scope, cb);
            }
        }
    }
}

unsafe extern "C" fn cb_popups_wrap_open(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    v8::tc_scope!(let tc, scope);
    let src = v8_str(
        tc,
        r#"(function(){
            var origOpen = window.open;
            if (typeof origOpen !== 'function' || origOpen.__ditingTimingWrapped) return;
            var wrapped = function open(url, target, features) {
                var h = origOpen.apply(this, arguments);
                if (!h || h === window || h.__ditingTimingAttached) return h;
                h.__ditingTimingAttached = true;
                var origin = Date.now();
                var marks = [];
                var timing = { navigationStart: origin, loadEventStart: 0, loadEventEnd: 0 };
                var navEntry = {
                    entryType: 'navigation',
                    startTime: 0,
                    get loadEventStart() { return timing.loadEventStart > 0 ? Math.max(0, timing.loadEventStart - origin) : 0; },
                    get loadEventEnd() { return timing.loadEventEnd > 0 ? Math.max(0, timing.loadEventEnd - origin) : 0; },
                    get duration() { return this.loadEventEnd; }
                };
                var perf = {
                    get timeOrigin() { return origin; },
                    get timing() { return timing; },
                    now: function() { return Math.max(0, Date.now() - origin); },
                    mark: function(n) { marks.push({ name: String(n), entryType: 'mark', startTime: perf.now(), duration: 0 }); },
                    getEntriesByName: function(n) { var s = String(n); return marks.filter(function(m){ return m.name === s; }); },
                    getEntriesByType: function(t) { return t === 'navigation' ? [navEntry] : t === 'mark' ? marks.slice() : []; }
                };
                h.Array = Array;
                h.performance = perf;
                var initialHref = (h.location && h.location.href) || 'about:blank';
                var isSameOrigin = (initialHref === 'about:blank');
                if (!isSameOrigin) {
                    try {
                        isSameOrigin = new URL(initialHref, location.href).origin === location.origin;
                    } catch (e) {}
                }
                if (isSameOrigin && document && document.implementation && typeof document.implementation.createHTMLDocument === 'function') {
                    try {
                        var pdoc = document.implementation.createHTMLDocument('');
                        Object.defineProperty(pdoc, 'defaultView', { value: h, configurable: true });
                        Object.defineProperty(pdoc, 'URL', { get: function() { return (h.location && h.location.href) || 'about:blank'; }, configurable: true });
                        h.document = pdoc;
                        h.top = h;
                        h.self = h;
                        h.window = h;
                        h.parent = h;
                        h.origin = location.origin;
                    } catch (e) {}
                }
                var onloadCb = null;
                var loadStarted = false;
                function startLoadIfNeeded() {
                    if (loadStarted) return;
                    var href = h.location && h.location.href;
                    if (!href || href === 'about:blank') return;
                    try {
                        var u = new URL(href, location.href);
                        if (u.origin !== location.origin) return;
                    } catch (e) { return; }
                    loadStarted = true;
                    fetch(href).then(function(r){ return r.text().catch(function(){}); }, function(){}).then(function(){
                        if (h.closed) return;
                        var tStart = Math.max(origin + 1, Date.now());
                        timing.loadEventStart = tStart;
                        timing.loadEventEnd = 0;
                        if (typeof onloadCb === 'function') {
                            try { onloadCb.call(h, new Event('load')); } catch (e) {}
                        }
                        Promise.resolve().then(function(){
                            timing.loadEventEnd = Math.max(tStart, Date.now());
                        });
                    });
                }
                Object.defineProperty(h, 'onload', {
                    configurable: true,
                    enumerable: true,
                    get: function() { return onloadCb; },
                    set: function(fn) {
                        onloadCb = (typeof fn === 'function') ? fn : null;
                        if (onloadCb) startLoadIfNeeded();
                    }
                });
                return h;
            };
            wrapped.__ditingTimingWrapped = true;
            window.open = wrapped;
        })()"#,
    );
    if let Some(script) = v8::Script::compile(tc, src, None) {
        let _ = script.run(tc);
    }
    if tc.has_caught() {
        tc.reset();
    }
}
