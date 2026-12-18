//! Phase D1j: Navigation API public methods, history wrappers, and global installer.
//!
//! Part 2 of `navigation.js` replacement.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::dom_wrap_sel_d1h::{def_acc_data, mk_fn};
use super::event_hooks_d1j::read_arr;
use super::finalize_window::RawCb;
use super::nav_activation_d1j::{nav_ensure_activation, nav_entry_visible};
use super::nav_core_d1j::{
    nav_cur_url, nav_current_entry, nav_entry_change, nav_entry_url, nav_history, nav_loc_href,
    nav_meta_of, nav_mk_entry, nav_push_or_replace, nav_res_obj, nav_run_clean,
    nav_schedule_async_traverse, NavDestInfo,
};
use super::tail_dom_canvas::{alloc_patch_slot, new_wm};

pub(crate) fn nav_api_d1j_external_refs() -> [RawCb; 14] {
    [
        cb_nav_add_listener,
        cb_nav_prop,
        cb_nav_on_get,
        cb_nav_on_set,
        cb_nav_entries,
        cb_nav_navigate,
        cb_nav_reload,
        cb_nav_traverse_to,
        cb_nav_back,
        cb_nav_forward,
        cb_nav_update_current_entry,
        cb_nav_hist_wrap,
        cb_nav_intercept_global,
        cb_nav_global_get,
    ]
}

unsafe extern "C" fn cb_nav_add_listener(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_arr(scope, global, slot) else {
        return;
    };
    let ty = args.get(0).to_rust_string_lossy(scope);
    if ty == "navigate" {
        let cur = state
            .get_index(scope, 4)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        let nv = v8::Integer::new(scope, cur + 1);
        state.set_index(scope, 4, nv.into());
    } else if ty == "currententrychange" {
        let cur = state
            .get_index(scope, 5)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        let nv = v8::Integer::new(scope, cur + 1);
        state.set_index(scope, 5, nv.into());
    }
    if let (Some(nav), Some(orig)) = (
        state.get_index(scope, 3),
        state
            .get_index(scope, 10)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) {
        let mut call_args = Vec::with_capacity(args.length() as usize);
        for i in 0..args.length() {
            call_args.push(args.get(i));
        }
        if let Some(res) = orig.call(scope, nav, &call_args) {
            rv.set(res);
        }
    }
}

unsafe extern "C" fn cb_nav_prop(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, kind) = (packed >> 3, packed & 7);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_arr(scope, global, slot) else {
        return;
    };
    match kind {
        0 => rv.set(nav_current_entry(scope, global, slot, state)),
        1 => {
            let can = nav_history(scope, global).is_some_and(|h| {
                let idx = get_prop(scope, h, "index")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                let Some(stack) =
                    get_prop(scope, h, "stack").and_then(|v| Local::<v8::Array>::try_from(v).ok())
                else {
                    return false;
                };
                for i in 0..(idx.max(0) as u32) {
                    let visible = stack
                        .get_index(scope, i)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .is_some_and(|o| nav_entry_visible(scope, global, o));
                    if visible {
                        return true;
                    }
                }
                false
            });
            rv.set(v8::Boolean::new(scope, can).into());
        }
        2 => {
            let can = nav_history(scope, global).is_some_and(|h| {
                let idx = get_prop(scope, h, "index")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                let Some(stack) =
                    get_prop(scope, h, "stack").and_then(|v| Local::<v8::Array>::try_from(v).ok())
                else {
                    return false;
                };
                let len = stack.length() as i32;
                for i in (idx + 1).max(0)..len {
                    let visible = stack
                        .get_index(scope, i as u32)
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .is_some_and(|o| nav_entry_visible(scope, global, o));
                    if visible {
                        return true;
                    }
                }
                false
            });
            rv.set(v8::Boolean::new(scope, can).into());
        }
        3 => {
            let tr = state
                .get_index(scope, 6)
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(tr);
        }
        4 => rv.set(nav_ensure_activation(scope, global, slot, state)),
        _ => {}
    }
}

const NAV_ON_EVENTS: [&str; 4] = [
    "navigate",
    "navigatesuccess",
    "navigateerror",
    "currententrychange",
];

unsafe extern "C" fn cb_nav_on_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, idx) = (packed >> 2, (packed & 3) as u32);
    let global = scope.get_current_context().global(scope);
    if let Some(val) = read_arr(scope, global, slot).and_then(|s| s.get_index(scope, 11 + idx)) {
        rv.set(val);
    } else {
        rv.set(v8::null(scope).into());
    }
}

unsafe extern "C" fn cb_nav_on_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, idx) = (packed >> 2, (packed & 3) as u32);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_arr(scope, global, slot) else {
        return;
    };
    let was_fn = state
        .get_index(scope, 11 + idx)
        .is_some_and(|v| v.is_function());
    let val = args.get(0);
    let is_fn = val.is_function();
    if is_fn {
        state.set_index(scope, 11 + idx, val);
    } else {
        let nv = v8::null(scope);
        state.set_index(scope, 11 + idx, nv.into());
    }
    let counter_slot = match idx {
        0 => Some(4u32), // onnavigate
        3 => Some(5u32), // oncurrententrychange
        _ => None,
    };
    if let Some(cs) = counter_slot {
        let delta = (is_fn as i32) - (was_fn as i32);
        if delta != 0 {
            let cur = state
                .get_index(scope, cs)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let nv = v8::Integer::new(scope, (cur + delta).max(0));
            state.set_index(scope, cs, nv.into());
        }
    }
}

pub(super) unsafe extern "C" fn cb_nav_entries(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    // Special case: used as deferred Promise executor when data is an Array starting with 7!
    if let Ok(cap) = Local::<v8::Array>::try_from(args.data()) {
        if cap.get_index(scope, 0).and_then(|v| v.int32_value(scope)) == Some(7) {
            cap.set_index(scope, 1, args.get(0));
            cap.set_index(scope, 2, args.get(1));
            return;
        }
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_arr(scope, global, slot) else {
        return;
    };
    let out = v8::Array::new(scope, 0);
    if let Some(stack) = nav_history(scope, global)
        .and_then(|h| get_prop(scope, h, "stack"))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        let len = stack.length();
        let mut out_i = 0u32;
        for i in 0..len {
            if let Some(e) = stack.get_index(scope, i) {
                let visible = Local::<v8::Object>::try_from(e)
                    .ok()
                    .is_some_and(|o| nav_entry_visible(scope, global, o));
                if !visible {
                    continue;
                }
                let w = nav_mk_entry(scope, global, slot, state, e);
                out.set_index(scope, out_i, w);
                out_i += 1;
            }
        }
    }
    rv.set(out.into());
}

unsafe extern "C" fn cb_nav_navigate(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        throw_type_error(scope,
            "Failed to execute 'navigate' on 'Navigation': 1 argument required, but only 0 present.",
        );
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_arr(scope, global, slot) else {
        return;
    };
    let url_str = args.get(0).to_rust_string_lossy(scope);
    let opts = Local::<v8::Object>::try_from(args.get(1)).ok();
    let loc_href = nav_loc_href(scope, global);
    let url_obj = {
        let Some(url_ctor) =
            get_prop(scope, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            return;
        };
        let us = v8_str(scope, &url_str);
        let bs = v8_str(scope, &loc_href);
        v8::tc_scope!(let tc, scope);
        url_ctor.new_instance(tc, &[us.into(), bs.into()])
    };
    let Some(u) = url_obj else {
        let msg = format!("Failed to execute 'navigate' on 'Navigation': Invalid URL '{url_str}'.");
        throw_dom_exception(scope, &msg, "SyntaxError");
        return;
    };
    let u_href = get_prop(scope, u, "href")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let hist_opt = opts
        .and_then(|o| get_prop(scope, o, "history"))
        .filter(|v| !v.is_undefined())
        .map(|v| v.to_rust_string_lossy(scope));
    let mut nav_type = if hist_opt.as_deref() == Some("replace") {
        "replace"
    } else {
        "push"
    };
    if (hist_opt.is_none() || hist_opt.as_deref() == Some("auto")) && u_href == loc_href {
        nav_type = "replace";
    }
    let same_doc = u_href.split('#').next() == loc_href.split('#').next();
    let opt_state = opts
        .and_then(|o| get_prop(scope, o, "state"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let dest_info = NavDestInfo {
        key: None,
        id: None,
        index: -1,
        same_document: same_doc,
        state: opt_state,
    };
    if let Some(res) = nav_run_clean(
        scope,
        global,
        slot,
        state,
        nav_type,
        u,
        opts,
        dest_info,
        |sc, intercepted| {
            if intercepted || same_doc {
                let from = nav_current_entry(sc, global, slot, state);
                if !nav_push_or_replace(sc, global, slot, state, nav_type, opt_state, &u_href) {
                    return;
                }
                if let Some(nav) = state
                    .get_index(sc, 3)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    nav_entry_change(sc, global, nav, Some(nav_type), from);
                }
                if !intercepted && same_doc {
                    let hst = get_prop(sc, global, "history")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|h| get_prop(sc, h, "state"))
                        .unwrap_or_else(|| v8::null(sc).into());
                    super::history_mo_d1i::hist_fire_popstate(sc, global, hst);
                }
            } else {
                if nav_type == "push" {
                    let tv = v8::Boolean::new(sc, true);
                    set_prop(sc, global, "__diting_nav_explicit_push", tv.into());
                }
                let uv = v8_str(sc, &u_href);
                let rep = v8::Boolean::new(sc, nav_type == "replace");
                let _ = call_global(sc, global, "__diting_locNavRaw", &[uv.into(), rep.into()]);
            }
        },
    ) {
        rv.set(nav_res_obj(scope, res).into());
    }
}

unsafe extern "C" fn cb_nav_reload(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_arr(scope, global, slot) else {
        return;
    };
    let Some(u) = nav_cur_url(scope, global) else {
        return;
    };
    let opts = Local::<v8::Object>::try_from(args.get(0)).ok();
    let opt_state = opts
        .and_then(|o| get_prop(scope, o, "state"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let dest_info = NavDestInfo {
        key: None,
        id: None,
        index: -1,
        same_document: false,
        state: opt_state,
    };
    if let Some(res) = nav_run_clean(
        scope,
        global,
        slot,
        state,
        "reload",
        u,
        opts,
        dest_info,
        |sc, intercepted| {
            if !opt_state.is_undefined() {
                if let Some(h) = nav_history(sc, global) {
                    let idx = get_prop(sc, h, "index")
                        .and_then(|v| v.uint32_value(sc))
                        .unwrap_or(0);
                    if let Some(cur) = get_prop(sc, h, "stack")
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        .and_then(|s| s.get_index(sc, idx))
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let m = nav_meta_of(sc, global, state, cur);
                        set_prop(sc, m, "state", opt_state);
                    }
                }
            }
            if !intercepted {
                if let Some(loc) = get_prop(sc, global, "location")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let _ = call_method(sc, loc, "reload", &[]);
                }
            }
        },
    ) {
        rv.set(nav_res_obj(scope, res).into());
    }
}

fn nav_traverse<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    state: Local<'s, v8::Array>,
    dest: Local<'s, v8::Object>,
    opts: Option<Local<'s, v8::Object>>,
) -> Option<Local<'s, v8::Object>> {
    let mut idx = -1i32;
    if let Some(stack) = nav_history(scope, global)
        .and_then(|h| get_prop(scope, h, "stack"))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..stack.length() {
            if stack
                .get_index(scope, i)
                .is_some_and(|v| v.strict_equals(dest.into()))
            {
                idx = i as i32;
                break;
            }
        }
    }
    let url_ctor =
        get_prop(scope, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let eu_s = nav_entry_url(scope, global, dest);
    let eu = v8_str(scope, &eu_s);
    let lh_s = nav_loc_href(scope, global);
    let lh = v8_str(scope, &lh_s);
    let u = url_ctor.new_instance(scope, &[eu.into(), lh.into()])?;
    let m = nav_meta_of(scope, global, state, dest);
    let cross = get_prop(scope, dest, "cross").is_some_and(|v| v.boolean_value(scope));
    let has_nav_listeners = state
        .get_index(scope, 4)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        > 0;
    if !cross && !has_nav_listeners && idx >= 0 {
        return nav_schedule_async_traverse(scope, global, slot, idx);
    }
    let dest_info = NavDestInfo {
        key: get_prop(scope, m, "key"),
        id: get_prop(scope, m, "id"),
        index: idx,
        same_document: !cross,
        state: get_prop(scope, m, "state").unwrap_or_else(|| v8::undefined(scope).into()),
    };
    let res = nav_run_clean(
        scope,
        global,
        slot,
        state,
        "traverse",
        u,
        opts,
        dest_info,
        |sc, _| {
            let from = nav_current_entry(sc, global, slot, state);
            let cur_idx = nav_history(sc, global)
                .and_then(|h| get_prop(sc, h, "index"))
                .and_then(|v| v.int32_value(sc))
                .unwrap_or(0);
            if let (Some(hist), Some(go)) = (
                get_prop(sc, global, "history"),
                state
                    .get_index(sc, 9)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                let delta = v8::Integer::new(sc, idx - cur_idx);
                let _ = go.call(sc, hist, &[delta.into()]);
            }
            if !cross {
                if let Some(nav) = state
                    .get_index(sc, 3)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    nav_entry_change(sc, global, nav, Some("traverse"), from);
                }
            }
        },
    )?;
    Some(nav_res_obj(scope, res))
}

unsafe extern "C" fn cb_nav_traverse_to(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_arr(scope, global, slot) else {
        return;
    };
    let key = args.get(0).to_rust_string_lossy(scope);
    let mut found: Option<Local<v8::Object>> = None;
    if let Some(stack) = nav_history(scope, global)
        .and_then(|h| get_prop(scope, h, "stack"))
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        for i in 0..stack.length() {
            if let Some(e) = stack
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let m = nav_meta_of(scope, global, state, e);
                if get_prop(scope, m, "key").is_some_and(|v| v.to_rust_string_lossy(scope) == key) {
                    found = Some(e);
                    break;
                }
            }
        }
    }
    let Some(target) = found else {
        throw_dom_exception(
            scope,
            "Failed to execute 'traverseTo' on 'Navigation': Invalid key",
            "InvalidStateError",
        );
        return;
    };
    let opts = Local::<v8::Object>::try_from(args.get(1)).ok();
    if let Some(res) = nav_traverse(scope, global, slot, state, target, opts) {
        rv.set(res.into());
    }
}

unsafe extern "C" fn cb_nav_back(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_arr(scope, global, slot) else {
        return;
    };
    let Some(h) = nav_history(scope, global) else {
        return;
    };
    let idx = get_prop(scope, h, "index")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if idx <= 0 {
        throw_dom_exception(
            scope,
            "Failed to execute 'back' on 'Navigation': Cannot go back",
            "InvalidStateError",
        );
        return;
    }
    if let Some(dest) = get_prop(scope, h, "stack")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|s| s.get_index(scope, (idx - 1) as u32))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let opts = Local::<v8::Object>::try_from(args.get(0)).ok();
        if let Some(res) = nav_traverse(scope, global, slot, state, dest, opts) {
            rv.set(res.into());
        }
    }
}

unsafe extern "C" fn cb_nav_forward(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_arr(scope, global, slot) else {
        return;
    };
    let Some(h) = nav_history(scope, global) else {
        return;
    };
    let idx = get_prop(scope, h, "index")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(stack) =
        get_prop(scope, h, "stack").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    if idx >= stack.length() as i32 - 1 {
        throw_dom_exception(
            scope,
            "Failed to execute 'forward' on 'Navigation': Cannot go forward",
            "InvalidStateError",
        );
        return;
    }
    if let Some(dest) = stack
        .get_index(scope, (idx + 1) as u32)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let opts = Local::<v8::Object>::try_from(args.get(0)).ok();
        if let Some(res) = nav_traverse(scope, global, slot, state, dest, opts) {
            rv.set(res.into());
        }
    }
}

unsafe extern "C" fn cb_nav_update_current_entry(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if args.length() < 1 {
        throw_type_error(
            scope,
            "Failed to execute 'updateCurrentEntry' on 'Navigation': 1 argument required, but only 0 present.",
        );
        return;
    }
    let Ok(opts) = Local::<v8::Object>::try_from(args.get(0)) else {
        throw_type_error(
            scope,
            "Failed to execute 'updateCurrentEntry' on 'Navigation': The provided value is not of type 'NavigationUpdateCurrentEntryOptions'.",
        );
        return;
    };
    let sk = v8_str(scope, "state");
    let has_state = opts.has(scope, sk.into()).unwrap_or(false);
    let st_raw = if has_state {
        opts.get(scope, sk.into())
            .unwrap_or_else(|| v8::undefined(scope).into())
    } else {
        v8::undefined(scope).into()
    };
    if !has_state || st_raw.is_undefined() {
        throw_type_error(
            scope,
            "Failed to execute 'updateCurrentEntry' on 'Navigation': Failed to read the 'state' property from 'NavigationUpdateCurrentEntryOptions': Required member is undefined.",
        );
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_arr(scope, global, slot) else {
        return;
    };
    let Some(st) = super::clone_worker_d1h::structured_clone_value(scope, global, st_raw) else {
        return;
    };
    let _ = nav_ensure_activation(scope, global, slot, state);
    if let Some(h) = nav_history(scope, global) {
        let idx = get_prop(scope, h, "index")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
        if let Some(cur) = get_prop(scope, h, "stack")
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .and_then(|s| s.get_index(scope, idx))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let m = nav_meta_of(scope, global, state, cur);
            set_prop(scope, m, "state", st);
        }
    }
    let cur = nav_current_entry(scope, global, slot, state);
    if let Some(nav) = state
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        nav_entry_change(scope, global, nav, None, cur);
    }
}

unsafe extern "C" fn cb_nav_hist_wrap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let packed = args.data().int32_value(scope).unwrap_or(0);
    let (slot, is_replace) = (packed >> 1, (packed & 1) != 0);
    let hist_meth = if is_replace {
        "replaceState"
    } else {
        "pushState"
    };
    if !super::finalize_ladders::check_min_args(scope, args.length(), 2, "History", hist_meth) {
        return;
    }
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_arr(scope, global, slot) else {
        return;
    };
    let nl = state
        .get_index(scope, 4)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let nel = state
        .get_index(scope, 5)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let is_frame_recv = super::iframe_nav_d1n::frame_hist_state(scope, args.this()).is_some();
    if !is_frame_recv && nl != 0 {
        if let Some(nav) = state
            .get_index(scope, 3)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let allowed = super::nav_core_d1j::dispatch_history_navigate_event(
                scope,
                global,
                nav,
                is_replace,
                args.get(0),
                args.get(2),
            );
            if !allowed {
                return;
            }
        }
    }
    if !is_frame_recv {
        let _ = nav_ensure_activation(scope, global, slot, state);
    }
    let from = if !is_frame_recv && (nl != 0 || nel != 0) {
        Some(nav_current_entry(scope, global, slot, state))
    } else {
        None
    };
    let orig_idx = if is_replace { 8 } else { 7 };
    let Some(orig) = state
        .get_index(scope, orig_idx)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(r) = super::finalize_ladders::call_forwarded(scope, orig, args.this().into(), &args)
    else {
        return;
    };
    if let Some(from_entry) = from {
        if let Some(nav) = state
            .get_index(scope, 3)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            nav_entry_change(
                scope,
                global,
                nav,
                Some(if is_replace { "replace" } else { "push" }),
                from_entry,
            );
        }
    }
    rv.set(r);
}

unsafe extern "C" fn cb_nav_intercept_global(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(state) = read_arr(scope, global, slot) else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    let nl = state
        .get_index(scope, 4)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nl == 0 {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    }
    let href = args.get(0).to_rust_string_lossy(scope);
    let replace = args.get(1).boolean_value(scope);
    let loc_href = nav_loc_href(scope, global);
    let u = {
        let Some(url_ctor) =
            get_prop(scope, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            rv.set(v8::Boolean::new(scope, false).into());
            return;
        };
        let hs = v8_str(scope, &href);
        let bs = v8_str(scope, &loc_href);
        v8::tc_scope!(let tc, scope);
        url_ctor.new_instance(tc, &[hs.into(), bs.into()])
    };
    let Some(u) = u else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    let u_href = get_prop(scope, u, "href")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let nav_type = if replace { "replace" } else { "push" };
    let same_doc = u_href.split('#').next() == loc_href.split('#').next();
    let undef = v8::undefined(scope);
    let dest_info = NavDestInfo {
        key: None,
        id: None,
        index: -1,
        same_document: same_doc,
        state: undef.into(),
    };
    let handled = nav_run_clean(
        scope,
        global,
        slot,
        state,
        nav_type,
        u,
        None,
        dest_info,
        |sc, intercepted| {
            if intercepted {
                let from = nav_current_entry(sc, global, slot, state);
                let u_val: Local<v8::Value> = v8::undefined(sc).into();
                let _ = nav_push_or_replace(sc, global, slot, state, nav_type, u_val, &u_href);
                if let Some(nav) = state
                    .get_index(sc, 3)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    nav_entry_change(sc, global, nav, Some(nav_type), from);
                }
            }
        },
    )
    .is_some_and(|r| r.handled);
    rv.set(v8::Boolean::new(scope, handled).into());
}

unsafe extern "C" fn cb_nav_global_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if let Some(nav) = read_arr(scope, global, slot).and_then(|s| s.get_index(scope, 3)) {
        rv.set(nav);
    }
}

fn chain_iface(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    child_name: &str,
    parent_name: &str,
) {
    let (Some(c), Some(p)) = (
        get_prop(scope, global, child_name).and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, global, parent_name).and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let (Some(cp), Some(pp)) = (
        get_prop(scope, c, "prototype").and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        get_prop(scope, p, "prototype"),
    ) else {
        return;
    };
    if cp
        .get_prototype(scope)
        .is_none_or(|cur| !cur.strict_equals(pp))
    {
        cp.set_prototype(scope, pp);
        c.set_prototype(scope, p.into());
    }
}

pub fn install_navigation(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    chain_iface(scope, global, "Navigation", "EventTarget");
    chain_iface(scope, global, "NavigationHistoryEntry", "EventTarget");
    chain_iface(scope, global, "NavigateEvent", "Event");
    chain_iface(scope, global, "NavigationCurrentEntryChangeEvent", "Event");

    let Some(et_ctor) = get_prop(scope, global, "EventTarget")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(nav) = et_ctor.new_instance(scope, &[]) else {
        return;
    };
    if let Some(np) = get_prop(scope, global, "Navigation")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .or_else(|| get_prop(scope, et_ctor.into(), "prototype"))
    {
        nav.set_prototype(scope, np);
    }

    let orig_add =
        get_prop(scope, nav, "addEventListener").unwrap_or_else(|| v8::undefined(scope).into());
    let orig_dispatch =
        get_prop(scope, nav, "dispatchEvent").unwrap_or_else(|| v8::undefined(scope).into());
    let hist =
        get_prop(scope, global, "history").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let real_push = hist
        .and_then(|h| get_prop(scope, h, "pushState"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let real_replace = hist
        .and_then(|h| get_prop(scope, h, "replaceState"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let real_go = hist
        .and_then(|h| get_prop(scope, h, "go"))
        .unwrap_or_else(|| v8::undefined(scope).into());

    let state = v8::Array::new(scope, 19);
    let wm0 = new_wm(scope, global).unwrap();
    let wm1 = new_wm(scope, global).unwrap();
    let wm2 = new_wm(scope, global).unwrap();
    let zero = v8::Integer::new(scope, 0);
    let nv = v8::null(scope);
    state.set_index(scope, 0, wm0.into());
    state.set_index(scope, 1, wm1.into());
    state.set_index(scope, 2, wm2.into());
    state.set_index(scope, 3, nav.into());
    state.set_index(scope, 4, zero.into());
    state.set_index(scope, 5, zero.into());
    state.set_index(scope, 6, nv.into());
    state.set_index(scope, 7, real_push);
    state.set_index(scope, 8, real_replace);
    state.set_index(scope, 9, real_go);
    state.set_index(scope, 10, orig_add);
    for i in 11..15 {
        state.set_index(scope, i, nv.into());
    }
    state.set_index(scope, 15, et_ctor.into());
    let nhe_proto = get_prop(scope, global, "NavigationHistoryEntry")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .or_else(|| get_prop(scope, et_ctor.into(), "prototype"))
        .unwrap_or_else(|| nv.into());
    state.set_index(scope, 16, nhe_proto);
    state.set_index(scope, 17, orig_dispatch);
    state.set_index(scope, 18, nv.into());
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();
    let slot_pk = v8_str(scope, "__diting_nav_state_slot");
    let slot_sym = v8::Private::for_api(scope, Some(slot_pk));
    let _ = global.set_private(scope, slot_sym, slot_v);
    super::world_membrane::install_navigate_event_ctor(scope, global);
    super::world_membrane::install_world_membrane(scope, global);

    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let tv = v8::Boolean::new(scope, true);
    #[allow(clippy::too_many_arguments)]
    fn def_method<'s>(
        scope: &mut v8::PinScope<'s, '_>,
        oc: Local<'s, v8::Object>,
        tv: Local<'s, v8::Boolean>,
        target: Local<'s, v8::Object>,
        name: &str,
        cb: RawCb,
        len: i32,
        data: Local<'s, v8::Value>,
    ) -> Local<'s, v8::Function> {
        let f = mk_fn(scope, cb, name, len, data);
        let desc = v8::Object::new(scope);
        set_prop(scope, desc, "value", f.into());
        set_prop(scope, desc, "writable", tv.into());
        set_prop(scope, desc, "configurable", tv.into());
        let ks = v8_str(scope, name);
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[target.into(), ks.into(), desc.into()],
        );
        f
    }

    let _ = def_method(
        scope,
        oc,
        tv,
        nav,
        "addEventListener",
        cb_nav_add_listener,
        1,
        slot_v,
    );
    let nav_proto_target = get_prop(scope, global, "Navigation")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap_or(nav);
    for (name, kind) in [
        ("currentEntry", 0),
        ("canGoBack", 1),
        ("canGoForward", 2),
        ("transition", 3),
        ("activation", 4),
    ] {
        let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 3) | kind).into();
        def_acc_data(scope, nav_proto_target, name, cb_nav_prop, None, Some(d));
    }
    for (i, ev) in NAV_ON_EVENTS.iter().enumerate() {
        let on_name = format!("on{ev}");
        let d: Local<v8::Value> = v8::Integer::new(scope, (slot << 2) | (i as i32)).into();
        def_acc_data(
            scope,
            nav_proto_target,
            &on_name,
            cb_nav_on_get,
            Some(cb_nav_on_set),
            Some(d),
        );
    }

    let _ = def_method(scope, oc, tv, nav, "entries", cb_nav_entries, 0, slot_v);
    let _ = def_method(scope, oc, tv, nav, "navigate", cb_nav_navigate, 2, slot_v);
    let _ = def_method(scope, oc, tv, nav, "reload", cb_nav_reload, 0, slot_v);
    let _ = def_method(
        scope,
        oc,
        tv,
        nav,
        "traverseTo",
        cb_nav_traverse_to,
        2,
        slot_v,
    );
    let _ = def_method(scope, oc, tv, nav, "back", cb_nav_back, 1, slot_v);
    let _ = def_method(scope, oc, tv, nav, "forward", cb_nav_forward, 1, slot_v);
    let _ = def_method(
        scope,
        oc,
        tv,
        nav,
        "updateCurrentEntry",
        cb_nav_update_current_entry,
        1,
        slot_v,
    );
    let _ = def_method(scope, oc, tv, nav, "getEntries", cb_nav_entries, 0, slot_v);

    if let Some(h) = hist {
        let d_push: Local<v8::Value> = v8::Integer::new(scope, slot << 1).into();
        let fp = def_method(scope, oc, tv, h, "pushState", cb_nav_hist_wrap, 0, d_push);
        let _ = call_global(scope, global, "_markNative", &[fp.into()]);
        super::finalize_ladders::mark_self_arity(scope, fp, "History", "pushState", 2, false);
        let d_rep: Local<v8::Value> = v8::Integer::new(scope, (slot << 1) | 1).into();
        let fr = def_method(scope, oc, tv, h, "replaceState", cb_nav_hist_wrap, 0, d_rep);
        let _ = call_global(scope, global, "_markNative", &[fr.into()]);
        super::finalize_ladders::mark_self_arity(scope, fr, "History", "replaceState", 2, false);
        super::history_mo_d1i::update_main_hist_nav_hooks(scope, h, fp, fr);
    }

    let ic_g = mk_fn(scope, cb_nav_intercept_global, "", 2, slot_v);
    set_prop(scope, global, "__navigationIntercept", ic_g.into());
    def_acc_data(
        scope,
        global,
        "navigation",
        cb_nav_global_get,
        None,
        Some(slot_v),
    );
}
