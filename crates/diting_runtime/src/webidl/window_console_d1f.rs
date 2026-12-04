//! Phase D1f: Location face, uncaught error reporting, console face, and window scroll family.
//!
//! Replaces:
//! - `location_face.js`
//! - `error_report.js`
//! - `console_face.js`
//! - `scroll_family.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, Name, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_type_error;
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, define_accessor, read_patch_slot};

pub(crate) fn window_console_d1f_external_refs() -> [RawCb; 27] {
    [
        cb_resolve_url,
        cb_current_url,
        cb_loc_parts,
        cb_loc_href_get,
        cb_loc_href_set,
        cb_loc_part_get,
        cb_loc_frag_dir_get,
        cb_loc_to_string,
        cb_loc_assign,
        cb_loc_reload,
        cb_loc_replace,
        cb_global_loc_get,
        cb_global_loc_set,
        cb_default_onerror,
        cb_report_uncaught,
        cb_report_uncaught_error,
        cb_console_log_level,
        cb_console_noop,
        cb_console_profile,
        cb_console_assert,
        cb_console_create_task,
        cb_console_context,
        cb_scroll_to,
        cb_scroll_by,
        cb_scroll_alias,
        cb_scroll_offset_get,
        cb_wc_d1f_unused,
    ]
}

unsafe extern "C" fn cb_wc_d1f_unused(_info: *const FunctionCallbackInfo) {}

fn mark_native(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) {
    let _ = call_global(scope, global, "__diting_markNative", &[val]);
}

fn def_own_acc(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    getter: Option<Local<'_, v8::Function>>,
    setter: Option<Local<'_, v8::Function>>,
) {
    let k: Local<Name> = v8_str(scope, name).into();
    define_accessor(scope, obj, k, getter, setter);
}

fn json_stringify<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    val: Local<'_, v8::Value>,
) -> Option<String> {
    let json_v = get_prop(scope, global, "JSON")?;
    let json_obj = Local::<v8::Object>::try_from(json_v).ok()?;
    let res = call_method(scope, json_obj, "stringify", &[val])?;
    let s = Local::<v8::String>::try_from(res).ok()?;
    Some(s.to_rust_string_lossy(scope))
}

fn date_now_secs(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> f64 {
    let ms = get_prop(scope, global, "Date")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| call_method(scope, d, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    ms / 1000.0
}

// ============================================================================
// 1. location_face.js
// ============================================================================

fn resolve_url_str(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url_val: Local<'_, v8::Value>,
) -> Option<String> {
    let s = url_val.to_string(scope)?.to_rust_string_lossy(scope);
    if s.is_empty()
        || s.starts_with("http://")
        || s.starts_with("https://")
        || s.starts_with("about:")
    {
        return Some(s);
    }
    let resolved = {
        v8::tc_scope!(let tc, scope);
        let res = (|| -> Option<String> {
            let base = call_global(tc, global, "_docBase", &[])?;
            let url_ctor_v = get_prop(tc, global, "URL")?;
            let url_ctor = Local::<v8::Function>::try_from(url_ctor_v).ok()?;
            let s_v = v8_str(tc, &s);
            let inst = url_ctor.new_instance(tc, &[s_v.into(), base])?;
            let href = get_prop(tc, inst, "href")?;
            Some(href.to_string(tc)?.to_rust_string_lossy(tc))
        })();
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            res
        }
    };
    Some(resolved.unwrap_or(s))
}

fn current_url_str(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> String {
    if let Some(vu) = get_prop(scope, global, "__virtualUrl") {
        if vu.boolean_value(scope) {
            if let Some(s) = vu.to_string(scope) {
                return s.to_rust_string_lossy(scope);
            }
        }
    }
    let cmd = v8_str(scope, "document_url");
    if let Some(du) = call_global(scope, global, "_domParse", &[cmd.into()]) {
        if du.boolean_value(scope) {
            if let Some(s) = du.to_string(scope) {
                return s.to_rust_string_lossy(scope);
            }
        }
    }
    "about:blank".to_string()
}

fn loc_parts_url<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    memo_slot: i32,
) -> Local<'s, v8::Value> {
    let href = current_url_str(scope, global);
    let memo = read_patch_slot(scope, global, memo_slot)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(m) = memo {
        let prev_k = get_prop(scope, m, "k")
            .filter(|v| v.is_string())
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope));
        if prev_k.as_deref() == Some(href.as_str()) {
            if let Some(u) = get_prop(scope, m, "u") {
                return u;
            }
        }
        let parsed: Local<'s, v8::Value> = {
            v8::tc_scope!(let tc, scope);
            let u = get_prop(tc, global, "URL")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|ctor| {
                    let hv = v8_str(tc, &href);
                    ctor.new_instance(tc, &[hv.into()])
                });
            if tc.has_caught() {
                tc.reset();
                v8::null(tc).into()
            } else {
                match u {
                    Some(obj) => obj.into(),
                    None => v8::null(tc).into(),
                }
            }
        };
        let hk = v8_str(scope, &href);
        set_prop(scope, m, "k", hk.into());
        set_prop(scope, m, "u", parsed);
        return parsed;
    }
    v8::null(scope).into()
}

fn loc_navigate_op(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url_val: Local<'_, v8::Value>,
) {
    let Some(resolved) = resolve_url_str(scope, global, url_val) else {
        return;
    };
    let r_v = v8_str(scope, &resolved);
    set_prop(scope, global, "__virtualUrl", r_v.into());
    if let Some(ops_v) = get_prop(scope, global, "_OPS") {
        if let Ok(ops) = Local::<v8::Object>::try_from(ops_v) {
            let get_s = v8_str(scope, "GET");
            let empty_s = v8_str(scope, "");
            let _ = call_method(
                scope,
                ops,
                "op_navigate",
                &[r_v.into(), get_s.into(), empty_s.into()],
            );
        }
    }
}

unsafe extern "C" fn cb_resolve_url(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    if let Some(s) = resolve_url_str(scope, global, args.get(0)) {
        rv.set(v8_str(scope, &s).into());
    }
}

unsafe extern "C" fn cb_current_url(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let s = current_url_str(scope, global);
    rv.set(v8_str(scope, &s).into());
}

unsafe extern "C" fn cb_loc_parts(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let u = loc_parts_url(scope, global, slot);
    rv.set(u);
}

unsafe extern "C" fn cb_loc_href_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let s = current_url_str(scope, global);
    rv.set(v8_str(scope, &s).into());
}

unsafe extern "C" fn cb_loc_href_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    loc_navigate_op(scope, global, args.get(0));
}

const LOC_PARTS: [(&str, &str); 8] = [
    ("origin", ""),
    ("protocol", ""),
    ("host", ""),
    ("hostname", ""),
    ("pathname", "/"),
    ("search", ""),
    ("hash", ""),
    ("port", ""),
];

// data = (memo_slot << 4) | part_idx
unsafe extern "C" fn cb_loc_part_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let part_idx = (packed & 0xF) as usize;
    let memo_slot = packed >> 4;
    let Some(&(prop, fallback)) = LOC_PARTS.get(part_idx) else {
        rv.set(v8_str(scope, "").into());
        return;
    };
    let u = loc_parts_url(scope, global, memo_slot);
    if let Ok(u_obj) = Local::<v8::Object>::try_from(u) {
        if let Some(v) = get_prop(scope, u_obj, prop) {
            rv.set(v);
            return;
        }
    }
    rv.set(v8_str(scope, fallback).into());
}

unsafe extern "C" fn cb_loc_frag_dir_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    if let Some(v) = get_prop(scope, global, "__diting_fragmentDirective") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_loc_to_string(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    if let Some(v) = get_prop(scope, args.this(), "href") {
        rv.set(v);
    }
}

unsafe extern "C" fn cb_loc_assign(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    loc_navigate_op(scope, global, args.get(0));
}

unsafe extern "C" fn cb_loc_reload(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let href = get_prop(scope, args.this(), "href").unwrap_or_else(|| v8::undefined(scope).into());
    loc_navigate_op(scope, global, href);
}

unsafe extern "C" fn cb_loc_replace(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    loc_navigate_op(scope, global, args.get(0));
}

unsafe extern "C" fn cb_global_loc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    if let Some(fl) = get_prop(scope, global, "__diting_frame_location") {
        if fl.boolean_value(scope) {
            rv.set(fl);
            return;
        }
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(loc) = read_patch_slot(scope, global, slot) {
        rv.set(loc);
    }
}

unsafe extern "C" fn cb_global_loc_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let f_val = v8::Boolean::new(scope, false);
    let _ = call_global(
        scope,
        global,
        "__diting_locNav",
        &[args.get(0), f_val.into()],
    );
}

pub fn install_location_face(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let null_v = v8::null(scope);
    set_prop(scope, global, "__virtualUrl", null_v.into());

    let memo = v8::Object::new(scope);
    set_prop(scope, memo, "k", null_v.into());
    set_prop(scope, memo, "u", null_v.into());
    let memo_slot = alloc_patch_slot(scope, global, memo.into());
    let memo_smi = v8::Integer::new(scope, memo_slot);

    let loc = v8::Object::new(scope);
    let g_href = make_native_fn(scope, cb_loc_href_get, "get href", 0, None);
    let s_href = make_native_fn(scope, cb_loc_href_set, "set href", 1, None);
    def_own_acc(scope, loc, "href", g_href, s_href);

    for (idx, &(prop, _)) in LOC_PARTS.iter().enumerate() {
        let packed = (memo_slot << 4) | (idx as i32);
        let d = v8::Integer::new(scope, packed);
        let gname = format!("get {prop}");
        let g = make_native_fn(scope, cb_loc_part_get, &gname, 0, Some(d.into()));
        def_own_acc(scope, loc, prop, g, None);
    }
    let g_fd = make_native_fn(scope, cb_loc_frag_dir_get, "get fragmentDirective", 0, None);
    def_own_acc(scope, loc, "fragmentDirective", g_fd, None);

    if let Some(f) = make_native_fn(scope, cb_loc_to_string, "toString", 0, None) {
        set_prop(scope, loc, "toString", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_loc_assign, "assign", 1, None) {
        set_prop(scope, loc, "assign", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_loc_reload, "reload", 0, None) {
        set_prop(scope, loc, "reload", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_loc_replace, "replace", 1, None) {
        set_prop(scope, loc, "replace", f.into());
    }

    let loc_slot = alloc_patch_slot(scope, global, loc.into());
    let loc_smi = v8::Integer::new(scope, loc_slot);
    let g_loc = make_native_fn(
        scope,
        cb_global_loc_get,
        "get location",
        0,
        Some(loc_smi.into()),
    );
    let s_loc = make_native_fn(scope, cb_global_loc_set, "set location", 1, None);
    def_own_acc(scope, global, "location", g_loc, s_loc);

    if let Some(f) = make_native_fn(scope, cb_current_url, "__currentUrl", 0, None) {
        install_hidden_val(scope, global, "__currentUrl", f.into());
    }
    if let Some(f) = make_native_fn(scope, cb_loc_parts, "__locParts", 0, Some(memo_smi.into())) {
        install_hidden_val(scope, global, "__locParts", f.into());
    }
    install_hidden_val(scope, global, "_locationObj", loc.into());
    if let Some(f) = make_native_fn(scope, cb_resolve_url, "_resolveUrl", 1, None) {
        install_hidden_val(scope, global, "_resolveUrl", f.into());
    }
}

// ============================================================================
// 2. error_report.js
// ============================================================================

unsafe extern "C" fn cb_default_onerror(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(errs_v) = get_prop(scope, global, "__diting_errors") else {
        return;
    };
    let Ok(errs) = Local::<v8::Array>::try_from(errs_v) else {
        return;
    };
    let entry = v8::Object::new(scope);
    let msg = args
        .get(0)
        .to_string(scope)
        .unwrap_or_else(|| v8_str(scope, ""));
    let src_v = args.get(1);
    let src = if src_v.boolean_value(scope) {
        src_v.to_string(scope).unwrap_or_else(|| v8_str(scope, ""))
    } else {
        v8_str(scope, "")
    };
    let err_v = args.get(4);
    let err_s = if err_v.boolean_value(scope) {
        err_v.to_string(scope).unwrap_or_else(|| v8_str(scope, ""))
    } else {
        v8_str(scope, "")
    };
    set_prop(scope, entry, "msg", msg.into());
    set_prop(scope, entry, "src", src.into());
    set_prop(scope, entry, "line", args.get(2));
    set_prop(scope, entry, "error", err_s.into());
    let idx = errs.length();
    let _ = errs.set_index(scope, idx, entry.into());
}

fn call_console_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    arg: Local<'_, v8::Value>,
) {
    v8::tc_scope!(let tc, scope);
    if let Some(c_v) = get_prop(tc, global, "console") {
        if let Ok(c_obj) = Local::<v8::Object>::try_from(c_v) {
            let _ = call_method(tc, c_obj, "error", &[arg]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

unsafe extern "C" fn cb_report_uncaught(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);

    v8::tc_scope!(let tc, scope);
    let msg_arg = args.get(0);
    let message = if msg_arg.is_null_or_undefined() {
        String::new()
    } else {
        msg_arg
            .to_string(tc)
            .map(|s| s.to_rust_string_lossy(tc))
            .unwrap_or_default()
    };
    let src_arg = args.get(1);
    let source = if src_arg.boolean_value(tc) {
        src_arg
            .to_string(tc)
            .map(|s| s.to_rust_string_lossy(tc))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let line_i32 = args.get(2).int32_value(tc).unwrap_or(0);
    let err_arg = args.get(3);
    let label = if message.starts_with("Uncaught ") {
        message.clone()
    } else {
        format!("Uncaught {message}")
    };

    let err_has_stack = Local::<v8::Object>::try_from(err_arg)
        .ok()
        .and_then(|o| get_prop(tc, o, "stack"))
        .is_some_and(|v| v.boolean_value(tc));

    if get_prop(tc, global, "__diting_reporting").is_some_and(|v| v.boolean_value(tc)) {
        let log_v: Local<'_, v8::Value> = if err_has_stack {
            err_arg
        } else {
            v8_str(tc, &label).into()
        };
        call_console_error(tc, global, log_v);
        if tc.has_caught() {
            tc.reset();
        }
        return;
    }
    let tv = v8::Boolean::new(tc, true);
    set_prop(tc, global, "__diting_reporting", tv.into());

    // 1. onerror handler
    let onerr_v = {
        let hs = get_prop(tc, global, "__windowOnHandlers")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let onerror_k = v8_str(tc, "onerror");
        match hs {
            Some(h) if h.has_own_property(tc, onerror_k.into()) == Some(true) => {
                h.get(tc, onerror_k.into())
            }
            _ => get_prop(tc, global, "onerror"),
        }
    };
    if let Some(oe) = onerr_v {
        if let Ok(oe_fn) = Local::<v8::Function>::try_from(oe) {
            v8::tc_scope!(let tc2, tc);
            let m_v = v8_str(tc2, &message);
            let s_v = v8_str(tc2, &source);
            let l_v = v8::Integer::new(tc2, line_i32);
            let c_v = v8::Integer::new(tc2, 0);
            let e_v: Local<'_, v8::Value> = if err_arg.boolean_value(tc2) {
                err_arg
            } else {
                v8::null(tc2).into()
            };
            let u = v8::undefined(tc2);
            let _ = oe_fn.call(
                tc2,
                u.into(),
                &[m_v.into(), s_v.into(), l_v.into(), c_v.into(), e_v],
            );
            if tc2.has_caught() {
                tc2.reset();
            }
        }
    }

    // 2. ErrorEvent('error', ...)
    {
        v8::tc_scope!(let tc2, tc);
        if let Some(ee_ctor_v) = get_prop(tc2, global, "ErrorEvent") {
            if let Ok(ee_ctor) = Local::<v8::Function>::try_from(ee_ctor_v) {
                let ev_name = v8_str(tc2, "error");
                let init = v8::Object::new(tc2);
                let m_v = v8_str(tc2, &message);
                let s_v = v8_str(tc2, &source);
                let l_v = v8::Integer::new(tc2, line_i32);
                let e_v: Local<'_, v8::Value> = if err_arg.boolean_value(tc2) {
                    err_arg
                } else {
                    v8::null(tc2).into()
                };
                set_prop(tc2, init, "message", m_v.into());
                set_prop(tc2, init, "filename", s_v.into());
                set_prop(tc2, init, "lineno", l_v.into());
                set_prop(tc2, init, "error", e_v);
                if let Some(ev) = ee_ctor.new_instance(tc2, &[ev_name.into(), init.into()]) {
                    let _ = call_method(tc2, global, "dispatchEvent", &[ev.into()]);
                }
            }
        }
        if tc2.has_caught() {
            tc2.reset();
        }
    }

    // 3. CDP Runtime.exceptionThrown
    {
        v8::tc_scope!(let tc2, tc);
        let err_obj = Local::<v8::Object>::try_from(err_arg).ok();
        let class_name = err_obj
            .and_then(|o| get_prop(tc2, o, "name"))
            .filter(|v| v.boolean_value(tc2))
            .and_then(|v| v.to_string(tc2))
            .map(|s| s.to_rust_string_lossy(tc2))
            .unwrap_or_else(|| "Error".to_string());
        let description = err_obj
            .and_then(|o| get_prop(tc2, o, "stack"))
            .filter(|v| v.boolean_value(tc2))
            .and_then(|v| v.to_string(tc2))
            .map(|s| s.to_rust_string_lossy(tc2))
            .unwrap_or_else(|| message.clone());
        let exc_obj = v8::Object::new(tc2);
        let t_obj = v8_str(tc2, "object");
        let st_err = v8_str(tc2, "error");
        let cn_v = v8_str(tc2, &class_name);
        let desc_v = v8_str(tc2, &description);
        set_prop(tc2, exc_obj, "type", t_obj.into());
        set_prop(tc2, exc_obj, "subtype", st_err.into());
        set_prop(tc2, exc_obj, "className", cn_v.into());
        set_prop(tc2, exc_obj, "description", desc_v.into());

        let details = v8::Object::new(tc2);
        let eid = v8::Integer::new(tc2, 1);
        let txt = v8_str(tc2, &format!("Uncaught {message}"));
        let ln = v8::Integer::new(tc2, line_i32);
        let col = v8::Integer::new(tc2, 0);
        let url_v = v8_str(tc2, &source);
        set_prop(tc2, details, "exceptionId", eid.into());
        set_prop(tc2, details, "text", txt.into());
        set_prop(tc2, details, "lineNumber", ln.into());
        set_prop(tc2, details, "columnNumber", col.into());
        set_prop(tc2, details, "url", url_v.into());
        set_prop(tc2, details, "exception", exc_obj.into());

        let params = v8::Object::new(tc2);
        let ts = date_now_secs(tc2, global);
        let ts_v = v8::Number::new(tc2, ts);
        set_prop(tc2, params, "timestamp", ts_v.into());
        set_prop(tc2, params, "exceptionDetails", details.into());

        let payload = v8::Object::new(tc2);
        let m_str = v8_str(tc2, "Runtime.exceptionThrown");
        set_prop(tc2, payload, "method", m_str.into());
        set_prop(tc2, payload, "params", params.into());

        if let Some(js) = json_stringify(tc2, global, payload.into()) {
            if let Some(ops_v) = get_prop(tc2, global, "_OPS") {
                if let Ok(ops) = Local::<v8::Object>::try_from(ops_v) {
                    let lvl = v8_str(tc2, "debug");
                    let body = format!("\x00__diting_cdp_ev__:{js}");
                    let body_v = v8_str(tc2, &body);
                    let _ = call_method(tc2, ops, "op_console_msg", &[lvl.into(), body_v.into()]);
                }
            }
        }
        if tc2.has_caught() {
            tc2.reset();
        }
    }

    // 4. console.error
    let log_v: Local<'_, v8::Value> = if err_has_stack {
        err_arg
    } else {
        v8_str(tc, &label).into()
    };
    call_console_error(tc, global, log_v);

    let fv = v8::Boolean::new(tc, false);
    set_prop(tc, global, "__diting_reporting", fv.into());
    if tc.has_caught() {
        tc.reset();
    }
}

fn parse_first_stack_frame(stack: &str) -> Option<(String, i32)> {
    for frame in stack.split('\n').skip(1) {
        // Match /([^\s()]+):(\d+):\d+/
        let bytes = frame.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            while i < bytes.len()
                && (bytes[i].is_ascii_whitespace() || bytes[i] == b'(' || bytes[i] == b')')
            {
                i += 1;
            }
            let tok_start = i;
            while i < bytes.len()
                && !(bytes[i].is_ascii_whitespace() || bytes[i] == b'(' || bytes[i] == b')')
            {
                i += 1;
            }
            let tok = &frame[tok_start..i];
            if let Some(last_colon) = tok.rfind(':') {
                let col_part = &tok[last_colon + 1..];
                if !col_part.is_empty() && col_part.bytes().all(|b| b.is_ascii_digit()) {
                    let before_col = &tok[..last_colon];
                    if let Some(prev_colon) = before_col.rfind(':') {
                        let line_part = &before_col[prev_colon + 1..];
                        let url_part = &before_col[..prev_colon];
                        if !url_part.is_empty()
                            && !line_part.is_empty()
                            && line_part.bytes().all(|b| b.is_ascii_digit())
                        {
                            let line = line_part.parse::<i32>().unwrap_or(0);
                            return Some((url_part.to_string(), line));
                        }
                    }
                }
            }
        }
    }
    None
}

unsafe extern "C" fn cb_report_uncaught_error(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let err = args.get(0);
    let src_arg = args.get(1);

    let err_obj = Local::<v8::Object>::try_from(err).ok();
    let err_msg = err_obj
        .and_then(|o| get_prop(scope, o, "message"))
        .filter(|v| v.boolean_value(scope))
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope));
    let message = if let Some(em) = err_msg {
        let name = err_obj
            .and_then(|o| get_prop(scope, o, "name"))
            .filter(|v| v.boolean_value(scope))
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope));
        match name {
            Some(n) if n != "Error" && !em.starts_with(&n) => format!("{n}: {em}"),
            _ => em,
        }
    } else {
        err.to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default()
    };

    let mut source = if src_arg.boolean_value(scope) {
        src_arg
            .to_string(scope)
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default()
    } else {
        String::new()
    };
    let mut line: i32 = 0;
    if source.is_empty() {
        if let Some(stack) = err_obj
            .and_then(|o| get_prop(scope, o, "stack"))
            .filter(|v| v.boolean_value(scope))
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
        {
            if let Some((u, l)) = parse_first_stack_frame(&stack) {
                source = u;
                line = l;
            }
        }
    }
    let m_v = v8_str(scope, &message);
    let s_v = v8_str(scope, &source);
    let l_v = v8::Integer::new(scope, line);
    let _ = call_global(
        scope,
        global,
        "__diting_reportUncaught",
        &[m_v.into(), s_v.into(), l_v.into(), err],
    );
}

pub fn install_error_report(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let errs = v8::Array::new(scope, 0);
    set_prop(scope, global, "__diting_errors", errs.into());

    if let Some(f) = make_native_fn(scope, cb_default_onerror, "onerror", 5, None) {
        set_prop(scope, global, "onerror", f.into());
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_report_uncaught,
        "__diting_reportUncaught",
        4,
        None,
    ) {
        set_prop(scope, global, "__diting_reportUncaught", f.into());
    }
    if let Some(f) = make_native_fn(
        scope,
        cb_report_uncaught_error,
        "__diting_reportUncaughtError",
        2,
        None,
    ) {
        set_prop(scope, global, "__diting_reportUncaughtError", f.into());
    }
}

// ============================================================================
// 3. console_face.js
// ============================================================================

fn new_weak_set<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    if let Some(ws_v) = get_prop(scope, global, "WeakSet") {
        if let Ok(ws_ctor) = Local::<v8::Function>::try_from(ws_v) {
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
        let cdp_cargs =
            get_prop(tc, global, "__diting_cdp_cargs").is_some_and(|v| v.boolean_value(tc));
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
                        let t = v8_str(tc, "undefined");
                        set_prop(tc, obj, "type", t.into());
                    } else if a.is_null() {
                        let t = v8_str(tc, "object");
                        let st = v8_str(tc, "null");
                        let nv = v8::null(tc);
                        set_prop(tc, obj, "type", t.into());
                        set_prop(tc, obj, "subtype", st.into());
                        set_prop(tc, obj, "value", nv.into());
                    } else if a.is_string() {
                        let t = v8_str(tc, "string");
                        set_prop(tc, obj, "type", t.into());
                        set_prop(tc, obj, "value", a);
                    } else if a.is_number() {
                        let t = v8_str(tc, "number");
                        set_prop(tc, obj, "type", t.into());
                        set_prop(tc, obj, "value", a);
                    } else if a.is_boolean() {
                        let t = v8_str(tc, "boolean");
                        set_prop(tc, obj, "type", t.into());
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
                        if let Ok(ops) = Local::<v8::Object>::try_from(ops_v) {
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
        let fmt_max = get_prop(tc, global, "_FMT_MAX")
            .and_then(|v| v.uint32_value(tc))
            .unwrap_or(4096) as usize;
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
        if let Some(ops_v) = get_prop(tc, global, "_OPS") {
            if let Ok(ops) = Local::<v8::Object>::try_from(ops_v) {
                let lv = v8_str(tc, level);
                let mv = v8_str(tc, &final_str);
                let _ = call_method(tc, ops, "op_console_msg", &[lv.into(), mv.into()]);
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }

    if level == "error" {
        v8::tc_scope!(let tc, scope);
        let errs = match get_prop(tc, global, "__diting_errors")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            Some(a) => a,
            None => {
                let a = v8::Array::new(tc, 0);
                set_prop(tc, global, "__diting_errors", a.into());
                a
            }
        };
        let mut err_parts: Vec<String> = Vec::with_capacity(items.len());
        let stack_k = v8_str(tc, "stack");
        let msg_k = v8_str(tc, "message");
        for &a in items {
            if a.is_object() && !a.is_null() {
                let st = call_global(tc, global, "_peek", &[a, stack_k.into()]);
                if let Some(sv) = st {
                    if sv.is_string() {
                        let s = sv.to_string(tc).unwrap().to_rust_string_lossy(tc);
                        if !s.is_empty() {
                            err_parts.push(s);
                            continue;
                        }
                    }
                }
                let m = call_global(tc, global, "_peek", &[a, msg_k.into()]);
                if let Some(mv) = m {
                    if mv.is_string() {
                        let s = mv.to_string(tc).unwrap().to_rust_string_lossy(tc);
                        if !s.is_empty() {
                            err_parts.push(s);
                            continue;
                        }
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
        let mv = v8_str(tc, &msg_s);
        set_prop(tc, entry, "msg", mv.into());
        let idx = errs.length();
        let _ = errs.set_index(tc, idx, entry.into());
        if tc.has_caught() {
            tc.reset();
        }
    }
}

const CONSOLE_LEVELS: [&str; 4] = ["log", "warn", "error", "debug"];

unsafe extern "C" fn cb_console_log_level(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let lvl_idx = args.data().int32_value(scope).unwrap_or(0) as usize;
    let level = CONSOLE_LEVELS.get(lvl_idx).copied().unwrap_or("log");
    let n = args.length();
    let mut items = Vec::with_capacity(n as usize);
    for i in 0..n {
        items.push(args.get(i));
    }
    console_emit(scope, global, level, &items);
}

unsafe extern "C" fn cb_console_noop(_info: *const FunctionCallbackInfo) {}

unsafe extern "C" fn cb_console_profile(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(orig) = read_patch_slot(scope, global, slot) {
        if let Ok(func) = Local::<v8::Function>::try_from(orig) {
            let n = args.length();
            let mut argv = Vec::with_capacity(n as usize);
            for i in 0..n {
                argv.push(args.get(i));
            }
            if let Some(res) = func.call(scope, args.this().into(), &argv) {
                rv.set(res);
            }
        }
    }
}

unsafe extern "C" fn cb_console_assert(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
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
}

unsafe extern "C" fn cb_console_create_task(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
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
    let run_fn = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         args: v8::FunctionCallbackArguments<'_>,
         mut rv: v8::ReturnValue<'_>| {
            let fn_v = args.get(0);
            let Ok(func) = Local::<v8::Function>::try_from(fn_v) else {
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
                    let e = tc.exception();
                    tc.reset();
                    e
                } else {
                    if let Some(r) = res {
                        rv.set(r);
                    }
                    None
                }
            };
            if let Some(e) = exc_opt {
                let _ = call_global(scope, global, "__diting_reportUncaughtError", &[e]);
            }
        },
    )
    .length(1)
    .build(scope)
    .unwrap();
    let run_name = v8_str(scope, "run");
    run_fn.set_name(run_name);
    set_prop(scope, task, "run", run_fn.into());
    rv.set(task.into());
}

unsafe extern "C" fn cb_console_context(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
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
            if let Ok(mf) = Local::<v8::Object>::try_from(mv) {
                if mv.is_function() {
                    if let Some(bound) = call_method(scope, mf, "bind", &[this.into()]) {
                        set_prop(scope, ctx, m, bound);
                    }
                }
            }
        }
    }
    rv.set(ctx.into());
}

pub fn install_console_face(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let old_console =
        get_prop(scope, global, "console").and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
        "time",
        "timeEnd",
        "timeLog",
        "count",
        "countReset",
        "clear",
    ] {
        if let Some(f) = make_native_fn(scope, cb_console_noop, name, 0, None) {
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
    if let Some(f) = make_native_fn(scope, cb_console_assert, "assert", 1, None) {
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
        if let Ok(obj_ctor) = Local::<v8::Object>::try_from(obj_ctor_v) {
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

fn scroll_root<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let doc_v = get_prop(scope, global, "document")?;
    let doc = Local::<v8::Object>::try_from(doc_v).ok()?;
    let se = get_prop(scope, doc, "scrollingElement")?;
    Local::<v8::Object>::try_from(se).ok()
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

fn do_window_scroll(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    x: Local<'_, v8::Value>,
    y: Local<'_, v8::Value>,
    relative: bool,
) {
    let Some(root) = scroll_root(scope, global) else {
        return;
    };
    let before_left = num_prop_or_zero(scope, root, "scrollLeft");
    let before_top = num_prop_or_zero(scope, root, "scrollTop");

    let (left_v, top_v) = if !x.is_null() && x.is_object() {
        let obj = Local::<v8::Object>::try_from(x).unwrap();
        let l = get_prop(scope, obj, "left").unwrap_or_else(|| v8::undefined(scope).into());
        let t = get_prop(scope, obj, "top").unwrap_or_else(|| v8::undefined(scope).into());
        (l, t)
    } else {
        (x, y)
    };

    let tv = v8::Boolean::new(scope, true);
    set_prop(scope, root, "_scrollSuppress", tv.into());
    if !left_v.is_undefined() {
        let cur = if relative {
            num_prop_or_zero(scope, root, "scrollLeft")
        } else {
            0.0
        };
        let delta = num_or_zero(scope, Some(left_v));
        let nv = v8::Number::new(scope, cur + delta);
        set_prop(scope, root, "scrollLeft", nv.into());
    }
    if !top_v.is_undefined() {
        let cur = if relative {
            num_prop_or_zero(scope, root, "scrollTop")
        } else {
            0.0
        };
        let delta = num_or_zero(scope, Some(top_v));
        let nv = v8::Number::new(scope, cur + delta);
        set_prop(scope, root, "scrollTop", nv.into());
    }
    let fv = v8::Boolean::new(scope, false);
    set_prop(scope, root, "_scrollSuppress", fv.into());

    let after_left = num_prop_or_zero(scope, root, "scrollLeft");
    let after_top = num_prop_or_zero(scope, root, "scrollTop");
    if after_left == before_left && after_top == before_top {
        return;
    }

    if let Some(cb) = v8::Function::builder(
        |scope: &mut v8::PinScope<'_, '_>,
         _args: v8::FunctionCallbackArguments<'_>,
         _rv: v8::ReturnValue<'_>| {
            v8::tc_scope!(let tc, scope);
            let global = tc.get_current_context().global(tc);
            let ev_ctor =
                get_prop(tc, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok());
            if let Some(ctor) = ev_ctor {
                let doc = get_prop(tc, global, "document")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                let scroll_s = v8_str(tc, "scroll");
                let no_bub = v8::Object::new(tc);
                let f = v8::Boolean::new(tc, false);
                set_prop(tc, no_bub, "bubbles", f.into());
                if let Some(d) = doc {
                    if let Some(ev) = ctor.new_instance(tc, &[scroll_s.into(), no_bub.into()]) {
                        let _ = call_method(tc, d, "dispatchEvent", &[ev.into()]);
                    }
                }
                if let Some(ev) = ctor.new_instance(tc, &[scroll_s.into(), no_bub.into()]) {
                    let _ = call_method(tc, global, "dispatchEvent", &[ev.into()]);
                }
                if let Some(d) = doc {
                    let se_s = v8_str(tc, "scrollend");
                    let bub = v8::Object::new(tc);
                    let t = v8::Boolean::new(tc, true);
                    set_prop(tc, bub, "bubbles", t.into());
                    if let Some(ev) = ctor.new_instance(tc, &[se_s.into(), bub.into()]) {
                        let _ = call_method(tc, d, "dispatchEvent", &[ev.into()]);
                    }
                }
            }
            if tc.has_caught() {
                tc.reset();
            }
        },
    )
    .build(scope)
    {
        let zero = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), zero.into()]);
    }
}

unsafe extern "C" fn cb_scroll_to(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    do_window_scroll(scope, global, args.get(0), args.get(1), false);
}

unsafe extern "C" fn cb_scroll_by(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    do_window_scroll(scope, global, args.get(0), args.get(1), true);
}

unsafe extern "C" fn cb_scroll_alias(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    do_window_scroll(scope, global, args.get(0), args.get(1), false);
}

// data: 0 = scrollLeft, 1 = scrollTop
unsafe extern "C" fn cb_scroll_offset_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let mut rv = ReturnValue::from_function_callback_info(info);
    let global = scope.get_current_context().global(scope);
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
}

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
