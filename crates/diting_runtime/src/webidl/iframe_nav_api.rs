//! Child browsing context (`iframe.contentWindow.navigation`) implementation.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::{throw_dom_exception, throw_type_error};
use super::dom_wrap_sel_d1h::{def_acc_data, mk_fn};
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::nav_core_d1j::nav_uuid;
use super::tail_dom_canvas::new_wm;

pub(crate) fn iframe_nav_api_external_refs() -> [RawCb; 7] {
    [
        cb_fnav_prop,
        cb_fnav_on_get,
        cb_fnav_on_set,
        cb_fnav_method,
        cb_fnav_entry_prop,
        cb_fnav_entry_get_state,
        cb_fnav_async,
    ]
}

// fnav state Array layout (len 8):
// 0: win (Object)
// 1: hst (Object: { win, stack, idx, sr })
// 2: nav (Object)
// 3: meta WeakMap (stackEntry -> { key, id, state })
// 4: wrappers WeakMap (stackEntry -> NavigationHistoryEntry)
// 5: oncurrententrychange (Value)
// 6: activation (Object | null)
// 7: iframe_el (Object | null)

fn bump_joint_history(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let cur = get_prop(scope, global, "__diting_jointHistDelta")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let nv = v8::Integer::new(scope, cur + 1);
    set_prop(scope, global, "__diting_jointHistDelta", nv.into());
}

fn fnav_schedule_macrotask(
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

fn fnav_meta_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'s, v8::Array>,
    entry: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    let wm = st
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .unwrap();
    if let Some(m) =
        wm_get(scope, wm, entry.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return m;
    }
    let m = v8::Object::new(scope);
    let k_s = nav_uuid(scope, global);
    let k = v8_str(scope, &k_s);
    let id_s = nav_uuid(scope, global);
    let id = v8_str(scope, &id_s);
    let undef = v8::undefined(scope);
    set_prop(scope, m, "key", k.into());
    set_prop(scope, m, "id", id.into());
    set_prop(scope, m, "state", undef.into());
    wm_set(scope, wm, entry.into(), m.into());
    m
}

fn fnav_mk_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'s, v8::Array>,
    stack_val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Ok(entry) = Local::<v8::Object>::try_from(stack_val) else {
        return v8::null(scope).into();
    };
    let Some(wrappers) = st
        .get_index(scope, 4)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return v8::null(scope).into();
    };
    if let Some(w) = wm_get(scope, wrappers, entry.into()).filter(|v| !v.is_undefined()) {
        return w;
    }
    let w = get_prop(scope, global, "EventTarget")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|c| c.new_instance(scope, &[]))
        .unwrap_or_else(|| v8::Object::new(scope));
    if let Some(p) = get_prop(scope, global, "NavigationHistoryEntry")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        w.set_prototype(scope, p);
    }
    for (name, kind) in [
        ("url", 0),
        ("key", 1),
        ("id", 2),
        ("index", 3),
        ("sameDocument", 4),
    ] {
        let d = v8::Array::new(scope, 3);
        d.set_index(scope, 0, st.into());
        d.set_index(scope, 1, entry.into());
        d.set_index(scope, 2, v8::Integer::new(scope, kind).into());
        def_acc_data(scope, w, name, cb_fnav_entry_prop, None, Some(d.into()));
    }
    let gsd = v8::Array::new(scope, 2);
    gsd.set_index(scope, 0, st.into());
    gsd.set_index(scope, 1, entry.into());
    let gs_fn = mk_fn(scope, cb_fnav_entry_get_state, "getState", 0, gsd.into());
    set_prop(scope, w, "getState", gs_fn.into());
    wm_set(scope, wrappers, entry.into(), w.into());
    w.into()
}

fn fnav_current_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'s, v8::Array>,
) -> Local<'s, v8::Value> {
    let Some(hst) = st
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return v8::null(scope).into();
    };
    let idx = get_prop(scope, hst, "idx")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let Some(cur) = get_prop(scope, hst, "stack")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .and_then(|a| a.get_index(scope, idx))
    else {
        return v8::null(scope).into();
    };
    fnav_mk_entry(scope, global, st, cur)
}

fn fnav_ensure_activation<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'s, v8::Array>,
) -> Local<'s, v8::Value> {
    if let Some(existing) = st.get_index(scope, 6) {
        if existing.is_object() {
            return existing;
        }
    }
    let entry_v = fnav_current_entry(scope, global, st);
    let act = v8::Object::new(scope);
    if let Some(p) = get_prop(scope, global, "NavigationActivation")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        act.set_prototype(scope, p);
    }
    let from_v: Local<v8::Value> = v8::null(scope).into();
    let ntv = v8_str(scope, "replace");
    for (k, v) in [
        ("entry", entry_v),
        ("from", from_v),
        ("navigationType", ntv.into()),
    ] {
        let ks = v8_str(scope, k);
        let _ = act.define_own_property(scope, ks.into(), v, v8::PropertyAttribute::READ_ONLY);
    }
    st.set_index(scope, 6, act.into());
    act.into()
}

fn fnav_fire_currententrychange(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    nav_type: Option<&str>,
    from: Local<'_, v8::Value>,
) {
    let Some(nav) = st
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let ts = v8_str(scope, "currententrychange");
    let Some(ev) = ev_ctor.new_instance(scope, &[ts.into()]) else {
        return;
    };
    if let Some(p) = get_prop(scope, global, "NavigationCurrentEntryChangeEvent")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        ev.set_prototype(scope, p);
    }
    let nt: Local<v8::Value> = match nav_type {
        Some(s) => v8_str(scope, s).into(),
        None => v8::null(scope).into(),
    };
    for (k, v) in [("navigationType", nt), ("from", from)] {
        let ks = v8_str(scope, k);
        let _ = ev.define_own_property(scope, ks.into(), v, v8::PropertyAttribute::READ_ONLY);
    }
    let _ = call_global(scope, global, "__diting_markTrusted", &[ev.into()]);
    let orig_disp = get_prop(scope, global, "EventTarget")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| get_prop(scope, p, "dispatchEvent"))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    if let Some(df) = orig_disp {
        let _ = df.call(scope, nav.into(), &[ev.into()]);
    } else {
        let _ = call_method(scope, nav, "dispatchEvent", &[ev.into()]);
    }
}

fn fnav_fire_win_popstate(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    state_v: Local<'_, v8::Value>,
) {
    let win_et = super::iframe_proxy_d1n::event_target_for_iframe_win(scope, global, win);
    if let Some(ps_ctor) = get_prop(scope, global, "PopStateEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ty = v8_str(scope, "popstate");
        let init = v8::Object::new(scope);
        set_prop(scope, init, "state", state_v);
        if let Some(ev) = ps_ctor.new_instance(scope, &[ty.into(), init.into()]) {
            let _ = call_method(scope, win_et, "dispatchEvent", &[ev.into()]);
        }
    }
}

fn fnav_fire_win_hashchange(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    old_url: &str,
    new_url: &str,
) {
    if !super::nav_activation_d1j::hist_urls_hash_changed(old_url, new_url) {
        return;
    }
    let win_et = super::iframe_proxy_d1n::event_target_for_iframe_win(scope, global, win);
    if let Some(hc_ctor) = get_prop(scope, global, "HashChangeEvent")
        .or_else(|| get_prop(scope, global, "Event"))
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ty = v8_str(scope, "hashchange");
        let init = v8::Object::new(scope);
        let ou = v8_str(scope, old_url);
        let nu = v8_str(scope, new_url);
        set_prop(scope, init, "oldURL", ou.into());
        set_prop(scope, init, "newURL", nu.into());
        if let Some(ev) = hc_ctor.new_instance(scope, &[ty.into(), init.into()]) {
            set_prop(scope, ev, "oldURL", ou.into());
            set_prop(scope, ev, "newURL", nu.into());
            let _ = call_method(scope, win_et, "dispatchEvent", &[ev.into()]);
        }
    }
}

fn fnav_new_result<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(
    Local<'s, v8::Object>,
    Local<'s, v8::Function>,
    Local<'s, v8::Function>,
)> {
    let pctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let mk_p = |sc: &mut v8::PinScope<'s, '_>| -> Option<(Local<'s, v8::Promise>, Local<'s, v8::Function>)> {
        let cap = v8::Array::new(sc, 3);
        cap.set_index(sc, 0, v8::Integer::new(sc, 7).into());
        let exec = mk_fn(sc, super::nav_api_d1j::cb_nav_entries, "", 2, cap.into());
        let prom = pctor
            .new_instance(sc, &[exec.into()])
            .and_then(|o| Local::<v8::Promise>::try_from(o).ok())?;
        let res = cap
            .get_index(sc, 1)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
        Some((prom, res))
    };
    let (committed, res_c) = mk_p(scope)?;
    let (finished, res_f) = mk_p(scope)?;
    let out = v8::Object::new(scope);
    set_prop(scope, out, "committed", committed.into());
    set_prop(scope, out, "finished", finished.into());
    Some((out, res_c, res_f))
}

unsafe extern "C" fn cb_fnav_entry_prop(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(d) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(st), Some(entry)) = (
        d.get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        d.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let kind = d
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    match kind {
        0 => {
            let u = get_prop(scope, entry, "url")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            rv.set(v8_str(scope, &u).into());
        }
        1 => {
            let m = fnav_meta_of(scope, global, st, entry);
            if let Some(k) = get_prop(scope, m, "key") {
                rv.set(k);
            }
        }
        2 => {
            let m = fnav_meta_of(scope, global, st, entry);
            if let Some(id) = get_prop(scope, m, "id") {
                rv.set(id);
            }
        }
        3 => {
            let mut idx = -1i32;
            if let Some(stack) = st
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|h| get_prop(scope, h, "stack"))
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                for i in 0..stack.length() {
                    if stack
                        .get_index(scope, i)
                        .is_some_and(|v| v.strict_equals(entry.into()))
                    {
                        idx = i as i32;
                        break;
                    }
                }
            }
            rv.set(v8::Integer::new(scope, idx).into());
        }
        4 => rv.set(v8::Boolean::new(scope, true).into()),
        _ => {}
    }
}

unsafe extern "C" fn cb_fnav_entry_get_state(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(d) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let (Some(st), Some(entry)) = (
        d.get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        d.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let m = fnav_meta_of(scope, global, st, entry);
    let s = get_prop(scope, m, "state").unwrap_or_else(|| v8::undefined(scope).into());
    if s.is_undefined() {
        rv.set(v8::undefined(scope).into());
    } else if let Some(cl) = super::clone_worker_d1h::structured_clone_value(scope, global, s) {
        rv.set(cl);
    }
}

unsafe extern "C" fn cb_fnav_prop(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(d) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(st) = d
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let kind = d
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    match kind {
        0 => rv.set(fnav_current_entry(scope, global, st)),
        1 => {
            let can = st
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|h| get_prop(scope, h, "idx"))
                .and_then(|v| v.int32_value(scope))
                .is_some_and(|i| i > 0);
            rv.set(v8::Boolean::new(scope, can).into());
        }
        2 => {
            let can = st
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_some_and(|h| {
                    let idx = get_prop(scope, h, "idx")
                        .and_then(|v| v.int32_value(scope))
                        .unwrap_or(0);
                    let len = get_prop(scope, h, "stack")
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        .map(|a| a.length() as i32)
                        .unwrap_or(0);
                    idx + 1 < len
                });
            rv.set(v8::Boolean::new(scope, can).into());
        }
        3 => rv.set(v8::null(scope).into()),
        4 => rv.set(fnav_ensure_activation(scope, global, st)),
        _ => {}
    }
}

unsafe extern "C" fn cb_fnav_on_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(st) = Local::<v8::Array>::try_from(args.data()) {
        if let Some(v) = st.get_index(scope, 5) {
            rv.set(v);
            return;
        }
    }
    rv.set(v8::null(scope).into());
}

unsafe extern "C" fn cb_fnav_on_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(st) = Local::<v8::Array>::try_from(args.data()) {
        let val = args.get(0);
        if val.is_function() {
            st.set_index(scope, 5, val);
        } else {
            let nv = v8::null(scope);
            st.set_index(scope, 5, nv.into());
        }
    }
}

// cb_fnav_async kinds:
// 0: hashchange macrotask -> [0, win, old_url, new_url]
// 1: traverse macrotask -> [1, st, target_idx, res_c, res_f]
// 2: popstate + hashchange macrotask -> [2, win, state_v, old_url, new_url]
// 3: resolve finished microtask -> [3, st, res_f]
unsafe extern "C" fn cb_fnav_async(info: *const FunctionCallbackInfo) {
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
            let Some(win) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let ou = ctx
                .get_index(scope, 2)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let nu = ctx
                .get_index(scope, 3)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            fnav_fire_win_hashchange(scope, global, win, &ou, &nu);
        }
        1 => {
            let Some(st) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let target_idx = ctx
                .get_index(scope, 2)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let (Some(win), Some(hst)) = (
                st.get_index(scope, 0)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                st.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) else {
                return;
            };
            let Some(stack) =
                get_prop(scope, hst, "stack").and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            if target_idx < 0 || target_idx >= stack.length() as i32 {
                return;
            }
            let _ = fnav_ensure_activation(scope, global, st);
            let from = fnav_current_entry(scope, global, st);
            let old_url = get_prop(scope, win, "_url")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let tv = v8::Integer::new(scope, target_idx);
            set_prop(scope, hst, "idx", tv.into());
            let (new_url, hist_state) = stack
                .get_index(scope, target_idx as u32)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .map(|e| {
                    let u = get_prop(scope, e, "url")
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default();
                    let hs = get_prop(scope, e, "state").unwrap_or_else(|| v8::null(scope).into());
                    (u, hs)
                })
                .unwrap_or_else(|| (String::new(), v8::null(scope).into()));
            let uv = v8_str(scope, &new_url);
            set_prop(scope, win, "_url", uv.into());
            if let Some(doc) =
                get_prop(scope, win, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                set_prop(scope, doc, "_url", uv.into());
            }
            let entry = fnav_current_entry(scope, global, st);
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if let Some(rc) = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = rc.call(scope, undef, &[entry]);
            }
            fnav_fire_currententrychange(scope, global, st, Some("traverse"), from);
            if let Some(rf) = ctx
                .get_index(scope, 4)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = rf.call(scope, undef, &[entry]);
            }
            let pop_ctx = v8::Array::new(scope, 5);
            pop_ctx.set_index(scope, 0, v8::Integer::new(scope, 2).into());
            pop_ctx.set_index(scope, 1, win.into());
            pop_ctx.set_index(scope, 2, hist_state);
            let ou_v = v8_str(scope, &old_url);
            let nu_v = v8_str(scope, &new_url);
            pop_ctx.set_index(scope, 3, ou_v.into());
            pop_ctx.set_index(scope, 4, nu_v.into());
            let pop_cb = mk_fn(scope, cb_fnav_async, "", 0, pop_ctx.into());
            fnav_schedule_macrotask(scope, global, pop_cb);
        }
        2 => {
            let Some(win) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let st_v = ctx
                .get_index(scope, 2)
                .unwrap_or_else(|| v8::null(scope).into());
            let ou = ctx
                .get_index(scope, 3)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let nu = ctx
                .get_index(scope, 4)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            fnav_fire_win_popstate(scope, global, win, st_v);
            let hc_ctx = v8::Array::new(scope, 4);
            hc_ctx.set_index(scope, 0, v8::Integer::new(scope, 0).into());
            hc_ctx.set_index(scope, 1, win.into());
            let ou_v = v8_str(scope, &ou);
            let nu_v = v8_str(scope, &nu);
            hc_ctx.set_index(scope, 2, ou_v.into());
            hc_ctx.set_index(scope, 3, nu_v.into());
            let hc_cb = mk_fn(scope, cb_fnav_async, "", 0, hc_ctx.into());
            fnav_schedule_macrotask(scope, global, hc_cb);
        }
        3 => {
            let Some(st) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let entry = fnav_current_entry(scope, global, st);
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if let Some(rf) = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = rf.call(scope, undef, &[entry]);
            }
        }
        _ => {}
    }
}

// cb_fnav_method data: [st, op]
// op: 0=entries, 1=navigate, 2=back, 3=forward, 4=traverseTo, 5=updateCurrentEntry, 6=reload
unsafe extern "C" fn cb_fnav_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(d) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(st) = d
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let op = d
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let (Some(win), Some(hst)) = (
        st.get_index(scope, 0)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        st.get_index(scope, 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        return;
    };
    let Some(stack) =
        get_prop(scope, hst, "stack").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    match op {
        0 => {
            let out = v8::Array::new(scope, 0);
            for i in 0..stack.length() {
                if let Some(e) = stack.get_index(scope, i) {
                    let w = fnav_mk_entry(scope, global, st, e);
                    out.set_index(scope, i, w);
                }
            }
            rv.set(out.into());
        }
        1 => {
            if args.length() < 1 {
                throw_type_error(
                    scope,
                    "Failed to execute 'navigate' on 'Navigation': 1 argument required, but only 0 present.",
                );
                return;
            }
            let raw_url = args.get(0).to_rust_string_lossy(scope);
            let opts = Local::<v8::Object>::try_from(args.get(1)).ok();
            let cur_url = get_prop(scope, win, "_url")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "about:blank".to_string());
            let resolved = url::Url::parse(&cur_url)
                .ok()
                .and_then(|b| b.join(&raw_url).ok())
                .or_else(|| url::Url::parse(&raw_url).ok());
            let Some(u) = resolved else {
                throw_dom_exception(
                    scope,
                    &format!(
                        "Failed to execute 'navigate' on 'Navigation': Invalid URL '{raw_url}'."
                    ),
                    "SyntaxError",
                );
                return;
            };
            let u_href = u.to_string();
            let same_doc = u_href.split('#').next() == cur_url.split('#').next();
            let hist_opt = opts
                .and_then(|o| get_prop(scope, o, "history"))
                .filter(|v| !v.is_undefined())
                .map(|v| v.to_rust_string_lossy(scope));
            let nav_type = if hist_opt.as_deref() == Some("replace")
                || ((hist_opt.is_none() || hist_opt.as_deref() == Some("auto"))
                    && u_href == cur_url)
            {
                "replace"
            } else {
                "push"
            };
            let opt_state = opts
                .and_then(|o| get_prop(scope, o, "state"))
                .unwrap_or_else(|| v8::undefined(scope).into());
            let cloned_state = if opt_state.is_undefined() {
                opt_state
            } else {
                let Some(cl) =
                    super::clone_worker_d1h::structured_clone_value(scope, global, opt_state)
                else {
                    return;
                };
                cl
            };
            let Some((res_obj, res_c, res_f)) = fnav_new_result(scope, global) else {
                return;
            };
            if same_doc {
                let _ = fnav_ensure_activation(scope, global, st);
                let from = fnav_current_entry(scope, global, st);
                let idx = get_prop(scope, hst, "idx")
                    .and_then(|v| v.uint32_value(scope))
                    .unwrap_or(0);
                let new_entry = v8::Object::new(scope);
                let nl = v8::null(scope);
                let uv = v8_str(scope, &u_href);
                set_prop(scope, new_entry, "state", nl.into());
                set_prop(scope, new_entry, "url", uv.into());
                if nav_type == "push" {
                    let trunc = v8::Integer::new_from_unsigned(scope, idx + 1);
                    set_prop(scope, stack.into(), "length", trunc.into());
                    stack.set_index(scope, idx + 1, new_entry.into());
                    let nidx = v8::Integer::new_from_unsigned(scope, idx + 1);
                    set_prop(scope, hst, "idx", nidx.into());
                    bump_joint_history(scope, global);
                } else {
                    stack.set_index(scope, idx, new_entry.into());
                }
                let m = fnav_meta_of(scope, global, st, new_entry);
                set_prop(scope, m, "state", cloned_state);
                set_prop(scope, win, "_url", uv.into());
                if let Some(doc) = get_prop(scope, win, "document")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    set_prop(scope, doc, "_url", uv.into());
                }
                fnav_fire_currententrychange(scope, global, st, Some(nav_type), from);
                fnav_fire_win_popstate(scope, global, win, nl.into());
                let cur_e = fnav_current_entry(scope, global, st);
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let _ = res_c.call(scope, undef, &[cur_e]);
                if let Some(pctor) = get_prop(scope, global, "Promise")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(pr_ok) = call_method(scope, pctor, "resolve", &[])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let fin_ctx = v8::Array::new(scope, 3);
                        fin_ctx.set_index(scope, 0, v8::Integer::new(scope, 3).into());
                        fin_ctx.set_index(scope, 1, st.into());
                        fin_ctx.set_index(scope, 2, res_f.into());
                        let fin_cb = mk_fn(scope, cb_fnav_async, "", 0, fin_ctx.into());
                        let _ = call_method(scope, pr_ok, "then", &[fin_cb.into()]);
                    }
                }
                let hc_ctx = v8::Array::new(scope, 4);
                hc_ctx.set_index(scope, 0, v8::Integer::new(scope, 0).into());
                hc_ctx.set_index(scope, 1, win.into());
                let cu_v = v8_str(scope, &cur_url);
                let uh_v = v8_str(scope, &u_href);
                hc_ctx.set_index(scope, 2, cu_v.into());
                hc_ctx.set_index(scope, 3, uh_v.into());
                let hc_cb = mk_fn(scope, cb_fnav_async, "", 0, hc_ctx.into());
                fnav_schedule_macrotask(scope, global, hc_cb);
            } else if let Some(iframe_el) = st
                .get_index(scope, 7)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let uv = v8_str(scope, &u_href);
                let tr = v8::Boolean::new(scope, true);
                let _ = call_global(
                    scope,
                    global,
                    "__diting_loadIframeSrc",
                    &[iframe_el.into(), uv.into(), tr.into()],
                );
            }
            rv.set(res_obj.into());
        }
        2..=4 => {
            let idx = get_prop(scope, hst, "idx")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let target_idx = match op {
                2 => {
                    if idx <= 0 {
                        throw_dom_exception(
                            scope,
                            "Failed to execute 'back' on 'Navigation': Cannot go back",
                            "InvalidStateError",
                        );
                        return;
                    }
                    idx - 1
                }
                3 => {
                    if idx + 1 >= stack.length() as i32 {
                        throw_dom_exception(
                            scope,
                            "Failed to execute 'forward' on 'Navigation': Cannot go forward",
                            "InvalidStateError",
                        );
                        return;
                    }
                    idx + 1
                }
                4 => {
                    let want_key = args.get(0).to_rust_string_lossy(scope);
                    let mut found = -1i32;
                    for i in 0..stack.length() {
                        if let Some(e) = stack
                            .get_index(scope, i)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            let m = fnav_meta_of(scope, global, st, e);
                            if get_prop(scope, m, "key")
                                .is_some_and(|v| v.to_rust_string_lossy(scope) == want_key)
                            {
                                found = i as i32;
                                break;
                            }
                        }
                    }
                    if found < 0 {
                        throw_dom_exception(
                            scope,
                            "Failed to execute 'traverseTo' on 'Navigation': Invalid key",
                            "InvalidStateError",
                        );
                        return;
                    }
                    found
                }
                _ => return,
            };
            let Some((res_obj, res_c, res_f)) = fnav_new_result(scope, global) else {
                return;
            };
            let tr_ctx = v8::Array::new(scope, 5);
            tr_ctx.set_index(scope, 0, v8::Integer::new(scope, 1).into());
            tr_ctx.set_index(scope, 1, st.into());
            tr_ctx.set_index(scope, 2, v8::Integer::new(scope, target_idx).into());
            tr_ctx.set_index(scope, 3, res_c.into());
            tr_ctx.set_index(scope, 4, res_f.into());
            let tr_cb = mk_fn(scope, cb_fnav_async, "", 0, tr_ctx.into());
            fnav_schedule_macrotask(scope, global, tr_cb);
            rv.set(res_obj.into());
        }
        5 => {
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
            let st_raw = opts
                .get(scope, sk.into())
                .unwrap_or_else(|| v8::undefined(scope).into());
            if !opts.has(scope, sk.into()).unwrap_or(false) || st_raw.is_undefined() {
                throw_type_error(
                    scope,
                    "Failed to execute 'updateCurrentEntry' on 'Navigation': Failed to read the 'state' property from 'NavigationUpdateCurrentEntryOptions': Required member is undefined.",
                );
                return;
            }
            let Some(cl) = super::clone_worker_d1h::structured_clone_value(scope, global, st_raw)
            else {
                return;
            };
            let _ = fnav_ensure_activation(scope, global, st);
            let idx = get_prop(scope, hst, "idx")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            if let Some(cur) = stack
                .get_index(scope, idx)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let m = fnav_meta_of(scope, global, st, cur);
                set_prop(scope, m, "state", cl);
            }
            let cur_e = fnav_current_entry(scope, global, st);
            fnav_fire_currententrychange(scope, global, st, None, cur_e);
        }
        6 => {
            let Some((res_obj, _, _)) = fnav_new_result(scope, global) else {
                return;
            };
            if let Some(iframe_el) = st
                .get_index(scope, 7)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let cur_url = get_prop(scope, win, "_url")
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let uv = v8_str(scope, &cur_url);
                let tr = v8::Boolean::new(scope, true);
                let _ = call_global(
                    scope,
                    global,
                    "__diting_loadIframeSrc",
                    &[iframe_el.into(), uv.into(), tr.into()],
                );
            }
            rv.set(res_obj.into());
        }
        _ => {}
    }
}

pub(super) fn frame_nav_notify_history_change(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    nav_type: &str,
    from: Local<'_, v8::Value>,
) {
    let pk_s = v8_str(scope, "diting.frameNavState");
    let pk = v8::Private::for_api(scope, Some(pk_s));
    let Some(st) = win
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    fnav_fire_currententrychange(scope, global, st, Some(nav_type), from);
}

pub(super) fn frame_nav_prepare_history_change<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    let pk_s = v8_str(scope, "diting.frameNavState");
    let pk = v8::Private::for_api(scope, Some(pk_s));
    let Some(st) = win
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return v8::null(scope).into();
    };
    let _ = fnav_ensure_activation(scope, global, st);
    fnav_current_entry(scope, global, st)
}

pub(super) fn make_frame_navigation<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    hist: Local<'_, v8::Object>,
    owner_el: Local<'_, v8::Value>,
) -> Local<'s, v8::Object> {
    let nav = get_prop(scope, global, "EventTarget")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|c| c.new_instance(scope, &[]))
        .unwrap_or_else(|| v8::Object::new(scope));
    if let Some(p) = get_prop(scope, global, "Navigation")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        nav.set_prototype(scope, p);
    }
    let Some(hst) = super::iframe_nav_d1n::frame_hist_state(scope, hist) else {
        return nav;
    };
    let st = v8::Array::new(scope, 8);
    let wm0 = new_wm(scope, global).unwrap();
    let wm1 = new_wm(scope, global).unwrap();
    let nv = v8::null(scope);
    st.set_index(scope, 0, win.into());
    st.set_index(scope, 1, hst.into());
    st.set_index(scope, 2, nav.into());
    st.set_index(scope, 3, wm0.into());
    st.set_index(scope, 4, wm1.into());
    st.set_index(scope, 5, nv.into());
    st.set_index(scope, 6, nv.into());
    st.set_index(scope, 7, owner_el);

    let pk_s = v8_str(scope, "diting.frameNavState");
    let pk = v8::Private::for_api(scope, Some(pk_s));
    let _ = win.set_private(scope, pk, st.into());

    for (name, kind) in [
        ("currentEntry", 0),
        ("canGoBack", 1),
        ("canGoForward", 2),
        ("transition", 3),
        ("activation", 4),
    ] {
        let d = v8::Array::new(scope, 2);
        d.set_index(scope, 0, st.into());
        d.set_index(scope, 1, v8::Integer::new(scope, kind).into());
        def_acc_data(scope, nav, name, cb_fnav_prop, None, Some(d.into()));
    }
    def_acc_data(
        scope,
        nav,
        "oncurrententrychange",
        cb_fnav_on_get,
        Some(cb_fnav_on_set),
        Some(st.into()),
    );
    for (name, len, op) in [
        ("entries", 0, 0),
        ("navigate", 1, 1),
        ("back", 0, 2),
        ("forward", 0, 3),
        ("traverseTo", 1, 4),
        ("updateCurrentEntry", 1, 5),
        ("reload", 0, 6),
    ] {
        let d = v8::Array::new(scope, 2);
        d.set_index(scope, 0, st.into());
        d.set_index(scope, 1, v8::Integer::new(scope, op).into());
        let f = mk_fn(scope, cb_fnav_method, name, len, d.into());
        set_prop(scope, nav, name, f.into());
    }
    nav
}
