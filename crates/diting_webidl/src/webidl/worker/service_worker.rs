//! Native W3C Service Worker state store, isolated worker-surface boot,
//! `Clients` API (`claim` / `matchAll` / `get`), and `ServiceWorkerContainer`
//! query methods (`ready`, `getRegistration`, `getRegistrations`).
//! Lifecycle tasks and `FetchEvent` interception live in
//! [`super::service_worker_fetch`].

use v8::{Local, PropertyDescriptor};

use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_arr, idx_bool, idx_fn, idx_i32, idx_map, idx_obj, idx_set, idx_str_lossy,
    istr, priv_get, priv_set, prop_fn, prop_obj, prop_str, set_prop_str, webidl_cb,
};
use crate::webidl::dom::domcore_node::ops_obj;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{make_native_fn, RawCb};
use crate::webidl::perf::navigator_subs::{dir_scope, make_sw_registration, new_dom_exception};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_sw_promise_exec, cb_sw_wself_fn, cb_sw_clients_fn, cb_sw_wait_until, cb_sw_reg_method,
    cb_sw_post_msg_task, cb_worker_swc_method,
);

// Per-realm SW state stored in `v8::Private("diting:swst")` on `global` (Array len 6):
// 0: regs (Map: scope_url String -> reg_entry Array)
// 1: inflight_scopes (Set of scope_url String)
// 2: ready_waiters (Array of resolve Function)
// 3: controller_entry (reg_entry Array or null)
// 4: internal_fetch_depth (Integer Smi)
// 5: hydrated_from_host (Boolean)
pub(crate) const ST_REGS: u32 = 0;
pub(crate) const ST_INFLIGHT: u32 = 1;
const ST_READY_WAITERS: u32 = 2;
pub(crate) const ST_CONTROLLER: u32 = 3;
pub(crate) const ST_INTERNAL_DEPTH: u32 = 4;
const ST_HYDRATED: u32 = 5;

// `reg_entry` Array layout (len 9):
pub(crate) const RE_SCOPE: u32 = 0;
pub(crate) const RE_SCRIPT_URL: u32 = 1;
const RE_CODE: u32 = 2;
pub(crate) const RE_REG_OBJ: u32 = 3;
pub(crate) const RE_SW_OBJ: u32 = 4;
pub(crate) const RE_WSELF: u32 = 5;
const RE_SKIP_WAITING: u32 = 6;
pub(crate) const RE_CLAIMED: u32 = 7;
pub(crate) const RE_UNREGISTERED: u32 = 8;

fn sw_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = istr(scope, b"diting:swst");
    v8::Private::for_api(scope, Some(k))
}

webidl_cb!(fn cb_sw_promise_exec(scope, args) {
    if let Some(b) = as_arr(args.data()) {
        b.set_index(scope, 0, args.get(0));
    }
});

fn new_waiter_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
) -> Option<(Local<'s, v8::Value>, Local<'s, v8::Function>)> {
    let pctor = prop_fn(scope, global, "Promise")?;
    let b = v8::Array::new(scope, 1);
    let exec = make_native_fn(scope, cb_sw_promise_exec, "", 2, Some(b.into()))?;
    let p = pctor.new_instance(scope, &[exec.into()])?;
    let res_fn = idx_fn(scope, b, 0)?;
    Some((p.into(), res_fn))
}

pub(crate) fn peek_sw_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    let pk = sw_priv_key(scope);
    global.get_private(scope, pk).and_then(as_arr)
}

pub(crate) fn ensure_sw_state<'s>(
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

pub(crate) fn def_own_val(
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

pub(crate) fn doc_href_and_origin(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) -> (String, String) {
    let loc = prop_obj(scope, global, "location");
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

pub(crate) fn url_origin(
    _scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    href: &str,
) -> String {
    diting_runtime::whatwg_url_origin_str(href).unwrap_or_default()
}

fn proto_or_et<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    iface: &str,
) -> Local<'s, v8::Value> {
    prop_obj(scope, global, iface)
        .and_then(|c| get_prop(scope, c, "prototype"))
        .filter(|v| v.is_object())
        .or_else(|| {
            prop_obj(scope, global, "EventTarget").and_then(|c| get_prop(scope, c, "prototype"))
        })
        .unwrap_or_else(|| v8::null(scope).into())
}

pub(crate) fn enter_internal_sw_fetch<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
) {
    let st = ensure_sw_state(scope, global);
    let d = idx_i32(scope, st, ST_INTERNAL_DEPTH).unwrap_or(0);
    let nv = v8::Integer::new(scope, d + 1);
    st.set_index(scope, ST_INTERNAL_DEPTH, nv.into());
}

pub(crate) fn exit_internal_sw_fetch<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) {
    if let Some(st) = peek_sw_state(scope, global) {
        let d = idx_i32(scope, st, ST_INTERNAL_DEPTH).unwrap_or(0);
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
    let Some(nav) = prop_obj(scope, global, "navigator") else {
        return;
    };
    let Some(swc) = prop_obj(scope, nav, "serviceWorker") else {
        return;
    };
    let slot_obj = crate::webidl::core::runtime_shims::ensure_lift_slot(scope, swc);
    set_prop(scope, slot_obj, "controller", sw_val);
    if fire_event {
        if let Some(ev_ctor) = prop_fn(scope, global, "Event") {
            let ty = v8_str(scope, "controllerchange");
            if let Some(ev) = ev_ctor.new_instance(scope, &[ty.into()]) {
                v8::tc_scope!(let tc, scope);
                let _ = call_method(tc, swc, "dispatchEvent", &[ev.into()]);
            }
        }
    }
}

pub(crate) fn set_sw_state_prop(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sw_obj: Local<'_, v8::Object>,
    new_state: &str,
) {
    let sv = v8_str(scope, new_state);
    def_own_val(scope, sw_obj, "state", sv.into(), true);
    if let Some(ev_ctor) = prop_fn(scope, global, "Event") {
        let ty = v8_str(scope, "statechange");
        if let Some(ev) = ev_ctor.new_instance(scope, &[ty.into()]) {
            v8::tc_scope!(let tc, scope);
            let _ = call_method(tc, sw_obj, "dispatchEvent", &[ev.into()]);
        }
    }
}

pub(crate) fn find_matching_reg_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    target_url: &str,
) -> Option<Local<'s, v8::Array>> {
    let regs = idx_map(scope, st, ST_REGS)?;
    if regs.size() == 0 {
        return None;
    }
    let want_origin = url_origin(scope, global, target_url);
    let flat = regs.as_array(scope);
    let mut best: Option<(usize, Local<'s, v8::Array>)> = None;
    let mut i = 0u32;
    while i + 1 < flat.length() {
        let Some(entry) = idx_arr(scope, flat, i + 1) else {
            i += 2;
            continue;
        };
        i += 2;
        if idx_bool(scope, entry, RE_UNREGISTERED) {
            continue;
        }
        let sc = idx_str_lossy(scope, entry, RE_SCOPE).unwrap_or_default();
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
    let Some(inf) = idx_set(scope, st, ST_INFLIGHT) else {
        return false;
    };
    if inf.size() == 0 {
        return false;
    }
    let arr = inf.as_array(scope);
    for i in 0..arr.length() {
        let sc = idx_str_lossy(scope, arr, i).unwrap_or_default();
        if !sc.is_empty() && target_url.starts_with(&sc) {
            return true;
        }
    }
    false
}

pub(crate) fn settle_ready_waiters_if_possible<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    st: Local<'s, v8::Array>,
) {
    let Some(waiters) = idx_arr(scope, st, ST_READY_WAITERS) else {
        return;
    };
    if waiters.length() == 0 {
        return;
    }
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    let (href, _) = doc_href_and_origin(scope, global);
    if let Some(entry) = find_matching_reg_entry(scope, global, st, &href) {
        let active = idx_obj(scope, entry, RE_REG_OBJ)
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
            if let Some(res_fn) = idx_fn(scope, waiters, i) {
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
        if let Some(res_fn) = idx_fn(scope, waiters, i) {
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
    if let Some(inf) = idx_set(scope, st, ST_INFLIGHT) {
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
    if let Some(inf) = idx_set(scope, st, ST_INFLIGHT) {
        let sv = v8_str(scope, scope_str);
        let _ = inf.delete(scope, sv.into());
    }
    settle_ready_waiters_if_possible(scope, global, st);
}

pub(crate) fn sw_ready_promise<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let (href, _) = doc_href_and_origin(scope, global);
    sw_ready_promise_for_base(scope, global, &href)
}

pub(crate) fn sw_ready_promise_for_base<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    href: &str,
) -> Option<Local<'s, v8::Value>> {
    let st = ensure_sw_state(scope, global);
    if let Some(entry) = find_matching_reg_entry(scope, global, st, href) {
        let reg_obj = entry.get_index(scope, RE_REG_OBJ)?;
        let is_active = as_obj(reg_obj)
            .and_then(|ro| get_prop(scope, ro, "active"))
            .is_some_and(|v| v.is_object() && !v.is_null());
        if is_active {
            let resolver = v8::PromiseResolver::new(scope)?;
            let _ = resolver.resolve(scope, reg_obj);
            return Some(resolver.get_promise(scope).into());
        }
        let (p, res_fn) = new_waiter_promise(scope, global)?;
        if let Some(waiters) = idx_arr(scope, st, ST_READY_WAITERS) {
            if waiters.length() < 1024 {
                waiters.set_index(scope, waiters.length(), res_fn.into());
            }
        }
        return Some(p);
    }
    if has_inflight_for_url(scope, st, href) {
        let (p, res_fn) = new_waiter_promise(scope, global)?;
        if let Some(waiters) = idx_arr(scope, st, ST_READY_WAITERS) {
            if waiters.length() < 1024 {
                waiters.set_index(scope, waiters.length(), res_fn.into());
            }
        }
        return Some(p);
    }
    let reg = make_sw_registration(scope, &dir_scope(href));
    let resolver = v8::PromiseResolver::new(scope)?;
    let _ = resolver.resolve(scope, reg.into());
    Some(resolver.get_promise(scope).into())
}

pub(crate) fn sw_get_registration<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    client_url_arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let (doc_href, doc_origin) = doc_href_and_origin(scope, global);
    sw_get_registration_for_base(scope, global, &doc_href, &doc_origin, client_url_arg)
}

pub(crate) fn sw_get_registration_for_base<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    doc_href: &str,
    doc_origin: &str,
    client_url_arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let st = ensure_sw_state(scope, global);
    let target_url = if client_url_arg.is_undefined() {
        doc_href.to_string()
    } else {
        let resolved = {
            v8::tc_scope!(let tc, scope);
            let dh = v8_str(tc, doc_href);
            prop_fn(tc, global, "URL")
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
    let (_, doc_origin) = doc_href_and_origin(scope, global);
    sw_get_registrations_for_origin(scope, global, &doc_origin)
}

pub(crate) fn sw_get_registrations_for_origin<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    doc_origin: &str,
) -> Option<Local<'s, v8::Value>> {
    let st = ensure_sw_state(scope, global);
    let out = v8::Array::new(scope, 0);
    if let Some(regs) = idx_map(scope, st, ST_REGS) {
        let flat = regs.as_array(scope);
        let mut idx = 0u32;
        let mut i = 0u32;
        while i + 1 < flat.length() {
            if let Some(entry) = idx_arr(scope, flat, i + 1) {
                let unreg = idx_bool(scope, entry, RE_UNREGISTERED);
                let sc = idx_str_lossy(scope, entry, RE_SCOPE).unwrap_or_default();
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

// Worker `navigator.serviceWorker` container callbacks (bound to worker `surf`):
// 0: register(scriptURL, opts), 1: getRegistration(clientURL), 2: getRegistrations(),
// 3: get ready, 4: startMessages()
webidl_cb!(fn cb_worker_swc_method(scope, global, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let op = idx_i32(scope, ctx, 0).unwrap_or(-1);
    let surf = idx_obj(scope, ctx, 1)?;
    let (href, origin) = doc_href_and_origin(scope, surf);
    let out = match op {
        0 => crate::webidl::perf::navigator_subs::sw_register_with_base(
            scope,
            global,
            &href,
            &origin,
            args.get(0),
            args.get(1),
        ),
        1 => sw_get_registration_for_base(scope, global, &href, &origin, args.get(0)),
        2 => sw_get_registrations_for_origin(scope, global, &origin),
        3 => sw_ready_promise_for_base(scope, global, &href),
        _ => None,
    };
    if let Some(v) = out {
        rv.set(v);
    }
});

pub(crate) fn make_worker_sw_container<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    surf: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let proto = proto_or_et(scope, global, "ServiceWorkerContainer");
    let swc = v8::Object::with_prototype_and_properties(scope, proto, &[], &[]);
    let nv = v8::null(scope);
    def_own_val(scope, swc, "controller", nv.into(), true);
    def_own_val(scope, swc, "oncontrollerchange", nv.into(), true);
    def_own_val(scope, swc, "onmessage", nv.into(), true);
    def_own_val(scope, swc, "onmessageerror", nv.into(), true);
    let f_reg = mk_ctx_fn(scope, cb_worker_swc_method, "register", 1, 0, surf.into());
    let f_get = mk_ctx_fn(
        scope,
        cb_worker_swc_method,
        "getRegistration",
        0,
        1,
        surf.into(),
    );
    let f_gets = mk_ctx_fn(
        scope,
        cb_worker_swc_method,
        "getRegistrations",
        0,
        2,
        surf.into(),
    );
    let f_start = mk_ctx_fn(
        scope,
        cb_worker_swc_method,
        "startMessages",
        0,
        4,
        surf.into(),
    );
    def_own_val(scope, swc, "register", f_reg.into(), true);
    def_own_val(scope, swc, "getRegistration", f_get.into(), true);
    def_own_val(scope, swc, "getRegistrations", f_gets.into(), true);
    def_own_val(scope, swc, "startMessages", f_start.into(), true);
    let f_ready = mk_ctx_fn(scope, cb_worker_swc_method, "get ready", 0, 3, surf.into());
    let undef_v: Local<v8::Value> = v8::undefined(scope).into();
    let mut desc = PropertyDescriptor::new_from_get_set(f_ready.into(), undef_v);
    desc.set_enumerable(true);
    desc.set_configurable(true);
    let rk = v8_str(scope, "ready");
    let _ = swc.define_property(scope, rk.into(), &desc);
    swc
}

// 0: reg.update(), 1: reg.unregister(), 2: sw.postMessage(msg)
webidl_cb!(fn cb_sw_reg_method(scope, global, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let op = idx_i32(scope, ctx, 0).unwrap_or(0);
    let entry = idx_arr(scope, ctx, 1)?;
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
            let was_unreg = idx_bool(scope, entry, RE_UNREGISTERED);
            let tv = v8::Boolean::new(scope, true);
            entry.set_index(scope, RE_UNREGISTERED, tv.into());
            let scope_str = idx_str_lossy(scope, entry, RE_SCOPE).unwrap_or_default();
            dispose_sw_context(scope, &scope_str);
            if let Some(ops) = ops_obj(scope, global) {
                let sv = v8_str(scope, &scope_str);
                let _ = call_method(scope, ops, "op_sw_remove_reg", &[sv.into()]);
            }
            if let Some(st) = peek_sw_state(scope, global) {
                if let Some(regs) = idx_map(scope, st, ST_REGS) {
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
            let (cloned, ports_arr) = super::clone_worker::structured_clone_with_transfer_ports(
                    scope, global, msg, tx_opt, true,
                )?;
            let origin_str = if op == 2 {
                doc_href_and_origin(scope, global).1
            } else {
                let su = idx_str_lossy(scope, entry, RE_SCRIPT_URL).unwrap_or_default();
                url_origin(scope, global, &su)
            };
            let origin_v = v8_str(scope, &origin_str);
            let dir_v = v8::Integer::new(scope, if op == 2 { 0 } else { 1 });
            let tctx = v8::Array::new(scope, 6);
            tctx.set_index(scope, 0, dir_v.into());
            tctx.set_index(scope, 1, entry.into());
            tctx.set_index(scope, 2, cloned);
            tctx.set_index(scope, 3, ports_arr.into());
            tctx.set_index(scope, 4, origin_v.into());
            if let Some(target_swc) = prop_obj(scope, args.this(), "__ditingClientSwc") {
                tctx.set_index(scope, 5, target_swc.into());
            }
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
});

pub(crate) fn make_sw_client_obj_for<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    entry: Local<'s, v8::Array>,
    client_id: &str,
    doc_href: &str,
    frame_type: &str,
    target_swc: Option<Local<'s, v8::Object>>,
) -> Local<'s, v8::Object> {
    let cl = v8::Object::new(scope);
    let id_v = v8_str(scope, client_id);
    let url_v = v8_str(scope, doc_href);
    let ty_v = v8_str(scope, "window");
    let ft_v = v8_str(scope, frame_type);
    let vs_v = v8_str(scope, "visible");
    let tr_v = v8::Boolean::new(scope, true);
    set_prop(scope, cl, "id", id_v.into());
    set_prop(scope, cl, "url", url_v.into());
    set_prop(scope, cl, "type", ty_v.into());
    set_prop(scope, cl, "frameType", ft_v.into());
    set_prop(scope, cl, "visibilityState", vs_v.into());
    set_prop(scope, cl, "focused", tr_v.into());
    if let Some(swc) = target_swc {
        def_own_val(scope, cl, "__ditingClientSwc", swc.into(), false);
    }
    let f_post = mk_ctx_fn(scope, cb_sw_reg_method, "postMessage", 1, 3, entry.into());
    def_own_val(scope, cl, "postMessage", f_post.into(), true);
    let _ = global;
    cl
}

fn make_sw_client_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    entry: Local<'s, v8::Array>,
    doc_href: &str,
) -> Local<'s, v8::Object> {
    make_sw_client_obj_for(
        scope,
        global,
        entry,
        "client-document-1",
        doc_href,
        "top-level",
        None,
    )
}

webidl_cb!(fn cb_sw_post_msg_task(scope, global, args) -> Option<()> {
    let tctx = as_arr(args.data())?;
    let dir = idx_i32(scope, tctx, 0).unwrap_or(0);
    let (Some(entry), Some(data)) = (idx_arr(scope, tctx, 1), tctx.get_index(scope, 2)) else {
        return None;
    };
    let ports_v = tctx
        .get_index(scope, 3)
        .unwrap_or_else(|| v8::Array::new(scope, 0).into());
    let origin_v = tctx
        .get_index(scope, 4)
        .unwrap_or_else(|| v8_str(scope, "").into());
    let empty_id = v8_str(scope, "");

    if dir == 0 {
        let wself = idx_obj(scope, entry, RE_WSELF)?;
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
        let swc = idx_obj(scope, tctx, 5).or_else(|| {
            let nav = prop_obj(scope, global, "navigator")?;
            prop_obj(scope, nav, "serviceWorker")
        })?;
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
        let ev = prop_fn(scope, global, "MessageEvent")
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
});

// `wself` methods:
// 0: addEventListener(type, fn, opts) -> forwards to EventTarget `et`
// 1: removeEventListener(type, fn, opts) -> forwards to EventTarget `et`
// 2: skipWaiting()
// 3: sw_self_fetch(input, init) -> bypasses SW re-entrancy & document CSP
webidl_cb!(fn cb_sw_wself_fn(scope, global, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let op = idx_i32(scope, ctx, 0).unwrap_or(-1);
    match op {
        0 | 1 => {
            let et = idx_obj(scope, ctx, 1)?;
            let method = if op == 0 {
                "addEventListener"
            } else {
                "removeEventListener"
            };
            let fwd: Vec<Local<v8::Value>> = (0..args.length()).map(|i| args.get(i)).collect();
            let _ = call_method(scope, et, method, &fwd);
        }
        2 => {
            if let Some(entry) = idx_arr(scope, ctx, 1) {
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
            let sw_url = idx_arr(scope, ctx, 1)
                .and_then(|e| idx_str_lossy(scope, e, RE_SCRIPT_URL))
                .unwrap_or_default();
            let sw_rp = idx_arr(scope, ctx, 1)
                .and_then(|e| prop_str(scope, e.into(), "_respReferrerPolicy"))
                .unwrap_or_default();
            let res = {
                v8::tc_scope!(let tc, scope);
                let mut a0 = args.get(0);
                if args.length() >= 1 && a0.is_string() && !sw_url.is_empty() {
                    let raw_u = a0.to_rust_string_lossy(tc);
                    if let Ok(base) = url::Url::parse(&sw_url) {
                        if let Ok(abs) = base.join(&raw_u) {
                            a0 = v8_str(tc, abs.as_str()).into();
                        }
                    }
                }
                let is_req_input = args.length() >= 1
                    && !a0.is_string()
                    && prop_obj(tc, global, "Request").is_some_and(|c| {
                        crate::webidl::dom::event_hooks::is_instance_of_ctor(tc, a0, c)
                    });
                let out = if args.length() == 0 {
                    call_global(tc, global, "__ditingFetchShim", &[])
                } else {
                    let init_obj = v8::Object::new(tc);
                    let mut has_rp = false;
                    let mut has_ref = false;
                    if args.length() >= 2 {
                        if let Some(src) = as_obj(args.get(1)) {
                            if let Some(ks) = src.get_own_property_names(
                                tc,
                                v8::GetPropertyNamesArgs::default(),
                            ) {
                                for i in 0..ks.length() {
                                    if let Some(k) = ks.get_index(tc, i) {
                                        if let Some(v) = src.get(tc, k) {
                                            let ks_s = k.to_rust_string_lossy(tc);
                                            if ks_s == "referrerPolicy" && !v.is_undefined() {
                                                has_rp = true;
                                            }
                                            if ks_s == "referrer" && !v.is_undefined() {
                                                has_ref = true;
                                            }
                                            let _ = init_obj.set(tc, k, v);
                                        }
                                    }
                                }
                            }
                            for sym in [
                                crate::webidl::core::v8_util::PRIV_FETCH_SKIP_DOC_CSP,
                                crate::webidl::core::v8_util::PRIV_FETCH_WORKER_OPAQUE,
                                crate::webidl::core::v8_util::PRIV_FETCH_FORCE_PREFLIGHT,
                            ] {
                                if crate::webidl::core::v8_util::get_priv_bool(tc, src, sym) {
                                    crate::webidl::core::v8_util::set_priv_bool(
                                        tc, init_obj, sym, true,
                                    );
                                }
                            }
                            for sym in [
                                crate::webidl::core::v8_util::PRIV_FETCH_SW_HOP,
                                crate::webidl::core::v8_util::PRIV_FETCH_RESOURCE_TYPE,
                                crate::webidl::core::v8_util::PRIV_FETCH_WORKER_WID,
                                crate::webidl::core::v8_util::PRIV_SW_REDIR_COUNT,
                            ] {
                                if let Some(v) =
                                    crate::webidl::core::v8_util::get_priv_val(tc, src, sym)
                                {
                                    crate::webidl::core::v8_util::set_priv_val(
                                        tc, init_obj, sym, v,
                                    );
                                }
                            }
                        }
                    }
                    // ServiceWorker global `fetch()` runs under the SW's own policy,
                    // not the host document's CSP / window mixed-content gate or host RT buffer.
                    crate::webidl::core::v8_util::set_priv_bool(
                        tc,
                        init_obj,
                        crate::webidl::core::v8_util::PRIV_FETCH_SKIP_DOC_CSP,
                        true,
                    );
                    crate::webidl::core::v8_util::set_priv_bool(tc, init_obj, "diting:skip_rt", true);
                    if let Ok(su) = url::Url::parse(&sw_url) {
                        let so = su.origin().ascii_serialization();
                        if !so.is_empty() && so != "null" {
                            let sov = v8_str(tc, &so);
                            crate::webidl::core::v8_util::set_priv_val(
                                tc,
                                init_obj,
                                "diting:sw_origin",
                                sov.into(),
                            );
                        }
                    }
                    if !has_ref && !is_req_input && !sw_url.is_empty() {
                        set_prop_str(tc, init_obj, "referrer", &sw_url);
                    }
                    if !has_rp && !sw_rp.is_empty() {
                        set_prop_str(tc, init_obj, "referrerPolicy", &sw_rp);
                    }
                    call_global(tc, global, "__ditingFetchShim", &[a0, init_obj.into()])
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
});

// `self.clients` methods:
// 0: claim(), 1: matchAll(opts), 2: get(id)
webidl_cb!(fn cb_sw_clients_fn(scope, global, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let op = idx_i32(scope, ctx, 0).unwrap_or(0);
    let entry = idx_arr(scope, ctx, 1)?;
    match op {
        0 => {
            let tv = v8::Boolean::new(scope, true);
            entry.set_index(scope, RE_CLAIMED, tv.into());
            let (doc_href, doc_origin) = doc_href_and_origin(scope, global);
            let sc = idx_str_lossy(scope, entry, RE_SCOPE).unwrap_or_default();
            let bypass = ops_obj(scope, global)
                .and_then(|ops| call_method(scope, ops, "op_bypass_service_worker", &[]))
                .is_some_and(|v| v.boolean_value(scope));
            if !bypass
                && !idx_bool(scope, entry, RE_UNREGISTERED)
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
            let include_uncontrolled = as_obj(args.get(0))
                .and_then(|o| get_prop(scope, o, "includeUncontrolled"))
                .is_some_and(|v| v.boolean_value(scope));
            let out = super::service_worker_fetch::sw_clients_match_all(
                scope,
                global,
                entry,
                include_uncontrolled,
            );
            if let Some(resolver) = v8::PromiseResolver::new(scope) {
                let _ = resolver.resolve(scope, out.into());
                rv.set(resolver.get_promise(scope).into());
            }
        }
        2 => {
            let want = args.get(0).to_rust_string_lossy(scope);
            let val = super::service_worker_fetch::sw_clients_get(scope, global, entry, &want);
            if let Some(resolver) = v8::PromiseResolver::new(scope) {
                let _ = resolver.resolve(scope, val);
                rv.set(resolver.get_promise(scope).into());
            }
        }
        _ => {}
    }
});

fn mk_ctx_fn<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    name: &str,
    len: i32,
    op: i32,
    target: Local<'_, v8::Value>,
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
    resp_hdrs: Option<&super::service_worker_fetch::SwRespHeaders>,
) -> Result<Local<'s, v8::Object>, Local<'s, v8::Value>> {
    let su_v = entry
        .get_index(scope, RE_SCRIPT_URL)
        .unwrap_or_else(|| v8_str(scope, "").into());
    let shim = v8::Object::new(scope);
    set_prop(scope, shim, "_url", su_v);
    if let Some(h) = resp_hdrs {
        for (k, v) in [
            ("_respCsp", &h.csp),
            ("_respCspReportOnly", &h.csp_ro),
            ("_respReportingEndpoints", &h.reporting_endpoints),
            ("_respReportTo", &h.report_to),
            ("_respReferrerPolicy", &h.referrer_policy),
        ] {
            if !v.is_empty() {
                set_prop_str(scope, shim, k, v);
            }
        }
        if !h.referrer_policy.is_empty() {
            set_prop_str(
                scope,
                entry.into(),
                "_respReferrerPolicy",
                &h.referrer_policy,
            );
        }
    }
    let imp_fn =
        call_global(scope, global, "_workerImportScripts", &[shim.into()]).unwrap_or_else(|| {
            mk_ctx_fn(scope, cb_sw_wself_fn, "importScripts", 0, 4, entry.into()).into()
        });
    let kind_s = v8_str(scope, "service");
    let wself_template = call_global(
        scope,
        global,
        "_workerSurfaceCommon",
        &[imp_fn, kind_s.into(), su_v],
    )
    .and_then(as_obj)
    .unwrap_or_else(|| v8::Object::new(scope));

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
    set_prop(scope, wself_template, "skipWaiting", f_skip.into());
    set_prop(scope, wself_template, "fetch", f_fetch.into());
    set_prop(scope, wself_template, "clients", clients.into());
    set_prop(scope, wself_template, "registration", reg_obj);
    set_prop(scope, wself_template, "oninstall", nv.into());
    set_prop(scope, wself_template, "onactivate", nv.into());
    set_prop(scope, wself_template, "onfetch", nv.into());
    set_prop(scope, wself_template, "onmessage", nv.into());
    set_prop(scope, wself_template, "onerror", nv.into());

    // Wire single-stack worker networking (URL resolution against scriptURL,
    // document-CSP bypass, and worker connect-src enforcement), real EventTarget
    // dispatch, response-header CSP/Trusted Types hooks, and worker timers.
    super::worker_net::attach_worker_network_wrappers(
        scope,
        global,
        wself_template,
        "",
        Some(shim),
    );
    let et = prop_fn(scope, global, "EventTarget")
        .and_then(|c| c.new_instance(scope, &[]))
        .unwrap_or_else(|| v8::Object::new(scope));
    let f_add = mk_ctx_fn(scope, cb_sw_wself_fn, "addEventListener", 2, 0, et.into());
    let f_rem = mk_ctx_fn(
        scope,
        cb_sw_wself_fn,
        "removeEventListener",
        2,
        1,
        et.into(),
    );
    set_prop(scope, wself_template, "addEventListener", f_add.into());
    set_prop(scope, wself_template, "removeEventListener", f_rem.into());
    if let Some(dis_fn) = prop_obj(scope, et, "dispatchEvent") {
        if let Some(bound) = call_method(scope, dis_fn, "bind", &[et.into()]) {
            set_prop(scope, wself_template, "dispatchEvent", bound);
        }
    }
    super::worker_csp::install_worker_csp_checker(scope, global, wself_template, shim, Some(et));
    super::worker_classic::attach_worker_timers(scope, global, wself_template, shim, et, None, -1);

    // Boot ServiceWorker inside a real `BARE_CONTEXT_SNAPSHOT_INDEX` child
    // `v8::Context` (genuine per-realm ES intrinsics, native global lexical
    // environment, no `with (self)` scope hack or main-window global masking).
    let main_ctx = scope.get_current_context();
    let Some((wctx_g, wg_g)) = super::worker_module_v8::populate_bare_worker_context(
        scope,
        main_ctx,
        wself_template,
        false,
    ) else {
        return Err(v8::undefined(scope).into());
    };
    let wself = Local::new(scope, &wg_g);
    set_prop(scope, shim, "_workerSelf", wself.into());
    set_prop(scope, shim, "_workerRaw", wself.into());
    priv_set(scope, wself, b"diting#sw_et", et.into());

    let scope_str = idx_str_lossy(scope, entry, RE_SCOPE).unwrap_or_default();
    if let Some(realm) = crate::realm_state::ensure_realm_from_scope(scope) {
        const MAX_SW_CONTEXTS: usize = 64;
        let prev = {
            let mut map = realm.sw_contexts.borrow_mut();
            let prev = map.remove(&scope_str);
            if map.len() >= MAX_SW_CONTEXTS {
                // Evict one inactive context if the realm hit the cap.
                if let Some(evict_key) = map.keys().next().cloned() {
                    if let Some(evicted) = map.remove(&evict_key) {
                        Local::new(scope, &evicted).clear_all_slots();
                    }
                }
            }
            map.insert(scope_str.clone(), wctx_g.clone());
            prev
        };
        if let Some(old_ctx) = prev {
            Local::new(scope, &old_ctx).clear_all_slots();
        }
    }

    if !code.trim().is_empty() {
        let script_url_str = idx_str_lossy(scope, entry, RE_SCRIPT_URL).unwrap_or_default();
        let eval_res: Result<(), Option<v8::Global<v8::Value>>> = {
            v8::scope!(let hs, scope);
            let wctx_l = Local::new(hs, &wctx_g);
            let wscope = &mut v8::ContextScope::new(hs, wctx_l);
            let undef: Local<v8::Value> = v8::undefined(wscope).into();
            v8::tc_scope!(let tc, wscope);
            let src_s = v8_str(tc, code);
            let name_s = v8_str(tc, &script_url_str);
            let origin = v8::ScriptOrigin::new(
                tc,
                name_s.into(),
                0,
                0,
                false,
                0,
                None,
                false,
                false,
                false,
                None,
            );
            let compiled = diting_runtime::vm::with_internal_codegen_allowed(tc, |s| {
                v8::Script::compile(s, src_s, Some(&origin))
            });
            match compiled {
                Some(script) => {
                    let r = script.run(tc);
                    if tc.has_caught() || r.is_none() {
                        if tc.has_terminated() {
                            Err(None)
                        } else {
                            let ex = tc.exception().unwrap_or(undef);
                            tc.reset();
                            Err(Some(v8::Global::new(tc, ex)))
                        }
                    } else {
                        Ok(())
                    }
                }
                None => {
                    if tc.has_terminated() {
                        Err(None)
                    } else {
                        let ex = tc.exception().unwrap_or(undef);
                        tc.reset();
                        Err(Some(v8::Global::new(tc, ex)))
                    }
                }
            }
        };
        if let Err(ex_opt) = eval_res {
            dispose_sw_context(scope, &scope_str);
            return Err(match ex_opt {
                Some(ex_g) => Local::new(scope, ex_g),
                None => v8::undefined(scope).into(),
            });
        }
    }

    entry.set_index(scope, RE_WSELF, wself.into());
    Ok(wself)
}

fn dispose_sw_context(scope: &mut v8::PinScope<'_, '_>, scope_str: &str) {
    let Some(realm) = crate::realm_state::realm_from_scope(scope) else {
        return;
    };
    let removed = realm.sw_contexts.borrow_mut().remove(scope_str);
    if let Some(ctx_g) = removed {
        let local_ctx = Local::new(scope, &ctx_g);
        if local_ctx != scope.get_current_context() {
            local_ctx.clear_all_slots();
        }
    }
}

pub(crate) fn dispatch_wself_event(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    wself: Local<'_, v8::Object>,
    ty: &str,
    ev: Local<'_, v8::Object>,
) {
    let target_ctx = wself.get_creation_context(scope);
    if let Some(wctx) = target_ctx {
        v8::scope!(let hs, scope);
        let cscope = &mut v8::ContextScope::new(hs, wctx);
        let wself_l = Local::new(cscope, wself);
        let ev_l = Local::new(cscope, ev);
        dispatch_wself_event_in_scope(cscope, wself_l, ty, ev_l);
    } else {
        dispatch_wself_event_in_scope(scope, wself, ty, ev);
    }
}

fn dispatch_wself_event_in_scope(
    scope: &mut v8::PinScope<'_, '_>,
    wself: Local<'_, v8::Object>,
    ty: &str,
    ev: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    if let Some(on_fn) = prop_fn(tc, wself, &format!("on{ty}")) {
        let _ = on_fn.call(tc, wself.into(), &[ev.into()]);
        if tc.has_caught() {
            if tc.has_terminated() {
                return;
            }
            tc.reset();
        }
    }
    if let Some(et) = priv_get(tc, wself, b"diting#sw_et").and_then(as_obj) {
        let _ = call_method(tc, et, "dispatchEvent", &[ev.into()]);
        if tc.has_caught() {
            if tc.has_terminated() {
                return;
            }
            tc.reset();
        }
    }
}

webidl_cb!(fn cb_sw_wait_until(scope, global, args) -> Option<()> {
    let wait_arr = as_arr(args.data())?;
    if wait_arr.length() >= 256 {
        return None;
    }
    if let Some(pctor) = prop_obj(scope, global, "Promise") {
        if let Some(pr) = call_method(scope, pctor, "resolve", &[args.get(0)]) {
            wait_arr.set_index(scope, wait_arr.length(), pr);
        }
    }
});

pub(crate) fn make_extendable_event<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    ty: &str,
) -> (Local<'s, v8::Object>, Local<'s, v8::Array>) {
    let ty_v = v8_str(scope, ty);
    let ev = prop_fn(scope, global, "Event")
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

#[allow(clippy::too_many_arguments)]
pub(crate) fn create_reg_and_sw_objects<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    scope_str: &str,
    script_url: &str,
    code: &str,
    already_active: bool,
    reuse_reg: Option<Local<'s, v8::Object>>,
    resp_hdrs: Option<&super::service_worker_fetch::SwRespHeaders>,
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
        super::service_worker_fetch::attach_sw_reg_managers(scope, global, ro);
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

    boot_service_worker(scope, global, entry, code, resp_hdrs)?;
    Ok(entry)
}

fn maybe_hydrate_from_host<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    st: Local<'s, v8::Array>,
) {
    if idx_bool(scope, st, ST_HYDRATED) {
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
    let Some(raw) = call_method(scope, ops, "op_sw_list_regs", &[]) else {
        return;
    };
    let arr = if let Some(a) = as_arr(raw) {
        a
    } else if let Some(json_s) = raw.is_string().then(|| raw.to_string(scope)).flatten() {
        let Some(a) = v8::json::parse(scope, json_s).and_then(as_arr) else {
            return;
        };
        a
    } else {
        return;
    };
    let Some(regs) = idx_map(scope, st, ST_REGS) else {
        return;
    };
    for i in 0..arr.length() {
        let Some(tup) = idx_arr(scope, arr, i) else {
            continue;
        };
        let sc = idx_str_lossy(scope, tup, 0).unwrap_or_default();
        let su = idx_str_lossy(scope, tup, 1).unwrap_or_default();
        let cd = idx_str_lossy(scope, tup, 2).unwrap_or_default();
        if sc.is_empty() {
            continue;
        }
        if let Ok(entry) = create_reg_and_sw_objects(scope, global, &sc, &su, &cd, true, None, None)
        {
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
        if idx_bool(scope, best, RE_CLAIMED) {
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
