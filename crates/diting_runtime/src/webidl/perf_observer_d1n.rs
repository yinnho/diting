//! Phase D1n-3a: Native `PerformanceServerTiming`, `EventCounts`,
//! `PerformanceObserverEntryList`, and `PerformanceObserver` (`performance.js` part 1b).

use super::audio_nodes_d1n::def_acc_on;
use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::{make_native_fn, wm_get, wm_set, RawCb};
use super::perf_entries_d1n::{
    mk_op, object_create_proto, read_op_st, read_st, throw_illegal_ctor, throw_type_err,
    ST_POEL_WM, ST_PO_KICK_FN, ST_PO_LIVE, ST_PO_SCHED, ST_PO_WM, SUPPORTED_ENTRY_TYPES,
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
        if qlen == 0 {
            continue;
        }
        let batch = v8::Array::new(scope, qlen as i32);
        for j in 0..qlen {
            if let Some(item) = q.get_index(scope, j) {
                batch.set_index(scope, j, item);
            }
        }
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
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        v8::tc_scope!(let tc, scope);
        let _ = cb.call(tc, undef, &[list_obj.into(), obs]);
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

unsafe extern "C" fn cb_pst_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    throw_illegal_ctor(scope, &args, "PerformanceServerTiming");
}

unsafe extern "C" fn cb_pst_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    match args.data().int32_value(scope).unwrap_or(-1) {
        0 | 2 => rv.set(v8_str(scope, "").into()),
        1 => rv.set(v8::Integer::new(scope, 0).into()),
        3 => {
            let o = v8::Object::new(scope);
            let e = v8_str(scope, "");
            let z = v8::Integer::new(scope, 0);
            set_prop(scope, o, "name", e.into());
            set_prop(scope, o, "duration", z.into());
            set_prop(scope, o, "description", e.into());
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
    let global = scope.get_current_context().global(scope);
    let Some(st) = read_st(scope, global, args.data()) else {
        return;
    };
    let entries = if let Ok(arr) = Local::<v8::Array>::try_from(args.get(0)) {
        call_method(scope, arr.into(), "slice", &[])
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .unwrap_or_else(|| v8::Array::new(scope, 0))
    } else {
        v8::Array::new(scope, 0)
    };
    if let Some(wm) = st
        .get_index(scope, ST_POEL_WM)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        wm_set(scope, wm, args.this().into(), entries.into());
    }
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
    let entries = st
        .get_index(scope, ST_POEL_WM)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .unwrap_or_else(|| v8::Array::new(scope, 0));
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
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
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
            wm_set(scope, po_wm, this.into(), rec.into());
        }
        1 => {
            // observe(options)
            let opt_v = args.get(0);
            let Ok(opts) = Local::<v8::Object>::try_from(opt_v) else {
                throw_type_err(
                    scope,
                    "Failed to execute 'observe' on 'PerformanceObserver': A PerformanceObserverInit dictionary was not passed.",
                );
                return;
            };
            let et_k = v8_str(scope, "entryTypes");
            let t_k = v8_str(scope, "type");
            let has_et = opts.has_own_property(scope, et_k.into()).unwrap_or(false);
            let has_t = opts.has_own_property(scope, t_k.into()).unwrap_or(false);
            let mut types_vec: Vec<String> = Vec::new();
            if has_et {
                if has_t {
                    throw_type_err(
                        scope,
                        "Failed to execute 'observe' on 'PerformanceObserver': An observe() call must not include both entryTypes and type arguments.",
                    );
                    return;
                }
                let Some(et_arr) = get_prop(scope, opts, "entryTypes")
                    .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                else {
                    throw_type_err(
                        scope,
                        "Failed to execute 'observe' on 'PerformanceObserver': entryTypes must be an array.",
                    );
                    return;
                };
                for i in 0..et_arr.length() {
                    if let Some(v) = et_arr.get_index(scope, i) {
                        types_vec.push(v.to_rust_string_lossy(scope));
                    }
                }
            } else if let Some(tv) = get_prop(scope, opts, "type").filter(|v| v.is_string()) {
                types_vec.push(tv.to_rust_string_lossy(scope));
            } else {
                throw_type_err(
                    scope,
                    "Failed to execute 'observe' on 'PerformanceObserver': A PerformanceObserverInit dictionary was not passed.",
                );
                return;
            }
            for t in &types_vec {
                if !SUPPORTED_ENTRY_TYPES.contains(&t.as_str()) {
                    throw_type_err(
                        scope,
                        &format!(
                            "Failed to execute 'observe' on 'PerformanceObserver': The entry type '{t}' is unsupported."
                        ),
                    );
                    return;
                }
            }
            let Some(rec) = wm_get(scope, po_wm, this.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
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
            if get_prop(scope, opts, "buffered").is_some_and(|v| v.boolean_value(scope)) {
                if let Some(perf) = get_prop(scope, global, "performance")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(existing) = call_method(scope, perf, "getEntries", &[])
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        if let Some(q) = get_prop(scope, rec, "queue")
                            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        {
                            for j in 0..existing.length() {
                                if let Some(entry) = existing
                                    .get_index(scope, j)
                                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                                {
                                    if let Some(et) = get_prop(scope, entry, "entryType") {
                                        if target_set.has(scope, et).unwrap_or(false) {
                                            let ql = q.length();
                                            q.set_index(scope, ql, entry.into());
                                        }
                                    }
                                }
                            }
                            if q.length() > 0 {
                                schedule_po_kick(scope, global, st);
                            }
                        }
                    }
                }
            }
        }
        2 => {
            // disconnect()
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
            if let Some(rec) = wm_get(scope, po_wm, this.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(ts) =
                    get_prop(scope, rec, "types").and_then(|v| Local::<v8::Set>::try_from(v).ok())
                {
                    ts.clear();
                }
                let empty = v8::Array::new(scope, 0);
                set_prop(scope, rec, "queue", empty.into());
            }
        }
        3 => {
            // takeRecords()
            let out = v8::Array::new(scope, 0);
            if let Some(rec) = wm_get(scope, po_wm, this.into())
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(q) =
                    get_prop(scope, rec, "queue").and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    for i in 0..q.length() {
                        if let Some(e) = q.get_index(scope, i) {
                            out.set_index(scope, i, e);
                        }
                    }
                    let z = v8::Integer::new(scope, 0);
                    set_prop(scope, q.into(), "length", z.into());
                }
            }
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
            let ov = v8::Integer::new(scope, op);
            let gn = format!("get {name}");
            if let Some(gf) = make_native_fn(scope, cb_pst_acc, &gn, 0, Some(ov.into())) {
                def_acc_on(scope, global, proto, name, gf, None);
            }
        }
        let ov3 = v8::Integer::new(scope, 3);
        if let Some(tj) = make_native_fn(scope, cb_pst_acc, "toJSON", 0, Some(ov3.into())) {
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
            None,
        ) {
            def_acc_on(scope, global, ctor, "supportedEntryTypes", sg, None);
        }
        seal_iface(scope, ctor, proto);
        let _ = call_global(scope, global, "_markNativeProto", &[proto.into()]);
    }
}
