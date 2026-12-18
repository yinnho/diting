//! Native CDP popup `window.open` performance/timing/onload wrapper (replaces
//! runtime `v8::Script::compile` in `perf_api_d1n::cb_popups_wrap_open`).

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::finalize_window::{make_native_fn, RawCb};
use super::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_bool, idx_f64, idx_fn, idx_i32, idx_obj, prop_bool,
    prop_f64, prop_fn, prop_obj, set_prop_bool, set_prop_f64, set_prop_str, webidl_cb,
};
use v8::{Local, Name, PropertyDescriptor};

// Popup state array `pst`:
// [0] origin (f64 Number = Date.now())
// [1] marks (Array)
// [2] timing (Object { navigationStart, loadEventStart, loadEventEnd })
// [3] navEntry (Object)
// [4] h (popup handle Object)
// [5] onloadCb (Function | null)
// [6] loadStarted (Boolean)
const PST_ORIGIN: u32 = 0;
const PST_MARKS: u32 = 1;
const PST_TIMING: u32 = 2;
const PST_NAV_ENTRY: u32 = 3;
const PST_HANDLE: u32 = 4;
const PST_ONLOAD: u32 = 5;
const PST_LOAD_STARTED: u32 = 6;

pub(super) fn perf_popup_external_refs() -> [RawCb; 2] {
    [cb_popup_open_wrap, cb_popup_op]
}

fn date_now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

fn mk_popup_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    pst: Local<'_, v8::Array>,
    op: i32,
    name: &str,
    len: i32,
) -> Option<Local<'s, v8::Function>> {
    let data = v8::Array::new(scope, 2);
    data.set_index(scope, 0, pst.into());
    let ov = v8::Integer::new(scope, op);
    data.set_index(scope, 1, ov.into());
    make_native_fn(scope, cb_popup_op, name, len, Some(data.into()))
}

fn def_ro_getter(
    scope: &mut v8::PinScope<'_, '_>,
    target: Local<'_, v8::Object>,
    prop: &str,
    pst: Local<'_, v8::Array>,
    op: i32,
    enumerable: bool,
) {
    if let Some(gf) = mk_popup_cb(scope, pst, op, &format!("get {prop}"), 0) {
        let mut desc = PropertyDescriptor::new_from_get_set(gf.into(), v8::undefined(scope).into());
        desc.set_enumerable(enumerable);
        desc.set_configurable(true);
        let k: Local<Name> = v8_str(scope, prop).into();
        let _ = target.define_property(scope, k, &desc);
    }
}

fn popup_href(scope: &mut v8::PinScope<'_, '_>, h: Local<'_, v8::Object>) -> Option<String> {
    let loc = prop_obj(scope, h, "location")?;
    let hv = get_prop(scope, loc, "href")?;
    if !hv.boolean_value(scope) {
        return None;
    }
    Some(hv.to_rust_string_lossy(scope))
}

fn is_same_origin_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    href: &str,
) -> bool {
    let Some(loc) = prop_obj(scope, global, "location") else {
        return false;
    };
    let Some(loc_href) = get_prop(scope, loc, "href") else {
        return false;
    };
    let Some(loc_origin) = get_prop(scope, loc, "origin") else {
        return false;
    };
    let Some(url_ctor) = prop_fn(scope, global, "URL") else {
        return false;
    };
    let href_v = v8_str(scope, href);
    v8::tc_scope!(let tc, scope);
    let ok = url_ctor
        .new_instance(tc, &[href_v.into(), loc_href])
        .and_then(|u| get_prop(tc, u, "origin"))
        .is_some_and(|uo| uo.strict_equals(loc_origin));
    if tc.has_caught() {
        tc.reset();
        return false;
    }
    ok
}

fn start_popup_load_if_needed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    pst: Local<'_, v8::Array>,
) {
    if idx_bool(scope, pst, PST_LOAD_STARTED) {
        return;
    }
    let Some(h) = idx_obj(scope, pst, PST_HANDLE) else {
        return;
    };
    let Some(href) = popup_href(scope, h) else {
        return;
    };
    if href.is_empty() || href == "about:blank" {
        return;
    }
    if !is_same_origin_url(scope, global, &href) {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    pst.set_index(scope, PST_LOAD_STARTED, tv.into());

    let href_v = v8_str(scope, &href);
    let Some(fetch_p) = call_global(scope, global, "fetch", &[href_v.into()])
        .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
    else {
        return;
    };
    let (Some(on_resp), Some(noop), Some(on_done)) = (
        mk_popup_cb(scope, pst, 11, "", 1),
        mk_popup_cb(scope, pst, 12, "", 0),
        mk_popup_cb(scope, pst, 13, "", 0),
    ) else {
        return;
    };
    if let Some(p2) = fetch_p.then2(scope, on_resp, noop) {
        let _ = p2.then(scope, on_done);
    }
}

// Op table for `cb_popup_op` (data = [pst, op]):
// 0: navEntry.loadEventStart getter
// 1: navEntry.loadEventEnd getter
// 2: navEntry.duration getter
// 3: perf.timeOrigin getter
// 4: perf.timing getter
// 5: perf.now()
// 6: perf.mark(n)
// 7: perf.getEntriesByName(n)
// 8: perf.getEntriesByType(t)
// 9: pdoc.URL getter
// 10: h.onload getter
// 11: fetch(href) onFulfilled -> r.text().catch(noop)
// 12: noop
// 13: load done callback -> fire onload + schedule loadEventEnd
// 14: Promise.resolve().then -> stamp timing.loadEventEnd
// 15: h.onload setter
webidl_cb!(fn cb_popup_op(scope, global, args, mut rv) {
    let Some(cfg) = as_arr(args.data()) else {
        return;
    };
    let Some(pst) = idx_arr(scope, cfg, 0) else {
        return;
    };
    let op = idx_i32(scope, cfg, 1).unwrap_or(-1);
    let origin = idx_f64(scope, pst, PST_ORIGIN).unwrap_or(0.0);
    match op {
        0 => {
            let les = idx_obj(scope, pst, PST_TIMING)
                .and_then(|t| prop_f64(scope, t, "loadEventStart"))
                .unwrap_or(0.0);
            let out = if les > 0.0 {
                (les - origin).max(0.0)
            } else {
                0.0
            };
            rv.set(v8::Number::new(scope, out).into());
        }
        1 => {
            let lee = idx_obj(scope, pst, PST_TIMING)
                .and_then(|t| prop_f64(scope, t, "loadEventEnd"))
                .unwrap_or(0.0);
            let out = if lee > 0.0 {
                (lee - origin).max(0.0)
            } else {
                0.0
            };
            rv.set(v8::Number::new(scope, out).into());
        }
        2 => {
            if let Some(v) = get_prop(scope, args.this(), "loadEventEnd") {
                rv.set(v);
            } else {
                rv.set(v8::Number::new(scope, 0.0).into());
            }
        }
        3 => rv.set(v8::Number::new(scope, origin).into()),
        4 => {
            if let Some(t) = pst.get_index(scope, PST_TIMING) {
                rv.set(t);
            }
        }
        5 => {
            let now = (date_now_ms() - origin).max(0.0);
            rv.set(v8::Number::new(scope, now).into());
        }
        6 => {
            let Some(marks) = idx_arr(scope, pst, PST_MARKS) else {
                return;
            };
            let name = args
                .get(0)
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "undefined".to_string());
            let entry = v8::Object::new(scope);
            set_prop_str(scope, entry, "name", &name);
            set_prop_str(scope, entry, "entryType", "mark");
            set_prop_f64(scope, entry, "startTime", (date_now_ms() - origin).max(0.0));
            set_prop_f64(scope, entry, "duration", 0.0);
            let idx = marks.length();
            marks.set_index(scope, idx, entry.into());
        }
        7 => {
            let out = v8::Array::new(scope, 0);
            let want = args
                .get(0)
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_else(|| "undefined".to_string());
            if let Some(marks) = idx_arr(scope, pst, PST_MARKS) {
                let mut o = 0u32;
                for i in 0..marks.length() {
                    if let Some(m) = idx_obj(scope, marks, i) {
                        if get_prop(scope, m, "name")
                            .map(|v| v.to_rust_string_lossy(scope))
                            .as_deref()
                            == Some(want.as_str())
                        {
                            out.set_index(scope, o, m.into());
                            o += 1;
                        }
                    }
                }
            }
            rv.set(out.into());
        }
        8 => {
            let ty = args
                .get(0)
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            if ty == "navigation" {
                let out = v8::Array::new(scope, 1);
                if let Some(ne) = pst.get_index(scope, PST_NAV_ENTRY) {
                    out.set_index(scope, 0, ne);
                }
                rv.set(out.into());
            } else if ty == "mark" {
                let out = v8::Array::new(scope, 0);
                if let Some(marks) = idx_arr(scope, pst, PST_MARKS) {
                    for i in 0..marks.length() {
                        if let Some(m) = marks.get_index(scope, i) {
                            out.set_index(scope, i, m);
                        }
                    }
                }
                rv.set(out.into());
            } else {
                rv.set(v8::Array::new(scope, 0).into());
            }
        }
        9 => {
            let href = idx_obj(scope, pst, PST_HANDLE)
                .and_then(|h| popup_href(scope, h))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "about:blank".to_string());
            rv.set(v8_str(scope, &href).into());
        }
        10 => {
            if let Some(cb) = pst.get_index(scope, PST_ONLOAD) {
                rv.set(cb);
            } else {
                rv.set_null();
            }
        }
        11 => {
            if let Some(resp) = as_obj(args.get(0)) {
                if let Some(tp) = call_method(scope, resp, "text", &[])
                    .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
                {
                    if let Some(noop) = mk_popup_cb(scope, pst, 12, "", 0) {
                        if let Some(p) = tp.catch(scope, noop) {
                            rv.set(p.into());
                        }
                    }
                }
            }
        }
        12 => {}
        13 => {
            let Some(h) = idx_obj(scope, pst, PST_HANDLE) else {
                return;
            };
            if prop_bool(scope, h, "closed") {
                return;
            }
            let t_start = (origin + 1.0).max(date_now_ms());
            if let Some(timing) = idx_obj(scope, pst, PST_TIMING) {
                set_prop_f64(scope, timing, "loadEventStart", t_start);
                set_prop_f64(scope, timing, "loadEventEnd", 0.0);
            }
            if let Some(cb) = idx_fn(scope, pst, PST_ONLOAD) {
                v8::tc_scope!(let tc, scope);
                if let Some(ev_ctor) = prop_fn(tc, global, "Event") {
                    let lt = v8_str(tc, "load");
                    if let Some(ev) = ev_ctor.new_instance(tc, &[lt.into()]) {
                        let _ = cb.call(tc, h.into(), &[ev.into()]);
                    }
                }
                if tc.has_caught() {
                    tc.reset();
                }
            }
            if let Some(resolver) = v8::PromiseResolver::new(scope) {
                let _ = resolver.resolve(scope, v8::undefined(scope).into());
                let end_cfg = v8::Array::new(scope, 3);
                end_cfg.set_index(scope, 0, pst.into());
                end_cfg.set_index(scope, 1, v8::Integer::new(scope, 14).into());
                end_cfg.set_index(scope, 2, v8::Number::new(scope, t_start).into());
                if let Some(end_cb) =
                    make_native_fn(scope, cb_popup_op, "", 0, Some(end_cfg.into()))
                {
                    let _ = resolver.get_promise(scope).then(scope, end_cb);
                }
            }
        }
        14 => {
            let t_start = idx_f64(scope, cfg, 2).unwrap_or(origin);
            if let Some(timing) = idx_obj(scope, pst, PST_TIMING) {
                set_prop_f64(scope, timing, "loadEventEnd", t_start.max(date_now_ms()));
            }
        }
        15 => {
            let v = args.get(0);
            if v.is_function() {
                pst.set_index(scope, PST_ONLOAD, v);
                start_popup_load_if_needed(scope, global, pst);
            } else {
                let nv = v8::null(scope);
                pst.set_index(scope, PST_ONLOAD, nv.into());
            }
        }
        _ => {}
    }
});

webidl_cb!(fn cb_popup_open_wrap(scope, global, args, mut rv) {
    let Some(orig_open) = as_fn(args.data()) else {
        return;
    };
    let argc = args.length().max(0) as usize;
    let mut call_args = Vec::with_capacity(argc);
    for i in 0..argc {
        call_args.push(args.get(i as i32));
    }
    let Some(h_val) = orig_open.call(scope, args.this().into(), &call_args) else {
        return;
    };
    rv.set(h_val);
    let Some(h) = as_obj(h_val) else {
        return;
    };
    if h.strict_equals(global.into()) || prop_bool(scope, h, "__ditingTimingAttached") {
        return;
    }
    set_prop_bool(scope, h, "__ditingTimingAttached", true);

    let origin = date_now_ms();
    let marks = v8::Array::new(scope, 0);
    let timing = v8::Object::new(scope);
    set_prop_f64(scope, timing, "navigationStart", origin);
    set_prop_f64(scope, timing, "loadEventStart", 0.0);
    set_prop_f64(scope, timing, "loadEventEnd", 0.0);

    let nav_entry = v8::Object::new(scope);
    set_prop_str(scope, nav_entry, "entryType", "navigation");
    set_prop_f64(scope, nav_entry, "startTime", 0.0);

    let pst = v8::Array::new(scope, 7);
    pst.set_index(scope, PST_ORIGIN, v8::Number::new(scope, origin).into());
    pst.set_index(scope, PST_MARKS, marks.into());
    pst.set_index(scope, PST_TIMING, timing.into());
    pst.set_index(scope, PST_NAV_ENTRY, nav_entry.into());
    pst.set_index(scope, PST_HANDLE, h.into());
    pst.set_index(scope, PST_ONLOAD, v8::null(scope).into());
    pst.set_index(scope, PST_LOAD_STARTED, v8::Boolean::new(scope, false).into());

    def_ro_getter(scope, nav_entry, "loadEventStart", pst, 0, true);
    def_ro_getter(scope, nav_entry, "loadEventEnd", pst, 1, true);
    def_ro_getter(scope, nav_entry, "duration", pst, 2, true);

    let perf = v8::Object::new(scope);
    def_ro_getter(scope, perf, "timeOrigin", pst, 3, true);
    def_ro_getter(scope, perf, "timing", pst, 4, true);
    if let Some(f) = mk_popup_cb(scope, pst, 5, "now", 0) {
        set_prop(scope, perf, "now", f.into());
    }
    if let Some(f) = mk_popup_cb(scope, pst, 6, "mark", 1) {
        set_prop(scope, perf, "mark", f.into());
    }
    if let Some(f) = mk_popup_cb(scope, pst, 7, "getEntriesByName", 1) {
        set_prop(scope, perf, "getEntriesByName", f.into());
    }
    if let Some(f) = mk_popup_cb(scope, pst, 8, "getEntriesByType", 1) {
        set_prop(scope, perf, "getEntriesByType", f.into());
    }

    if let Some(arr_ctor) = get_prop(scope, global, "Array") {
        set_prop(scope, h, "Array", arr_ctor);
    }
    set_prop(scope, h, "performance", perf.into());

    let initial_href = popup_href(scope, h)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "about:blank".to_string());
    let same_origin =
        initial_href == "about:blank" || is_same_origin_url(scope, global, &initial_href);
    if same_origin {
        v8::tc_scope!(let tc, scope);
        if let Some(impl_obj) = prop_obj(tc, global, "document")
            .and_then(|d| prop_obj(tc, d, "implementation"))
        {
            let empty_title = v8_str(tc, "");
            if let Some(pdoc) =
                call_method(tc, impl_obj, "createHTMLDocument", &[empty_title.into()])
                    .and_then(as_obj)
            {
                let mut dv_desc = PropertyDescriptor::new_from_value(h.into());
                dv_desc.set_configurable(true);
                let dv_k: Local<Name> = v8_str(tc, "defaultView").into();
                let _ = pdoc.define_property(tc, dv_k, &dv_desc);
                def_ro_getter(tc, pdoc, "URL", pst, 9, false);
                set_prop(tc, h, "document", pdoc.into());
                set_prop(tc, h, "top", h.into());
                set_prop(tc, h, "self", h.into());
                set_prop(tc, h, "window", h.into());
                set_prop(tc, h, "parent", h.into());
                if let Some(loc_origin) = prop_obj(tc, global, "location")
                    .and_then(|l| get_prop(tc, l, "origin"))
                {
                    set_prop(tc, h, "origin", loc_origin);
                }
            }
        }
        if tc.has_caught() {
            tc.reset();
        }
    }

    if let (Some(gf), Some(sf)) = (
        mk_popup_cb(scope, pst, 10, "get onload", 0),
        mk_popup_cb(scope, pst, 15, "set onload", 1),
    ) {
        let mut desc = PropertyDescriptor::new_from_get_set(gf.into(), sf.into());
        desc.set_configurable(true);
        desc.set_enumerable(true);
        let k: Local<Name> = v8_str(scope, "onload").into();
        let _ = h.define_property(scope, k, &desc);
    }
});

pub(super) fn wrap_window_open_for_popups(scope: &mut v8::PinScope<'_, '_>) {
    v8::tc_scope!(let tc, scope);
    let global = tc.get_current_context().global(tc);
    let Some(orig_open) = prop_fn(tc, global, "open") else {
        return;
    };
    if prop_bool(tc, orig_open.into(), "__ditingTimingWrapped") {
        return;
    }
    if let Some(wrapped) = make_native_fn(tc, cb_popup_open_wrap, "open", 3, Some(orig_open.into()))
    {
        set_prop_bool(tc, wrapped.into(), "__ditingTimingWrapped", true);
        set_prop(tc, global, "open", wrapped.into());
    }
    if tc.has_caught() {
        tc.reset();
    }
}
