//! Native W3C Service Worker state store, isolated worker-surface boot,
//! `Clients` API (`claim` / `matchAll` / `get`), and `ServiceWorkerContainer`
//! query methods (`ready`, `getRegistration`, `getRegistrations`).
//! Lifecycle tasks and `FetchEvent` interception live in
//! [`super::service_worker_fetch_d2`].

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyDescriptor, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::domcore_node_d2::ops_obj;
use super::finalize_window::{make_native_fn, RawCb};
use super::navigator_subs_d1m::{dir_scope, make_sw_registration, new_dom_exception};

pub(crate) fn service_worker_d2_external_refs() -> [RawCb; 6] {
    [
        cb_sw_promise_exec,
        cb_sw_wself_fn,
        cb_sw_clients_fn,
        cb_sw_wait_until,
        cb_sw_reg_method,
        cb_sw_post_msg_task,
    ]
}

// Per-realm SW state stored in `v8::Private("diting:swst")` on `global` (Array len 6):
// 0: regs (Map: scope_url String -> reg_entry Array)
// 1: inflight_scopes (Set of scope_url String)
// 2: ready_waiters (Array of resolve Function)
// 3: controller_entry (reg_entry Array or null)
// 4: internal_fetch_depth (Integer Smi)
// 5: hydrated_from_host (Boolean)
pub(super) const ST_REGS: u32 = 0;
pub(super) const ST_INFLIGHT: u32 = 1;
const ST_READY_WAITERS: u32 = 2;
pub(super) const ST_CONTROLLER: u32 = 3;
pub(super) const ST_INTERNAL_DEPTH: u32 = 4;
const ST_HYDRATED: u32 = 5;

// `reg_entry` Array layout (len 9):
const RE_SCOPE: u32 = 0;
const RE_SCRIPT_URL: u32 = 1;
const RE_CODE: u32 = 2;
pub(super) const RE_REG_OBJ: u32 = 3;
pub(super) const RE_SW_OBJ: u32 = 4;
pub(super) const RE_WSELF: u32 = 5;
const RE_SKIP_WAITING: u32 = 6;
const RE_CLAIMED: u32 = 7;
pub(super) const RE_UNREGISTERED: u32 = 8;

#[inline]
fn istr<'s>(scope: &mut v8::PinScope<'s, '_>, bytes: &[u8]) -> Local<'s, v8::String> {
    v8::String::new_from_one_byte(scope, bytes, v8::NewStringType::Internalized).unwrap()
}

fn sw_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:swst");
    v8::Private::for_api(scope, Some(k))
}

unsafe extern "C" fn cb_sw_promise_exec(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    if let Ok(b) = Local::<v8::Array>::try_from(args.data()) {
        b.set_index(scope, 0, args.get(0));
    }
}

fn new_waiter_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
) -> Option<(Local<'s, v8::Value>, Local<'s, v8::Function>)> {
    let pctor =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let b = v8::Array::new(scope, 1);
    let exec = make_native_fn(scope, cb_sw_promise_exec, "", 2, Some(b.into()))?;
    let p = pctor.new_instance(scope, &[exec.into()])?;
    let res_fn = b
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    Some((p.into(), res_fn))
}

pub(super) fn peek_sw_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let pk = sw_priv_key(scope);
    global
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

pub(super) fn ensure_sw_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
) -> Local<'s, v8::Array> {
    if let Some(st) = peek_sw_state(scope, global) {
        maybe_hydrate_from_host(scope, global, st);
        return st;
    }
    let st = v8::Array::new(scope, 6);
    let regs = v8::Map::new(scope);
    let inflight = v8::Set::new(scope);
    let waiters = v8::Array::new(scope, 0);
    let nv = v8::null(scope);
    let zv = v8::Integer::new(scope, 0);
    let fv = v8::Boolean::new(scope, false);
    st.set_index(scope, ST_REGS, regs.into());
    st.set_index(scope, ST_INFLIGHT, inflight.into());
    st.set_index(scope, ST_READY_WAITERS, waiters.into());
    st.set_index(scope, ST_CONTROLLER, nv.into());
    st.set_index(scope, ST_INTERNAL_DEPTH, zv.into());
    st.set_index(scope, ST_HYDRATED, fv.into());
    let pk = sw_priv_key(scope);
    let _ = global.set_private(scope, pk, st.into());
    maybe_hydrate_from_host(scope, global, st);
    st
}

pub(super) fn def_own_val(
    scope: &mut v8::PinScope<'_, '_>,
    obj: Local<'_, v8::Object>,
    name: &str,
    val: Local<'_, v8::Value>,
    enumerable: bool,
) {
    let k = v8_str(scope, name);
    let mut d = PropertyDescriptor::new_from_value_writable(val, true);
    d.set_enumerable(enumerable);
    d.set_configurable(true);
    let _ = obj.define_property(scope, k.into(), &d);
}

fn doc_href_and_origin(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> (String, String) {
    let loc =
        get_prop(scope, global, "location").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let href = loc
        .and_then(|l| get_prop(scope, l, "href"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let origin = loc
        .and_then(|l| get_prop(scope, l, "origin"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    (href, origin)
}

fn url_origin(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    href: &str,
) -> String {
    v8::tc_scope!(let tc, scope);
    let hv = v8_str(tc, href);
    get_prop(tc, global, "URL")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|u| u.new_instance(tc, &[hv.into()]))
        .and_then(|u| get_prop(tc, u, "origin"))
        .map(|v| v.to_rust_string_lossy(tc))
        .unwrap_or_default()
}

fn proto_or_et<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    iface: &str,
) -> Local<'s, v8::Value> {
    get_prop(scope, global, iface)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .filter(|v| v.is_object())
        .or_else(|| {
            get_prop(scope, global, "EventTarget")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|c| get_prop(scope, c, "prototype"))
        })
        .unwrap_or_else(|| v8::null(scope).into())
}

pub(crate) fn enter_internal_sw_fetch<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
) {
    let st = ensure_sw_state(scope, global);
    let d = st
        .get_index(scope, ST_INTERNAL_DEPTH)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let nv = v8::Integer::new(scope, d + 1);
    st.set_index(scope, ST_INTERNAL_DEPTH, nv.into());
}

pub(crate) fn exit_internal_sw_fetch<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some(st) = peek_sw_state(scope, global) {
        let d = st
            .get_index(scope, ST_INTERNAL_DEPTH)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        let nv = v8::Integer::new(scope, (d - 1).max(0));
        st.set_index(scope, ST_INTERNAL_DEPTH, nv.into());
    }
}

fn set_swc_controller(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sw_val: Local<'_, v8::Value>,
    fire_event: bool,
) {
    let Some(nav) =
        get_prop(scope, global, "navigator").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(swc) =
        get_prop(scope, nav, "serviceWorker").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(lift_fn) = get_prop(scope, global, "__diting_liftSlot")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        if let Some(slot_obj) = lift_fn
            .call(scope, global.into(), &[swc.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            set_prop(scope, slot_obj, "controller", sw_val);
        } else {
            def_own_val(scope, swc, "controller", sw_val, true);
        }
    } else {
        def_own_val(scope, swc, "controller", sw_val, true);
    }
    if fire_event {
        if let Some(ev_ctor) =
            get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let ty = v8_str(scope, "controllerchange");
            if let Some(ev) = ev_ctor.new_instance(scope, &[ty.into()]) {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, swc, "dispatchEvent", &[ev.into()]);
            }
        }
    }
}

pub(super) fn set_sw_state_prop(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sw_obj: Local<'_, v8::Object>,
    new_state: &str,
) {
    let sv = v8_str(scope, new_state);
    def_own_val(scope, sw_obj, "state", sv.into(), true);
    if let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ty = v8_str(scope, "statechange");
        if let Some(ev) = ev_ctor.new_instance(scope, &[ty.into()]) {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, sw_obj, "dispatchEvent", &[ev.into()]);
        }
    }
}

fn find_matching_reg_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    target_url: &str,
) -> Option<Local<'s, v8::Array>> {
    let regs = st
        .get_index(scope, ST_REGS)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())?;
    if regs.size() == 0 {
        return None;
    }
    let want_origin = url_origin(scope, global, target_url);
    let flat = regs.as_array(scope);
    let mut best: Option<(usize, Local<'s, v8::Array>)> = None;
    let mut i = 0u32;
    while i + 1 < flat.length() {
        let Some(entry) = flat
            .get_index(scope, i + 1)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            i += 2;
            continue;
        };
        i += 2;
        if entry
            .get_index(scope, RE_UNREGISTERED)
            .is_some_and(|v| v.boolean_value(scope))
        {
            continue;
        }
        let sc = entry
            .get_index(scope, RE_SCOPE)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if !sc.is_empty()
            && target_url.starts_with(&sc)
            && url_origin(scope, global, &sc) == want_origin
            && best.as_ref().is_none_or(|(len, _)| sc.len() >= *len)
        {
            best = Some((sc.len(), entry));
        }
    }
    best.map(|(_, e)| e)
}

fn has_inflight_for_url(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
    target_url: &str,
) -> bool {
    let Some(inf) = st
        .get_index(scope, ST_INFLIGHT)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return false;
    };
    if inf.size() == 0 {
        return false;
    }
    let arr = inf.as_array(scope);
    for i in 0..arr.length() {
        let sc = arr
            .get_index(scope, i)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if !sc.is_empty() && target_url.starts_with(&sc) {
            return true;
        }
    }
    false
}

pub(super) fn settle_ready_waiters_if_possible<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    st: Local<'s, v8::Array>,
) {
    let Some(waiters) = st
        .get_index(scope, ST_READY_WAITERS)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    if waiters.length() == 0 {
        return;
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let (href, _) = doc_href_and_origin(scope, global);
    if let Some(entry) = find_matching_reg_entry(scope, global, st, &href) {
        let active = entry
            .get_index(scope, RE_REG_OBJ)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|ro| get_prop(scope, ro, "active"))
            .is_some_and(|v| v.is_object() && !v.is_null());
        if !active {
            return;
        }
        let Some(reg_obj) = entry.get_index(scope, RE_REG_OBJ) else {
            return;
        };
        let fresh = v8::Array::new(scope, 0);
        st.set_index(scope, ST_READY_WAITERS, fresh.into());
        for i in 0..waiters.length() {
            if let Some(res_fn) = waiters
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let _ = res_fn.call(scope, undef, &[reg_obj]);
            }
        }
        return;
    }
    if has_inflight_for_url(scope, st, &href) {
        return;
    }
    let fallback: Local<v8::Value> = make_sw_registration(scope, &dir_scope(&href)).into();
    let fresh = v8::Array::new(scope, 0);
    st.set_index(scope, ST_READY_WAITERS, fresh.into());
    for i in 0..waiters.length() {
        if let Some(res_fn) = waiters
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let _ = res_fn.call(scope, undef, &[fallback]);
        }
    }
}

pub(crate) fn note_inflight_register<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    scope_str: &str,
) {
    let st = ensure_sw_state(scope, global);
    if let Some(inf) = st
        .get_index(scope, ST_INFLIGHT)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        if inf.size() < 128 {
            let sv = v8_str(scope, scope_str);
            let _ = inf.add(scope, sv.into());
        }
    }
}

pub(crate) fn clear_inflight_register<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    scope_str: &str,
) {
    let Some(st) = peek_sw_state(scope, global) else {
        return;
    };
    if let Some(inf) = st
        .get_index(scope, ST_INFLIGHT)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    {
        let sv = v8_str(scope, scope_str);
        let _ = inf.delete(scope, sv.into());
    }
    settle_ready_waiters_if_possible(scope, global, st);
}

pub(crate) fn sw_ready_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let st = ensure_sw_state(scope, global);
    let (href, _) = doc_href_and_origin(scope, global);
    if let Some(entry) = find_matching_reg_entry(scope, global, st, &href) {
        let reg_obj = entry.get_index(scope, RE_REG_OBJ)?;
        let is_active = Local::<v8::Object>::try_from(reg_obj)
            .ok()
            .and_then(|ro| get_prop(scope, ro, "active"))
            .is_some_and(|v| v.is_object() && !v.is_null());
        if is_active {
            let resolver = v8::PromiseResolver::new(scope)?;
            let _ = resolver.resolve(scope, reg_obj);
            return Some(resolver.get_promise(scope).into());
        }
        let (p, res_fn) = new_waiter_promise(scope, global)?;
        if let Some(waiters) = st
            .get_index(scope, ST_READY_WAITERS)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            if waiters.length() < 1024 {
                waiters.set_index(scope, waiters.length(), res_fn.into());
            }
        }
        return Some(p);
    }
    if has_inflight_for_url(scope, st, &href) {
        let (p, res_fn) = new_waiter_promise(scope, global)?;
        if let Some(waiters) = st
            .get_index(scope, ST_READY_WAITERS)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            if waiters.length() < 1024 {
                waiters.set_index(scope, waiters.length(), res_fn.into());
            }
        }
        return Some(p);
    }
    let reg = make_sw_registration(scope, &dir_scope(&href));
    let resolver = v8::PromiseResolver::new(scope)?;
    let _ = resolver.resolve(scope, reg.into());
    Some(resolver.get_promise(scope).into())
}

pub(crate) fn sw_get_registration<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    client_url_arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let st = ensure_sw_state(scope, global);
    let (doc_href, doc_origin) = doc_href_and_origin(scope, global);
    let target_url = if client_url_arg.is_undefined() {
        doc_href
    } else {
        let resolved = {
            v8::tc_scope!(let tc, scope);
            let dh = v8_str(tc, &doc_href);
            get_prop(tc, global, "URL")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|u| u.new_instance(tc, &[client_url_arg, dh.into()]))
                .and_then(|u| get_prop(tc, u, "href"))
                .map(|v| v.to_rust_string_lossy(tc))
        };
        let Some(u) = resolved else {
            let resolver = v8::PromiseResolver::new(scope)?;
            let m = v8_str(
                scope,
                "Failed to get a ServiceWorkerRegistration: The URL is not valid.",
            );
            let err = v8::Exception::type_error(scope, m);
            let _ = resolver.reject(scope, err);
            return Some(resolver.get_promise(scope).into());
        };
        if url_origin(scope, global, &u) != doc_origin {
            let err = new_dom_exception(
                scope,
                global,
                "Failed to get a ServiceWorkerRegistration: The origin of the provided documentURL does not match the current origin.",
                Some("SecurityError"),
            );
            let resolver = v8::PromiseResolver::new(scope)?;
            let _ = resolver.reject(scope, err);
            return Some(resolver.get_promise(scope).into());
        }
        u
    };
    let resolver = v8::PromiseResolver::new(scope)?;
    if let Some(entry) = find_matching_reg_entry(scope, global, st, &target_url) {
        if let Some(ro) = entry.get_index(scope, RE_REG_OBJ) {
            let _ = resolver.resolve(scope, ro);
            return Some(resolver.get_promise(scope).into());
        }
    }
    let undef = v8::undefined(scope);
    let _ = resolver.resolve(scope, undef.into());
    Some(resolver.get_promise(scope).into())
}

pub(crate) fn sw_get_registrations<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let st = ensure_sw_state(scope, global);
    let (_, doc_origin) = doc_href_and_origin(scope, global);
    let out = v8::Array::new(scope, 0);
    if let Some(regs) = st
        .get_index(scope, ST_REGS)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        let flat = regs.as_array(scope);
        let mut idx = 0u32;
        let mut i = 0u32;
        while i + 1 < flat.length() {
            if let Some(entry) = flat
                .get_index(scope, i + 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let unreg = entry
                    .get_index(scope, RE_UNREGISTERED)
                    .is_some_and(|v| v.boolean_value(scope));
                let sc = entry
                    .get_index(scope, RE_SCOPE)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if !unreg && url_origin(scope, global, &sc) == doc_origin {
                    if let Some(ro) = entry.get_index(scope, RE_REG_OBJ) {
                        out.set_index(scope, idx, ro);
                        idx += 1;
                    }
                }
            }
            i += 2;
        }
    }
    let resolver = v8::PromiseResolver::new(scope)?;
    let _ = resolver.resolve(scope, out.into());
    Some(resolver.get_promise(scope).into())
}

// 0: reg.update(), 1: reg.unregister(), 2: sw.postMessage(msg)
unsafe extern "C" fn cb_sw_reg_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let op = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(entry) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    match op {
        0 => {
            if let (Some(resolver), Some(ro)) = (
                v8::PromiseResolver::new(scope),
                entry.get_index(scope, RE_REG_OBJ),
            ) {
                let _ = resolver.resolve(scope, ro);
                rv.set(resolver.get_promise(scope).into());
            }
        }
        1 => {
            let was_unreg = entry
                .get_index(scope, RE_UNREGISTERED)
                .is_some_and(|v| v.boolean_value(scope));
            let tv = v8::Boolean::new(scope, true);
            entry.set_index(scope, RE_UNREGISTERED, tv.into());
            let scope_str = entry
                .get_index(scope, RE_SCOPE)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if let Some(ops) = ops_obj(scope, global) {
                let sv = v8_str(scope, &scope_str);
                let _ = call_method(scope, ops, "op_sw_remove_reg", &[sv.into()]);
            }
            if let Some(st) = peek_sw_state(scope, global) {
                if let Some(regs) = st
                    .get_index(scope, ST_REGS)
                    .and_then(|v| Local::<v8::Map>::try_from(v).ok())
                {
                    let sv = v8_str(scope, &scope_str);
                    let _ = regs.delete(scope, sv.into());
                }
                settle_ready_waiters_if_possible(scope, global, st);
            }
            if let Some(resolver) = v8::PromiseResolver::new(scope) {
                let res_b = v8::Boolean::new(scope, !was_unreg);
                let _ = resolver.resolve(scope, res_b.into());
                rv.set(resolver.get_promise(scope).into());
            }
        }
        2 | 3 => {
            let msg = args.get(0);
            let tx_opt = (args.length() >= 2 && !args.get(1).is_undefined()).then(|| args.get(1));
            let Some((cloned, ports_arr)) =
                super::clone_worker_d1h::structured_clone_with_transfer_ports(
                    scope, global, msg, tx_opt, true,
                )
            else {
                return;
            };
            let origin_str = if op == 2 {
                doc_href_and_origin(scope, global).1
            } else {
                let su = entry
                    .get_index(scope, RE_SCRIPT_URL)
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                url_origin(scope, global, &su)
            };
            let origin_v = v8_str(scope, &origin_str);
            let dir_v = v8::Integer::new(scope, if op == 2 { 0 } else { 1 });
            let tctx = v8::Array::new(scope, 5);
            tctx.set_index(scope, 0, dir_v.into());
            tctx.set_index(scope, 1, entry.into());
            tctx.set_index(scope, 2, cloned);
            tctx.set_index(scope, 3, ports_arr.into());
            tctx.set_index(scope, 4, origin_v.into());
            if let Some(tfn) = make_native_fn(scope, cb_sw_post_msg_task, "", 0, Some(tctx.into()))
            {
                let z = v8::Integer::new(scope, 0);
                let _ = call_global(
                    scope,
                    global,
                    "_scheduleAfter",
                    &[z.into(), z.into(), tfn.into()],
                );
            }
        }
        _ => {}
    }
}

fn make_sw_client_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    entry: Local<'s, v8::Array>,
    doc_href: &str,
) -> Local<'s, v8::Object> {
    let cl = v8::Object::new(scope);
    let id_v = v8_str(scope, "client-document-1");
    let url_v = v8_str(scope, doc_href);
    let ty_v = v8_str(scope, "window");
    let ft_v = v8_str(scope, "top-level");
    let vs_v = v8_str(scope, "visible");
    let tr_v = v8::Boolean::new(scope, true);
    set_prop(scope, cl, "id", id_v.into());
    set_prop(scope, cl, "url", url_v.into());
    set_prop(scope, cl, "type", ty_v.into());
    set_prop(scope, cl, "frameType", ft_v.into());
    set_prop(scope, cl, "visibilityState", vs_v.into());
    set_prop(scope, cl, "focused", tr_v.into());
    let f_post = mk_ctx_fn(scope, cb_sw_reg_method, "postMessage", 1, 3, entry.into());
    def_own_val(scope, cl, "postMessage", f_post.into(), true);
    let _ = global;
    cl
}

unsafe extern "C" fn cb_sw_post_msg_task(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(tctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let dir = tctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let (Some(entry), Some(data)) = (
        tctx.get_index(scope, 1)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok()),
        tctx.get_index(scope, 2),
    ) else {
        return;
    };
    let ports_v = tctx
        .get_index(scope, 3)
        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
    let origin_v = tctx
        .get_index(scope, 4)
        .unwrap_or_else(|| v8_str(scope, "").into());
    let empty_id = v8_str(scope, "");

    if dir == 0 {
        let Some(wself) = entry
            .get_index(scope, RE_WSELF)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        // W3C Service Workers §4.5: `ExtendableMessageEvent` inherits from
        // `ExtendableEvent` (carrying `waitUntil(p)`) plus `data`, `origin`,
        // `lastEventId`, `source` (Client), and `ports`.
        let (ev, _wait_arr) = make_extendable_event(scope, global, "message");
        let (doc_href, _) = doc_href_and_origin(scope, global);
        let source_obj = make_sw_client_obj(scope, global, entry, &doc_href);
        set_prop(scope, ev, "data", data);
        set_prop(scope, ev, "origin", origin_v);
        set_prop(scope, ev, "lastEventId", empty_id.into());
        set_prop(scope, ev, "source", source_obj.into());
        set_prop(scope, ev, "ports", ports_v);
        dispatch_wself_event(scope, global, wself, "message", ev);
    } else {
        let Some(nav) = get_prop(scope, global, "navigator")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        let Some(swc) = get_prop(scope, nav, "serviceWorker")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        let sw_src = entry
            .get_index(scope, RE_SW_OBJ)
            .unwrap_or_else(|| v8::null(scope).into());
        let ty = v8_str(scope, "message");
        let init = v8::Object::new(scope);
        set_prop(scope, init, "data", data);
        set_prop(scope, init, "origin", origin_v);
        set_prop(scope, init, "lastEventId", empty_id.into());
        set_prop(scope, init, "source", sw_src);
        set_prop(scope, init, "ports", ports_v);
        let ev = get_prop(scope, global, "MessageEvent")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            .and_then(|c| c.new_instance(scope, &[ty.into(), init.into()]))
            .unwrap_or_else(|| {
                let o = v8::Object::new(scope);
                set_prop(scope, o, "type", ty.into());
                set_prop(scope, o, "data", data);
                set_prop(scope, o, "origin", origin_v);
                set_prop(scope, o, "lastEventId", empty_id.into());
                set_prop(scope, o, "source", sw_src);
                set_prop(scope, o, "ports", ports_v);
                o
            });
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, swc, "dispatchEvent", &[ev.into()]);
    }
}

// `wself` methods:
// 0: addEventListener(type, fn)
// 1: removeEventListener(type, fn)
// 2: skipWaiting()
// 3: sw_self_fetch(input, init) -> bypasses SW re-entrancy
// 4: noop importScripts
unsafe extern "C" fn cb_sw_wself_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let op = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    match op {
        0 | 1 => {
            let Some(wself) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let ty = args.get(0).to_rust_string_lossy(scope);
            let cb = args.get(1);
            if !cb.is_function() {
                return;
            }
            let Some(tbl) = get_prop(scope, wself, "_swListeners")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            let list = get_prop(scope, tbl, &ty)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .unwrap_or_else(|| {
                    let a = v8::Array::new(scope, 0);
                    set_prop(scope, tbl, &ty, a.into());
                    a
                });
            if op == 0 {
                for i in 0..list.length() {
                    if list
                        .get_index(scope, i)
                        .is_some_and(|v| v.strict_equals(cb))
                    {
                        return;
                    }
                }
                if list.length() < 1024 {
                    list.set_index(scope, list.length(), cb);
                }
            } else {
                let fresh = v8::Array::new(scope, 0);
                let mut idx = 0u32;
                for i in 0..list.length() {
                    if let Some(v) = list.get_index(scope, i) {
                        if !v.strict_equals(cb) {
                            fresh.set_index(scope, idx, v);
                            idx += 1;
                        }
                    }
                }
                set_prop(scope, tbl, &ty, fresh.into());
            }
        }
        2 => {
            if let Some(entry) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                let tv = v8::Boolean::new(scope, true);
                entry.set_index(scope, RE_SKIP_WAITING, tv.into());
            }
            if let Some(resolver) = v8::PromiseResolver::new(scope) {
                let u = v8::undefined(scope);
                let _ = resolver.resolve(scope, u.into());
                rv.set(resolver.get_promise(scope).into());
            }
        }
        3 => {
            enter_internal_sw_fetch(scope, global);
            let res = {
                v8::tc_scope!(let tc, scope);
                let a0 = args.get(0);
                let a1 = args.get(1);
                let out = if args.length() >= 2 {
                    call_global(tc, global, "__ditingFetchShim", &[a0, a1])
                } else if args.length() == 1 {
                    call_global(tc, global, "__ditingFetchShim", &[a0])
                } else {
                    call_global(tc, global, "__ditingFetchShim", &[])
                };
                if tc.has_caught() {
                    let ex = tc.exception();
                    tc.reset();
                    Err(ex)
                } else {
                    Ok(out)
                }
            };
            exit_internal_sw_fetch(scope, global);
            match res {
                Ok(Some(v)) => rv.set(v),
                Err(Some(ex)) => {
                    scope.throw_exception(ex);
                }
                _ => {}
            }
        }
        _ => {}
    }
}

// `self.clients` methods:
// 0: claim(), 1: matchAll(opts), 2: get(id)
unsafe extern "C" fn cb_sw_clients_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let op = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let Some(entry) = ctx
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    match op {
        0 => {
            let tv = v8::Boolean::new(scope, true);
            entry.set_index(scope, RE_CLAIMED, tv.into());
            let (doc_href, doc_origin) = doc_href_and_origin(scope, global);
            let sc = entry
                .get_index(scope, RE_SCOPE)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let bypass = ops_obj(scope, global)
                .and_then(|ops| call_method(scope, ops, "op_bypass_service_worker", &[]))
                .is_some_and(|v| v.boolean_value(scope));
            if !bypass
                && !entry
                    .get_index(scope, RE_UNREGISTERED)
                    .is_some_and(|v| v.boolean_value(scope))
                && doc_href.starts_with(&sc)
                && url_origin(scope, global, &sc) == doc_origin
            {
                let st = ensure_sw_state(scope, global);
                st.set_index(scope, ST_CONTROLLER, entry.into());
                if let Some(sw_obj) = entry.get_index(scope, RE_SW_OBJ) {
                    set_swc_controller(scope, global, sw_obj, true);
                }
            }
            if let Some(resolver) = v8::PromiseResolver::new(scope) {
                let u = v8::undefined(scope);
                let _ = resolver.resolve(scope, u.into());
                rv.set(resolver.get_promise(scope).into());
            }
        }
        1 => {
            let include_uncontrolled = Local::<v8::Object>::try_from(args.get(0))
                .ok()
                .and_then(|o| get_prop(scope, o, "includeUncontrolled"))
                .is_some_and(|v| v.boolean_value(scope));
            let st = ensure_sw_state(scope, global);
            let is_ctrl = st
                .get_index(scope, ST_CONTROLLER)
                .is_some_and(|c| c.strict_equals(entry.into()));
            let (doc_href, doc_origin) = doc_href_and_origin(scope, global);
            let sc = entry
                .get_index(scope, RE_SCOPE)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let out = v8::Array::new(scope, 0);
            if url_origin(scope, global, &sc) == doc_origin && (is_ctrl || include_uncontrolled) {
                let cl = make_sw_client_obj(scope, global, entry, &doc_href);
                out.set_index(scope, 0, cl.into());
            }
            if let Some(resolver) = v8::PromiseResolver::new(scope) {
                let _ = resolver.resolve(scope, out.into());
                rv.set(resolver.get_promise(scope).into());
            }
        }
        2 => {
            let want = args.get(0).to_rust_string_lossy(scope);
            let (doc_href, doc_origin) = doc_href_and_origin(scope, global);
            let sc = entry
                .get_index(scope, RE_SCOPE)
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let val: Local<v8::Value> =
                if want == "client-document-1" && url_origin(scope, global, &sc) == doc_origin {
                    make_sw_client_obj(scope, global, entry, &doc_href).into()
                } else {
                    v8::undefined(scope).into()
                };
            if let Some(resolver) = v8::PromiseResolver::new(scope) {
                let _ = resolver.resolve(scope, val);
                rv.set(resolver.get_promise(scope).into());
            }
        }
        _ => {}
    }
}

fn mk_ctx_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    name: &str,
    len: i32,
    op: i32,
    target: Local<'s, v8::Value>,
) -> Local<'s, v8::Function> {
    let arr = v8::Array::new(scope, 2);
    let ov = v8::Integer::new(scope, op);
    arr.set_index(scope, 0, ov.into());
    arr.set_index(scope, 1, target);
    make_native_fn(scope, cb, name, len, Some(arr.into())).unwrap()
}

fn boot_service_worker<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    entry: Local<'s, v8::Array>,
    code: &str,
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
    let noop_imp = mk_ctx_fn(scope, cb_sw_wself_fn, "importScripts", 0, 4, entry.into());
    let kind_s = v8_str(scope, "service");
    let su_v = entry
        .get_index(scope, RE_SCRIPT_URL)
        .unwrap_or_else(|| v8_str(scope, "").into());
    let wself = call_global(
        scope,
        global,
        "_workerSurfaceCommon",
        &[noop_imp.into(), kind_s.into(), su_v],
    )
    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    .unwrap_or_else(|| v8::Object::new(scope));

    let null_proto = v8::null(scope);
    let listeners = v8::Object::with_prototype_and_properties(scope, null_proto.into(), &[], &[]);
    def_own_val(scope, wself, "_swListeners", listeners.into(), false);

    let f_add = mk_ctx_fn(
        scope,
        cb_sw_wself_fn,
        "addEventListener",
        2,
        0,
        wself.into(),
    );
    let f_rem = mk_ctx_fn(
        scope,
        cb_sw_wself_fn,
        "removeEventListener",
        2,
        1,
        wself.into(),
    );
    let f_skip = mk_ctx_fn(scope, cb_sw_wself_fn, "skipWaiting", 0, 2, entry.into());
    let f_fetch = mk_ctx_fn(scope, cb_sw_wself_fn, "fetch", 2, 3, entry.into());

    let clients = v8::Object::new(scope);
    let f_claim = mk_ctx_fn(scope, cb_sw_clients_fn, "claim", 0, 0, entry.into());
    let f_match = mk_ctx_fn(scope, cb_sw_clients_fn, "matchAll", 0, 1, entry.into());
    let f_get = mk_ctx_fn(scope, cb_sw_clients_fn, "get", 1, 2, entry.into());
    set_prop(scope, clients, "claim", f_claim.into());
    set_prop(scope, clients, "matchAll", f_match.into());
    set_prop(scope, clients, "get", f_get.into());

    let reg_obj = entry
        .get_index(scope, RE_REG_OBJ)
        .unwrap_or_else(|| v8::null(scope).into());
    let nv = v8::null(scope);
    set_prop(scope, wself, "addEventListener", f_add.into());
    set_prop(scope, wself, "removeEventListener", f_rem.into());
    set_prop(scope, wself, "skipWaiting", f_skip.into());
    set_prop(scope, wself, "fetch", f_fetch.into());
    set_prop(scope, wself, "clients", clients.into());
    set_prop(scope, wself, "registration", reg_obj);
    set_prop(scope, wself, "oninstall", nv.into());
    set_prop(scope, wself, "onactivate", nv.into());
    set_prop(scope, wself, "onfetch", nv.into());
    set_prop(scope, wself, "onmessage", nv.into());
    set_prop(scope, wself, "self", wself.into());

    if !code.trim().is_empty() {
        let body = format!("with (self) {{\n{code}\n}}");
        let Some(fn_ctor) = get_prop(scope, global, "Function")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        else {
            return Ok(wself);
        };
        let params = [
            "self",
            "addEventListener",
            "removeEventListener",
            "skipWaiting",
            "clients",
            "registration",
            "fetch",
            "window",
            "document",
            "importScripts",
        ];
        let mut fn_args: Vec<Local<v8::Value>> =
            params.iter().map(|p| v8_str(scope, p).into()).collect();
        fn_args.push(v8_str(scope, &body).into());

        let restore = call_global(scope, global, "_maskMainThreadGlobals", &[])
            .and_then(|v| Local::<v8::Function>::try_from(v).ok());
        let scope_chain = call_global(scope, global, "_workerScopeChain", &[wself.into()])
            .unwrap_or_else(|| wself.into());
        let undef: Local<v8::Value> = v8::undefined(scope).into();

        let eval_res = {
            v8::tc_scope!(let tc, scope);
            let compiled = crate::vm::with_internal_codegen_allowed(tc, |s| {
                fn_ctor
                    .new_instance(s, &fn_args)
                    .and_then(|o| Local::<v8::Function>::try_from(Local::<v8::Value>::from(o)).ok())
            });
            match compiled {
                Some(func) => {
                    let call_args = [
                        scope_chain,
                        f_add.into(),
                        f_rem.into(),
                        f_skip.into(),
                        clients.into(),
                        reg_obj,
                        f_fetch.into(),
                        undef,
                        undef,
                        noop_imp.into(),
                    ];
                    let r = func.call(tc, wself.into(), &call_args);
                    if tc.has_caught() || r.is_none() {
                        let ex = tc.exception().unwrap_or(undef);
                        tc.reset();
                        Err(ex)
                    } else {
                        Ok(())
                    }
                }
                None => {
                    let ex = tc.exception().unwrap_or(undef);
                    tc.reset();
                    Err(ex)
                }
            }
        };
        if let Some(rf) = restore {
            let _ = rf.call(scope, global.into(), &[]);
        }
        eval_res?;
    }

    entry.set_index(scope, RE_WSELF, wself.into());
    Ok(wself)
}

pub(super) fn dispatch_wself_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    wself: Local<'_, v8::Object>,
    ty: &str,
    ev: Local<'_, v8::Object>,
) {
    let restore = call_global(scope, global, "_maskMainThreadGlobals", &[])
        .and_then(|v| Local::<v8::Function>::try_from(v).ok());
    {
        v8::tc_scope!(let tc, scope);
        if let Some(on_fn) = get_prop(tc, wself, &format!("on{ty}"))
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let _ = on_fn.call(tc, wself.into(), &[ev.into()]);
            if tc.has_caught() {
                tc.reset();
            }
        }
        if let Some(list) = get_prop(tc, wself, "_swListeners")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|t| get_prop(tc, t, ty))
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        {
            let snap_len = list.length();
            let mut fns = Vec::with_capacity(snap_len as usize);
            for i in 0..snap_len {
                if let Some(f) = list
                    .get_index(tc, i)
                    .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                {
                    fns.push(f);
                }
            }
            for f in fns {
                let _ = f.call(tc, wself.into(), &[ev.into()]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
        }
    }
    if let Some(rf) = restore {
        let _ = rf.call(scope, global.into(), &[]);
    }
}

unsafe extern "C" fn cb_sw_wait_until(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(wait_arr) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    if wait_arr.length() >= 256 {
        return;
    }
    if let Some(pctor) =
        get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        if let Some(pr) = call_method(scope, pctor, "resolve", &[args.get(0)]) {
            wait_arr.set_index(scope, wait_arr.length(), pr);
        }
    }
}

pub(super) fn make_extendable_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    ty: &str,
) -> (Local<'s, v8::Object>, Local<'s, v8::Array>) {
    let ty_v = v8_str(scope, ty);
    let ev = get_prop(scope, global, "Event")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .and_then(|c| c.new_instance(scope, &[ty_v.into()]))
        .unwrap_or_else(|| {
            let o = v8::Object::new(scope);
            set_prop(scope, o, "type", ty_v.into());
            o
        });
    let wait_arr = v8::Array::new(scope, 0);
    if let Some(wf) = make_native_fn(
        scope,
        cb_sw_wait_until,
        "waitUntil",
        1,
        Some(wait_arr.into()),
    ) {
        def_own_val(scope, ev, "waitUntil", wf.into(), true);
    }
    (ev, wait_arr)
}

pub(super) fn create_reg_and_sw_objects<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    scope_str: &str,
    script_url: &str,
    code: &str,
    already_active: bool,
    reuse_reg: Option<Local<'s, v8::Object>>,
) -> Result<Local<'s, v8::Array>, Local<'s, v8::Value>> {
    let entry = v8::Array::new(scope, 10);
    let sc_v = v8_str(scope, scope_str);
    let su_v = v8_str(scope, script_url);
    let cd_v = v8_str(scope, code);
    let nv = v8::null(scope);
    let fv = v8::Boolean::new(scope, false);

    let sw_proto = proto_or_et(scope, global, "ServiceWorker");
    let sw_obj = v8::Object::with_prototype_and_properties(scope, sw_proto, &[], &[]);
    let init_st = v8_str(
        scope,
        if already_active {
            "activated"
        } else {
            "installing"
        },
    );
    def_own_val(scope, sw_obj, "scriptURL", su_v.into(), true);
    def_own_val(scope, sw_obj, "state", init_st.into(), true);
    def_own_val(scope, sw_obj, "onstatechange", nv.into(), true);
    def_own_val(scope, sw_obj, "onerror", nv.into(), true);

    let reg_obj = if let Some(existing_reg) = reuse_reg {
        def_own_val(scope, existing_reg, "installing", sw_obj.into(), true);
        existing_reg
    } else {
        let reg_proto = proto_or_et(scope, global, "ServiceWorkerRegistration");
        let ro = v8::Object::with_prototype_and_properties(scope, reg_proto, &[], &[]);
        let imp_v = v8_str(scope, "imports");
        def_own_val(scope, ro, "scope", sc_v.into(), true);
        def_own_val(scope, ro, "updateViaCache", imp_v.into(), true);
        def_own_val(
            scope,
            ro,
            "installing",
            if already_active {
                nv.into()
            } else {
                sw_obj.into()
            },
            true,
        );
        def_own_val(scope, ro, "waiting", nv.into(), true);
        def_own_val(
            scope,
            ro,
            "active",
            if already_active {
                sw_obj.into()
            } else {
                nv.into()
            },
            true,
        );
        def_own_val(scope, ro, "onupdatefound", nv.into(), true);
        super::service_worker_fetch_d2::attach_sw_reg_managers(scope, global, ro);
        ro
    };

    entry.set_index(scope, RE_SCOPE, sc_v.into());
    entry.set_index(scope, RE_SCRIPT_URL, su_v.into());
    entry.set_index(scope, RE_CODE, cd_v.into());
    entry.set_index(scope, RE_REG_OBJ, reg_obj.into());
    entry.set_index(scope, RE_SW_OBJ, sw_obj.into());
    entry.set_index(scope, RE_WSELF, nv.into());
    entry.set_index(scope, RE_SKIP_WAITING, fv.into());
    entry.set_index(scope, RE_CLAIMED, fv.into());
    entry.set_index(scope, RE_UNREGISTERED, fv.into());
    entry.set_index(scope, 9, nv.into());

    let f_upd = mk_ctx_fn(scope, cb_sw_reg_method, "update", 0, 0, entry.into());
    let f_unr = mk_ctx_fn(scope, cb_sw_reg_method, "unregister", 0, 1, entry.into());
    let f_pm = mk_ctx_fn(scope, cb_sw_reg_method, "postMessage", 1, 2, entry.into());
    def_own_val(scope, reg_obj, "update", f_upd.into(), true);
    def_own_val(scope, reg_obj, "unregister", f_unr.into(), true);
    def_own_val(scope, sw_obj, "postMessage", f_pm.into(), true);

    boot_service_worker(scope, global, entry, code)?;
    Ok(entry)
}

fn maybe_hydrate_from_host<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    st: Local<'s, v8::Array>,
) {
    if st
        .get_index(scope, ST_HYDRATED)
        .is_some_and(|v| v.boolean_value(scope))
    {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    st.set_index(scope, ST_HYDRATED, tv.into());
    let Some(ops) = ops_obj(scope, global) else {
        return;
    };
    let flags = call_method(scope, ops, "op_sw_state_flags", &[])
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if (flags & 2) == 0 {
        return;
    }
    let Some(json_s) = call_method(scope, ops, "op_sw_list_regs", &[])
        .filter(|v| v.is_string())
        .and_then(|v| v.to_string(scope))
    else {
        return;
    };
    let Some(arr) =
        v8::json::parse(scope, json_s).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(regs) = st
        .get_index(scope, ST_REGS)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        return;
    };
    for i in 0..arr.length() {
        let Some(tup) = arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        let sc = tup
            .get_index(scope, 0)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let su = tup
            .get_index(scope, 1)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let cd = tup
            .get_index(scope, 2)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if sc.is_empty() {
            continue;
        }
        if let Ok(entry) = create_reg_and_sw_objects(scope, global, &sc, &su, &cd, true, None) {
            entry.set_index(scope, RE_CLAIMED, tv.into());
            let sc_v = v8_str(scope, &sc);
            let _ = regs.set(scope, sc_v.into(), entry.into());
        }
    }
    attach_claimed_controller_if_needed(scope, global, st, flags);
}

fn attach_claimed_controller_if_needed<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    st: Local<'s, v8::Array>,
    flags: i32,
) {
    if (flags & 1) != 0 {
        return;
    }
    if st
        .get_index(scope, ST_CONTROLLER)
        .is_some_and(|v| !v.is_null_or_undefined())
    {
        return;
    }
    let (doc_href, _) = doc_href_and_origin(scope, global);
    if let Some(best) = find_matching_reg_entry(scope, global, st, &doc_href) {
        if best
            .get_index(scope, RE_CLAIMED)
            .is_some_and(|v| v.boolean_value(scope))
        {
            st.set_index(scope, ST_CONTROLLER, best.into());
            if let Some(sw_obj) = best.get_index(scope, RE_SW_OBJ) {
                set_swc_controller(scope, global, sw_obj, false);
            }
        }
    }
}

pub(crate) fn sync_sw_from_host<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
) {
    let flags = ops_obj(scope, global)
        .and_then(|ops| call_method(scope, ops, "op_sw_state_flags", &[]))
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if (flags & 2) == 0 {
        return;
    }
    let st = ensure_sw_state(scope, global);
    attach_claimed_controller_if_needed(scope, global, st, flags);
}
