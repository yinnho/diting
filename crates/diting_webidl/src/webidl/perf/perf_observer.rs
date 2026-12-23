//! Native `PerformanceServerTiming`, `EventCounts`,
//! `PerformanceObserverEntryList`, and `PerformanceObserver` (`performance.js` part 1b).

use super::perf_entries::{
    get_dropped_count, is_window_global, mk_op, object_create_proto, read_op_st, read_st,
    throw_illegal_ctor, throw_type_err, RESERVED_TIMING_ATTRS, ST_PO_KICK_FN, ST_PO_LIVE,
    ST_PO_SCHED, ST_SUPPORTED_TYPES, SUPPORTED_ENTRY_TYPES,
};
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_bool, idx_obj, priv_get, priv_get_obj, priv_get_val_obj, priv_set,
    prop_arr, prop_bool, prop_f64, prop_fn, prop_obj, prop_set, prop_str_lossy, set_prop_bool,
    set_prop_i32, set_prop_str, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::media::audio_nodes::def_acc_on;

const PRIV_POEL_ENTRIES: &[u8] = b"diting#poel_entries";
const PRIV_PO_REC: &[u8] = b"diting#po_rec";
const PRIV_PST_BAG: &[u8] = b"diting#pst_bag";
const PRIV_CHILD_PO_SUPPORTED: &[u8] = b"diting#child_po_supported";
use crate::webidl::core::value_families::{build_iface, seal_iface};
use v8::{Local, PropertyAttribute};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_pst_ctor, cb_pst_acc, cb_ec_ctor, cb_ec_member, cb_poel_ctor, cb_poel_method,
    cb_po_ctor_method, cb_po_kick, cb_po_supported_types, cb_child_po_ctor,
    cb_child_po_supported_types,
);

fn mint_poel<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    _st: Local<'_, v8::Array>,
    entries: Local<'_, v8::Array>,
) -> Option<Local<'s, v8::Object>> {
    let obj = object_create_proto(scope, global, "PerformanceObserverEntryList")?;
    priv_set(scope, obj, PRIV_POEL_ENTRIES, entries.into());
    Some(obj)
}

fn schedule_po_kick(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
) {
    if idx_bool(scope, st, ST_PO_SCHED) {
        return;
    }
    let t = v8::Boolean::new(scope, true);
    st.set_index(scope, ST_PO_SCHED, t.into());
    let Some(kick) = st.get_index(scope, ST_PO_KICK_FN) else {
        return;
    };
    if get_prop(scope, global, "queueMicrotask").is_some_and(|v| v.is_function()) {
        let _ = call_global(scope, global, "queueMicrotask", &[kick]);
    } else if let Some(p_ctor) = prop_obj(scope, global, "Promise") {
        if let Some(p) = call_method(scope, p_ctor, "resolve", &[]).and_then(as_obj) {
            let _ = call_method(scope, p, "then", &[kick]);
        }
    }
}

pub(crate) fn po_emit(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    entry: Local<'_, v8::Object>,
) {
    po_emit_for(scope, global, st, entry, None);
}

pub(crate) fn po_emit_for(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    entry: Local<'_, v8::Object>,
    source_perf: Option<Local<'_, v8::Object>>,
) {
    let Some(live) = idx_arr(scope, st, ST_PO_LIVE) else {
        return;
    };
    let len = live.length();
    if len == 0 {
        return;
    }
    let Some(etype) = get_prop(scope, entry, "entryType") else {
        return;
    };
    let top_perf = prop_obj(scope, global, "performance");
    let src_is_top = match (source_perf, top_perf) {
        (None, _) => true,
        (Some(sp), Some(tp)) => sp.strict_equals(tp.into()),
        (Some(_), None) => false,
    };
    let mut any = false;
    for i in 0..len {
        let Some(obs) = live.get_index(scope, i) else {
            continue;
        };
        let Some(rec) = priv_get_val_obj(scope, obs, PRIV_PO_REC) else {
            continue;
        };
        if let Some(obs_perf) = prop_obj(scope, rec, "targetPerf") {
            let matches = source_perf.is_some_and(|sp| sp.strict_equals(obs_perf.into()))
                || (source_perf.is_none()
                    && top_perf.is_some_and(|tp| tp.strict_equals(obs_perf.into())));
            if !matches {
                continue;
            }
        } else if !src_is_top {
            continue;
        }
        let Some(types) = prop_set(scope, rec, "types") else {
            continue;
        };
        if !types.has(scope, etype).unwrap_or(false) {
            continue;
        }
        if let Some(q) = prop_arr(scope, rec, "queue") {
            let ql = q.length();
            q.set_index(scope, ql, entry.into());
            any = true;
        }
    }
    if any {
        schedule_po_kick(scope, global, st);
    }
}

webidl_cb!(fn cb_po_kick(scope, global, args) -> Option<()> {
    let st = read_st(scope, global, args.data())?;
    let f = v8::Boolean::new(scope, false);
    st.set_index(scope, ST_PO_SCHED, f.into());
    let live = idx_arr(scope, st, ST_PO_LIVE)?;
    let snap = call_method(scope, live.into(), "slice", &[])
        .and_then(as_arr)
        .unwrap_or(live);
    for i in 0..snap.length() {
        let Some(obs) = snap.get_index(scope, i) else {
            continue;
        };
        let Some(rec) = priv_get_val_obj(scope, obs, PRIV_PO_REC) else {
            continue;
        };
        let Some(q) = prop_arr(scope, rec, "queue") else {
            continue;
        };
        let qlen = q.length();
        let force_kick = prop_bool(scope, rec, "forceKick");
        if qlen == 0 && !force_kick {
            continue;
        }
        set_prop_bool(scope, rec, "forceKick", false);
        let batch = sort_entries_by_start(scope, q);
        set_prop_i32(scope, q.into(), "length", 0);
        let Some(cb) = prop_fn(scope, rec, "cb") else {
            continue;
        };
        let Some(list_obj) = mint_poel(scope, global, st, batch) else {
            continue;
        };
        let opts_obj = v8::Object::new(scope);
        let req_dropped = prop_bool(scope, rec, "reqDropped");
        if req_dropped {
            set_prop_bool(scope, rec, "reqDropped", false);
            let mut total_dropped = 0u32;
            if let Some(ts) = prop_set(scope, rec, "types") {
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
        if tc.has_caught() {
            if tc.has_terminated() {
                return None;
            }
            if let Some(err) = tc.exception() {
                tc.reset();
                if let Some(con) = prop_obj(tc, global, "console") {
                    let _ = call_method(tc, con, "error", &[err]);
                }
            } else {
                tc.reset();
            }
        }
    }
});

pub(crate) fn mint_server_timing<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    _st: Local<'_, v8::Array>,
    name: &str,
    duration: f64,
    description: &str,
) -> Option<Local<'s, v8::Object>> {
    let obj = object_create_proto(scope, global, "PerformanceServerTiming")?;
    let bag = v8::Object::new(scope);
    let nv = v8_str(scope, name);
    let dv = v8::Number::new(scope, duration);
    let descv = v8_str(scope, description);
    set_prop(scope, bag, "name", nv.into());
    set_prop(scope, bag, "duration", dv.into());
    set_prop(scope, bag, "description", descv.into());
    priv_set(scope, obj, PRIV_PST_BAG, bag.into());
    Some(obj)
}

webidl_cb!(fn cb_pst_ctor(scope, args) {
    if !args.is_construct_call() {
        throw_type_err(
            scope,
            "Failed to construct 'PerformanceServerTiming': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    throw_illegal_ctor(scope, &args, "PerformanceServerTiming");
});

webidl_cb!(fn cb_pst_acc(scope, args, mut rv) {
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let Some(bag) = priv_get_obj(scope, args.this(), PRIV_PST_BAG) else {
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
});

webidl_cb!(fn cb_ec_ctor(scope, args) {
    throw_illegal_ctor(scope, &args, "EventCounts");
});

webidl_cb!(fn cb_ec_member(scope, args, mut rv) {
    match args.data().int32_value(scope).unwrap_or(-1) {
        0 | 2 => rv.set_int32(0),
        1 => rv.set_bool(false),
        3 => {}
        4..=6 => {
            let m = v8::Map::new(scope);
            let mname = match args.data().int32_value(scope).unwrap_or(4) {
                4 => "entries",
                5 => "keys",
                _ => "values",
            };
            rv_opt(&mut rv, call_method(scope, m.into(), mname, &[]));
        }
        _ => {}
    }
});

webidl_cb!(fn cb_poel_ctor(scope, args) {
    if !args.is_construct_call() {
        throw_type_err(
            scope,
            "Failed to construct 'PerformanceObserverEntryList': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return;
    }
    throw_illegal_ctor(scope, &args, "PerformanceObserverEntryList");
});

webidl_cb!(fn cb_poel_method(scope, args, mut rv) -> Option<()> {
    let op = args.data().int32_value(scope).unwrap_or(-1);
    let Some(entries) = priv_get(scope, args.this(), PRIV_POEL_ENTRIES).and_then(as_arr) else {
        throw_type_err(scope, "Illegal invocation");
        return None;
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
                return None;
            }
            let want = crate::webidl::core::convert::dom_string(scope, args.get(0), PRE)?;
            for i in 0..entries.length() {
                if let Some(e) = idx_obj(scope, entries, i) {
                    let et = prop_str_lossy(scope, e, "entryType").unwrap_or_default();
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
                return None;
            }
            let want_name = crate::webidl::core::convert::dom_string(scope, args.get(0), PRE)?;
            let want_type = if args.length() <= 1 || args.get(1).is_undefined() {
                None
            } else {
                let ts = crate::webidl::core::convert::dom_string(scope, args.get(1), PRE)?;
                Some(ts)
            };
            for i in 0..entries.length() {
                if let Some(e) = idx_obj(scope, entries, i) {
                    let en = prop_str_lossy(scope, e, "name").unwrap_or_default();
                    let et = prop_str_lossy(scope, e, "entryType").unwrap_or_default();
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
});

webidl_cb!(fn cb_po_supported_types(scope, global, args, mut rv) {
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
        if let Some(oc) = prop_obj(scope, global, "Object") {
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
});

webidl_cb!(fn cb_child_po_supported_types(scope, global, args, mut rv) {
    if let Some(holder) = as_obj(args.data()) {
        if let Some(cached) = priv_get(scope, holder, PRIV_CHILD_PO_SUPPORTED)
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
        if let Some(oc) = prop_obj(scope, global, "Object") {
            let _ = call_method(scope, oc, "freeze", &[arr.into()]);
        }
        priv_set(scope, holder, PRIV_CHILD_PO_SUPPORTED, arr.into());
        rv.set(arr.into());
        return;
    }
    let arr = v8::Array::new(scope, SUPPORTED_ENTRY_TYPES.len() as i32);
    for (i, &t) in SUPPORTED_ENTRY_TYPES.iter().enumerate() {
        let s = v8_str(scope, t);
        arr.set_index(scope, i as u32, s.into());
    }
    rv.set(arr.into());
});

webidl_cb!(fn cb_child_po_ctor(scope, global, args, mut rv) -> Option<()> {
    if !args.is_construct_call() {
        throw_type_err(
            scope,
            "Failed to construct 'PerformanceObserver': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    let (parent_po, child_proxy) = if let Some(pair) = as_arr(args.data()) {
        (
            pair.get_index(scope, 0)
                .and_then(crate::webidl::core::v8_util::as_fn)?,
            idx_obj(scope, pair, 1),
        )
    } else {
        (crate::webidl::core::v8_util::as_fn(args.data())?, None)
    };
    let reflect = prop_obj(scope, global, "Reflect")?;
    let fwd = v8::Array::new(scope, args.length());
    for i in 0..args.length() {
        fwd.set_index(scope, i as u32, args.get(i));
    }
    if let Some(res) = call_method(
        scope,
        reflect,
        "construct",
        &[parent_po.into(), fwd.into(), parent_po.into()],
    ) {
        if let (Some(cp), Some(obs_o)) = (child_proxy, as_obj(res)) {
            if let (Some(rec), Some(cperf)) = (
                priv_get_obj(scope, obs_o, PRIV_PO_REC),
                prop_obj(scope, cp, "performance"),
            ) {
                let eff_perf = priv_get_obj(scope, cperf, b"diting#rawPerf").unwrap_or(cperf);
                set_prop(scope, rec, "targetPerf", eff_perf.into());
            }
        }
        rv.set(res);
    }
});

/// Install a child-realm `PerformanceObserver` on `child_proxy` (called while
/// `scope` is entered into the child iframe's `v8::Context`) so
/// `otherWindow.PerformanceObserver.supportedEntryTypes` returns a frozen
/// `[SameObject]` Array from `otherWindow`'s realm.
pub(crate) fn install_child_perf_observer(
    scope: &mut v8::PinScope<'_, '_>,
    top_global: Local<'_, v8::Object>,
    child_proxy: Local<'_, v8::Object>,
) {
    let Some(parent_po) = prop_fn(scope, top_global, "PerformanceObserver") else {
        return;
    };
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, parent_po.into());
    pair.set_index(scope, 1, child_proxy.into());
    let tmpl = v8::FunctionTemplate::builder_raw(cb_child_po_ctor)
        .data(pair.into())
        .length(1)
        .build(scope);
    let Some(ctor) = tmpl.get_function(scope) else {
        return;
    };
    let name_v = v8_str(scope, "PerformanceObserver");
    ctor.set_name(name_v);
    if let Some(proto) = get_prop(scope, parent_po.into(), "prototype") {
        let pk = v8_str(scope, "prototype");
        let _ = ctor.define_own_property(
            scope,
            pk.into(),
            proto,
            PropertyAttribute::READ_ONLY
                | PropertyAttribute::DONT_ENUM
                | PropertyAttribute::DONT_DELETE,
        );
    }
    let holder = v8::Object::new(scope);
    if let Some(sg) = make_native_fn(
        scope,
        cb_child_po_supported_types,
        "get supportedEntryTypes",
        0,
        Some(holder.into()),
    ) {
        def_acc_on(
            scope,
            child_proxy,
            ctor.into(),
            "supportedEntryTypes",
            sg,
            None,
        );
    }
    let _ = child_proxy.define_own_property(
        scope,
        name_v.into(),
        ctor.into(),
        PropertyAttribute::DONT_ENUM,
    );
}

webidl_cb!(fn cb_po_ctor_method(scope, global, args, mut rv) -> Option<()> {
    let (st, op) = read_op_st(scope, global, args.data())?;
    let this = args.this();
    match op {
        0 => {
            if !args.is_construct_call() {
                throw_type_err(
                    scope,
                    "Failed to construct 'PerformanceObserver': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
                );
                return None;
            }
            if !args.get(0).is_function() {
                throw_type_err(
                    scope,
                    "Failed to construct 'PerformanceObserver': 1 argument required, but only 0 present.",
                );
                return None;
            }
            let rec = v8::Object::new(scope);
            set_prop(scope, rec, "cb", args.get(0));
            let ts = v8::Set::new(scope);
            set_prop(scope, rec, "types", ts.into());
            let q = v8::Array::new(scope, 0);
            set_prop(scope, rec, "queue", q.into());
            set_prop_str(scope, rec, "obsType", "undefined");
            set_prop_bool(scope, rec, "reqDropped", true);
            priv_set(scope, this, PRIV_PO_REC, rec.into());
        }
        1 => {
            // observe(options)
            let Some(rec) = priv_get_obj(scope, this, PRIV_PO_REC) else {
                throw_type_err(scope, "Illegal invocation");
                return None;
            };
            let opt_v = args.get(0);
            let Some(opts) = as_obj(opt_v) else {
                throw_type_err(
                    scope,
                    "Failed to execute 'observe' on 'PerformanceObserver': A PerformanceObserverInit dictionary was not passed.",
                );
                return None;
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
                return None;
            }
            if has_et && has_t {
                throw_type_err(
                    scope,
                    "Failed to execute 'observe' on 'PerformanceObserver': An observe() call must not include both entryTypes and type arguments.",
                );
                return None;
            }
            if has_et && has_buf {
                throw_type_err(
                    scope,
                    "Failed to execute 'observe' on 'PerformanceObserver': The 'buffered' flag cannot be used with 'entryTypes'.",
                );
                return None;
            }
            let obs_type =
                prop_str_lossy(scope, rec, "obsType").unwrap_or_else(|| "undefined".to_string());
            if has_et && obs_type == "single" {
                crate::webidl::core::convert::throw_dom_exception(
                    scope,
                    "Failed to execute 'observe' on 'PerformanceObserver': This observer cannot change from 'type' to 'entryTypes'.",
                    "InvalidModificationError",
                );
                return None;
            }
            if has_t && obs_type == "multiple" {
                crate::webidl::core::convert::throw_dom_exception(
                    scope,
                    "Failed to execute 'observe' on 'PerformanceObserver': This observer cannot change from 'entryTypes' to 'type'.",
                    "InvalidModificationError",
                );
                return None;
            }
            let mut types_vec: Vec<String> = Vec::new();
            let mut single_type: Option<String> = None;
            if let Some(ev) = et_v {
                let Some(et_arr) = as_arr(ev) else {
                    throw_type_err(
                        scope,
                        "Failed to execute 'observe' on 'PerformanceObserver': entryTypes must be an array.",
                    );
                    return None;
                };
                for i in 0..et_arr.length() {
                    if let Some(v) = et_arr.get_index(scope, i) {
                        let s = crate::webidl::core::convert::dom_string(
                            scope,
                            v,
                            "Failed to execute 'observe' on 'PerformanceObserver'",
                        )?;
                        if SUPPORTED_ENTRY_TYPES.contains(&s.as_str()) {
                            types_vec.push(s);
                        }
                    }
                }
                set_prop_str(scope, rec, "obsType", "multiple");
                if types_vec.is_empty() {
                    return None;
                }
            } else if let Some(tv) = t_v {
                let s = crate::webidl::core::convert::dom_string(
                    scope,
                    tv,
                    "Failed to execute 'observe' on 'PerformanceObserver'",
                )?;
                set_prop_str(scope, rec, "obsType", "single");
                if !SUPPORTED_ENTRY_TYPES.contains(&s.as_str()) {
                    return None;
                }
                single_type = Some(s.clone());
                types_vec.push(s);
            }
            let target_set = if has_et {
                let s = v8::Set::new(scope);
                set_prop(scope, rec, "types", s.into());
                s
            } else {
                prop_set(scope, rec, "types").unwrap_or_else(|| {
                    let s = v8::Set::new(scope);
                    set_prop(scope, rec, "types", s.into());
                    s
                })
            };
            for t in &types_vec {
                let s = v8_str(scope, t);
                let _ = target_set.add(scope, s.into());
            }
            set_prop_bool(scope, rec, "reqDropped", true);
            if let Some(live) = idx_arr(scope, st, ST_PO_LIVE) {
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
            if has_t && prop_bool(scope, opts, "buffered") {
                if let Some(ref want_t) = single_type {
                    let target_perf = prop_obj(scope, rec, "targetPerf")
                        .or_else(|| prop_obj(scope, global, "performance"));
                    if let Some(perf) = target_perf {
                        let wt_v = v8_str(scope, want_t);
                        if let Some(existing) =
                            call_method(scope, perf, "getEntriesByType", &[wt_v.into()])
                                .and_then(as_arr)
                        {
                            if let Some(q) = prop_arr(scope, rec, "queue") {
                                for j in 0..existing.length() {
                                    if let Some(entry) = existing.get_index(scope, j) {
                                        let ql = q.length();
                                        q.set_index(scope, ql, entry);
                                    }
                                }
                                let dropped = get_dropped_count(scope, st, want_t);
                                if q.length() > 0 || dropped > 0 {
                                    if q.length() == 0 && dropped > 0 {
                                        set_prop_bool(scope, rec, "forceKick", true);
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
            let Some(rec) = priv_get_obj(scope, this, PRIV_PO_REC) else {
                throw_type_err(scope, "Illegal invocation");
                return None;
            };
            if let Some(live) = idx_arr(scope, st, ST_PO_LIVE) {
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
            if let Some(ts) = prop_set(scope, rec, "types") {
                ts.clear();
            }
            let empty = v8::Array::new(scope, 0);
            set_prop(scope, rec, "queue", empty.into());
        }
        3 => {
            // takeRecords()
            let Some(rec) = priv_get_obj(scope, this, PRIV_PO_REC) else {
                throw_type_err(scope, "Illegal invocation");
                return None;
            };
            let out = if let Some(q) = prop_arr(scope, rec, "queue") {
                let sorted = sort_entries_by_start(scope, q);
                set_prop_i32(scope, q.into(), "length", 0);
                sorted
            } else {
                v8::Array::new(scope, 0)
            };
            rv.set(out.into());
        }
        _ => {}
    }
});

pub(crate) fn install_perf_observers<'s>(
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
            let ov: Local<v8::Value> = v8::Integer::new(scope, op).into();
            let gn = format!("get {name}");
            if let Some(gf) = make_native_fn(scope, cb_pst_acc, &gn, 0, Some(ov)) {
                def_acc_on(scope, global, proto, name, gf, None);
            }
        }
        let ov3: Local<v8::Value> = v8::Integer::new(scope, 3).into();
        if let Some(tj) = make_native_fn(scope, cb_pst_acc, "toJSON", 0, Some(ov3)) {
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
            let ov: Local<v8::Value> = v8::Integer::new(scope, op).into();
            if let Some(f) = make_native_fn(scope, cb_poel_method, name, len, Some(ov)) {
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
        let timing = prop_obj(scope, this, "timing");
        let t_num = timing
            .and_then(|t| get_prop(scope, t, name))
            .filter(|v| v.is_number())
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        if !t_num.is_finite() || t_num == 0.0 {
            crate::webidl::core::convert::throw_dom_exception(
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
            .or_else(|| prop_f64(scope, this, "timeOrigin"))
            .unwrap_or(0.0);
        return Some((t_num - nav0).max(0.0));
    }
    if let Some(marks) = prop_arr(scope, ps, "_marks") {
        let mut i = marks.length();
        while i > 0 {
            i -= 1;
            if let Some(m) = idx_obj(scope, marks, i) {
                let mn = prop_str_lossy(scope, m, "name").unwrap_or_default();
                if mn == name {
                    return prop_f64(scope, m, "startTime");
                }
            }
        }
    }
    crate::webidl::core::convert::throw_dom_exception(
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
        let n = crate::webidl::core::convert::double(scope, val, pre)?;
        if n < 0.0 {
            throw_type_err(scope, &format!("{pre}: Timestamp cannot be negative."));
            return None;
        }
        Some(n)
    } else {
        let s = crate::webidl::core::convert::dom_string(scope, val, pre)?;
        resolve_measure_ref(scope, global, this, ps, &s)
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn parse_measure_args<'s>(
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
        let opts = as_obj(a_start)?;
        let raw_detail = { get_prop(scope, opts, "detail")? };
        let raw_dur = { get_prop(scope, opts, "duration")? };
        let raw_end = { get_prop(scope, opts, "end")? };
        let raw_start = { get_prop(scope, opts, "start")? };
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
                detail_v = Some(crate::webidl::worker::clone_worker::structured_clone_value(
                    scope, global, raw_detail,
                )?);
            }
            let opt_dur = if has_dur {
                Some(crate::webidl::core::convert::double(scope, raw_dur, pre)?)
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
            let s = crate::webidl::core::convert::dom_string(scope, a_end, pre)?;
            end_t = resolve_measure_ref(scope, global, this, ps, &s)?;
        }
    } else {
        if !a_start.is_null_or_undefined() {
            let s = crate::webidl::core::convert::dom_string(scope, a_start, pre)?;
            start_t = resolve_measure_ref(scope, global, this, ps, &s)?;
        }
        if !a_end.is_undefined() {
            let s = crate::webidl::core::convert::dom_string(scope, a_end, pre)?;
            end_t = resolve_measure_ref(scope, global, this, ps, &s)?;
        }
    }
    Some((start_t, end_t - start_t, detail_v))
}

pub(crate) fn sort_entries_by_start<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    arr: Local<'_, v8::Array>,
) -> Local<'s, v8::Array> {
    let len = arr.length();
    let mut items: Vec<(f64, Local<'s, v8::Value>)> = Vec::with_capacity(len as usize);
    for i in 0..len {
        if let Some(v) = arr.get_index(scope, i) {
            let t = as_obj(v)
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
