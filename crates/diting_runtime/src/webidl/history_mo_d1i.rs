//! Phase D1i: Functional History API and MutationObserver face.
//!
//! Replaces:
//! - `history_api.js`
//! - `mutation_observer.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::dom_wrap_sel_d1h::{def_acc_data, mk_ctor, mk_fn};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::tail_dom_canvas::{alloc_patch_slot, define_method_on, new_wm};

pub(crate) fn history_mo_d1i_external_refs() -> [RawCb; 18] {
    [
        cb_hist_sync_css_target,
        cb_hist_length_get,
        cb_hist_state_get,
        cb_hist_push_state,
        cb_hist_replace_state,
        cb_hist_go,
        cb_hist_back,
        cb_hist_forward,
        cb_hist_debug_get,
        cb_mo_ctor,
        cb_mo_observe,
        cb_mo_disconnect,
        cb_mo_take_records,
        cb_mo_flush,
        cb_mo_arm,
        cb_mo_build_records,
        cb_notify_mutation,
        cb_hist_async_event,
    ]
}

pub(crate) fn hist_schedule_macrotask(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
) {
    if get_prop(scope, global, "_runAsMacrotask").is_some_and(|v| v.is_function()) {
        let _ = call_global(scope, global, "_runAsMacrotask", &[cb.into()]);
    } else {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
    }
}

pub(super) fn hist_fire_popstate(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state_val: Local<'_, v8::Value>,
) {
    v8::tc_scope!(let tc, scope);
    if let Some(ps_ctor) =
        get_prop(tc, global, "PopStateEvent").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let pk = v8_str(tc, "popstate");
        let init = v8::Object::new(tc);
        set_prop(tc, init, "state", state_val);
        if let Some(ev) = ps_ctor.new_instance(tc, &[pk.into(), init.into()]) {
            let _ = call_method(tc, global, "dispatchEvent", &[ev.into()]);
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

use super::nav_activation_d1j::{hist_dispatch_hashchange_raw, hist_urls_hash_changed};

pub(super) fn hist_queue_hashchange(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    prev_url: &str,
    next_url: &str,
) {
    if !next_url.is_empty() {
        hist_sync_css_target(scope, global, next_url);
    }
    if !hist_urls_hash_changed(prev_url, next_url) {
        return;
    }
    let ctx = v8::Array::new(scope, 3);
    let k0 = v8::Integer::new(scope, 0);
    let pv = v8_str(scope, prev_url);
    let nv = v8_str(scope, next_url);
    ctx.set_index(scope, 0, k0.into());
    ctx.set_index(scope, 1, pv.into());
    ctx.set_index(scope, 2, nv.into());
    let cb = mk_fn(scope, cb_hist_async_event, "", 0, ctx.into());
    hist_schedule_macrotask(scope, global, cb);
}

pub(super) fn hist_queue_popstate_and_hashchange(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    state_val: Local<'_, v8::Value>,
    prev_url: &str,
    next_url: &str,
) {
    let ctx = v8::Array::new(scope, 4);
    let k1 = v8::Integer::new(scope, 1);
    let pv = v8_str(scope, prev_url);
    let nv = v8_str(scope, next_url);
    ctx.set_index(scope, 0, k1.into());
    ctx.set_index(scope, 1, state_val);
    ctx.set_index(scope, 2, pv.into());
    ctx.set_index(scope, 3, nv.into());
    let cb = mk_fn(scope, cb_hist_async_event, "", 0, ctx.into());
    hist_schedule_macrotask(scope, global, cb);
}

unsafe extern "C" fn cb_hist_async_event(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let kind = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    match kind {
        0 => {
            let prev = ctx
                .get_index(scope, 1)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let next = ctx
                .get_index(scope, 2)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            hist_dispatch_hashchange_raw(scope, global, &prev, &next);
        }
        1 => {
            let st_v = ctx
                .get_index(scope, 1)
                .unwrap_or_else(|| v8::null(scope).into());
            let prev = ctx
                .get_index(scope, 2)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let next = ctx
                .get_index(scope, 3)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            hist_fire_popstate(scope, global, st_v);
            hist_queue_hashchange(scope, global, &prev, &next);
        }
        2 => {
            let slot = ctx
                .get_index(scope, 1)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            let target = ctx
                .get_index(scope, 2)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if let Some(hst) = read_slot_obj(scope, global, slot) {
                super::nav_activation_d1j::nav_async_hist_traverse(scope, global, hst, target);
            }
        }
        _ => {}
    }
}

use super::v8_util::read_slot_obj;

// ============================================================================
// 1. history_api.js
// ============================================================================

fn hist_make_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    state: Local<'s, v8::Value>,
    url: Local<'s, v8::Value>,
    cross: bool,
) -> Local<'s, v8::Object> {
    let e = v8::Object::new(scope);
    set_prop(scope, e, "state", state);
    set_prop(scope, e, "url", url);
    if cross {
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, e, "cross", tr.into());
    }
    e
}

fn hist_ensure_seed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    hst: Local<'_, v8::Object>,
) {
    if get_prop(scope, hst, "seeded")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false)
    {
        return;
    }
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, hst, "seeded", tr.into());
    let (p, t) = {
        v8::tc_scope!(let tc, scope);
        let kp = v8_str(tc, "history_pos");
        let kt = v8_str(tc, "history_total");
        let raw_p = call_global(tc, global, "_domParse", &[kp.into()])
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(tc))
            .unwrap_or_default();
        let raw_t = call_global(tc, global, "_domParse", &[kt.into()])
            .filter(|v| !v.is_null_or_undefined())
            .map(|v| v.to_rust_string_lossy(tc))
            .unwrap_or_default();
        if tc.has_caught() {
            tc.reset();
            (0usize, 1usize)
        } else {
            let p_val = raw_p.trim().parse::<isize>().unwrap_or(0).max(0) as usize;
            let t_val = raw_t
                .trim()
                .parse::<isize>()
                .unwrap_or(1)
                .max((p_val + 1) as isize) as usize;
            (p_val, t_val)
        }
    };
    let Some(stack) =
        get_prop(scope, hst, "stack").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let mut pre: Vec<Local<v8::Value>> = Vec::with_capacity(stack.length() as usize);
    for i in 0..stack.length() {
        if let Some(el) = stack.get_index(scope, i) {
            pre.push(el);
        }
    }
    let zero = v8::Integer::new(scope, 0);
    set_prop(scope, stack.into(), "length", zero.into());
    let mut out_idx = 0u32;
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let undef_v: Local<v8::Value> = v8::undefined(scope).into();
    let seed_cur = hist_current_url(scope, global);
    let seed_url_v: Local<v8::Value> = if seed_cur.is_empty() {
        undef_v
    } else {
        v8_str(scope, &seed_cur).into()
    };
    let seed_urls = super::nav_activation_d1j::hist_read_seed_urls(scope, global);
    for i in 0..t {
        let entry: Local<v8::Value> = if i == p {
            if let Some(first) = pre.first().copied() {
                if let Ok(eo) = Local::<v8::Object>::try_from(first) {
                    let has_url =
                        get_prop(scope, eo, "url").is_some_and(|v| !v.is_null_or_undefined());
                    if !has_url && !seed_cur.is_empty() {
                        set_prop(scope, eo, "url", seed_url_v);
                    }
                }
                first
            } else {
                hist_make_entry(scope, null_v, seed_url_v, false).into()
            }
        } else {
            let u_v: Local<v8::Value> = seed_urls
                .get(i)
                .filter(|s| !s.is_empty())
                .map(|s| v8_str(scope, s).into())
                .unwrap_or(undef_v);
            hist_make_entry(scope, null_v, u_v, true).into()
        };
        stack.set_index(scope, out_idx, entry);
        out_idx += 1;
    }
    for entry in pre.iter().skip(1) {
        stack.set_index(scope, out_idx, *entry);
        out_idx += 1;
    }
    let new_idx = (p + pre.len().saturating_sub(1)) as i32;
    let iv = v8::Integer::new(scope, new_idx);
    set_prop(scope, hst, "idx", iv.into());
}

fn hist_current_url(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> String {
    call_global(scope, global, "__currentUrl", &[])
        .filter(|v| !v.is_null_or_undefined())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

fn hist_resolve_state_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url: Local<'_, v8::Value>,
) -> Option<String> {
    if url.is_null_or_undefined() {
        return Some(hist_current_url(scope, global));
    }
    let cur = hist_current_url(scope, global);
    let cur_origin = {
        v8::tc_scope!(let tc, scope);
        let cv = v8_str(tc, &cur);
        let res = get_prop(tc, global, "URL")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|c| c.new_instance(tc, &[cv.into()]))
            .and_then(|u| get_prop(tc, u, "origin"))
            .map(|v| v.to_rust_string_lossy(tc));
        if tc.has_caught() {
            tc.reset();
            "null".to_string()
        } else {
            res.unwrap_or_else(|| "null".to_string())
        }
    };
    let url_s = url.to_rust_string_lossy(scope);
    let resolved: Option<(String, String)> = {
        v8::tc_scope!(let tc, scope);
        let uv = v8_str(tc, &url_s);
        let cv = v8_str(tc, &cur);
        let out = get_prop(tc, global, "URL")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|c| c.new_instance(tc, &[uv.into(), cv.into()]))
            .and_then(|u| {
                let o = get_prop(tc, u, "origin")?.to_rust_string_lossy(tc);
                let h = get_prop(tc, u, "href")?.to_rust_string_lossy(tc);
                Some((o, h))
            });
        if tc.has_caught() {
            tc.reset();
            None
        } else {
            out
        }
    };
    let Some((res_origin, res_href)) = resolved else {
        throw_dom_exception(
            scope,
            &format!(
                "A history state object with URL '{url_s}' cannot be created in a document with origin '{cur_origin}'"
            ),
            "SecurityError",
        );
        return None;
    };
    if res_origin != cur_origin {
        throw_dom_exception(
            scope,
            &format!(
                "A history state object with URL '{res_href}' cannot be created in a document with origin '{cur_origin}'"
            ),
            "SecurityError",
        );
        return None;
    }
    Some(res_href)
}

fn hist_apply_virtual(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    hst: Local<'_, v8::Object>,
) {
    let idx = get_prop(scope, hst, "idx")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let url_v = get_prop(scope, hst, "stack")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|st| st.get_index(scope, idx))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|e| get_prop(scope, e, "url"))
        .filter(|v| !v.is_null_or_undefined())
        .unwrap_or_else(|| v8::null(scope).into());
    set_prop(scope, global, "__virtualUrl", url_v);
}

fn hist_sync_css_target(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    href: &str,
) {
    v8::tc_scope!(let tc, scope);
    let hv = v8_str(tc, href);
    if let Some(hash) = get_prop(tc, global, "URL")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|c| c.new_instance(tc, &[hv.into()]))
        .and_then(|u| get_prop(tc, u, "hash"))
        .map(|v| v.to_rust_string_lossy(tc))
    {
        let stripped = hash.strip_prefix('#').unwrap_or(&hash);
        let cmd = v8_str(tc, "set_css_target");
        let sv = v8_str(tc, stripped);
        let empty = v8_str(tc, "");
        let _ = call_global(tc, global, "_dom", &[cmd.into(), sv.into(), empty.into()]);
    }
    if tc.has_caught() {
        tc.reset();
    }
}

unsafe extern "C" fn cb_hist_sync_css_target(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let cur = hist_current_url(scope, global);
    hist_sync_css_target(scope, global, &cur);
}

fn main_hist_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>, name: &str) -> Local<'s, v8::Private> {
    let k = v8_str(scope, name);
    v8::Private::for_api(scope, Some(k))
}

pub(super) fn is_main_history(
    scope: &mut v8::PinScope<'_, '_>,
    receiver: Local<'_, v8::Object>,
) -> bool {
    let pk = main_hist_priv_key(scope, "diting.mainHist.state");
    receiver
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .is_some()
}

pub(super) fn update_main_hist_nav_hooks(
    scope: &mut v8::PinScope<'_, '_>,
    history: Local<'_, v8::Object>,
    push_fn: Local<'_, v8::Function>,
    replace_fn: Local<'_, v8::Function>,
) {
    let pk_push = main_hist_priv_key(scope, "diting.mainHist.pushState");
    let pk_rep = main_hist_priv_key(scope, "diting.mainHist.replaceState");
    let _ = history.set_private(scope, pk_push, push_fn.into());
    let _ = history.set_private(scope, pk_rep, replace_fn.into());
}

pub(super) fn exec_main_hist_acc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this_obj: Local<'_, v8::Object>,
    op: i32,
    args: &FunctionCallbackArguments<'_>,
    rv: &mut ReturnValue<'_, v8::Value>,
) {
    let pk = main_hist_priv_key(scope, "diting.mainHist.state");
    let Some(hst) = this_obj
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    match op {
        0 => {
            hist_ensure_seed(scope, global, hst);
            let len = get_prop(scope, hst, "stack")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .map(|a| a.length())
                .unwrap_or(0)
                + get_prop(scope, global, "__diting_jointHistDelta")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
            rv.set(v8::Integer::new_from_unsigned(scope, len).into());
        }
        1 => {
            hist_ensure_seed(scope, global, hst);
            let idx = get_prop(scope, hst, "idx")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            let st = get_prop(scope, hst, "stack")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|a| a.get_index(scope, idx))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|e| get_prop(scope, e, "state"))
                .unwrap_or_else(|| v8::null(scope).into());
            rv.set(st);
        }
        2 => {
            let sr = get_prop(scope, this_obj, "scrollRestoration")
                .unwrap_or_else(|| v8_str(scope, "auto").into());
            rv.set(sr);
        }
        3 => {
            let s = args.get(0).to_rust_string_lossy(scope);
            if s == "auto" || s == "manual" {
                let sv = v8_str(scope, &s);
                set_prop(scope, this_obj, "scrollRestoration", sv.into());
            }
        }
        _ => {}
    }
}

pub(super) fn exec_main_hist_method(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    this_obj: Local<'_, v8::Object>,
    op: i32,
    args: &FunctionCallbackArguments<'_>,
) {
    let key_name = match op {
        0 => "diting.mainHist.pushState",
        1 => "diting.mainHist.replaceState",
        2..=4 => "diting.mainHist.go",
        _ => return,
    };
    let pk = main_hist_priv_key(scope, key_name);
    let Some(func) = this_obj
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    match op {
        2 => {
            let d = v8::Integer::new(scope, -1);
            let _ = func.call(scope, this_obj.into(), &[d.into()]);
        }
        3 => {
            let d = v8::Integer::new(scope, 1);
            let _ = func.call(scope, this_obj.into(), &[d.into()]);
        }
        _ => {
            let mut call_args = Vec::with_capacity(args.length() as usize);
            for i in 0..args.length() {
                call_args.push(args.get(i));
            }
            let _ = func.call(scope, this_obj.into(), &call_args);
        }
    }
}

unsafe extern "C" fn cb_hist_length_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Some(fh) = super::iframe_nav_d1n::frame_hist_state(scope, args.this()) {
        super::iframe_nav_d1n::exec_frame_hist_acc(scope, fh, 0, &args, &mut rv);
        return;
    }
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(hst) = read_slot_obj(scope, global, slot) else {
        return;
    };
    hist_ensure_seed(scope, global, hst);
    let len = get_prop(scope, hst, "stack")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .map(|a| a.length())
        .unwrap_or(0)
        + get_prop(scope, global, "__diting_jointHistDelta")
            .and_then(|v| v.uint32_value(scope))
            .unwrap_or(0);
    rv.set(v8::Integer::new_from_unsigned(scope, len).into());
}

unsafe extern "C" fn cb_hist_state_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Some(fh) = super::iframe_nav_d1n::frame_hist_state(scope, args.this()) {
        super::iframe_nav_d1n::exec_frame_hist_acc(scope, fh, 1, &args, &mut rv);
        return;
    }
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(hst) = read_slot_obj(scope, global, slot) else {
        return;
    };
    hist_ensure_seed(scope, global, hst);
    let idx = get_prop(scope, hst, "idx")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let st = get_prop(scope, hst, "stack")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|a| a.get_index(scope, idx))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|e| get_prop(scope, e, "state"))
        .unwrap_or_else(|| v8::null(scope).into());
    rv.set(st);
}

unsafe extern "C" fn cb_hist_push_state(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(fh) = super::iframe_nav_d1n::frame_hist_state(scope, args.this()) {
        super::iframe_nav_d1n::exec_frame_hist_method(scope, global, args.this(), fh, 0, &args);
        return;
    }
    if args.length() < 2 {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute 'pushState' on 'History': 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(hst) = read_slot_obj(scope, global, slot) else {
        return;
    };
    hist_ensure_seed(scope, global, hst);
    let Some(state_v) = super::clone_worker_d1h::structured_clone_value(scope, global, args.get(0))
    else {
        return;
    };
    let Some(resolved) = hist_resolve_state_url(scope, global, args.get(2)) else {
        return;
    };
    let Some(stack) =
        get_prop(scope, hst, "stack").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let idx = get_prop(scope, hst, "idx")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let trunc_len = v8::Integer::new_from_unsigned(scope, idx + 1);
    set_prop(scope, stack.into(), "length", trunc_len.into());
    let rv = v8_str(scope, &resolved);
    let entry = hist_make_entry(scope, state_v, rv.into(), false);
    stack.set_index(scope, idx + 1, entry.into());
    let new_idx = v8::Integer::new_from_unsigned(scope, idx + 1);
    set_prop(scope, hst, "idx", new_idx.into());
    hist_apply_virtual(scope, global, hst);
    if !resolved.is_empty() {
        hist_sync_css_target(scope, global, &resolved);
    }
}

unsafe extern "C" fn cb_hist_replace_state(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(fh) = super::iframe_nav_d1n::frame_hist_state(scope, args.this()) {
        super::iframe_nav_d1n::exec_frame_hist_method(scope, global, args.this(), fh, 1, &args);
        return;
    }
    if args.length() < 2 {
        throw_type_error(
            scope,
            &format!(
                "Failed to execute 'replaceState' on 'History': 2 arguments required, but only {} present.",
                args.length()
            ),
        );
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(hst) = read_slot_obj(scope, global, slot) else {
        return;
    };
    hist_ensure_seed(scope, global, hst);
    let Some(state_v) = super::clone_worker_d1h::structured_clone_value(scope, global, args.get(0))
    else {
        return;
    };
    let Some(resolved) = hist_resolve_state_url(scope, global, args.get(2)) else {
        return;
    };
    let Some(stack) =
        get_prop(scope, hst, "stack").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let idx = get_prop(scope, hst, "idx")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let rv = v8_str(scope, &resolved);
    let entry = hist_make_entry(scope, state_v, rv.into(), false);
    stack.set_index(scope, idx, entry.into());
    hist_apply_virtual(scope, global, hst);
    if !resolved.is_empty() {
        hist_sync_css_target(scope, global, &resolved);
    }
}

unsafe extern "C" fn cb_hist_go(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    if let Some(fh) = super::iframe_nav_d1n::frame_hist_state(scope, args.this()) {
        super::iframe_nav_d1n::exec_frame_hist_method(scope, global, args.this(), fh, 4, &args);
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(hst) = read_slot_obj(scope, global, slot) else {
        return;
    };
    hist_ensure_seed(scope, global, hst);
    let n = args.get(0).int32_value(scope).unwrap_or(0);
    if n == 0 {
        if let Some(loc) =
            get_prop(scope, global, "location").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let _ = call_method(scope, loc, "reload", &[]);
        }
        return;
    }
    let Some(stack) =
        get_prop(scope, hst, "stack").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let len = stack.length() as i32;
    let idx = get_prop(scope, hst, "idx")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let next = (idx + n).clamp(0, (len - 1).max(0));
    if next == idx {
        return;
    }
    let is_cross = stack
        .get_index(scope, next as u32)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|e| get_prop(scope, e, "cross"))
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if is_cross {
        if let Some(ops) =
            get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let nv = v8::Integer::new(scope, next);
            let _ = call_method(scope, ops, "op_history_jump_to", &[nv.into()]);
        }
        return;
    }
    let mode = (args.length() >= 2 && args.get(1).is_string())
        .then(|| args.get(1).to_rust_string_lossy(scope));
    if mode.as_deref() != Some("__no_events") && mode.as_deref() != Some("__sync") {
        let ctx = v8::Array::new(scope, 3);
        ctx.set_index(scope, 0, v8::Integer::new(scope, 2).into());
        ctx.set_index(scope, 1, v8::Integer::new(scope, slot).into());
        ctx.set_index(scope, 2, v8::Integer::new(scope, next).into());
        let cb = mk_fn(scope, cb_hist_async_event, "", 0, ctx.into());
        hist_schedule_macrotask(scope, global, cb);
        return;
    }
    let prev_url = hist_current_url(scope, global);
    let nv = v8::Integer::new(scope, next);
    set_prop(scope, hst, "idx", nv.into());
    hist_apply_virtual(scope, global, hst);
    let next_url = hist_current_url(scope, global);
    if !next_url.is_empty() {
        hist_sync_css_target(scope, global, &next_url);
    }
    if mode.as_deref() == Some("__no_events") {
        return;
    }
    let st_v = stack
        .get_index(scope, next as u32)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|e| get_prop(scope, e, "state"))
        .unwrap_or_else(|| v8::null(scope).into());
    hist_fire_popstate(scope, global, st_v);
    hist_queue_hashchange(scope, global, &prev_url, &next_url);
}

unsafe extern "C" fn cb_hist_back(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let m1 = v8::Integer::new(scope, -1);
    let _ = call_method(scope, args.this(), "go", &[m1.into()]);
}

unsafe extern "C" fn cb_hist_forward(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let p1 = v8::Integer::new(scope, 1);
    let _ = call_method(scope, args.this(), "go", &[p1.into()]);
}

unsafe extern "C" fn cb_hist_debug_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(hst) = read_slot_obj(scope, global, slot) else {
        return;
    };
    hist_ensure_seed(scope, global, hst);
    let out = v8::Object::new(scope);
    if let Some(st) = get_prop(scope, hst, "stack") {
        set_prop(scope, out, "stack", st);
    }
    if let Some(ix) = get_prop(scope, hst, "idx") {
        set_prop(scope, out, "index", ix);
    }
    ReturnValue::from_function_callback_info(info).set(out.into());
}

pub fn install_history_api(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let stack = v8::Array::new(scope, 1);
    let null_v: Local<v8::Value> = v8::null(scope).into();
    let undef_v: Local<v8::Value> = v8::undefined(scope).into();
    let doc_entry = hist_make_entry(scope, null_v, undef_v, false);
    stack.set_index(scope, 0, doc_entry.into());

    let hst = v8::Object::new(scope);
    let z = v8::Integer::new(scope, 0);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, hst, "stack", stack.into());
    set_prop(scope, hst, "idx", z.into());
    set_prop(scope, hst, "seeded", fl.into());
    let slot = alloc_patch_slot(scope, global, hst.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    // __diting_syncCssTarget
    let f_sync = mk_fn(
        scope,
        cb_hist_sync_css_target,
        "__diting_syncCssTarget",
        0,
        undef_v,
    );
    let sk = v8_str(scope, "__diting_syncCssTarget");
    let mut sd = v8::PropertyDescriptor::new_from_value_writable(f_sync.into(), true);
    sd.set_configurable(true);
    let _ = global.define_property(scope, sk.into(), &sd);

    // globalThis.history
    let history = v8::Object::new(scope);
    def_acc_data(
        scope,
        history,
        "length",
        cb_hist_length_get,
        None,
        Some(slot_v),
    );
    def_acc_data(
        scope,
        history,
        "state",
        cb_hist_state_get,
        None,
        Some(slot_v),
    );
    let auto_v = v8_str(scope, "auto");
    set_prop(scope, history, "scrollRestoration", auto_v.into());
    define_method_on(
        scope,
        history,
        "pushState",
        cb_hist_push_state,
        3,
        Some(slot_v),
    );
    define_method_on(
        scope,
        history,
        "replaceState",
        cb_hist_replace_state,
        3,
        Some(slot_v),
    );
    define_method_on(scope, history, "go", cb_hist_go, 1, Some(slot_v));
    define_method_on(scope, history, "back", cb_hist_back, 0, None);
    define_method_on(scope, history, "forward", cb_hist_forward, 0, None);
    let pk_st = main_hist_priv_key(scope, "diting.mainHist.state");
    let _ = history.set_private(scope, pk_st, hst.into());
    for (prop, priv_name) in [
        ("pushState", "diting.mainHist.pushState"),
        ("replaceState", "diting.mainHist.replaceState"),
        ("go", "diting.mainHist.go"),
    ] {
        if let Some(f) = get_prop(scope, history, prop) {
            let pk = main_hist_priv_key(scope, priv_name);
            let _ = history.set_private(scope, pk, f);
        }
    }
    set_prop(scope, global, "history", history.into());

    // __diting_history
    let f_dbg = mk_fn(scope, cb_hist_debug_get, "__diting_history", 0, slot_v);
    let dk = v8_str(scope, "__diting_history");
    let dd = v8::PropertyDescriptor::new_from_value(f_dbg.into());
    let _ = global.define_property(scope, dk.into(), &dd);
}

// ============================================================================
// 2. mutation_observer.js
// ============================================================================

fn mo_build_records_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    payloads: Local<'_, v8::Array>,
    cache: Local<'_, v8::Map>,
) -> Local<'s, v8::Array> {
    let n = payloads.length();
    let out = v8::Array::new(scope, n as i32);
    for i in 0..n {
        let Some(p) = payloads
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let seq = get_prop(scope, p, "seq")
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let old_v = get_prop(scope, p, "old").unwrap_or_else(|| v8::undefined(scope).into());
        let old_key = if old_v.is_null() {
            "\0".to_string()
        } else {
            old_v.to_rust_string_lossy(scope)
        };
        let key_v = v8_str(scope, &format!("{seq}|{old_key}"));
        let rec = if let Some(hit) = cache.get(scope, key_v.into()).filter(|v| !v.is_undefined()) {
            hit
        } else {
            let init = v8::Object::new(scope);
            let ty = get_prop(scope, p, "type").unwrap_or_else(|| v8::undefined(scope).into());
            set_prop(scope, init, "type", ty);
            let tgt = get_prop(scope, p, "target")
                .and_then(|nid| call_global(scope, global, "_wrap", &[nid]))
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .unwrap_or_else(|| v8::null(scope).into());
            set_prop(scope, init, "target", tgt);

            for (src_k, dst_k) in [("added", "addedNodes"), ("removed", "removedNodes")] {
                let wrapped = v8::Array::new(scope, 0);
                let mut wi = 0u32;
                if let Some(arr) =
                    get_prop(scope, p, src_k).and_then(|v| Local::<v8::Array>::try_from(v).ok())
                {
                    for ai in 0..arr.length() {
                        if let Some(nid) = arr.get_index(scope, ai) {
                            if let Some(w) = call_global(scope, global, "_wrap", &[nid]) {
                                if !w.is_null_or_undefined() && w.boolean_value(scope) {
                                    wrapped.set_index(scope, wi, w);
                                    wi += 1;
                                }
                            }
                        }
                    }
                }
                let nl = call_global(scope, global, "__diting_mkNodeList", &[wrapped.into()])
                    .unwrap_or(wrapped.into());
                set_prop(scope, init, dst_k, nl);
            }
            let attr_v = get_prop(scope, p, "attr")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .unwrap_or_else(|| v8::null(scope).into());
            set_prop(scope, init, "attributeName", attr_v);
            let ns_v = get_prop(scope, p, "ns")
                .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                .unwrap_or_else(|| v8::null(scope).into());
            set_prop(scope, init, "attributeNamespace", ns_v);
            let old_out = if old_v.is_undefined() {
                v8::null(scope).into()
            } else {
                old_v
            };
            set_prop(scope, init, "oldValue", old_out);

            for (src_k, dst_k) in [("prev", "previousSibling"), ("next", "nextSibling")] {
                let sib = get_prop(scope, p, src_k)
                    .filter(|v| !v.is_null_or_undefined())
                    .and_then(|nid| call_global(scope, global, "_wrap", &[nid]))
                    .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
                    .unwrap_or_else(|| v8::null(scope).into());
                set_prop(scope, init, dst_k, sib);
            }
            let built = call_global(scope, global, "__diting_mkMutationRecord", &[init.into()])
                .unwrap_or(init.into());
            let _ = cache.set(scope, key_v.into(), built);
            built
        };
        out.set_index(scope, i, rec);
    }
    out
}

unsafe extern "C" fn cb_mo_ctor(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(wm) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(moid) = call_method(scope, ops, "op_mo_new", &[]) else {
        return;
    };
    let this = args.this();
    let st = v8::Object::new(scope);
    set_prop(scope, st, "callback", args.get(0));
    set_prop(scope, st, "moid", moid);
    wm_set(scope, wm, this.into(), st.into());
}

unsafe extern "C" fn cb_mo_observe(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let target_v = args.get(0);
    let target_nid = Local::<v8::Object>::try_from(target_v).ok().and_then(|o| {
        get_prop(scope, o, "_nid")
            .filter(|v| v.is_number())
            .or_else(|| {
                let root = get_prop(scope, o, "_root")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
                if get_prop(scope, root, "_isIframeDocRoot").is_some_and(|v| v.boolean_value(scope))
                {
                    get_prop(scope, root, "_nid").filter(|v| v.is_number())
                } else {
                    None
                }
            })
    });
    let Some(nid) = target_nid else {
        throw_type_error(
            scope,
            "Failed to execute 'observe' on 'MutationObserver': parameter 1 is not of type 'Node'.",
        );
        return;
    };
    let opts = Local::<v8::Object>::try_from(args.get(1)).ok();
    fn opt_prop<'s>(
        scope: &mut v8::PinScope<'s, '_>,
        opts: Option<Local<'s, v8::Object>>,
        k: &str,
    ) -> Local<'s, v8::Value> {
        opts.and_then(|o| get_prop(scope, o, k))
            .unwrap_or_else(|| v8::undefined(scope).into())
    }
    let raw_attrs = opt_prop(scope, opts, "attributes");
    let raw_aov = opt_prop(scope, opts, "attributeOldValue");
    let raw_af = opt_prop(scope, opts, "attributeFilter");
    let has_af = !raw_af.is_undefined();
    let af_arr = if has_af {
        let Ok(arr) = Local::<v8::Array>::try_from(raw_af) else {
            throw_type_error(
                scope,
                "Failed to execute 'observe' on 'MutationObserver': 'attributeFilter' must be a sequence.",
            );
            return;
        };
        Some(arr)
    } else {
        None
    };
    let eff_attrs = if !raw_attrs.is_undefined() {
        raw_attrs.boolean_value(scope)
    } else {
        !raw_aov.is_undefined() || has_af
    };
    let raw_cd = opt_prop(scope, opts, "characterData");
    let raw_cdov = opt_prop(scope, opts, "characterDataOldValue");
    let eff_cd = if !raw_cd.is_undefined() {
        raw_cd.boolean_value(scope)
    } else {
        !raw_cdov.is_undefined()
    };
    let child_list = opt_prop(scope, opts, "childList").boolean_value(scope);
    if !child_list && !eff_attrs && !eff_cd {
        throw_type_error(
            scope,
            "Failed to execute 'observe' on 'MutationObserver': The options object must set at least one of 'attributes', 'characterData', or 'childList' to true.",
        );
        return;
    }
    let aov = raw_aov.boolean_value(scope);
    let cdov = raw_cdov.boolean_value(scope);
    if aov && !eff_attrs {
        throw_type_error(
            scope,
            "Failed to execute 'observe' on 'MutationObserver': The options object may only set 'attributeOldValue' to true when 'attributes' is true or not present.",
        );
        return;
    }
    if has_af && !eff_attrs {
        throw_type_error(
            scope,
            "Failed to execute 'observe' on 'MutationObserver': The options object may only set 'attributeFilter' when 'attributes' is true or not present.",
        );
        return;
    }
    if cdov && !eff_cd {
        throw_type_error(
            scope,
            "Failed to execute 'observe' on 'MutationObserver': The options object may only set 'characterDataOldValue' to true when 'characterData' is true or not present.",
        );
        return;
    }
    let subtree = opt_prop(scope, opts, "subtree").boolean_value(scope);
    const MAX_ATTR_FILTER: u32 = 65_536;
    let filter_str = match af_arr {
        Some(arr) => {
            let len = arr.length();
            if len > MAX_ATTR_FILTER {
                super::convert::throw_range_error(
                    scope,
                    "Failed to execute 'observe' on 'MutationObserver': 'attributeFilter' exceeds maximum length.",
                );
                return;
            }
            let mut parts_s: Vec<String> = Vec::with_capacity((len as usize).min(1_024));
            for i in 0..len {
                if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                    return;
                }
                if let Some(el) = arr.get_index(scope, i) {
                    parts_s.push(el.to_rust_string_lossy(scope));
                }
            }
            format!("\x01{}", parts_s.join("\0"))
        }
        None => String::new(),
    };
    let Some(moid) = read_slot_obj(scope, global, slot)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|st| get_prop(scope, st, "moid"))
    else {
        return;
    };
    if let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let b_cl = v8::Boolean::new(scope, child_list);
        let b_at = v8::Boolean::new(scope, eff_attrs);
        let b_cd = v8::Boolean::new(scope, eff_cd);
        let b_st = v8::Boolean::new(scope, subtree);
        let b_ao = v8::Boolean::new(scope, aov);
        let b_co = v8::Boolean::new(scope, cdov);
        let fs_v = v8_str(scope, &filter_str);
        if let Some(cnt) = call_method(
            scope,
            ops,
            "op_mo_observe",
            &[
                moid,
                nid,
                b_cl.into(),
                b_at.into(),
                b_cd.into(),
                b_st.into(),
                b_ao.into(),
                b_co.into(),
                fs_v.into(),
            ],
        ) {
            if let Some(by_id) =
                get_prop(scope, global, "__moById").and_then(|v| Local::<v8::Map>::try_from(v).ok())
            {
                let _ = by_id.set(scope, moid, args.this().into());
            }
            set_prop(scope, global, "__moCount", cnt);
        }
    }
}

unsafe extern "C" fn cb_mo_disconnect(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(moid) = read_slot_obj(scope, global, slot)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|st| get_prop(scope, st, "moid"))
    else {
        return;
    };
    if let Some(by_id) =
        get_prop(scope, global, "__moById").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let _ = by_id.delete(scope, moid);
    }
    if let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(cnt) = call_method(scope, ops, "op_mo_disconnect", &[moid]) {
            set_prop(scope, global, "__moCount", cnt);
        }
    }
}

unsafe extern "C" fn cb_mo_take_records(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Some(moid) = read_slot_obj(scope, global, slot)
        .and_then(|wm| wm_get(scope, wm, args.this().into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|st| get_prop(scope, st, "moid"))
    else {
        ReturnValue::from_function_callback_info(info).set(v8::Array::new(scope, 0).into());
        return;
    };
    let raw = get_prop(scope, global, "_OPS")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ops| call_method(scope, ops, "op_mo_take_records", &[moid]))
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
        .unwrap_or_else(|| v8_str(scope, "[]"));
    let payloads = v8::json::parse(scope, raw)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .unwrap_or_else(|| v8::Array::new(scope, 0));
    let cache = v8::Map::new(scope);
    let recs = mo_build_records_impl(scope, global, payloads, cache);
    ReturnValue::from_function_callback_info(info).set(recs.into());
}

unsafe extern "C" fn cb_mo_flush(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, global, "__moFlushArmed", fl.into());
    let raw = get_prop(scope, global, "_OPS")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|ops| call_method(scope, ops, "op_mo_flush_drain", &[]))
        .and_then(|v| Local::<v8::String>::try_from(v).ok())
        .unwrap_or_else(|| v8_str(scope, "[]"));
    let Some(batches) =
        v8::json::parse(scope, raw).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(by_id) =
        get_prop(scope, global, "__moById").and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    let Some(wm) = read_slot_obj(scope, global, slot) else {
        return;
    };
    let shared_cache = v8::Map::new(scope);
    for i in 0..batches.length() {
        let Some(batch) = batches
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(m_id) = get_prop(scope, batch, "m") else {
            continue;
        };
        let Some(obs) = by_id
            .get(scope, m_id)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let Some(r_arr) =
            get_prop(scope, batch, "r").and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        if r_arr.length() == 0 {
            continue;
        }
        let records = mo_build_records_impl(scope, global, r_arr, shared_cache);
        let cb_opt = wm_get(scope, wm, obs.into())
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|st| get_prop(scope, st, "callback"))
            .and_then(|v| Local::<v8::Function>::try_from(v).ok());
        let Some(cb) = cb_opt else {
            continue;
        };
        let caught: Option<Local<v8::Value>> = {
            v8::tc_scope!(let tc, scope);
            let _ = cb.call(tc, obs.into(), &[records.into(), obs.into()]);
            if tc.has_caught() {
                let ex = tc.exception();
                tc.reset();
                ex
            } else {
                None
            }
        };
        if let Some(ex) = caught {
            let _ = call_global(scope, global, "__diting_reportUncaughtError", &[ex]);
        }
    }
}

unsafe extern "C" fn cb_mo_arm(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let armed = get_prop(scope, global, "__moFlushArmed")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !armed {
        let tr = v8::Boolean::new(scope, true);
        set_prop(scope, global, "__moFlushArmed", tr.into());
        if let Some(flush_fn) = get_prop(scope, global, "__moFlush")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            scope.enqueue_microtask(flush_fn);
        }
    }
}

unsafe extern "C" fn cb_mo_build_records(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let payloads =
        Local::<v8::Array>::try_from(args.get(0)).unwrap_or_else(|_| v8::Array::new(scope, 0));
    let cache = Local::<v8::Map>::try_from(args.get(1)).unwrap_or_else(|_| v8::Map::new(scope));
    let out = mo_build_records_impl(scope, global, payloads, cache);
    ReturnValue::from_function_callback_info(info).set(out.into());
}

unsafe extern "C" fn cb_notify_mutation(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let count = get_prop(scope, global, "__moCount")
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    if !count {
        return;
    }
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let join_arr = |scope: &mut v8::PinScope<'_, '_>, v: Local<'_, v8::Value>| -> String {
        let Ok(arr) = Local::<v8::Array>::try_from(v) else {
            return String::new();
        };
        let len = arr.length().min(65_536);
        let mut items: Vec<String> = Vec::with_capacity((len as usize).min(1_024));
        for i in 0..len {
            if (i & 0x3ff) == 0 && scope.is_execution_terminating() {
                break;
            }
            if let Some(el) = arr.get_index(scope, i) {
                items.push(el.to_rust_string_lossy(scope));
            }
        }
        items.join(",")
    };
    let added_s = join_arr(scope, args.get(2));
    let removed_s = join_arr(scope, args.get(3));
    let attr_v = args.get(4);
    let attr_s = if attr_v.is_null_or_undefined() || !attr_v.boolean_value(scope) {
        String::new()
    } else {
        attr_v.to_rust_string_lossy(scope)
    };
    let old_v = args.get(5);
    let has_old = !old_v.is_null_or_undefined();
    let old_s = if has_old {
        old_v.to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let prev_nid = args.get(6).int32_value(scope).unwrap_or(0);
    let next_nid = args.get(7).int32_value(scope).unwrap_or(0);

    let av = v8_str(scope, &added_s);
    let rv = v8_str(scope, &removed_s);
    let atv = v8_str(scope, &attr_s);
    let hov = v8::Boolean::new(scope, has_old);
    let osv = v8_str(scope, &old_s);
    let pnv = v8::Integer::new(scope, prev_nid);
    let nnv = v8::Integer::new(scope, next_nid);
    let matched = call_method(
        scope,
        ops,
        "op_mo_notify",
        &[
            args.get(0),
            args.get(1),
            av.into(),
            rv.into(),
            atv.into(),
            hov.into(),
            osv.into(),
            pnv.into(),
            nnv.into(),
        ],
    )
    .map(|v| v.boolean_value(scope))
    .unwrap_or(false);
    if matched {
        let _ = call_global(scope, global, "__moArm", &[]);
    }
}

pub fn install_mutation_observer(scope: &mut v8::PinScope<'_, '_>, global: Local<v8::Object>) {
    let Some(wm) = new_wm(scope, global) else {
        return;
    };
    let slot = alloc_patch_slot(scope, global, wm.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    let by_id = v8::Map::new(scope);
    let zero = v8::Integer::new(scope, 0);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, global, "__moById", by_id.into());
    set_prop(scope, global, "__moCount", zero.into());
    set_prop(scope, global, "__moFlushArmed", fl.into());

    let ctor = mk_ctor(scope, cb_mo_ctor, "MutationObserver", 1, slot_v);
    if let Some(proto) = get_prop(scope, ctor.into(), "prototype")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        define_method_on(scope, proto, "observe", cb_mo_observe, 2, Some(slot_v));
        define_method_on(
            scope,
            proto,
            "disconnect",
            cb_mo_disconnect,
            0,
            Some(slot_v),
        );
        define_method_on(
            scope,
            proto,
            "takeRecords",
            cb_mo_take_records,
            0,
            Some(slot_v),
        );
    }
    set_prop(scope, global, "MutationObserver", ctor.into());
    set_prop(scope, global, "WebKitMutationObserver", ctor.into());
    let _ = call_global(scope, global, "__diting_markNative", &[ctor.into()]);

    let f_flush = mk_fn(scope, cb_mo_flush, "__moFlush", 0, slot_v);
    let f_arm = mk_fn(scope, cb_mo_arm, "__moArm", 0, undef);
    let f_build = mk_fn(scope, cb_mo_build_records, "__moBuildRecords", 2, undef);
    let f_notify = mk_fn(scope, cb_notify_mutation, "__notifyMutation", 8, undef);
    set_prop(scope, global, "__moFlush", f_flush.into());
    set_prop(scope, global, "__moArm", f_arm.into());
    set_prop(scope, global, "__moBuildRecords", f_build.into());
    set_prop(scope, global, "__notifyMutation", f_notify.into());
}
