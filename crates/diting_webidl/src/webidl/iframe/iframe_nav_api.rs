//! Child browsing context (`iframe.contentWindow.navigation`) implementation.

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{priv_call, priv_get_i32, priv_set_i32, set_prop_bool};
use v8::{self, Local};

use crate::webidl::core::convert::{throw_dom_exception, throw_type_error};
use crate::webidl::dom::dom_wrap_sel::{def_acc_data, mk_fn};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::perf::nav_core::{nav_meta_for, PRIV_NAV_WRAPPER};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_fnav_prop, cb_fnav_on_get, cb_fnav_on_set, cb_fnav_method, cb_fnav_entry_prop,
    cb_fnav_entry_get_state, cb_fnav_async,
);

// fnav state Array layout (len 9):
// 0: win (Object)
// 1: hst (Object: { win, stack, idx, sr })
// 2: nav (Object)
// 3: unused (null; meta stored on stackEntry via PRIV_NAV_META)
// 4: unused (null; wrapper stored on stackEntry via PRIV_NAV_WRAPPER)
// 5: oncurrententrychange (Value)
// 6: activation (Object | null)
// 7: iframe_el (Object | null)
// 8: active_ac (AbortController | null for in-flight intercepted navigate)

fn bump_joint_history(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let cur = priv_get_i32(scope, global, b"diting#g:jointHistDelta").unwrap_or(0);
    priv_set_i32(scope, global, b"diting#g:jointHistDelta", cur + 1);
}

use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_fn, idx_i32, idx_obj, idx_str_lossy, priv_get, priv_set,
    prop_arr, prop_fn, prop_i32, prop_obj, prop_str_lossy, prop_u32, set_prop_i32, webidl_cb,
};
use crate::webidl::perf::history_mo::hist_schedule_macrotask as fnav_schedule_macrotask;

fn fnav_meta_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    _st: Local<'s, v8::Array>,
    entry: Local<'s, v8::Object>,
) -> Local<'s, v8::Object> {
    nav_meta_for(scope, global, entry)
}

fn fnav_mk_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'s, v8::Array>,
    stack_val: Local<'s, v8::Value>,
) -> Local<'s, v8::Value> {
    let Some(entry) = as_obj(stack_val) else {
        return v8::null(scope).into();
    };
    if let Some(w) = priv_get(scope, entry, PRIV_NAV_WRAPPER) {
        return w;
    }
    let w = prop_fn(scope, global, "EventTarget")
        .and_then(|c| c.new_instance(scope, &[]))
        .unwrap_or_else(|| v8::Object::new(scope));
    if let Some(p) = prop_obj(scope, global, "NavigationHistoryEntry")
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
    priv_set(scope, entry, PRIV_NAV_WRAPPER, w.into());
    w.into()
}

fn fnav_current_entry<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'s, v8::Array>,
) -> Local<'s, v8::Value> {
    let Some(hst) = idx_obj(scope, st, 1) else {
        return v8::null(scope).into();
    };
    let idx = prop_u32(scope, hst, "idx").unwrap_or(0);
    let Some(cur) = prop_arr(scope, hst, "stack").and_then(|a| a.get_index(scope, idx)) else {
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
    if let Some(p) = prop_obj(scope, global, "NavigationActivation")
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
    let Some(nav) = idx_obj(scope, st, 2) else {
        return;
    };
    let Some(ev_ctor) = prop_fn(scope, global, "Event") else {
        return;
    };
    let ts = v8_str(scope, "currententrychange");
    let Some(ev) = ev_ctor.new_instance(scope, &[ts.into()]) else {
        return;
    };
    if let Some(p) = prop_obj(scope, global, "NavigationCurrentEntryChangeEvent")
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
    let _ = crate::webidl::core::v8_util::priv_call(
        scope,
        global,
        b"diting#g:markTrusted",
        &[ev.into()],
    );
    let orig_disp = prop_obj(scope, global, "EventTarget")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj)
        .and_then(|p| get_prop(scope, p, "dispatchEvent"))
        .and_then(as_fn);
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
    let win_et = super::iframe_proxy::event_target_for_iframe_win(scope, global, win);
    if let Some(ps_ctor) = prop_fn(scope, global, "PopStateEvent") {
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
    if !crate::webidl::perf::nav_activation::hist_urls_hash_changed(old_url, new_url) {
        return;
    }
    let win_et = super::iframe_proxy::event_target_for_iframe_win(scope, global, win);
    if let Some(hc_ctor) = get_prop(scope, global, "HashChangeEvent")
        .or_else(|| get_prop(scope, global, "Event"))
        .and_then(as_fn)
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
    let pctor = prop_fn(scope, global, "Promise")?;
    let mk_p = |sc: &mut v8::PinScope<'s, '_>| -> Option<(Local<'s, v8::Promise>, Local<'s, v8::Function>)> {
        let cap = v8::Array::new(sc, 3);
        cap.set_index(sc, 0, v8::Integer::new(sc, 7).into());
        let exec = mk_fn(sc, crate::webidl::perf::nav_api::cb_nav_entries, "", 2, cap.into());
        let prom = pctor
            .new_instance(sc, &[exec.into()])
            .and_then(|o| Local::<v8::Promise>::try_from(o).ok())?;
        let res = idx_fn(sc, cap, 1)?;
        Some((prom, res))
    };
    let (committed, res_c) = mk_p(scope)?;
    let (finished, res_f) = mk_p(scope)?;
    let out = v8::Object::new(scope);
    set_prop(scope, out, "committed", committed.into());
    set_prop(scope, out, "finished", finished.into());
    Some((out, res_c, res_f))
}

webidl_cb!(fn cb_fnav_entry_prop(scope, global, args, mut rv) -> Option<()> {
    let d = as_arr(args.data())?;
    let (Some(st), Some(entry)) = (idx_arr(scope, d, 0), idx_obj(scope, d, 1)) else {
        return None;
    };
    let kind = idx_i32(scope, d, 2).unwrap_or(-1);
    match kind {
        0 => {
            let u = prop_str_lossy(scope, entry, "url").unwrap_or_default();
            rv.set(v8_str(scope, &u).into());
        }
        1 => {
            let m = fnav_meta_of(scope, global, st, entry);
            rv_opt(&mut rv, get_prop(scope, m, "key"));
        }
        2 => {
            let m = fnav_meta_of(scope, global, st, entry);
            rv_opt(&mut rv, get_prop(scope, m, "id"));
        }
        3 => {
            let mut idx = -1i32;
            if let Some(stack) = idx_obj(scope, st, 1)
                .and_then(|h| get_prop(scope, h, "stack"))
                .and_then(as_arr)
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
            rv.set_int32(idx);
        }
        4 => rv.set_bool(true),
        _ => {}
    }
});

webidl_cb!(fn cb_fnav_entry_get_state(scope, global, args, mut rv) -> Option<()> {
    let d = as_arr(args.data())?;
    let (Some(st), Some(entry)) = (idx_arr(scope, d, 0), idx_obj(scope, d, 1)) else {
        return None;
    };
    let m = fnav_meta_of(scope, global, st, entry);
    let s = get_prop(scope, m, "state").unwrap_or_else(|| v8::undefined(scope).into());
    if s.is_undefined() {
        rv.set_undefined();
    } else if let Some(cl) = crate::webidl::worker::clone_worker::structured_clone_value(scope, global, s) {
        rv.set(cl);
    }
});

webidl_cb!(fn cb_fnav_prop(scope, global, args, mut rv) -> Option<()> {
    let d = as_arr(args.data())?;
    let st = idx_arr(scope, d, 0)?;
    let kind = idx_i32(scope, d, 1).unwrap_or(-1);
    match kind {
        0 => rv.set(fnav_current_entry(scope, global, st)),
        1 => {
            let can = idx_obj(scope, st, 1)
                .and_then(|h| get_prop(scope, h, "idx"))
                .and_then(|v| v.int32_value(scope))
                .is_some_and(|i| i > 0);
            rv.set_bool(can);
        }
        2 => {
            let can = idx_obj(scope, st, 1).is_some_and(|h| {
                let idx = prop_i32(scope, h, "idx").unwrap_or(0);
                let len = prop_arr(scope, h, "stack")
                    .map(|a| a.length() as i32)
                    .unwrap_or(0);
                idx + 1 < len
            });
            rv.set_bool(can);
        }
        3 => rv.set_null(),
        4 => rv.set(fnav_ensure_activation(scope, global, st)),
        _ => {}
    }
});

webidl_cb!(fn cb_fnav_on_get(scope, args, mut rv) {
    if let Some(st) = as_arr(args.data()) {
        if let Some(v) = st.get_index(scope, 5) {
            rv.set(v);
            return;
        }
    }
    rv.set_null();
});

webidl_cb!(fn cb_fnav_on_set(scope, args) {
    if let Some(st) = as_arr(args.data()) {
        let val = args.get(0);
        if val.is_function() {
            st.set_index(scope, 5, val);
        } else {
            let nv = v8::null(scope);
            st.set_index(scope, 5, nv.into());
        }
    }
});

// cb_fnav_async kinds:
// 0: hashchange macrotask -> [0, win, old_url, new_url]
// 1: traverse macrotask -> [1, st, target_idx, res_c, res_f]
// 2: popstate + hashchange macrotask -> [2, win, state_v, old_url, new_url]
// 3: resolve finished microtask -> [3, st, res_f]
// 4: NavigateEvent.intercept(opts) -> [4, can_intercept, handlers_arr, intercepted_flag]
// 5: noop -> [5]
// 6: intercepted finish ok -> [6, st, ac, res_f]
// 7: intercepted finish err -> [7, st, ac, rej_f]
webidl_cb!(fn cb_fnav_async(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let kind = idx_i32(scope, ctx, 0).unwrap_or(-1);
    match kind {
        4 => {
            let can_ic = ctx
                .get_index(scope, 1)
                .is_some_and(|v| v.boolean_value(scope));
            if !can_ic {
                throw_dom_exception(
                    scope,
                    "Failed to execute 'intercept' on 'NavigateEvent': Navigation cannot be intercepted.",
                    "SecurityError",
                );
                return None;
            }
            if let Some(flag) = idx_arr(scope, ctx, 3) {
                flag.set_index(scope, 0, v8::Boolean::new(scope, true).into());
            }
            if let (Some(opts), Some(handlers)) = (as_obj(args.get(0)), idx_arr(scope, ctx, 2)) {
                if let Some(h) = get_prop(scope, opts, "handler").filter(|v| v.is_function()) {
                    let len = handlers.length();
                    handlers.set_index(scope, len, h);
                }
            }
        }
        5 => {}
        6 | 7 => {
            let st = idx_arr(scope, ctx, 1)?;
            let ac = ctx.get_index(scope, 2);
            if let Some(ac_v) = ac {
                if st.get_index(scope, 8).is_some_and(|cur| cur.strict_equals(ac_v)) {
                    st.set_index(scope, 8, v8::null(scope).into());
                }
            }
            if let Some(cb) = idx_fn(scope, ctx, 3) {
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                if kind == 6 {
                    let cur = fnav_current_entry(scope, global, st);
                    let _ = cb.call(scope, undef, &[cur]);
                } else {
                    let _ = cb.call(scope, undef, &[args.get(0)]);
                }
            }
        }
        0 => {
            let win = idx_obj(scope, ctx, 1)?;
            let ou = idx_str_lossy(scope, ctx, 2).unwrap_or_default();
            let nu = idx_str_lossy(scope, ctx, 3).unwrap_or_default();
            fnav_fire_win_hashchange(scope, global, win, &ou, &nu);
        }
        1 => {
            let st = idx_arr(scope, ctx, 1)?;
            let target_idx = idx_i32(scope, ctx, 2).unwrap_or(0);
            let (Some(win), Some(hst)) = (idx_obj(scope, st, 0), idx_obj(scope, st, 1)) else {
                return None;
            };
            let stack = prop_arr(scope, hst, "stack")?;
            if target_idx < 0 || target_idx >= stack.length() as i32 {
                return None;
            }
            let _ = fnav_ensure_activation(scope, global, st);
            let from = fnav_current_entry(scope, global, st);
            let old_url = prop_str_lossy(scope, win, "_url").unwrap_or_default();
            set_prop_i32(scope, hst, "idx", target_idx);
            let (new_url, hist_state) = idx_obj(scope, stack, target_idx as u32)
                .map(|e| {
                    let u = prop_str_lossy(scope, e, "url").unwrap_or_default();
                    let hs = get_prop(scope, e, "state").unwrap_or_else(|| v8::null(scope).into());
                    (u, hs)
                })
                .unwrap_or_else(|| (String::new(), v8::null(scope).into()));
            let uv = v8_str(scope, &new_url);
            set_prop(scope, win, "_url", uv.into());
            if let Some(doc) = prop_obj(scope, win, "document") {
                set_prop(scope, doc, "_url", uv.into());
            }
            let entry = fnav_current_entry(scope, global, st);
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if let Some(rc) = idx_fn(scope, ctx, 3) {
                let _ = rc.call(scope, undef, &[entry]);
            }
            fnav_fire_currententrychange(scope, global, st, Some("traverse"), from);
            if let Some(rf) = idx_fn(scope, ctx, 4) {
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
            let win = idx_obj(scope, ctx, 1)?;
            let st_v = ctx
                .get_index(scope, 2)
                .unwrap_or_else(|| v8::null(scope).into());
            let ou = idx_str_lossy(scope, ctx, 3).unwrap_or_default();
            let nu = idx_str_lossy(scope, ctx, 4).unwrap_or_default();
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
            let st = idx_arr(scope, ctx, 1)?;
            let entry = fnav_current_entry(scope, global, st);
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            if let Some(rf) = idx_fn(scope, ctx, 2) {
                let _ = rf.call(scope, undef, &[entry]);
            }
        }
        _ => {}
    }
});

// cb_fnav_method data: [st, op]
// op: 0=entries, 1=navigate, 2=back, 3=forward, 4=traverseTo, 5=updateCurrentEntry, 6=reload
webidl_cb!(fn cb_fnav_method(scope, global, args, mut rv) -> Option<()> {
    let d = as_arr(args.data())?;
    let st = idx_arr(scope, d, 0)?;
    let op = idx_i32(scope, d, 1).unwrap_or(-1);
    let (Some(win), Some(hst)) = (idx_obj(scope, st, 0), idx_obj(scope, st, 1)) else {
        return None;
    };
    let stack = prop_arr(scope, hst, "stack")?;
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
                return None;
            }
            let raw_url = args.get(0).to_rust_string_lossy(scope);
            let opts = as_obj(args.get(1));
            let cur_url =
                prop_str_lossy(scope, win, "_url").unwrap_or_else(|| "about:blank".to_string());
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
                return None;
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
                let cl = crate::webidl::worker::clone_worker::structured_clone_value(scope, global, opt_state)?;
                cl
            };
            let (res_obj, res_c, res_f) = fnav_new_result(scope, global)?;
            let can_intercept = same_doc
                || (url::Url::parse(&cur_url).ok().map(|a| a.origin().ascii_serialization())
                    == Some(u.origin().ascii_serialization())
                    && u.origin().ascii_serialization() != "null");

            // Dispatch cancelable `NavigateEvent` with `signal` & `intercept()`.
            let mut intercepted = false;
            let mut prevented = false;
            let handlers = v8::Array::new(scope, 0);
            let mut active_ac: Option<Local<v8::Object>> = None;
            if let (Some(nav_obj), Some(ev_ctor), Some(ac_ctor)) = (
                idx_obj(scope, st, 2),
                prop_fn(scope, global, "Event"),
                prop_fn(scope, global, "AbortController"),
            ) {
                // Abort any previously in-flight navigation on this frame.
                abort_frame_navigation_state(scope, global, st);
                if let Some(ac) = ac_ctor.new_instance(scope, &[]) {
                    let ac_signal =
                        get_prop(scope, ac, "signal").unwrap_or_else(|| v8::undefined(scope).into());
                    let tv = v8::Boolean::new(scope, true);
                    let fv = v8::Boolean::new(scope, false);
                    let ev_init = v8::Object::new(scope);
                    set_prop(scope, ev_init, "cancelable", tv.into());
                    let ev_name = v8_str(scope, "navigate");
                    if let Some(ev) = ev_ctor.new_instance(scope, &[ev_name.into(), ev_init.into()])
                    {
                        if let Some(p) = prop_obj(scope, global, "NavigateEvent")
                            .and_then(|c| get_prop(scope, c, "prototype"))
                        {
                            ev.set_prototype(scope, p);
                        }
                        let dest = v8::Object::new(scope);
                        if let Some(p) = prop_obj(scope, global, "NavigationDestination")
                            .and_then(|c| get_prop(scope, c, "prototype"))
                        {
                            dest.set_prototype(scope, p);
                        }
                        let hv = v8_str(scope, &u_href);
                        let sdv = v8::Boolean::new(scope, same_doc);
                        for (k, v) in [
                            ("url", hv.into()),
                            ("sameDocument", sdv.into()),
                        ] {
                            let ks = v8_str(scope, k);
                            let _ = dest.define_own_property(
                                scope,
                                ks.into(),
                                v,
                                v8::PropertyAttribute::READ_ONLY,
                            );
                        }
                        let ntv = v8_str(scope, nav_type);
                        let is_hc = crate::webidl::perf::nav_activation::hist_urls_hash_changed(
                            &cur_url, &u_href,
                        );
                        let civ = v8::Boolean::new(scope, can_intercept);
                        let hcv = v8::Boolean::new(scope, is_hc);
                        let ic_flag = v8::Array::new(scope, 1);
                        ic_flag.set_index(scope, 0, fv.into());
                        let ic_ctx = v8::Array::new(scope, 4);
                        ic_ctx.set_index(scope, 0, v8::Integer::new(scope, 4).into());
                        ic_ctx.set_index(scope, 1, v8::Boolean::new(scope, can_intercept).into());
                        ic_ctx.set_index(scope, 2, handlers.into());
                        ic_ctx.set_index(scope, 3, ic_flag.into());
                        let ic_fn = mk_fn(scope, cb_fnav_async, "intercept", 1, ic_ctx.into());
                        let noop_ctx = v8::Array::new(scope, 1);
                        noop_ctx.set_index(scope, 0, v8::Integer::new(scope, 5).into());
                        let noop_fn = mk_fn(scope, cb_fnav_async, "scroll", 0, noop_ctx.into());
                        for (k, v) in [
                            ("navigationType", ntv.into()),
                            ("destination", dest.into()),
                            ("canIntercept", civ.into()),
                            ("userInitiated", fv.into()),
                            ("hashChange", hcv.into()),
                            ("signal", ac_signal),
                            ("intercept", ic_fn.into()),
                            ("scroll", noop_fn.into()),
                        ] {
                            let ks = v8_str(scope, k);
                            let _ = ev.define_own_property(
                                scope,
                                ks.into(),
                                v,
                                v8::PropertyAttribute::READ_ONLY,
                            );
                        }
                        let _ = priv_call(scope, global, b"diting#g:markTrusted", &[ev.into()]);
                        let saved_inc =
                            super::iframe_nav::swap_incumbent_window(scope, global, win.into());
                        let not_prev = call_method(scope, nav_obj, "dispatchEvent", &[ev.into()])
                            .is_none_or(|v| v.boolean_value(scope));
                        super::iframe_nav::restore_incumbent_window(scope, global, saved_inc);
                        prevented = !not_prev;
                        intercepted = ic_flag
                            .get_index(scope, 0)
                            .is_some_and(|v| v.boolean_value(scope));
                        if prevented {
                            let ab_err = crate::webidl::core::convert::new_dom_exception(
                                scope,
                                "Navigation was aborted",
                                "AbortError",
                            );
                            let _ = call_method(scope, ac, "abort", &[ab_err]);
                        } else if intercepted {
                            active_ac = Some(ac);
                        }
                    }
                }
            }
            if prevented {
                rv.set(res_obj.into());
                return None;
            }
            if same_doc || intercepted {
                let _ = fnav_ensure_activation(scope, global, st);
                let from = fnav_current_entry(scope, global, st);
                let idx = prop_u32(scope, hst, "idx").unwrap_or(0);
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
                if let Some(doc) = prop_obj(scope, win, "document") {
                    set_prop(scope, doc, "_url", uv.into());
                    if !intercepted
                        && crate::webidl::perf::nav_activation::hist_urls_hash_changed(
                            &cur_url, &u_href,
                        )
                    {
                        crate::webidl::window::window_shims::loc_scroll_to_fragment_on(
                            scope, global, doc, &u_href, true,
                        );
                    }
                }
                fnav_fire_currententrychange(scope, global, st, Some(nav_type), from);
                if !intercepted {
                    fnav_fire_win_popstate(scope, global, win, nl.into());
                }
                let cur_e = fnav_current_entry(scope, global, st);
                let undef: Local<v8::Value> = v8::undefined(scope).into();
                let _ = res_c.call(scope, undef, &[cur_e]);
                if intercepted {
                    if let Some(ac) = active_ac {
                        st.set_index(scope, 8, ac.into());
                        let proms = v8::Array::new(scope, handlers.length() as i32);
                        let saved_inc =
                            super::iframe_nav::swap_incumbent_window(scope, global, win.into());
                        for i in 0..handlers.length() {
                            if let Some(hfn) = idx_fn(scope, handlers, i) {
                                v8::tc_scope!(let tc, scope);
                                let r = hfn.call(tc, undef, &[]);
                                if tc.has_caught() {
                                    let ex = tc.exception().unwrap_or(undef);
                                    tc.reset();
                                    if let Some(rp) = crate::webidl::streams::streams_qs::p_reject_native(tc, ex) {
                                        proms.set_index(tc, i, rp.into());
                                    }
                                } else {
                                    proms.set_index(tc, i, r.unwrap_or(undef));
                                }
                            }
                        }
                        super::iframe_nav::restore_incumbent_window(scope, global, saved_inc);
                        if let Some(pctor) = prop_obj(scope, global, "Promise") {
                            if let Some(all_p) =
                                call_method(scope, pctor, "all", &[proms.into()]).and_then(as_obj)
                            {
                                let ok_ctx = v8::Array::new(scope, 4);
                                ok_ctx.set_index(scope, 0, v8::Integer::new(scope, 6).into());
                                ok_ctx.set_index(scope, 1, st.into());
                                ok_ctx.set_index(scope, 2, ac.into());
                                ok_ctx.set_index(scope, 3, res_f.into());
                                let ok_cb = mk_fn(scope, cb_fnav_async, "", 0, ok_ctx.into());
                                let er_ctx = v8::Array::new(scope, 4);
                                er_ctx.set_index(scope, 0, v8::Integer::new(scope, 7).into());
                                er_ctx.set_index(scope, 1, st.into());
                                er_ctx.set_index(scope, 2, ac.into());
                                er_ctx.set_index(scope, 3, res_f.into());
                                let er_cb = mk_fn(scope, cb_fnav_async, "", 1, er_ctx.into());
                                let _ = call_method(
                                    scope,
                                    all_p,
                                    "then",
                                    &[ok_cb.into(), er_cb.into()],
                                );
                            }
                        }
                    }
                } else {
                    if let Some(pctor) = prop_obj(scope, global, "Promise") {
                        if let Some(pr_ok) =
                            call_method(scope, pctor, "resolve", &[]).and_then(as_obj)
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
                }
            } else if let Some(iframe_el) = idx_obj(scope, st, 7) {
                set_prop_bool(scope, iframe_el, "_ditingSuppressNextRt", true);
                let uv = v8_str(scope, &u_href);
                let tr = v8::Boolean::new(scope, true);
                let _ = priv_call(
                    scope,
                    global,
                    b"diting#g:loadIframeSrc",
                    &[iframe_el.into(), uv.into(), tr.into()],
                );
            }
            rv.set(res_obj.into());
        }
        2..=4 => {
            let idx = prop_i32(scope, hst, "idx").unwrap_or(0);
            let target_idx = match op {
                2 => {
                    if idx <= 0 {
                        throw_dom_exception(
                            scope,
                            "Failed to execute 'back' on 'Navigation': Cannot go back",
                            "InvalidStateError",
                        );
                        return None;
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
                        return None;
                    }
                    idx + 1
                }
                4 => {
                    let want_key = args.get(0).to_rust_string_lossy(scope);
                    let mut found = -1i32;
                    for i in 0..stack.length() {
                        if let Some(e) = idx_obj(scope, stack, i) {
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
                        return None;
                    }
                    found
                }
                _ => return None,
            };
            let (res_obj, res_c, res_f) = fnav_new_result(scope, global)?;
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
                return None;
            }
            let Some(opts) = as_obj(args.get(0)) else {
                throw_type_error(
                    scope,
                    "Failed to execute 'updateCurrentEntry' on 'Navigation': The provided value is not of type 'NavigationUpdateCurrentEntryOptions'.",
                );
                return None;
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
                return None;
            }
            let cl = crate::webidl::worker::clone_worker::structured_clone_value(scope, global, st_raw)?;
            let _ = fnav_ensure_activation(scope, global, st);
            let idx = prop_u32(scope, hst, "idx").unwrap_or(0);
            if let Some(cur) = idx_obj(scope, stack, idx) {
                let m = fnav_meta_of(scope, global, st, cur);
                set_prop(scope, m, "state", cl);
            }
            let cur_e = fnav_current_entry(scope, global, st);
            fnav_fire_currententrychange(scope, global, st, None, cur_e);
        }
        6 => {
            let (res_obj, _, _) = fnav_new_result(scope, global)?;
            if let Some(iframe_el) = idx_obj(scope, st, 7) {
                set_prop_bool(scope, iframe_el, "_ditingSuppressNextRt", true);
                let cur_url = prop_str_lossy(scope, win, "_url").unwrap_or_default();
                let uv = v8_str(scope, &cur_url);
                let tr = v8::Boolean::new(scope, true);
                let _ = priv_call(
                    scope,
                    global,
                    b"diting#g:loadIframeSrc",
                    &[iframe_el.into(), uv.into(), tr.into()],
                );
            }
            rv.set(res_obj.into());
        }
        _ => {}
    }
});

fn abort_frame_navigation_state(
    scope: &mut v8::PinScope<'_, '_>,
    _global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
) {
    let Some(ac) = idx_obj(scope, st, 8) else {
        return;
    };
    st.set_index(scope, 8, v8::null(scope).into());
    v8::tc_scope!(let tc, scope);
    let err =
        crate::webidl::core::convert::new_dom_exception(tc, "Navigation was aborted", "AbortError");
    let _ = call_method(tc, ac, "abort", &[err]);
    if tc.has_caught() {
        tc.reset();
    }
}

/// Synchronously abort any ongoing intercepted `navigation.navigate()` on an
/// iframe window (e.g. when `iframe.remove()` detaches the browsing context),
/// firing its `NavigateEvent.signal` abort algorithms synchronously.
pub(crate) fn abort_frame_navigation(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) {
    let pk_s = v8_str(scope, "diting.frameNavState");
    let pk = v8::Private::for_api(scope, Some(pk_s));
    let Some(st) = win.get_private(scope, pk).and_then(as_arr) else {
        return;
    };
    abort_frame_navigation_state(scope, global, st);
}

pub(crate) fn frame_nav_notify_history_change(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    nav_type: &str,
    from: Local<'_, v8::Value>,
) {
    let pk_s = v8_str(scope, "diting.frameNavState");
    let pk = v8::Private::for_api(scope, Some(pk_s));
    let Some(st) = win.get_private(scope, pk).and_then(as_arr) else {
        return;
    };
    fnav_fire_currententrychange(scope, global, st, Some(nav_type), from);
}

pub(crate) fn frame_nav_prepare_history_change<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Local<'s, v8::Value> {
    let pk_s = v8_str(scope, "diting.frameNavState");
    let pk = v8::Private::for_api(scope, Some(pk_s));
    let Some(st) = win.get_private(scope, pk).and_then(as_arr) else {
        return v8::null(scope).into();
    };
    let _ = fnav_ensure_activation(scope, global, st);
    fnav_current_entry(scope, global, st)
}

pub(crate) fn make_frame_navigation<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    hist: Local<'_, v8::Object>,
    owner_el: Local<'_, v8::Value>,
) -> Local<'s, v8::Object> {
    let nav = prop_fn(scope, global, "EventTarget")
        .and_then(|c| c.new_instance(scope, &[]))
        .unwrap_or_else(|| v8::Object::new(scope));
    if let Some(p) =
        prop_obj(scope, global, "Navigation").and_then(|c| get_prop(scope, c, "prototype"))
    {
        nav.set_prototype(scope, p);
    }
    let Some(hst) = super::iframe_nav::frame_hist_state(scope, hist) else {
        return nav;
    };
    let st = v8::Array::new(scope, 9);
    let nv = v8::null(scope);
    st.set_index(scope, 0, win.into());
    st.set_index(scope, 1, hst.into());
    st.set_index(scope, 2, nav.into());
    st.set_index(scope, 3, nv.into());
    st.set_index(scope, 4, nv.into());
    st.set_index(scope, 5, nv.into());
    st.set_index(scope, 6, nv.into());
    st.set_index(scope, 7, owner_el);
    st.set_index(scope, 8, nv.into());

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
