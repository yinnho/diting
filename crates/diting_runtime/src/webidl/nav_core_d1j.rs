//! Phase D1j: Navigation API core state, NavigationHistoryEntry, and run/intercept engine.
//!
//! Part 1 of `navigation.js` replacement.

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::convert::throw_dom_exception;
use super::dom_wrap_sel_d1h::{def_acc_data, mk_fn};
use super::event_hooks_d1j::read_arr;
use super::finalize_window::{wm_get, wm_set, RawCb};
use super::nav_api_d1j::cb_nav_entries;

pub(crate) fn nav_core_d1j_external_refs() -> [RawCb; 3] {
    [
        cb_nav_entry_prop,
        cb_nav_entry_get_state,
        cb_nav_runtime_helper,
    ]
}

// =========================================================================
// navigation.js: Navigation API
// =========================================================================
// State slot layout (Array len 19):
//  0: meta WeakMap (stackEntry -> {key, id, state})
//  1: wrappers WeakMap (stackEntry -> NavigationHistoryEntry)
//  2: entryToStack WeakMap (NavigationHistoryEntry -> stackEntry)
//  3: nav instance
//  4: navListeners (i32)
//  5: navEntryListeners (i32)
//  6: transition (Value)
//  7: realPush (Function)
//  8: realReplace (Function)
//  9: realGo (Function)
// 10: origAddL (Function)
// 11: onnavigate (Value)
// 12: onnavigatesuccess (Value)
// 13: onnavigateerror (Value)
// 14: oncurrententrychange (Value)
// 15: et_ctor (Function)
// 16: nhe_proto (Object)
// 17: origDispatch (Function)
// 18: activation (Object | null)

pub(super) fn nav_uuid(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> String {
    if let Some(c) =
        get_prop(scope, global, "crypto").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if get_prop(scope, c, "randomUUID").is_some_and(|v| v.is_function()) {
            if let Some(u) = call_method(scope, c, "randomUUID", &[]) {
                return u.to_rust_string_lossy(scope);
            }
        }
    }
    let r = get_prop(scope, global, "Math")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|m| call_method(scope, m, "random", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.123456);
    let s = r.to_string();
    s.get(2..).unwrap_or(&s).to_string()
}

pub(super) fn nav_history<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    call_global(scope, global, "__diting_history", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn nav_meta_in_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'s, v8::Array>,
    wm_idx: u32,
    entry: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    let wm_opt = state
        .get_index(scope, wm_idx)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let Some(wm) = wm_opt {
        if let Some(m) =
            wm_get(scope, wm, entry.into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            return m;
        }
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
    if let Some(wm) = wm_opt {
        wm_set(scope, wm, entry.into(), m.into());
    }
    m
}

pub(super) fn nav_meta_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    state: Local<'s, v8::Array>,
    entry: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    nav_meta_in_slot(scope, global, state, 0, entry)
}

pub(super) fn nav_loc_href(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> String {
    get_prop(scope, global, "location")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|l| get_prop(scope, l, "href"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
}

pub(super) fn nav_cur_url<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let url_ctor =
        get_prop(scope, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let href_s = nav_loc_href(scope, global);
    let href = v8_str(scope, &href_s);
    v8::tc_scope!(let tc, scope);
    url_ctor.new_instance(tc, &[href.into()])
}

pub(super) fn nav_entry_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    entry: Local<'_, v8::Object>,
) -> String {
    if let Some(u) = get_prop(scope, entry, "url") {
        if u.boolean_value(scope) {
            return u.to_rust_string_lossy(scope);
        }
    }
    nav_loc_href(scope, global)
}

pub(super) fn nav_mk_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    state: Local<'s, v8::Array>,
    stack_val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Ok(entry) = Local::<v8::Object>::try_from(stack_val) else {
        return v8::null(scope).into();
    };
    let Some(wrappers) = state
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return v8::null(scope).into();
    };
    if let Some(w) = wm_get(scope, wrappers, entry.into()).filter(|v| !v.is_undefined()) {
        return w;
    }
    let et_ctor = state
        .get_index(scope, 15)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "EventTarget")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        });
    let w = et_ctor
        .and_then(|c| c.new_instance(scope, &[]))
        .unwrap_or_else(|| v8::Object::new(scope));
    let proto = get_prop(scope, global, "NavigationHistoryEntry")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .or_else(|| state.get_index(scope, 16).filter(|v| v.is_object()));
    if let Some(p) = proto {
        w.set_prototype(scope, p);
    }
    let props = [
        ("url", 0),
        ("key", 1),
        ("id", 2),
        ("index", 3),
        ("sameDocument", 4),
    ];
    for (name, kind) in props {
        let packed: Local<v8::Value> = v8::Integer::new(scope, (slot << 3) | kind).into();
        def_acc_data(scope, w, name, cb_nav_entry_prop, None, Some(packed));
    }
    let gs_data: Local<v8::Value> = v8::Integer::new(scope, slot).into();
    let gs_fn = mk_fn(scope, cb_nav_entry_get_state, "getState", 0, gs_data);
    if let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let desc = v8::Object::new(scope);
        set_prop(scope, desc, "value", gs_fn.into());
        let t = v8::Boolean::new(scope, true);
        set_prop(scope, desc, "configurable", t.into());
        set_prop(scope, desc, "writable", t.into());
        let gsk = v8_str(scope, "getState");
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[w.into(), gsk.into(), desc.into()],
        );
    }
    wm_set(scope, wrappers, entry.into(), w.into());
    if let Some(e2s) = state
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        wm_set(scope, e2s, w.into(), entry.into());
    }
    w.into()
}

pub(super) fn nav_current_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    state: Local<'s, v8::Array>,
) -> Local<'s, v8::Value> {
    let Some(h) = nav_history(scope, global) else {
        return v8::null(scope).into();
    };
    let idx = get_prop(scope, h, "index")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let Some(stack) =
        get_prop(scope, h, "stack").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return v8::null(scope).into();
    };
    let Some(cur) = stack.get_index(scope, idx) else {
        return v8::null(scope).into();
    };
    nav_mk_entry(scope, global, slot, state, cur)
}

unsafe extern "C" fn cb_nav_entry_prop(info: *const FunctionCallbackInfo) {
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
    let Some(e2s) = state
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(entry) =
        wm_get(scope, e2s, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    match kind {
        0 => {
            if !super::nav_activation_d1j::nav_entry_visible(scope, global, entry) {
                rv.set(v8::null(scope).into());
            } else {
                let u = nav_entry_url(scope, global, entry);
                rv.set(v8_str(scope, &u).into());
            }
        }
        1 => {
            let m = nav_meta_of(scope, global, state, entry);
            if let Some(k) = get_prop(scope, m, "key") {
                rv.set(k);
            }
        }
        2 => {
            let m = nav_meta_of(scope, global, state, entry);
            if let Some(id) = get_prop(scope, m, "id") {
                rv.set(id);
            }
        }
        3 => {
            let mut idx = -1i32;
            if let Some(stack) = nav_history(scope, global)
                .and_then(|h| get_prop(scope, h, "stack"))
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let mut vis = 0i32;
                let len = stack.length();
                for i in 0..len {
                    if let Some(ev) = stack.get_index(scope, i) {
                        let visible = Local::<v8::Object>::try_from(ev).ok().is_some_and(|o| {
                            super::nav_activation_d1j::nav_entry_visible(scope, global, o)
                        });
                        if !visible {
                            continue;
                        }
                        if ev.strict_equals(entry.into()) {
                            idx = vis;
                            break;
                        }
                        vis += 1;
                    }
                }
            }
            rv.set(v8::Integer::new(scope, idx).into());
        }
        4 => {
            let cross = get_prop(scope, entry, "cross").is_some_and(|v| v.boolean_value(scope));
            rv.set(v8::Boolean::new(scope, !cross).into());
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_nav_entry_get_state(info: *const FunctionCallbackInfo) {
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
    let Some(e2s) = state
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(entry) =
        wm_get(scope, e2s, args.this().into()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let m = nav_meta_of(scope, global, state, entry);
    let s = get_prop(scope, m, "state").unwrap_or_else(|| v8::undefined(scope).into());
    if s.is_undefined() {
        rv.set(v8::undefined(scope).into());
    } else if let Some(cl) = call_global(scope, global, "structuredClone", &[s]) {
        rv.set(cl);
    }
}

pub(crate) fn read_nav_entry_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    entry_obj: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    let k = v8_str(scope, "__diting_nav_state_slot");
    let sym = v8::Private::for_api(scope, Some(k));
    let Some(slot) = global
        .get_private(scope, sym)
        .and_then(|v| v.int32_value(scope))
    else {
        return v8::undefined(scope).into();
    };
    let Some(state) = read_arr(scope, global, slot) else {
        return v8::undefined(scope).into();
    };
    let Some(e2s) = state
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return v8::undefined(scope).into();
    };
    let Some(entry) =
        wm_get(scope, e2s, entry_obj).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return v8::undefined(scope).into();
    };
    let m = nav_meta_of(scope, global, state, entry);
    let s = get_prop(scope, m, "state").unwrap_or_else(|| v8::undefined(scope).into());
    if s.is_undefined() {
        v8::undefined(scope).into()
    } else {
        call_global(scope, global, "structuredClone", &[s])
            .unwrap_or_else(|| v8::undefined(scope).into())
    }
}

/// Fires a cancelable `NavigateEvent` for `history.pushState`/`replaceState`.
/// Returns `true` if allowed to commit, `false` if canceled via `preventDefault()`.
pub(crate) fn dispatch_history_navigate_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nav: Local<'_, v8::Object>,
    is_replace: bool,
    state_arg: Local<'_, v8::Value>,
    url_arg: Local<'_, v8::Value>,
) -> bool {
    let loc_href = nav_loc_href(scope, global);
    let target_url_obj = {
        let Some(url_ctor) =
            get_prop(scope, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            return true;
        };
        let bs = v8_str(scope, &loc_href);
        if url_arg.is_null_or_undefined() {
            v8::tc_scope!(let tc, scope);
            url_ctor.new_instance(tc, &[bs.into()])
        } else {
            let Some(us) = url_arg.to_string(scope) else {
                return true;
            };
            let u_raw = us.to_rust_string_lossy(scope);
            let rs = v8_str(scope, &u_raw);
            v8::tc_scope!(let tc, scope);
            url_ctor.new_instance(tc, &[rs.into(), bs.into()])
        }
    };
    let Some(u_obj) = target_url_obj else {
        return true;
    };
    let loc_origin = get_prop(scope, global, "location")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|l| get_prop(scope, l, "origin"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let target_origin = get_prop(scope, u_obj, "origin")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if !loc_origin.is_empty() && !target_origin.is_empty() && loc_origin != target_origin {
        // Cross-origin: let History.pushState/replaceState throw SecurityError directly.
        return true;
    }
    let url_href = get_prop(scope, u_obj, "href")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| loc_href.clone());
    let Some(ac_ctor) = get_prop(scope, global, "AbortController")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return true;
    };
    let Some(ac) = ac_ctor.new_instance(scope, &[]) else {
        return true;
    };
    let ac_signal = get_prop(scope, ac, "signal").unwrap_or_else(|| v8::null(scope).into());
    let dest = v8::Object::new(scope);
    if let Some(p) = get_prop(scope, global, "NavigationDestination")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        dest.set_prototype(scope, p);
    }
    let hv = v8_str(scope, &url_href);
    let nv = v8::null(scope);
    let tv = v8::Boolean::new(scope, true);
    let fv = v8::Boolean::new(scope, false);
    let neg1 = v8::Integer::new(scope, -1);
    set_prop(scope, dest, "url", hv.into());
    set_prop(scope, dest, "key", nv.into());
    set_prop(scope, dest, "id", nv.into());
    set_prop(scope, dest, "index", neg1.into());
    set_prop(scope, dest, "sameDocument", tv.into());
    let cloned_st = if state_arg.is_undefined() {
        v8::undefined(scope).into()
    } else {
        call_global(scope, global, "structuredClone", &[state_arg]).unwrap_or(state_arg)
    };
    let gs_ctx = v8::Array::new(scope, 2);
    gs_ctx.set_index(scope, 0, v8::Integer::new(scope, 0).into());
    gs_ctx.set_index(scope, 1, cloned_st);
    let dest_gs = mk_fn(scope, cb_nav_runtime_helper, "getState", 0, gs_ctx.into());
    set_prop(scope, dest, "getState", dest_gs.into());

    let Some(ne_ctor) = get_prop(scope, global, "NavigateEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return true;
    };
    let init = v8::Object::new(scope);
    let nt = v8_str(scope, if is_replace { "replace" } else { "push" });
    let is_hc = nav_is_hash_change(scope, global, u_obj);
    let hcv = v8::Boolean::new(scope, is_hc);
    set_prop(scope, init, "cancelable", tv.into());
    set_prop(scope, init, "navigationType", nt.into());
    set_prop(scope, init, "destination", dest.into());
    set_prop(scope, init, "canIntercept", fv.into());
    set_prop(scope, init, "userInitiated", fv.into());
    set_prop(scope, init, "hashChange", hcv.into());
    set_prop(scope, init, "signal", ac_signal);
    set_prop(scope, init, "formData", nv.into());
    set_prop(scope, init, "downloadRequest", nv.into());
    set_prop(scope, init, "sourceElement", nv.into());
    let ev_name = v8_str(scope, "navigate");
    let Some(ev) = ne_ctor.new_instance(scope, &[ev_name.into(), init.into()]) else {
        return true;
    };
    let _ = call_global(scope, global, "__diting_markTrusted", &[ev.into()]);
    nav_dispatch_trusted(scope, global, nav, ev.into())
}

pub(super) fn nav_state_for_global<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(i32, Local<'s, v8::Array>)> {
    let k = v8_str(scope, "__diting_nav_state_slot");
    let sym = v8::Private::for_api(scope, Some(k));
    let slot = global
        .get_private(scope, sym)
        .and_then(|v| v.int32_value(scope))?;
    let state = read_arr(scope, global, slot)?;
    Some((slot, state))
}

fn nav_dispatch_trusted(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nav: Local<'_, v8::Object>,
    ev: Local<'_, v8::Value>,
) -> bool {
    if let Some((_, state)) = nav_state_for_global(scope, global) {
        if let Some(orig_disp) = state
            .get_index(scope, 17)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            return orig_disp
                .call(scope, nav.into(), &[ev])
                .is_none_or(|v| v.boolean_value(scope));
        }
    }
    call_method(scope, nav, "dispatchEvent", &[ev]).is_none_or(|v| v.boolean_value(scope))
}

fn nav_fire(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nav: Local<'_, v8::Object>,
    ev_type: &str,
    init: &[(&str, Local<'_, v8::Value>)],
    proto_ctor_name: Option<&str>,
) {
    let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let ts = v8_str(scope, ev_type);
    let Some(ev) = ev_ctor.new_instance(scope, &[ts.into()]) else {
        return;
    };
    if let Some(pname) = proto_ctor_name {
        if let Some(p) = get_prop(scope, global, pname)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype"))
        {
            ev.set_prototype(scope, p);
        }
    }
    if !init.is_empty() {
        if let Some(oc) =
            get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let t = v8::Boolean::new(scope, true);
            for (k, val) in init {
                let desc = v8::Object::new(scope);
                set_prop(scope, desc, "value", *val);
                set_prop(scope, desc, "enumerable", t.into());
                set_prop(scope, desc, "configurable", t.into());
                let ks = v8_str(scope, k);
                let _ = call_method(
                    scope,
                    oc,
                    "defineProperty",
                    &[ev.into(), ks.into(), desc.into()],
                );
            }
        }
    }
    let _ = call_global(scope, global, "__diting_markTrusted", &[ev.into()]);
    let _ = nav_dispatch_trusted(scope, global, nav, ev.into());
}

pub(super) fn nav_entry_change(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    nav: Local<'_, v8::Object>,
    nav_type: Option<&str>,
    from: Local<'_, v8::Value>,
) {
    let nt: Local<v8::Value> = match nav_type {
        Some(s) => v8_str(scope, s).into(),
        None => v8::null(scope).into(),
    };
    nav_fire(
        scope,
        global,
        nav,
        "currententrychange",
        &[("navigationType", nt), ("from", from)],
        Some("NavigationCurrentEntryChangeEvent"),
    );
}

pub(super) fn nav_push_or_replace<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    state: Local<'s, v8::Array>,
    nav_type: &str,
    entry_state: Local<'s, v8::Value>,
    url: &str,
) -> bool {
    let cloned_state = if entry_state.is_undefined() {
        entry_state
    } else {
        let Some(cl) = super::clone_worker_d1h::structured_clone_value(scope, global, entry_state)
        else {
            return false;
        };
        cl
    };
    let _ = super::nav_activation_d1j::nav_ensure_activation(scope, global, slot, state);
    let hist = get_prop(scope, global, "history");
    let fn_idx = if nav_type == "replace" { 8 } else { 7 };
    if let (Some(h), Some(f)) = (
        hist,
        state
            .get_index(scope, fn_idx)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
    ) {
        let nv = v8::null(scope);
        let emp = v8_str(scope, "");
        let uv = v8_str(scope, url);
        let _ = f.call(scope, h, &[nv.into(), emp.into(), uv.into()]);
    }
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
            set_prop(scope, m, "state", cloned_state);
        }
    }
    true
}

fn nav_same_origin(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url_obj: Local<'_, v8::Object>,
) -> bool {
    let Some(c) = nav_cur_url(scope, global) else {
        return false;
    };
    let co = get_prop(scope, c, "origin")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let uo = get_prop(scope, url_obj, "origin")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let cp = get_prop(scope, c, "protocol")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let up = get_prop(scope, url_obj, "protocol")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    co != "null" && uo == co && up == cp
}

fn nav_is_hash_change(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    url_obj: Local<'_, v8::Object>,
) -> bool {
    let Some(c) = nav_cur_url(scope, global) else {
        return false;
    };
    let ch = get_prop(scope, c, "hash")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let uh = get_prop(scope, url_obj, "hash")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let chref = get_prop(scope, c, "href")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let uhref = get_prop(scope, url_obj, "href")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    uh != ch && uhref.split('#').next() == chref.split('#').next()
}

fn mk_dom_exc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    msg: &str,
) -> Local<'s, v8::Value> {
    if let Some(ctor) = get_prop(scope, global, "DOMException")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let mv = v8_str(scope, msg);
        let nv = v8_str(scope, name);
        if let Some(ex) = ctor.new_instance(scope, &[mv.into(), nv.into()]) {
            return ex.into();
        }
    }
    let mv = v8_str(scope, msg);
    v8::Exception::error(scope, mv)
}

// Runtime helper callback kinds (never created at snapshot build time, so array data is safe):
// kind 0: dest.getState() -> data = [stateVal]
// kind 1: ev.intercept(o) -> data = [canInterceptBool, urlHref, ev, handlersArr, interceptedFlagArr]
// kind 2: noop (ev.scroll / promise.catch)
// kind 3: prevented microtask -> data = [slot, err, rejectC, rejectF]
// kind 4: sameDoc non-intercepted microtask -> data = [slot, resolveF]
// kind 5: intercepted Promise.all ok -> data = [slot, resolveF]
// kind 6: intercepted Promise.all err -> data = [slot, rejectF]
pub(super) unsafe extern "C" fn cb_nav_runtime_helper(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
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
            let s = ctx
                .get_index(scope, 1)
                .unwrap_or_else(|| v8::undefined(scope).into());
            if s.is_undefined() {
                rv.set(v8::undefined(scope).into());
            } else if let Some(cl) = call_global(scope, global, "structuredClone", &[s]) {
                rv.set(cl);
            }
        }
        1 => {
            let can = ctx
                .get_index(scope, 1)
                .is_some_and(|v| v.boolean_value(scope));
            let href = ctx
                .get_index(scope, 2)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if !can {
                let loc = nav_loc_href(scope, global);
                let msg = format!(
                    "Failed to execute 'intercept' on 'NavigateEvent': A navigation with URL '{href}' cannot be intercepted by a document with URL '{loc}'."
                );
                throw_dom_exception(scope, &msg, "SecurityError");
                return;
            }
            let dp = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|ev| get_prop(scope, ev, "defaultPrevented"))
                .is_some_and(|v| v.boolean_value(scope));
            if dp {
                throw_dom_exception(scope, "Failed to execute 'intercept' on 'NavigateEvent': The event has already been canceled.", "InvalidStateError");
                return;
            }
            if let Some(flag) = ctx
                .get_index(scope, 5)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let tv = v8::Boolean::new(scope, true);
                flag.set_index(scope, 0, tv.into());
            }
            if let Ok(o) = Local::<v8::Object>::try_from(args.get(0)) {
                if let Some(h) = get_prop(scope, o, "handler").filter(|v| v.is_function()) {
                    if let Some(arr) = ctx
                        .get_index(scope, 4)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                    {
                        let len = arr.length();
                        arr.set_index(scope, len, h);
                    }
                }
            }
        }
        2 => {}
        3 => {
            let slot = ctx
                .get_index(scope, 1)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            let err = ctx
                .get_index(scope, 2)
                .unwrap_or_else(|| v8::undefined(scope).into());
            if let Some(nav) = read_arr(scope, global, slot)
                .and_then(|s| s.get_index(scope, 3))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                nav_fire(scope, global, nav, "navigateerror", &[("error", err)], None);
            }
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if let Some(rc) = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = rc.call(scope, undef, &[err]);
            }
            if let Some(rf) = ctx
                .get_index(scope, 4)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = rf.call(scope, undef, &[err]);
            }
        }
        4 | 5 => {
            let slot = ctx
                .get_index(scope, 1)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            if let Some(state) = read_arr(scope, global, slot) {
                if kind == 5 {
                    let nv = v8::null(scope);
                    state.set_index(scope, 6, nv.into());
                }
                if let Some(nav) = state
                    .get_index(scope, 3)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    nav_fire(scope, global, nav, "navigatesuccess", &[], None);
                }
                let entry = nav_current_entry(scope, global, slot, state);
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                if let Some(rf) = ctx
                    .get_index(scope, 2)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let _ = rf.call(scope, undef, &[entry]);
                }
            }
        }
        6 => {
            let slot = ctx
                .get_index(scope, 1)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            let err = args.get(0);
            if let Some(state) = read_arr(scope, global, slot) {
                let nv = v8::null(scope);
                state.set_index(scope, 6, nv.into());
                if let Some(nav) = state
                    .get_index(scope, 3)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    nav_fire(scope, global, nav, "navigateerror", &[("error", err)], None);
                }
            }
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if let Some(rf) = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = rf.call(scope, undef, &[err]);
            }
        }
        // kind 7: async traverse commit -> data = [7, slot, destIdx, resC, resF]
        7 => {
            let slot = ctx
                .get_index(scope, 1)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            let target_idx = ctx
                .get_index(scope, 2)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let Some(state) = read_arr(scope, global, slot) else {
                return;
            };
            let from = nav_current_entry(scope, global, slot, state);
            let old_href = nav_loc_href(scope, global);
            let cur_idx = nav_history(scope, global)
                .and_then(|h| get_prop(scope, h, "index"))
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            if let (Some(hist), Some(go)) = (
                get_prop(scope, global, "history"),
                state
                    .get_index(scope, 9)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            ) {
                let delta = v8::Integer::new(scope, target_idx - cur_idx);
                let no_ev = v8_str(scope, "__no_events");
                let _ = go.call(scope, hist, &[delta.into(), no_ev.into()]);
            }
            let entry = nav_current_entry(scope, global, slot, state);
            let new_href = nav_loc_href(scope, global);
            let new_state = get_prop(scope, global, "history")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|h| get_prop(scope, h, "state"))
                .unwrap_or_else(|| v8::null(scope).into());
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if let Some(rc) = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = rc.call(scope, undef, &[entry]);
            }
            if let Some(nav) = state
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                nav_entry_change(scope, global, nav, Some("traverse"), from);
                if let Some(rf) = ctx
                    .get_index(scope, 4)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    let _ = rf.call(scope, undef, &[entry]);
                }
                nav_fire(scope, global, nav, "navigatesuccess", &[], None);
            }
            super::history_mo_d1i::hist_queue_popstate_and_hashchange(
                scope, global, new_state, &old_href, &new_href,
            );
        }
        _ => {}
    }
}

pub(super) fn nav_schedule_async_traverse<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    target_idx: i32,
) -> Option<Local<'s, v8::Object>> {
    let (committed, res_c, _rej_c) = new_deferred(scope, global)?;
    let (finished, res_f, _rej_f) = new_deferred(scope, global)?;
    let ctx = v8::Array::new(scope, 5);
    let k7 = v8::Integer::new(scope, 7);
    let sv = v8::Integer::new(scope, slot);
    let tv = v8::Integer::new(scope, target_idx);
    ctx.set_index(scope, 0, k7.into());
    ctx.set_index(scope, 1, sv.into());
    ctx.set_index(scope, 2, tv.into());
    ctx.set_index(scope, 3, res_c.into());
    ctx.set_index(scope, 4, res_f.into());
    let cb = mk_fn(scope, cb_nav_runtime_helper, "", 0, ctx.into());
    if get_prop(scope, global, "_runAsMacrotask").is_some_and(|v| v.is_function()) {
        let _ = call_global(scope, global, "_runAsMacrotask", &[cb.into()]);
    } else {
        let z = v8::Integer::new(scope, 0);
        let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
    }
    Some(nav_res_obj(
        scope,
        NavRunResult {
            handled: false,
            committed,
            finished,
        },
    ))
}

pub(super) struct NavDestInfo<'s> {
    pub(super) key: Option<Local<'s, v8::Value>>,
    pub(super) id: Option<Local<'s, v8::Value>>,
    pub(super) index: i32,
    pub(super) same_document: bool,
    pub(super) state: Local<'s, v8::Value>,
}

pub(super) struct NavRunResult<'s> {
    pub(super) handled: bool,
    committed: Local<'s, v8::Promise>,
    finished: Local<'s, v8::Promise>,
}

// Deferred Promise using `cb_nav_entries` with `[7, res, rej]` to capture `(resolve, reject)`
fn new_deferred<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<(
    Local<'s, v8::Promise>,
    Local<'s, v8::Function>,
    Local<'s, v8::Function>,
)> {
    let pctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let cap = v8::Array::new(scope, 3);
    let k7 = v8::Integer::new(scope, 7);
    cap.set_index(scope, 0, k7.into());
    let exec = mk_fn(scope, cb_nav_entries, "", 2, cap.into());
    let prom = pctor
        .new_instance(scope, &[exec.into()])
        .and_then(|o| Local::<v8::Promise>::try_from(o).ok())?;
    let res = cap
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let rej = cap
        .get_index(scope, 2)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    Some((prom, res, rej))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn nav_run_clean<'s, F>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    slot: i32,
    state: Local<'s, v8::Array>,
    nav_type: &str,
    url_obj: Local<'s, v8::Object>,
    opts: Option<Local<'s, v8::Object>>,
    dest_info: NavDestInfo<'s>,
    commit: F,
) -> Option<NavRunResult<'s>>
where
    F: FnOnce(&mut v8::PinScope<'s, '_>, bool),
{
    let nav = state
        .get_index(scope, 3)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let (committed, res_c, rej_c) = new_deferred(scope, global)?;
    let (finished, res_f, rej_f) = new_deferred(scope, global)?;

    let noop_ctx = v8::Array::new(scope, 1);
    let k2 = v8::Integer::new(scope, 2);
    noop_ctx.set_index(scope, 0, k2.into());
    let noop = mk_fn(scope, cb_nav_runtime_helper, "", 0, noop_ctx.into());
    let _ = committed.catch(scope, noop);
    let _ = finished.catch(scope, noop);

    let handlers = v8::Array::new(scope, 0);
    let intercepted_flag = v8::Array::new(scope, 1);
    let fv = v8::Boolean::new(scope, false);
    intercepted_flag.set_index(scope, 0, fv.into());

    let url_href = get_prop(scope, url_obj, "href")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let loc_href = nav_loc_href(scope, global);
    let same_doc = dest_info.same_document
        && nav_type != "reload"
        && url_href.split('#').next() == loc_href.split('#').next();
    let url_proto = get_prop(scope, url_obj, "protocol")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let loc_proto = get_prop(scope, global, "location")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|l| get_prop(scope, l, "protocol"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let can_intercept =
        nav_same_origin(scope, global, url_obj) || (url_proto == loc_proto && same_doc);

    let ac_ctor = get_prop(scope, global, "AbortController")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let ac = ac_ctor.new_instance(scope, &[])?;
    let ac_signal = get_prop(scope, ac, "signal").unwrap_or_else(|| v8::undefined(scope).into());

    let dest = v8::Object::new(scope);
    if let Some(p) = get_prop(scope, global, "NavigationDestination")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        dest.set_prototype(scope, p);
    }
    let gs_ctx = v8::Array::new(scope, 2);
    let k0 = v8::Integer::new(scope, 0);
    gs_ctx.set_index(scope, 0, k0.into());
    gs_ctx.set_index(scope, 1, dest_info.state);
    let dest_gs = mk_fn(scope, cb_nav_runtime_helper, "getState", 0, gs_ctx.into());

    let oc =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let tv = v8::Boolean::new(scope, true);
    let def_ro = |scope: &mut v8::PinScope<'s, '_>,
                  obj: Local<'s, v8::Object>,
                  k: &str,
                  v: Local<'s, v8::Value>,
                  enum_: bool,
                  cfg: bool| {
        let desc = v8::Object::new(scope);
        set_prop(scope, desc, "value", v);
        let eb = v8::Boolean::new(scope, enum_);
        let cb = v8::Boolean::new(scope, cfg);
        set_prop(scope, desc, "enumerable", eb.into());
        set_prop(scope, desc, "configurable", cb.into());
        let ks = v8_str(scope, k);
        let _ = call_method(
            scope,
            oc,
            "defineProperty",
            &[obj.into(), ks.into(), desc.into()],
        );
    };
    let hv = v8_str(scope, &url_href);
    let dk = dest_info.key.unwrap_or_else(|| v8::null(scope).into());
    let did = dest_info.id.unwrap_or_else(|| v8::null(scope).into());
    let didx = v8::Integer::new(scope, dest_info.index);
    let dsd = v8::Boolean::new(scope, dest_info.same_document);
    def_ro(scope, dest, "url", hv.into(), true, false);
    def_ro(scope, dest, "key", dk, true, false);
    def_ro(scope, dest, "id", did, true, false);
    def_ro(scope, dest, "index", didx.into(), true, false);
    def_ro(scope, dest, "sameDocument", dsd.into(), true, false);
    def_ro(scope, dest, "getState", dest_gs.into(), false, false);

    let ev_ctor =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let ev_init = v8::Object::new(scope);
    set_prop(scope, ev_init, "cancelable", tv.into());
    let nav_ev_name = v8_str(scope, "navigate");
    let ev = ev_ctor.new_instance(scope, &[nav_ev_name.into(), ev_init.into()])?;
    if let Some(p) = get_prop(scope, global, "NavigateEvent")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
    {
        ev.set_prototype(scope, p);
    }

    let user_init = opts
        .and_then(|o| get_prop(scope, o, "userInitiated"))
        .is_some_and(|v| v.boolean_value(scope));
    let info_v = opts
        .and_then(|o| get_prop(scope, o, "info"))
        .unwrap_or_else(|| v8::undefined(scope).into());
    let src_el = opts
        .and_then(|o| get_prop(scope, o, "sourceElement"))
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| v8::null(scope).into());

    let ntv = v8_str(scope, nav_type);
    let civ = v8::Boolean::new(scope, can_intercept);
    let uiv = v8::Boolean::new(scope, user_init);
    let is_hc = nav_is_hash_change(scope, global, url_obj);
    let hcv = v8::Boolean::new(scope, is_hc);
    let nv = v8::null(scope);
    def_ro(scope, ev, "navigationType", ntv.into(), true, true);
    def_ro(scope, ev, "destination", dest.into(), true, true);
    def_ro(scope, ev, "canIntercept", civ.into(), true, true);
    def_ro(scope, ev, "userInitiated", uiv.into(), true, true);
    def_ro(scope, ev, "hashChange", hcv.into(), true, true);
    def_ro(scope, ev, "signal", ac_signal, true, true);
    def_ro(scope, ev, "formData", nv.into(), true, true);
    def_ro(scope, ev, "downloadRequest", nv.into(), true, true);
    def_ro(scope, ev, "info", info_v, true, true);
    def_ro(scope, ev, "hasUAVisualTransition", fv.into(), true, true);
    def_ro(scope, ev, "sourceElement", src_el, true, true);
    let ev_fields = v8::Object::new(scope);
    set_prop(scope, ev_fields, "navigationType", ntv.into());
    set_prop(scope, ev_fields, "destination", dest.into());
    set_prop(scope, ev_fields, "canIntercept", civ.into());
    set_prop(scope, ev_fields, "userInitiated", uiv.into());
    set_prop(scope, ev_fields, "hashChange", hcv.into());
    set_prop(scope, ev_fields, "signal", ac_signal);
    set_prop(scope, ev_fields, "formData", nv.into());
    set_prop(scope, ev_fields, "downloadRequest", nv.into());
    set_prop(scope, ev_fields, "info", info_v);
    set_prop(scope, ev_fields, "hasUAVisualTransition", fv.into());
    set_prop(scope, ev_fields, "sourceElement", src_el);
    super::world_membrane::store_nav_ev_slot(scope, global, ev, ev_fields);

    let ic_ctx = v8::Array::new(scope, 6);
    let k1 = v8::Integer::new(scope, 1);
    ic_ctx.set_index(scope, 0, k1.into());
    ic_ctx.set_index(scope, 1, civ.into());
    ic_ctx.set_index(scope, 2, hv.into());
    ic_ctx.set_index(scope, 3, ev.into());
    ic_ctx.set_index(scope, 4, handlers.into());
    ic_ctx.set_index(scope, 5, intercepted_flag.into());
    let ic_fn = mk_fn(scope, cb_nav_runtime_helper, "intercept", 1, ic_ctx.into());
    def_ro(scope, ev, "intercept", ic_fn.into(), false, false);
    def_ro(scope, ev, "scroll", noop.into(), false, false);

    let _ = call_global(scope, global, "__diting_markTrusted", &[ev.into()]);
    let not_prev = nav_dispatch_trusted(scope, global, nav, ev.into());
    let prevented = !not_prev;
    let intercepted = intercepted_flag
        .get_index(scope, 0)
        .is_some_and(|v| v.boolean_value(scope));

    let pctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    let undef: Local<v8::Value> = v8::undefined(scope).into();

    if prevented {
        let _ = call_method(scope, ac, "abort", &[]);
        let err = mk_dom_exc(scope, global, "AbortError", "Navigation was aborted");
        if let Some(pr_ok) = call_method(scope, pctor, "resolve", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let ctx = v8::Array::new(scope, 5);
            let k3 = v8::Integer::new(scope, 3);
            let sv = v8::Integer::new(scope, slot);
            ctx.set_index(scope, 0, k3.into());
            ctx.set_index(scope, 1, sv.into());
            ctx.set_index(scope, 2, err);
            ctx.set_index(scope, 3, rej_c.into());
            ctx.set_index(scope, 4, rej_f.into());
            let cb = mk_fn(scope, cb_nav_runtime_helper, "", 0, ctx.into());
            let _ = call_method(scope, pr_ok, "then", &[cb.into()]);
        }
        return Some(NavRunResult {
            handled: true,
            committed,
            finished,
        });
    }

    let old_href = nav_loc_href(scope, global);
    commit(scope, intercepted);

    if !intercepted {
        if same_doc {
            let entry = nav_current_entry(scope, global, slot, state);
            let _ = res_c.call(scope, undef, &[entry]);
            if let Some(pr_ok) = call_method(scope, pctor, "resolve", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let ctx = v8::Array::new(scope, 3);
                let k4 = v8::Integer::new(scope, 4);
                let sv = v8::Integer::new(scope, slot);
                ctx.set_index(scope, 0, k4.into());
                ctx.set_index(scope, 1, sv.into());
                ctx.set_index(scope, 2, res_f.into());
                let cb = mk_fn(scope, cb_nav_runtime_helper, "", 0, ctx.into());
                let _ = call_method(scope, pr_ok, "then", &[cb.into()]);
            }
            if is_hc {
                let new_href = nav_loc_href(scope, global);
                if old_href != new_href {
                    super::history_mo_d1i::hist_queue_hashchange(
                        scope, global, &old_href, &new_href,
                    );
                }
            }
        }
        return Some(NavRunResult {
            handled: false,
            committed,
            finished,
        });
    }
    let entry = nav_current_entry(scope, global, slot, state);
    let _ = res_c.call(scope, undef, &[entry]);

    let trans = v8::Object::new(scope);
    set_prop(scope, trans, "navigationType", ntv.into());
    set_prop(scope, trans, "from", nv.into());
    if let Some(pr_c) = call_method(scope, pctor, "resolve", &[]) {
        set_prop(scope, trans, "committed", pr_c);
    }
    set_prop(scope, trans, "finished", finished.into());
    state.set_index(scope, 6, trans.into());

    let hlen = handlers.length();
    let proms = v8::Array::new(scope, hlen as i32);
    for i in 0..hlen {
        if let Some(h) = handlers
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let p = {
                v8::tc_scope!(let tc, scope);
                match h.call(tc, undef, &[]) {
                    Some(v) => call_method(tc, pctor, "resolve", &[v]),
                    None => {
                        let ex = tc.exception().unwrap_or_else(|| v8::undefined(tc).into());
                        tc.reset();
                        call_method(tc, pctor, "reject", &[ex])
                    }
                }
            };
            if let Some(pv) = p {
                proms.set_index(scope, i, pv);
            }
        }
    }
    if let Some(all_p) = call_method(scope, pctor, "all", &[proms.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let sv = v8::Integer::new(scope, slot);
        let ok_ctx = v8::Array::new(scope, 3);
        let k5 = v8::Integer::new(scope, 5);
        ok_ctx.set_index(scope, 0, k5.into());
        ok_ctx.set_index(scope, 1, sv.into());
        ok_ctx.set_index(scope, 2, res_f.into());
        let ok_cb = mk_fn(scope, cb_nav_runtime_helper, "", 0, ok_ctx.into());

        let err_ctx = v8::Array::new(scope, 3);
        let k6 = v8::Integer::new(scope, 6);
        err_ctx.set_index(scope, 0, k6.into());
        err_ctx.set_index(scope, 1, sv.into());
        err_ctx.set_index(scope, 2, rej_f.into());
        let err_cb = mk_fn(scope, cb_nav_runtime_helper, "", 1, err_ctx.into());

        let _ = call_method(scope, all_p, "then", &[ok_cb.into(), err_cb.into()]);
    }
    Some(NavRunResult {
        handled: true,
        committed,
        finished,
    })
}

pub(super) fn nav_res_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    res: NavRunResult<'s>,
) -> Local<'s, v8::Object> {
    let out = v8::Object::new(scope);
    set_prop(scope, out, "committed", res.committed.into());
    set_prop(scope, out, "finished", res.finished.into());
    out
}
