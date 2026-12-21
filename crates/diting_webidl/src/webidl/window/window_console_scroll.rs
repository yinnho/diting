//! Split partner: `console` face (`console_face.js`) and `window`
//! scroll family (`scroll_family.js`).

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, as_str, priv_get_arr, priv_set, prop_fn, prop_obj, prop_u32,
    set_prop_bool, set_prop_f64, set_prop_str, webidl_cb,
};
use v8::{self, Local};

use super::tail_dom_canvas::{alloc_patch_slot, read_patch_slot};
use super::window_console::{def_own_acc, json_stringify, mark_native};
use crate::webidl::core::convert::throw_type_error;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{make_native_fn, RawCb};

// ============================================================================
// 3. console_face.js
// ============================================================================

fn new_weak_set<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    if let Some(ws_v) = get_prop(scope, global, "WeakSet") {
        if let Some(ws_ctor) = as_fn(ws_v) {
            if let Some(inst) = ws_ctor.new_instance(scope, &[]) {
                return inst.into();
            }
        }
    }
    v8::Object::new(scope).into()
}

fn fmt_val_str(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> String {
    let z = v8::Integer::new(scope, 0);
    let ws = new_weak_set(scope, global);
    call_global(scope, global, "_fmtVal", &[val, z.into(), ws])
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn console_emit(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    level: &str,
    items: &[Local<'_, v8::Value>],
) {
    {
        v8::tc_scope!(let tc, scope);
        let cdp_cargs = crate::webidl::core::v8_util::priv_get(tc, global, b"diting#g:cdpCargs")
            .is_some_and(|v| v.boolean_value(tc));
        if cdp_cargs && items.len() > 1 {
            let first_nul = items[0].is_string()
                && items[0]
                    .to_string(tc)
                    .map(|s| s.to_rust_string_lossy(tc).starts_with('\0'))
                    .unwrap_or(false);
            if !first_nul {
                let typed = v8::Array::new(tc, items.len() as i32);
                for (i, &a) in items.iter().enumerate() {
                    let obj = v8::Object::new(tc);
                    if a.is_undefined() {
                        set_prop_str(tc, obj, "type", "undefined");
                    } else if a.is_null() {
                        let t = v8_str(tc, "object");
                        let st = v8_str(tc, "null");
                        let nv = v8::null(tc);
                        set_prop(tc, obj, "type", t.into());
                        set_prop(tc, obj, "subtype", st.into());
                        set_prop(tc, obj, "value", nv.into());
                    } else if a.is_string() {
                        set_prop_str(tc, obj, "type", "string");
                        set_prop(tc, obj, "value", a);
                    } else if a.is_number() {
                        set_prop_str(tc, obj, "type", "number");
                        set_prop(tc, obj, "value", a);
                    } else if a.is_boolean() {
                        set_prop_str(tc, obj, "type", "boolean");
                        set_prop(tc, obj, "value", a);
                    } else {
                        let t = v8_str(tc, "object");
                        let d = fmt_val_str(tc, global, a);
                        let dv = v8_str(tc, &d);
                        set_prop(tc, obj, "type", t.into());
                        set_prop(tc, obj, "description", dv.into());
                    }
                    let _ = typed.set_index(tc, i as u32, obj.into());
                }
                if let Some(js) = json_stringify(tc, global, typed.into()) {
                    if let Some(ops_v) = get_prop(tc, global, "_OPS") {
                        if let Some(ops) = as_obj(ops_v) {
                            let dl = v8_str(tc, "debug");
                            let msg = format!("\x00__diting_cargs__:{js}");
                            let mv = v8_str(tc, &msg);
                            let _ = call_method(tc, ops, "op_console_msg", &[dl.into(), mv.into()]);
                        }
                    }
                }
            }
        }
        let mut parts: Vec<String> = Vec::with_capacity(items.len());
        for &a in items {
            parts.push(fmt_val_str(tc, global, a));
        }
        let joined = parts.join(" ");
        let fmt_max = prop_u32(tc, global, "_FMT_MAX").unwrap_or(4096) as usize;
        let final_str = {
            let u16_len: usize = joined.encode_utf16().count();
            if u16_len > fmt_max {
                let prefix: String = joined.chars().take(fmt_max).collect();
                let rem = u16_len - fmt_max;
                format!("{prefix}\u{2026} (truncated {rem} chars)")
            } else {
                joined
            }
        };
        let safe_str =
            if final_str.starts_with('\0') && !diting_runtime::vm::is_cdp_bridge_privileged() {
                format!("\\0{}", &final_str[1..])
            } else {
                final_str
            };
        if let Some(ops_v) = get_prop(tc, global, "_OPS") {
            if let Some(ops) = as_obj(ops_v) {
                let lv = v8_str(tc, level);
                let mv = v8_str(tc, &safe_str);
                let _ = call_method(tc, ops, "op_console_msg", &[lv.into(), mv.into()]);
            }
        }
        if tc.has_caught() && !tc.has_terminated() {
            tc.reset();
        }
    }

    if level == "error" {
        v8::tc_scope!(let tc, scope);
        let errs = match priv_get_arr(tc, global, b"diting#g:errors") {
            Some(a) => a,
            None => {
                let a = v8::Array::new(tc, 0);
                priv_set(tc, global, b"diting#g:errors", a.into());
                a
            }
        };
        let mut err_parts: Vec<String> = Vec::with_capacity(items.len());
        let stack_k = v8_str(tc, "stack");
        let msg_k = v8_str(tc, "message");
        for &a in items {
            if a.is_object() && !a.is_null() {
                let st = call_global(tc, global, "_peek", &[a, stack_k.into()]);
                if let Some(sv) = st.and_then(as_str) {
                    let s = sv.to_rust_string_lossy(tc);
                    if !s.is_empty() {
                        err_parts.push(s);
                        continue;
                    }
                }
                let m = call_global(tc, global, "_peek", &[a, msg_k.into()]);
                if let Some(mv) = m.and_then(as_str) {
                    let s = mv.to_rust_string_lossy(tc);
                    if !s.is_empty() {
                        err_parts.push(s);
                        continue;
                    }
                }
                err_parts.push(fmt_val_str(tc, global, a));
            } else {
                let s = a
                    .to_string(tc)
                    .map(|v| v.to_rust_string_lossy(tc))
                    .unwrap_or_default();
                err_parts.push(s);
            }
        }
        let entry = v8::Object::new(tc);
        let msg_s = err_parts.join(" ");
        set_prop_str(tc, entry, "msg", &msg_s);
        let idx = errs.length();
        let _ = errs.set_index(tc, idx, entry.into());
        if tc.has_caught() && !tc.has_terminated() {
            tc.reset();
        }
    }
}

const CONSOLE_LEVELS: [&str; 4] = ["log", "warn", "error", "debug"];

webidl_cb!(pub(crate) fn cb_console_log_level(scope, global, args) {
    let lvl_idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let level = CONSOLE_LEVELS.get(lvl_idx).copied().unwrap_or("log");
    let n = args.length();
    let mut items = Vec::with_capacity(n as usize);
    for i in 0..n {
        items.push(args.get(i));
    }
    console_emit(scope, global, level, &items);
});

webidl_cb!(pub(crate) fn cb_console_noop(scope, args) {
    // WHATWG Console: count / countReset / time / timeLog / timeEnd convert
    // their optional `label` argument to DOMString when provided (!== undefined).
    if args.data().int32_value(scope) == Some(1) && args.length() > 0 && !args.get(0).is_undefined()
    {
        let _ = args.get(0).to_string(scope);
    }
});

webidl_cb!(pub(crate) fn cb_console_profile(scope, global, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(orig) = read_patch_slot(scope, global, slot) {
        if let Some(func) = as_fn(orig) {
            let n = args.length();
            let mut argv = Vec::with_capacity(n as usize);
            for i in 0..n {
                argv.push(args.get(i));
            }
            rv_opt(&mut rv, func.call(scope, args.this().into(), &argv));
        }
    }
});

webidl_cb!(pub(crate) fn cb_console_assert(scope, args) {
    if args.get(0).boolean_value(scope) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let n = args.length();
    let mut items = Vec::with_capacity((n.max(1)) as usize);
    items.push(v8_str(scope, "Assertion failed:").into());
    for i in 1..n {
        items.push(args.get(i));
    }
    console_emit(scope, global, "error", &items);
});

webidl_cb!(pub(crate) fn cb_console_create_task(scope, args, mut rv) {
    if args.length() == 0 {
        throw_type_error(
            scope,
            "Failed to execute 'createTask' on 'Console': 1 argument required, but only 0 present.",
        );
        return;
    }
    let Some(name_s) = args.get(0).to_string(scope) else {
        return;
    };
    let task = v8::Object::new(scope);
    set_prop(scope, task, "name", name_s.into());
    let Some(run_fn) = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         rv: v8::ReturnValue<'_>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, args, mut rv| {
                let fn_v = args.get(0);
                let Some(func) = as_fn(fn_v) else {
                    throw_type_error(
                        scope,
                        "Failed to execute 'run' on 'ConsoleTask': parameter 1 is not of type 'Function'.",
                    );
                    return;
                };
                let n = args.length();
                let mut argv = Vec::with_capacity((n - 1).max(0) as usize);
                for i in 1..n {
                    argv.push(args.get(i));
                }
                let global = scope.get_current_context().global(scope);
                let exc_opt: Option<Local<'_, v8::Value>> = {
                    v8::tc_scope!(let tc, scope);
                    let u = v8::undefined(tc);
                    let res = func.call(tc, u.into(), &argv);
                    if tc.has_caught() {
                        if tc.has_terminated() {
                            return;
                        }
                        let e = tc.exception();
                        tc.reset();
                        e
                    } else {
                        rv_opt(&mut rv, res);
                        None
                    }
                };
                if let Some(e) = exc_opt {
                    let _ = crate::webidl::core::v8_util::priv_call(
                        scope,
                        global,
                        b"diting#g:reportUncaughtError",
                        &[e],
                    );
                }
            });
        },
    )
    .length(1)
    .build(scope) else {
        return;
    };
    let run_name = v8_str(scope, "run");
    run_fn.set_name(run_name);
    set_prop(scope, task, "run", run_fn.into());
    rv.set(task.into());
});

webidl_cb!(pub(crate) fn cb_console_context(scope, args, mut rv) {
    let this = args.this();
    let lbl_arg = args.get(0);
    let label = if lbl_arg.is_undefined() {
        v8_str(scope, "")
    } else {
        match lbl_arg.to_string(scope) {
            Some(s) => s,
            None => return,
        }
    };
    let ctx = v8::Object::new(scope);
    set_prop(scope, ctx, "label", label.into());
    for m in [
        "log",
        "info",
        "warn",
        "error",
        "debug",
        "dir",
        "table",
        "trace",
        "group",
        "groupEnd",
        "groupCollapsed",
        "time",
        "timeLog",
        "timeEnd",
        "count",
        "countReset",
        "clear",
        "assert",
    ] {
        if let Some(mv) = get_prop(scope, this, m) {
            if let Some(mf) = as_obj(mv) {
                if mv.is_function() {
                    if let Some(bound) = call_method(scope, mf, "bind", &[this.into()]) {
                        set_prop(scope, ctx, m, bound);
                    }
                }
            }
        }
    }
    rv.set(ctx.into());
});

pub fn install_console_face(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let old_console = prop_obj(scope, global, "console");
    let v8_prof = old_console
        .and_then(|c| get_prop(scope, c, "profile"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let v8_prof_end = old_console
        .and_then(|c| get_prop(scope, c, "profileEnd"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let prof_slot = alloc_patch_slot(scope, global, v8_prof);
    let prof_end_slot = alloc_patch_slot(scope, global, v8_prof_end);

    let con = v8::Object::new(scope);
    for (name, lvl_idx) in [
        ("log", 0i32),
        ("warn", 1),
        ("error", 2),
        ("info", 0),
        ("debug", 3),
    ] {
        let d = v8::Integer::new(scope, lvl_idx);
        if let Some(f) = make_native_fn(scope, cb_console_log_level, name, 0, Some(d.into())) {
            set_prop(scope, con, name, f.into());
        }
    }
    for name in [
        "dir",
        "trace",
        "table",
        "group",
        "groupEnd",
        "groupCollapsed",
        "clear",
    ] {
        if let Some(f) = make_native_fn(scope, cb_console_noop, name, 0, None) {
            set_prop(scope, con, name, f.into());
        }
    }
    let label_tag = v8::Integer::new(scope, 1);
    for name in ["time", "timeEnd", "timeLog", "count", "countReset"] {
        if let Some(f) = make_native_fn(scope, cb_console_noop, name, 0, Some(label_tag.into())) {
            set_prop(scope, con, name, f.into());
        }
    }
    let ps = v8::Integer::new(scope, prof_slot);
    if let Some(f) = make_native_fn(scope, cb_console_profile, "profile", 0, Some(ps.into())) {
        set_prop(scope, con, "profile", f.into());
    }
    let pes = v8::Integer::new(scope, prof_end_slot);
    if let Some(f) = make_native_fn(scope, cb_console_profile, "profileEnd", 0, Some(pes.into())) {
        set_prop(scope, con, "profileEnd", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_console_assert, "assert", 0, None) {
        set_prop(scope, con, "assert", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_console_create_task, "createTask", 1, None) {
        set_prop(scope, con, "createTask", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_console_context, "context", 1, None) {
        set_prop(scope, con, "context", f.into());
    }

    // Prototype: Object.create(Object.prototype)
    if let Some(obj_ctor_v) = get_prop(scope, global, "Object") {
        if let Some(obj_ctor) = as_obj(obj_ctor_v) {
            if let Some(obj_proto) = get_prop(scope, obj_ctor, "prototype") {
                if let Some(proto) = call_method(scope, obj_ctor, "create", &[obj_proto]) {
                    let _ = con.set_prototype(scope, proto);
                }
            }
        }
    }
    set_prop(scope, global, "console", con.into());

    for name in ["log", "warn", "error", "info", "debug", "dir", "assert"] {
        if let Some(v) = get_prop(scope, con, name) {
            mark_native(scope, global, v);
        }
    }
}

// ============================================================================
// 4. scroll_family.js
// ============================================================================

fn scroll_doc_and_root<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win_obj: Local<'_, v8::Object>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let doc = get_prop(scope, win_obj, "document")
        .filter(|v| v.is_object() && !v.is_null())
        .or_else(|| get_prop(scope, global, "document"))
        .and_then(as_obj)?;
    let root = get_prop(scope, doc, "scrollingElement")
        .filter(|v| v.is_object() && !v.is_null())
        .or_else(|| get_prop(scope, doc, "documentElement"))
        .and_then(as_obj)?;
    Some((doc, root))
}

fn scroll_root<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    scroll_doc_and_root(scope, global, global).map(|(_, root)| root)
}

fn num_or_zero(scope: &mut v8::PinScope<'_, '_>, v: Option<Local<'_, v8::Value>>) -> f64 {
    let n = v.and_then(|x| x.number_value(scope)).unwrap_or(0.0);
    if n.is_nan() {
        0.0
    } else {
        n
    }
}

fn num_prop_or_zero(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
) -> f64 {
    let v = get_prop(scope, obj, name);
    num_or_zero(scope, v)
}

pub(crate) fn do_window_scroll_on(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win_obj: Local<'_, v8::Object>,
    x: Local<'_, v8::Value>,
    y: Local<'_, v8::Value>,
    relative: bool,
) {
    let Some((doc, root)) = scroll_doc_and_root(scope, global, win_obj) else {
        return;
    };
    let is_main = win_obj.strict_equals(global.into());
    let before_left = num_prop_or_zero(scope, root, "scrollLeft");
    let before_top = num_prop_or_zero(scope, root, "scrollTop");

    let (left_v, top_v, behavior) = if !x.is_null() && x.is_object() {
        let obj = Local::<v8::Object>::try_from(x).unwrap();
        let l = get_prop(scope, obj, "left").unwrap_or_else(|| v8::undefined(scope).into());
        let t = get_prop(scope, obj, "top").unwrap_or_else(|| v8::undefined(scope).into());
        let b = get_prop(scope, obj, "behavior")
            .filter(|v| !v.is_undefined())
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_else(|| "auto".to_string());
        (l, t, b)
    } else {
        (x, y, "auto".to_string())
    };

    if relative && is_main {
        let dx_req = num_or_zero(scope, Some(left_v));
        let dy_req = num_or_zero(scope, Some(top_v));
        if crate::webidl::dom::event_hooks::consume_wheel_container_scroll(
            scope, global, dx_req, dy_req,
        ) {
            return;
        }
    }

    let left_num = if !left_v.is_undefined() {
        let base = if relative { before_left } else { 0.0 };
        Some(base + num_or_zero(scope, Some(left_v)))
    } else {
        None
    };
    let top_num = if !top_v.is_undefined() {
        let base = if relative { before_top } else { 0.0 };
        Some(base + num_or_zero(scope, Some(top_v)))
    } else {
        None
    };
    if is_main {
        crate::webidl::dom::domcore_elem_scroll::perform_scroll_to_coords(
            scope, global, root, left_num, top_num, &behavior,
        );
        return;
    }

    crate::webidl::dom::domcore_elem_scroll::cancel_smooth_scroll(scope, root);
    set_prop_bool(scope, root, "_scrollSuppress", true);
    if let Some(lv) = left_num {
        set_prop_f64(scope, root, "scrollLeft", lv);
    }
    if let Some(tv_n) = top_num {
        set_prop_f64(scope, root, "scrollTop", tv_n);
    }
    set_prop_bool(scope, root, "_scrollSuppress", false);

    let after_left = num_prop_or_zero(scope, root, "scrollLeft");
    let after_top = num_prop_or_zero(scope, root, "scrollTop");
    if after_left == before_left && after_top == before_top {
        return;
    }
    crate::webidl::dom::intersection_api::schedule_intersection_recheck(scope, global);

    let win_et = if is_main {
        Local::new(scope, global)
    } else {
        crate::webidl::iframe::iframe_proxy::event_target_for_iframe_win(scope, global, win_obj)
    };
    let targets = v8::Array::new(scope, 2);
    let _ = targets.set_index(scope, 0, doc.into());
    let _ = targets.set_index(scope, 1, win_et.into());

    if let Some(cb) = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         rv: v8::ReturnValue<'_>| {
            diting_runtime::op_reg::guard_v8_fn(scope, args, rv, |scope, args, _rv| {
                v8::tc_scope!(let tc, scope);
                let global = tc.get_current_context().global(tc);
                let arr = as_arr(args.data());
                let doc = arr.and_then(|a| a.get_index(tc, 0)).and_then(as_obj);
                let win_target = arr
                    .and_then(|a| a.get_index(tc, 1))
                    .and_then(as_obj)
                    .unwrap_or(global);
                let ev_ctor = prop_fn(tc, global, "Event");
                if let Some(ctor) = ev_ctor {
                    let scroll_s = v8_str(tc, "scroll");
                    let no_bub = v8::Object::new(tc);
                    set_prop_bool(tc, no_bub, "bubbles", false);
                    if let Some(d) = doc {
                        if let Some(ev) = ctor.new_instance(tc, &[scroll_s.into(), no_bub.into()]) {
                            let _ = call_method(tc, d, "dispatchEvent", &[ev.into()]);
                        }
                    }
                    if let Some(ev) = ctor.new_instance(tc, &[scroll_s.into(), no_bub.into()]) {
                        let _ = call_method(tc, win_target, "dispatchEvent", &[ev.into()]);
                    }
                    if let Some(d) = doc {
                        let se_s = v8_str(tc, "scrollend");
                        let bub = v8::Object::new(tc);
                        set_prop_bool(tc, bub, "bubbles", true);
                        if let Some(ev) = ctor.new_instance(tc, &[se_s.into(), bub.into()]) {
                            let _ = call_method(tc, d, "dispatchEvent", &[ev.into()]);
                        }
                    }
                }
                if tc.has_caught() && !tc.has_terminated() {
                    tc.reset();
                }
            });
        },
    )
    .data(targets.into())
    .build(scope)
    {
        let zero = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), zero.into()]);
    }
}

fn do_window_scroll(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    x: Local<'_, v8::Value>,
    y: Local<'_, v8::Value>,
    relative: bool,
) {
    do_window_scroll_on(scope, global, global, x, y, relative);
}

webidl_cb!(pub(crate) fn cb_scroll_to(scope, global, args) {
    do_window_scroll(scope, global, args.get(0), args.get(1), false);
});

webidl_cb!(pub(crate) fn cb_scroll_by(scope, global, args) {
    do_window_scroll(scope, global, args.get(0), args.get(1), true);
});

webidl_cb!(pub(crate) fn cb_scroll_alias(scope, global, args) {
    do_window_scroll(scope, global, args.get(0), args.get(1), false);
});

// data: 0 = scrollLeft, 1 = scrollTop
webidl_cb!(pub(crate) fn cb_scroll_offset_get(scope, global, args, mut rv) {
    let prop = if args.data().int32_value(scope).unwrap_or(0) == 0 {
        "scrollLeft"
    } else {
        "scrollTop"
    };
    let val = scroll_root(scope, global)
        .and_then(|r| get_prop(scope, r, prop))
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| v8::Integer::new(scope, 0).into());
    rv.set(val);
});

pub fn install_scroll_family(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    for (name, cb) in [
        ("scrollTo", cb_scroll_to as RawCb),
        ("scrollBy", cb_scroll_by as RawCb),
        ("scroll", cb_scroll_alias as RawCb),
    ] {
        if let Some(f) = make_native_fn(scope, cb, name, 2, None) {
            set_prop(scope, global, name, f.into());
            mark_native(scope, global, f.into());
        }
    }
    for (name, kind) in [
        ("scrollX", 0i32),
        ("pageXOffset", 0),
        ("scrollY", 1),
        ("pageYOffset", 1),
    ] {
        let d = v8::Integer::new(scope, kind);
        let gname = format!("get {name}");
        let g = make_native_fn(scope, cb_scroll_offset_get, &gname, 0, Some(d.into()));
        def_own_acc(scope, global, name, g, None);
    }
}
