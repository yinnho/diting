//! Phase D1n-3a: Native `PerformanceServerTiming`, `EventCounts`,
//! `PerformanceObserverEntryList`, and `PerformanceObserver` (`performance.js` part 1b).

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::perf_entries_d1n::{
    get_dropped_count, is_window_global, mk_op, object_create_proto, read_op_st, read_st,
    throw_illegal_ctor, throw_type_err, RESERVED_TIMING_ATTRS, ST_POEL_WM, ST_PO_KICK_FN,
    ST_PO_LIVE, ST_PO_SCHED, ST_PO_WM, ST_PST_WM, ST_SUPPORTED_TYPES, SUPPORTED_ENTRY_TYPES,
};
use super::value_families::{build_iface, seal_iface};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn perf_observer_external_refs() -> [RawCb; 9] {
    [
        cb_pst_ctor,
        cb_pst_acc,
        cb_ec_ctor,
        cb_ec_member,
        cb_poel_ctor,
        cb_poel_method,
        cb_po_ctor_method,
        cb_po_kick,
        cb_po_supported_types,
    ]
}

fn mint_poel<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    entries: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    let obj = object_create_proto(scope, global, "PerformanceObserverEntryList")?;
    if let Some(wm) = st
        .get_index(scope, ST_POEL_WM)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        wm_set(scope, wm, obj.into(), entries.into());
    }
    Some(obj)
}

fn schedule_po_kick(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
) {
    if st
        .get_index(scope, ST_PO_SCHED)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let t = v8::Boolean::new(scope, true);
    st.set_index(scope, ST_PO_SCHED, t.into());
    let Some(kick) = st.get_index(scope, ST_PO_KICK_FN) else {
        return;
    };
    if get_prop(scope, global, "queueMicrotask").is_some_and(|v| v.is_function()) {
        let _ = call_global(scope, global, "queueMicrotask", &[kick]);
    } else if let Some(p_ctor) =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(p) = call_method(scope, p_ctor, "resolve", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, p, "then", &[kick]);
        }
    }
}

pub(super) fn po_emit(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    entry: Local<'_, v8::Object>,
) {
    let (Some(live), Some(po_wm)) = (
        st.get_index(scope, ST_PO_LIVE)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        st.get_index(scope, ST_PO_WM)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let len = live.length();
    if len == 0 {
        return;
    }
    let Some(etype) = get_prop(scope, entry, "entryType") else {
        return;
    };
    let mut any = false;
    for i in 0..len {
        let Some(obs) = live.get_index(scope, i) else {
            continue;
        };
        let Some(rec) =
            wm_get(scope, po_wm, obs).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(types) =
            get_prop(scope, rec, "types").and_then(|v| Local::<v8::Set>::try_from(v).ok())
        else {
            continue;
        };
        if !types.has(scope, etype).unwrap_or(false) {
            continue;
        }
        if let Some(q) =
            get_prop(scope, rec, "queue").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let ql = q.length();
            q.set_index(scope, ql, entry.into());
            any = true;
        }
    }
    if any {
        schedule_po_kick(scope, global, st);
    }
}

unsafe extern "C" fn cb_po_kick(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(st) = read_st(scope, global, args.data()) else {
        return;
    };
    let f = v8::Boolean::new(scope, false);
    st.set_index(scope, ST_PO_SCHED, f.into());
    let (Some(live), Some(po_wm)) = (
        st.get_index(scope, ST_PO_LIVE)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        st.get_index(scope, ST_PO_WM)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let snap = call_method(scope, live.into(), "slice", &[])
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .unwrap_or(live);
    for i in 0..snap.length() {
        let Some(obs) = snap.get_index(scope, i) else {
            continue;
        };
        let Some(rec) =
            wm_get(scope, po_wm, obs).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(q) =
            get_prop(scope, rec, "queue").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let qlen = q.length();
        let force_kick = get_prop(scope, rec, "forceKick").is_some_and(|v| v.boolean_value(scope));
        if qlen == 0 && !force_kick {
            continue;
        }
        let fb = v8::Boolean::new(scope, false);
        set_prop(scope, rec, "forceKick", fb.into());
        let batch = sort_entries_by_start(scope, q);
        let z = v8::Integer::new(scope, 0);
        set_prop(scope, q.into(), "length", z.into());
        let Some(cb) =
            get_prop(scope, rec, "cb").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            continue;
        };
        let Some(list_obj) = mint_poel(scope, global, st, batch) else {
            continue;
        };
        let opts_obj = v8::Object::new(scope);
        let req_dropped =
            get_prop(scope, rec, "reqDropped").is_some_and(|v| v.boolean_value(scope));
        if req_dropped {
            set_prop(scope, rec, "reqDropped", fb.into());
            let mut total_dropped = 0u32;
            if let Some(ts) =
                get_prop(scope, rec, "types").and_then(|v| Local::<v8::Set>::try_from(v).ok())
            {
                let ta = ts.as_array(scope);
                for k in 0..ta.length() {
                    if let Some(tv) = ta.get_index(scope, k) {
                        let tstr = tv.to_rust_string_lossy(scope);
                        total_dropped =
                            total_dropped.saturating_add(get_dropped_count(scope, st, &tstr));
                    }
                }
            }
            let dv = v8::Integer::new_from_unsigned(scope, total_dropped);
            set_prop(scope, opts_obj, "droppedEntriesCount", dv.into());
        }
        v8::tc_scope!(let tc, scope);
        let _ = cb.call(tc, obs, &[list_obj.into(), obs, opts_obj.into()]);
        if let Some(err) = tc.exception() {
            tc.reset();
            if let Some(con) =
                get_prop(tc, global, "console").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let _ = call_method(tc, con, "error", &[err]);
            }
        }
    }
}

pub(super) fn mint_server_timing<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    name: &str,
    duration: f64,
    description: &str,
) -> Option<Local<'s, v8::Object>> {
    let obj = object_create_proto(scope, global, "PerformanceServerTiming")?;
    if let Some(wm) = st
        .get_index(scope, ST_PST_WM)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let bag = v8::Object::new(scope);
        let nv = v8_str(scope, name);
        let dv = v8::Number::new(scope, duration);
        let descv = v8_str(scope, description);
        set_prop(scope, bag, "name", nv.into());
        set_prop(scope, bag, "duration", dv.into());
        set_prop(scope, bag, "description", descv.into());
        wm_set(scope, wm, obj.into(), bag.into());
    }
    Some(obj)
}

unsafe extern "C" fn cb_pst_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_err(
            scope,
            "Failed to construct 'PerformanceServerTiming': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    throw_illegal_ctor(scope, &args, "PerformanceServerTiming");
}

unsafe extern "C" fn cb_pst_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some((st, op)) = read_op_st(scope, global, args.data()) else {
        throw_type_err(scope, "Illegal invocation");
        return;
    };
    let Some(bag) = st
        .get_index(scope, ST_PST_WM)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        throw_type_err(scope, "Illegal invocation");
        return;
    };
    match op {
        0 => {
            let v = get_prop(scope, bag, "name").unwrap_or_else(|| v8_str(scope, "").into());
            rv.set(v);
        }
        1 => {
            let v = get_prop(scope, bag, "duration")
                .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
            rv.set(v);
        }
        2 => {
            let v = get_prop(scope, bag, "description").unwrap_or_else(|| v8_str(scope, "").into());
            rv.set(v);
        }
        3 => {
            let o = v8::Object::new(scope);
            let nv = get_prop(scope, bag, "name").unwrap_or_else(|| v8_str(scope, "").into());
            let dv = get_prop(scope, bag, "duration")
                .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
            let descv =
                get_prop(scope, bag, "description").unwrap_or_else(|| v8_str(scope, "").into());
            set_prop(scope, o, "name", nv);
            set_prop(scope, o, "duration", dv);
            set_prop(scope, o, "description", descv);
            rv.set(o.into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_ec_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    throw_illegal_ctor(scope, &args, "EventCounts");
}

unsafe extern "C" fn cb_ec_member(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    match args.data().int32_value(scope).unwrap_or(-1) {
        0 | 2 => rv.set(v8::Integer::new(scope, 0).into()),
        1 => rv.set(v8::Boolean::new(scope, false).into()),
        3 => {}
        4..=6 => {
            let m = v8::Map::new(scope);
            let mname = match args.data().int32_value(scope).unwrap_or(4) {
                4 => "entries",
                5 => "keys",
                _ => "values",
            };
            if let Some(it) = call_method(scope, m.into(), mname, &[]) {
                rv.set(it);
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_poel_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if !args.is_construct_call() {
        throw_type_err(
            scope,
            "Failed to construct 'PerformanceObserverEntryList': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    throw_illegal_ctor(scope, &args, "PerformanceObserverEntryList");
}

unsafe extern "C" fn cb_poel_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some((st, op)) = read_op_st(scope, global, args.data()) else {
        return;
    };
    let Some(entries) = st
        .get_index(scope, ST_POEL_WM)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        throw_type_err(scope, "Illegal invocation");
        return;
    };
    let out = v8::Array::new(scope, 0);
    let mut oi = 0u32;
    match op {
        0 => {
            for i in 0..entries.length() {
                if let Some(e) = entries.get_index(scope, i) {
                    out.set_index(scope, oi, e);
                    oi += 1;
                }
            }
        }
        1 => {
            const PRE: &str =
                "Failed to execute 'getEntriesByType' on 'PerformanceObserverEntryList'";
            if args.length() < 1 {
                throw_type_err(
                    scope,
                    &format!("{PRE}: 1 argument required, but only 0 present."),
                );
                return;
            }
            let Some(want) = super::convert::dom_string(scope, args.get(0), PRE) else {
                return;
            };
            for i in 0..entries.length() {
                if let Some(e) = entries
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let et = get_prop(scope, e, "entryType")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    if et == want {
                        out.set_index(scope, oi, e.into());
                        oi += 1;
                    }
                }
            }
        }
        2 => {
            const PRE: &str =
                "Failed to execute 'getEntriesByName' on 'PerformanceObserverEntryList'";
            if args.length() < 1 {
                throw_type_err(
                    scope,
                    &format!("{PRE}: 1 argument required, but only 0 present."),
                );
                return;
            }
            let Some(want_name) = super::convert::dom_string(scope, args.get(0), PRE) else {
                return;
            };
            let want_type = if args.length() <= 1 || args.get(1).is_undefined() {
                None
            } else {
                let Some(ts) = super::convert::dom_string(scope, args.get(1), PRE) else {
                    return;
                };
                Some(ts)
            };
            for i in 0..entries.length() {
                if let Some(e) = entries
                    .get_index(scope, i)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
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
            }
        }
        _ => {}
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_po_supported_types(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(st) = read_st(scope, global, args.data()) {
        if let Some(cached) = st
            .get_index(scope, ST_SUPPORTED_TYPES)
            .filter(|v| v.is_array())
        {
            rv.set(cached);
            return;
        }
        let arr = v8::Array::new(scope, SUPPORTED_ENTRY_TYPES.len() as i32);
        for (i, &t) in SUPPORTED_ENTRY_TYPES.iter().enumerate() {
            let s = v8_str(scope, t);
            arr.set_index(scope, i as u32, s.into());
        }
        if let Some(oc) =
            get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, oc, "freeze", &[arr.into()]);
        }
        st.set_index(scope, ST_SUPPORTED_TYPES, arr.into());
        rv.set(arr.into());
        return;
    }
    let arr = v8::Array::new(scope, SUPPORTED_ENTRY_TYPES.len() as i32);
    for (i, &t) in SUPPORTED_ENTRY_TYPES.iter().enumerate() {
        let s = v8_str(scope, t);
        arr.set_index(scope, i as u32, s.into());
    }
    rv.set(arr.into());
}

unsafe extern "C" fn cb_po_ctor_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some((st, op)) = read_op_st(scope, global, args.data()) else {
        return;
    };
    let Some(po_wm) = st
        .get_index(scope, ST_PO_WM)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let this = args.this();
    match op {
        0 => {
            if !args.is_construct_call() {
                throw_type_err(
                    scope,
                    "Failed to construct 'PerformanceObserver': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
                );
                return;
            }
            if !args.get(0).is_function() {
                throw_type_err(
                    scope,
                    "Failed to construct 'PerformanceObserver': 1 argument required, but only 0 present.",
                );
                return;
            }
            let rec = v8::Object::new(scope);
            set_prop(scope, rec, "cb", args.get(0));
            let ts = v8::Set::new(scope);
            set_prop(scope, rec, "types", ts.into());
            let q = v8::Array::new(scope, 0);
            set_prop(scope, rec, "queue", q.into());
            let ot = v8_str(scope, "undefined");
            set_prop(scope, rec, "obsType", ot.into());
            let tb = v8::Boolean::new(scope, true);
            set_prop(scope, rec, "reqDropped", tb.into());
            wm_set(scope, po_wm, this.into(), rec.into());
        }
        1 => {
            // observe(options)
            let Some(rec) = wm_get(scope, po_wm, this.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                throw_type_err(scope, "Illegal invocation");
                return;
            };
            let opt_v = args.get(0);
            let Ok(opts) = Local::<v8::Object>::try_from(opt_v) else {
                throw_type_err(
                    scope,
                    "Failed to execute 'observe' on 'PerformanceObserver': A PerformanceObserverInit dictionary was not passed.",
                );
                return;
            };
            let et_v = get_prop(scope, opts, "entryTypes").filter(|v| !v.is_undefined());
            let t_v = get_prop(scope, opts, "type").filter(|v| !v.is_undefined());
            let has_buf = get_prop(scope, opts, "buffered").is_some_and(|v| !v.is_undefined());
            let has_et = et_v.is_some();
            let has_t = t_v.is_some();
            if !has_et && !has_t {
                throw_type_err(
                    scope,
                    "Failed to execute 'observe' on 'PerformanceObserver': A PerformanceObserverInit dictionary was not passed.",
                );
                return;
            }
            if has_et && has_t {
                throw_type_err(
                    scope,
                    "Failed to execute 'observe' on 'PerformanceObserver': An observe() call must not include both entryTypes and type arguments.",
                );
                return;
            }
            if has_et && has_buf {
                throw_type_err(
                    scope,
                    "Failed to execute 'observe' on 'PerformanceObserver': The 'buffered' flag cannot be used with 'entryTypes'.",
                );
                return;
            }
            let obs_type = get_prop(scope, rec, "obsType")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "undefined".to_string());
            if has_et && obs_type == "single" {
                super::convert::throw_dom_exception(
                    scope,
                    "Failed to execute 'observe' on 'PerformanceObserver': This observer cannot change from 'type' to 'entryTypes'.",
                    "InvalidModificationError",
                );
                return;
            }
            if has_t && obs_type == "multiple" {
                super::convert::throw_dom_exception(
                    scope,
                    "Failed to execute 'observe' on 'PerformanceObserver': This observer cannot change from 'entryTypes' to 'type'.",
                    "InvalidModificationError",
                );
                return;
            }
            let mut types_vec: Vec<String> = Vec::new();
            let mut single_type: Option<String> = None;
            if let Some(ev) = et_v {
                let Ok(et_arr) = Local::<v8::Array>::try_from(ev) else {
                    throw_type_err(
                        scope,
                        "Failed to execute 'observe' on 'PerformanceObserver': entryTypes must be an array.",
                    );
                    return;
                };
                for i in 0..et_arr.length() {
                    if let Some(v) = et_arr.get_index(scope, i) {
                        let Some(s) = super::convert::dom_string(
                            scope,
                            v,
                            "Failed to execute 'observe' on 'PerformanceObserver'",
                        ) else {
                            return;
                        };
                        if SUPPORTED_ENTRY_TYPES.contains(&s.as_str()) {
                            types_vec.push(s);
                        }
                    }
                }
                let m = v8_str(scope, "multiple");
                set_prop(scope, rec, "obsType", m.into());
                if types_vec.is_empty() {
                    return;
                }
            } else if let Some(tv) = t_v {
                let Some(s) = super::convert::dom_string(
                    scope,
                    tv,
                    "Failed to execute 'observe' on 'PerformanceObserver'",
                ) else {
                    return;
                };
                let sg = v8_str(scope, "single");
                set_prop(scope, rec, "obsType", sg.into());
                if !SUPPORTED_ENTRY_TYPES.contains(&s.as_str()) {
                    return;
                }
                single_type = Some(s.clone());
                types_vec.push(s);
            }
            let target_set = if has_et {
                let s = v8::Set::new(scope);
                set_prop(scope, rec, "types", s.into());
                s
            } else {
                get_prop(scope, rec, "types")
                    .and_then(|v| Local::<v8::Set>::try_from(v).ok())
                    .unwrap_or_else(|| {
                        let s = v8::Set::new(scope);
                        set_prop(scope, rec, "types", s.into());
                        s
                    })
            };
            for t in &types_vec {
                let s = v8_str(scope, t);
                let _ = target_set.add(scope, s.into());
            }
            let tb = v8::Boolean::new(scope, true);
            set_prop(scope, rec, "reqDropped", tb.into());
            if let Some(live) = st
                .get_index(scope, ST_PO_LIVE)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let mut found = false;
                for i in 0..live.length() {
                    if live
                        .get_index(scope, i)
                        .is_some_and(|v| v.strict_equals(this.into()))
                    {
                        found = true;
                        break;
                    }
                }
                if !found {
                    let ll = live.length();
                    live.set_index(scope, ll, this.into());
                }
            }
            if has_t && get_prop(scope, opts, "buffered").is_some_and(|v| v.boolean_value(scope)) {
                if let Some(ref want_t) = single_type {
                    if let Some(perf) = get_prop(scope, global, "performance")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let wt_v = v8_str(scope, want_t);
                        if let Some(existing) =
                            call_method(scope, perf, "getEntriesByType", &[wt_v.into()])
                                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        {
                            if let Some(q) = get_prop(scope, rec, "queue")
                                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                            {
                                for j in 0..existing.length() {
                                    if let Some(entry) = existing.get_index(scope, j) {
                                        let ql = q.length();
                                        q.set_index(scope, ql, entry);
                                    }
                                }
                                let dropped = get_dropped_count(scope, st, want_t);
                                if q.length() > 0 || dropped > 0 {
                                    if q.length() == 0 && dropped > 0 {
                                        set_prop(scope, rec, "forceKick", tb.into());
                                    }
                                    schedule_po_kick(scope, global, st);
                                }
                            }
                        }
                    }
                }
            }
        }
        2 => {
            // disconnect()
            let Some(rec) = wm_get(scope, po_wm, this.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                throw_type_err(scope, "Illegal invocation");
                return;
            };
            if let Some(live) = st
                .get_index(scope, ST_PO_LIVE)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                for i in 0..live.length() {
                    if live
                        .get_index(scope, i)
                        .is_some_and(|v| v.strict_equals(this.into()))
                    {
                        let idx_v = v8::Integer::new(scope, i as i32);
                        let one = v8::Integer::new(scope, 1);
                        let _ =
                            call_method(scope, live.into(), "splice", &[idx_v.into(), one.into()]);
                        break;
                    }
                }
            }
            if let Some(ts) =
                get_prop(scope, rec, "types").and_then(|v| Local::<v8::Set>::try_from(v).ok())
            {
                ts.clear();
            }
            let empty = v8::Array::new(scope, 0);
            set_prop(scope, rec, "queue", empty.into());
        }
        3 => {
            // takeRecords()
            let Some(rec) = wm_get(scope, po_wm, this.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                throw_type_err(scope, "Illegal invocation");
                return;
            };
            let out = if let Some(q) =
                get_prop(scope, rec, "queue").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let sorted = sort_entries_by_start(scope, q);
                let z = v8::Integer::new(scope, 0);
                set_prop(scope, q.into(), "length", z.into());
                sorted
            } else {
                v8::Array::new(scope, 0)
            };
            rv.set(out.into());
        }
        _ => {}
    }
}

pub(super) fn install_perf_observers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    slot: Local<'s, v8::Value>,
) {
    if let Some(kfn) = make_native_fn(scope, cb_po_kick, "", 0, Some(slot)) {
        st.set_index(scope, ST_PO_KICK_FN, kfn.into());
    }
    // PerformanceServerTiming
    if let Some((ctor, proto)) = build_iface(
        scope,
        global,
        "PerformanceServerTiming",
        0,
        cb_pst_ctor,
        None,
    ) {
        for (name, op) in [("name", 0), ("duration", 1), ("description", 2)] {
            let os = mk_op(scope, global, slot, op);
            let gn = format!("get {name}");
            if let Some(gf) = make_native_fn(scope, cb_pst_acc, &gn, 0, Some(os)) {
                def_acc_on(scope, global, proto, name, gf, None);
            }
        }
        let os3 = mk_op(scope, global, slot, 3);
        if let Some(tj) = make_native_fn(scope, cb_pst_acc, "toJSON", 0, Some(os3)) {
            let k = v8_str(scope, "toJSON");
            let _ = proto.define_own_property(scope, k.into(), tj.into(), PropertyAttribute::NONE);
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    // EventCounts
    if let Some((ctor, proto)) = build_iface(scope, global, "EventCounts", 0, cb_ec_ctor, None) {
        let z = v8::Integer::new(scope, 0);
        if let Some(gf) = make_native_fn(scope, cb_ec_member, "get size", 0, Some(z.into())) {
            def_acc_on(scope, global, proto, "size", gf, None);
        }
        for (name, len, op) in [
            ("has", 1, 1),
            ("get", 1, 2),
            ("forEach", 1, 3),
            ("entries", 0, 4),
            ("keys", 0, 5),
            ("values", 0, 6),
        ] {
            let ov = v8::Integer::new(scope, op);
            if let Some(f) = make_native_fn(scope, cb_ec_member, name, len, Some(ov.into())) {
                let k = v8_str(scope, name);
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            }
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    // PerformanceObserverEntryList
    if let Some((ctor, proto)) = build_iface(
        scope,
        global,
        "PerformanceObserverEntryList",
        0,
        cb_poel_ctor,
        Some(slot),
    ) {
        for (name, len, op) in [
            ("getEntries", 0, 0),
            ("getEntriesByType", 1, 1),
            ("getEntriesByName", 1, 2),
        ] {
            let os = mk_op(scope, global, slot, op);
            if let Some(f) = make_native_fn(scope, cb_poel_method, name, len, Some(os)) {
                let k = v8_str(scope, name);
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            }
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }

    // PerformanceObserver
    let po_ctor_slot = mk_op(scope, global, slot, 0);
    if let Some((ctor, proto)) = build_iface(
        scope,
        global,
        "PerformanceObserver",
        1,
        cb_po_ctor_method,
        Some(po_ctor_slot),
    ) {
        for (name, len, op) in [
            ("observe", 1, 1),
            ("disconnect", 0, 2),
            ("takeRecords", 0, 3),
        ] {
            let os = mk_op(scope, global, slot, op);
            if let Some(f) = make_native_fn(scope, cb_po_ctor_method, name, len, Some(os)) {
                let k = v8_str(scope, name);
                let _ =
                    proto.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
            }
        }
        if let Some(sg) = make_native_fn(
            scope,
            cb_po_supported_types,
            "get supportedEntryTypes",
            0,
            Some(slot),
        ) {
            def_acc_on(scope, global, ctor, "supportedEntryTypes", sg, None);
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }
}

fn resolve_measure_ref(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    ps: Local<'_, v8::Object>,
    name: &str,
) -> Option<f64> {
    if RESERVED_TIMING_ATTRS.contains(&name) {
        if !is_window_global(scope, global) {
            throw_type_err(
                scope,
                &format!(
                    "Failed to execute 'measure' on 'Performance': '{name}' is only supported in Window contexts."
                ),
            );
            return None;
        }
        if name == "navigationStart" {
            return Some(0.0);
        }
        let timing =
            get_prop(scope, this, "timing").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let t_num = timing
            .and_then(|t| get_prop(scope, t, name))
            .filter(|v| v.is_number())
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        if !t_num.is_finite() || t_num == 0.0 {
            super::convert::throw_dom_exception(
                scope,
                &format!(
                    "Failed to execute 'measure' on 'Performance': The mark '{name}' has a timestamp of 0."
                ),
                "InvalidAccessError",
            );
            return None;
        }
        let nav0 = timing
            .and_then(|t| get_prop(scope, t, "navigationStart"))
            .and_then(|v| v.number_value(scope))
            .filter(|&n| n != 0.0 && n.is_finite())
            .or_else(|| get_prop(scope, this, "timeOrigin").and_then(|v| v.number_value(scope)))
            .unwrap_or(0.0);
        return Some((t_num - nav0).max(0.0));
    }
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
    super::convert::throw_dom_exception(
        scope,
        &format!("Failed to execute 'measure' on 'Performance': The mark '{name}' does not exist."),
        "SyntaxError",
    );
    None
}

fn resolve_measure_opt_ts(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    ps: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
    pre: &str,
) -> Option<f64> {
    if val.is_number() {
        let n = super::convert::double(scope, val, pre)?;
        if n < 0.0 {
            throw_type_err(scope, &format!("{pre}: Timestamp cannot be negative."));
            return None;
        }
        Some(n)
    } else {
        let s = super::convert::dom_string(scope, val, pre)?;
        resolve_measure_ref(scope, global, this, ps, &s)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn parse_measure_args<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    ps: Local<'_, v8::Object>,
    a_start: Local<'_, v8::Value>,
    a_end: Local<'_, v8::Value>,
    now_val: f64,
    pre: &str,
) -> Option<(f64, f64, Option<Local<'s, v8::Value>>)> {
    let mut start_t = 0.0_f64;
    let mut end_t = now_val;
    let mut detail_v: Option<Local<'s, v8::Value>> = None;
    if a_start.is_object() {
        let opts = Local::<v8::Object>::try_from(a_start).ok()?;
        let raw_detail = {
            let k = v8_str(scope, "detail");
            opts.get(scope, k.into())?
        };
        let raw_dur = {
            let k = v8_str(scope, "duration");
            opts.get(scope, k.into())?
        };
        let raw_end = {
            let k = v8_str(scope, "end");
            opts.get(scope, k.into())?
        };
        let raw_start = {
            let k = v8_str(scope, "start");
            opts.get(scope, k.into())?
        };
        let has_detail = !raw_detail.is_undefined();
        let has_dur = !raw_dur.is_undefined();
        let has_end = !raw_end.is_undefined();
        let has_start = !raw_start.is_undefined();
        if has_detail || has_dur || has_end || has_start {
            if !a_end.is_undefined() {
                throw_type_err(
                    scope,
                    &format!("{pre}: Cannot specify both options object and endMark."),
                );
                return None;
            }
            if !has_start && !has_end {
                throw_type_err(
                    scope,
                    &format!(
                        "{pre}: Options object must contain at least one of 'start' or 'end'."
                    ),
                );
                return None;
            }
            if has_start && has_dur && has_end {
                throw_type_err(
                    scope,
                    &format!("{pre}: Cannot specify all three of 'start', 'duration', and 'end'."),
                );
                return None;
            }
            if has_detail {
                detail_v = Some(super::clone_worker_d1h::structured_clone_value(
                    scope, global, raw_detail,
                )?);
            }
            let opt_dur = if has_dur {
                Some(super::convert::double(scope, raw_dur, pre)?)
            } else {
                None
            };
            let opt_start = if has_start {
                Some(resolve_measure_opt_ts(
                    scope, global, this, ps, raw_start, pre,
                )?)
            } else {
                None
            };
            let opt_end = if has_end {
                Some(resolve_measure_opt_ts(
                    scope, global, this, ps, raw_end, pre,
                )?)
            } else {
                None
            };
            match (opt_start, opt_end, opt_dur) {
                (Some(s), Some(e), None) => {
                    start_t = s;
                    end_t = e;
                }
                (Some(s), None, Some(d)) => {
                    start_t = s;
                    end_t = s + d;
                }
                (None, Some(e), Some(d)) => {
                    start_t = e - d;
                    end_t = e;
                }
                (Some(s), None, None) => {
                    start_t = s;
                    end_t = now_val;
                }
                (None, Some(e), None) => {
                    start_t = 0.0;
                    end_t = e;
                }
                _ => {}
            }
        } else if !a_end.is_undefined() {
            let s = super::convert::dom_string(scope, a_end, pre)?;
            end_t = resolve_measure_ref(scope, global, this, ps, &s)?;
        }
    } else {
        if !a_start.is_null_or_undefined() {
            let s = super::convert::dom_string(scope, a_start, pre)?;
            start_t = resolve_measure_ref(scope, global, this, ps, &s)?;
        }
        if !a_end.is_undefined() {
            let s = super::convert::dom_string(scope, a_end, pre)?;
            end_t = resolve_measure_ref(scope, global, this, ps, &s)?;
        }
    }
    Some((start_t, end_t - start_t, detail_v))
}

pub(super) fn sort_entries_by_start<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'_, v8::Array>,
) -> Local<'s, v8::Array> {
    let len = arr.length();
    let mut items: Vec<(f64, Local<'s, v8::Value>)> = Vec::with_capacity(len as usize);
    for i in 0..len {
        if let Some(v) = arr.get_index(scope, i) {
            let t = Local::<v8::Object>::try_from(v)
                .ok()
                .and_then(|o| get_prop(scope, o, "startTime"))
                .and_then(|sv| sv.number_value(scope))
                .unwrap_or(0.0);
            items.push((t, v));
        }
    }
    items.sort_by(|a, b| a.0.total_cmp(&b.0));
    let out = v8::Array::new(scope, items.len() as i32);
    for (i, (_, v)) in items.into_iter().enumerate() {
        out.set_index(scope, i as u32, v);
    }
    out
}
