//! Native CDP popup `window.open` performance/timing/onload wrapper (replaces
//! runtime `v8::Script::compile` in `perf_api_d1n::cb_popups_wrap_open`).

use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, idx_arr, idx_bool, idx_f64, idx_fn, idx_i32, idx_obj, prop_bool,
    prop_f64, prop_fn, prop_obj, set_prop_bool, set_prop_f64, set_prop_str, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use v8::{Local, Name, PropertyDescriptor};

// Popup state array `pst`:
// [0] origin (f64 Number = Date.now())
// [1] marks (Array)
// [2] timing (Object { navigationStart, loadEventStart, loadEventEnd })
// [3] navEntry (Object)
// [4] h (popup handle Object)
// [5] onloadCb (Function | null)
// [6] loadStarted (Boolean)
// [7] auxEl (HTMLIFrameElement | null)
// [8] loadListeners (Array of Function)
// [9] loaded (Boolean)
const PST_ORIGIN: u32 = 0;
const PST_MARKS: u32 = 1;
const PST_TIMING: u32 = 2;
const PST_NAV_ENTRY: u32 = 3;
const PST_HANDLE: u32 = 4;
const PST_ONLOAD: u32 = 5;
const PST_LOAD_STARTED: u32 = 6;
const PST_AUX_EL: u32 = 7;
const PST_LOAD_LISTENERS: u32 = 8;
const PST_LOADED: u32 = 9;

crate::webidl::core::v8_util::ext_refs!(pub(crate) EXTERNAL_REFS => cb_popup_open_wrap, cb_popup_op);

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
        diting_runtime::tc_reset_safe!(tc);
        return false;
    }
    ok
}

fn sync_same_origin_popup_handle(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    h: Local<'_, v8::Object>,
    aux_el: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    if let Some(pdoc) = prop_obj(tc, aux_el, "_iframeDoc") {
        set_prop(tc, h, "document", pdoc.into());
    }
    if let Some(iwin) = prop_obj(tc, aux_el, "_iframeWin") {
        set_prop(tc, iwin, "opener", global.into());
        set_prop(tc, iwin, "top", h.into());
        set_prop(tc, iwin, "parent", h.into());
        set_prop(tc, iwin, "self", h.into());
        set_prop(tc, iwin, "window", h.into());
        for mname in [
            "eval",
            "setTimeout",
            "setInterval",
            "clearTimeout",
            "clearInterval",
        ] {
            if let Some(mfn) = prop_fn(tc, iwin, mname)
                && let Some(bound) = call_method(tc, mfn.into(), "bind", &[iwin.into()])
            {
                set_prop(tc, h, mname, bound);
            }
        }
        for cname in [
            "SharedWorker",
            "Worker",
            "BroadcastChannel",
            "MessageChannel",
        ] {
            if let Some(cval) = get_prop(tc, iwin, cname) {
                set_prop(tc, h, cname, cval);
            }
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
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

    if let Some(aux_el) = idx_obj(scope, pst, PST_AUX_EL) {
        set_prop_bool(scope, h, "__ditingSkipCdpOpen", true);
        if !prop_bool(scope, aux_el, "_ditingPopupLoadWired") {
            set_prop_bool(scope, aux_el, "_ditingPopupLoadWired", true);
            if let Some(on_aux_load) = mk_popup_cb(scope, pst, 20, "", 0) {
                let lv = v8_str(scope, "load");
                let _ = call_method(
                    scope,
                    aux_el,
                    "addEventListener",
                    &[lv.into(), on_aux_load.into()],
                );
            }
        }
        crate::webidl::html::htmlelem_iframe::load_iframe_src_impl(
            scope, global, aux_el, &href, true,
        );
        return;
    }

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
// 16: window.stop()
// 17: same-origin CDP popup close() wrapper -> also close aux iwin (fires pagehide + releases locks/SharedWorkers)
// 18: same-origin CDP popup addEventListener wrapper -> forward to aux iwin (preserving load)
webidl_cb!(fn cb_popup_op(scope, global, args, mut rv) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let pst = idx_arr(scope, cfg, 0)?;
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
            rv.set_double(out);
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
            rv.set_double(out);
        }
        2 => {
            if let Some(v) = get_prop(scope, args.this(), "loadEventEnd") {
                rv.set(v);
            } else {
                rv.set_double(0.0);
            }
        }
        3 => rv.set_double(origin),
        4 => {
            rv_opt(&mut rv, pst.get_index(scope, PST_TIMING));
        }
        5 => {
            let now = (date_now_ms() - origin).max(0.0);
            rv.set_double(now);
        }
        6 => {
            const MAX_POPUP_PERF_MARKS: u32 = 4096;
            let marks = idx_arr(scope, pst, PST_MARKS)?;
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
            if marks.length() >= MAX_POPUP_PERF_MARKS {
                let _ = call_method(scope, marks.into(), "shift", &[]);
            }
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
                    if let Some(m) = idx_obj(scope, marks, i)
                        && get_prop(scope, m, "name")
                            .map(|v| v.to_rust_string_lossy(scope))
                            .as_deref()
                            == Some(want.as_str())
                        {
                            out.set_index(scope, o, m.into());
                            o += 1;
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
            if let Some(resp) = as_obj(args.get(0))
                && let Some(tp) = call_method(scope, resp, "text", &[])
                    .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
                    && let Some(noop) = mk_popup_cb(scope, pst, 12, "", 0) {
                        rv_opt(&mut rv, tp.catch(scope, noop));
                    }
        }
        12 => {}
        13 => {
            let h = idx_obj(scope, pst, PST_HANDLE)?;
            if prop_bool(scope, h, "closed") {
                return None;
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
                    diting_runtime::tc_reset_safe!(tc);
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
        16 => {
            // `window.stop()`: cancel any pending async navigation so transient
            // `about:blank` stays live with its inherited Policy Container.
            let tv = v8::Boolean::new(scope, true);
            pst.set_index(scope, PST_LOAD_STARTED, tv.into());
            if let Some(aux_el) = idx_obj(scope, pst, PST_AUX_EL) {
                let cur_seq = prop_f64(scope, aux_el, "_iframeLoadSeq").unwrap_or(0.0);
                let next_seq = v8::Number::new(scope, cur_seq + 1.0);
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    scope,
                    aux_el,
                    "_iframeLoadSeq",
                    next_seq.into(),
                );
            }
        }
        17 => {
            if let Some(h) = idx_obj(scope, pst, PST_HANDLE) {
                if let Some(nm) = get_prop(scope, h, "name")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .filter(|s| !s.is_empty())
                {
                    let map = crate::webidl::core::v8_util::priv_ensure_map(
                        scope,
                        global,
                        b"diting#g:namedPopups",
                    );
                    let nk = v8_str(scope, &nm);
                    let _ = map.delete(scope, nk.into());
                }
                if let Some(orig_close) = crate::webidl::core::v8_util::priv_get_fn(
                    scope,
                    h,
                    b"diting#origPopupClose",
                ) {
                    let _ = orig_close.call(scope, args.this().into(), &[]);
                }
            }
            if let Some(iwin) = idx_obj(scope, pst, PST_AUX_EL)
                .and_then(|el| prop_obj(scope, el, "_iframeWin"))
                .filter(|w| !prop_bool(scope, *w, "closed"))
            {
                let _ = call_method(scope, iwin, "close", &[]);
            }
        }
        18 => {
            let ty = args.get(0).to_rust_string_lossy(scope);
            if ty == "load" {
                let h_opt = idx_obj(scope, pst, PST_HANDLE);
                let href_opt = h_opt.and_then(|h| popup_href(scope, h));
                let use_aux_load = idx_obj(scope, pst, PST_AUX_EL).is_some()
                    && href_opt.as_deref().is_some_and(|u| {
                        !u.is_empty()
                            && u != "about:blank"
                            && is_same_origin_url(scope, global, u)
                    });
                if use_aux_load {
                    let listener = args.get(1);
                    if listener.is_function() {
                        if idx_bool(scope, pst, PST_LOADED) {
                            if let Some(st) = prop_fn(scope, global, "setTimeout") {
                                let z = v8::Integer::new(scope, 0);
                                let _ = st.call(scope, global.into(), &[listener, z.into()]);
                            }
                        } else if let Some(arr) = idx_arr(scope, pst, PST_LOAD_LISTENERS) {
                            let len = arr.length();
                            arr.set_index(scope, len, listener);
                            start_popup_load_if_needed(scope, global, pst);
                        }
                    }
                    return None;
                }
                if let Some(orig_add) = h_opt.and_then(|h| {
                    crate::webidl::core::v8_util::priv_get_fn(scope, h, b"diting#origPopupAddEv")
                }) {
                    let _ = orig_add.call(scope, args.this().into(), &[args.get(0), args.get(1)]);
                }
            }
            if let Some(iwin) = idx_obj(scope, pst, PST_AUX_EL)
                .and_then(|el| prop_obj(scope, el, "_iframeWin"))
            {
                let et = crate::webidl::iframe::iframe_proxy::event_target_for_iframe_win(
                    scope, global, iwin,
                );
                let mut fwd = Vec::with_capacity(args.length() as usize);
                for i in 0..args.length() {
                    fwd.push(args.get(i));
                }
                let _ = call_method(scope, et, "addEventListener", &fwd);
            }
        }
        19 => {
            // `h.__ditingJsNav(raw)` for `popupHandle.location.href = "javascript:..."`
            if let Some(aux_el) = idx_obj(scope, pst, PST_AUX_EL)
                && let Some(raw_s) = args.get(0).to_string(scope) {
                    let raw = raw_s.to_rust_string_lossy(scope);
                    crate::webidl::perf::js_nav::queue_js_nav(
                        scope,
                        global,
                        &raw,
                        crate::webidl::perf::js_nav::TARGET_IFRAME,
                        Some(aux_el),
                        Some(aux_el),
                    );
                }
        }
        20 => {
            // `aux_el` finished loading a same-origin popup document.
            let h = idx_obj(scope, pst, PST_HANDLE)?;
            if prop_bool(scope, h, "closed") {
                return None;
            }
            if let Some(aux_el) = idx_obj(scope, pst, PST_AUX_EL) {
                sync_same_origin_popup_handle(scope, global, h, aux_el);
            }
            pst.set_index(scope, PST_LOADED, v8::Boolean::new(scope, true).into());
            let t_start = (origin + 1.0).max(date_now_ms());
            if let Some(timing) = idx_obj(scope, pst, PST_TIMING) {
                set_prop_f64(scope, timing, "loadEventStart", t_start);
                set_prop_f64(scope, timing, "loadEventEnd", 0.0);
            }
            let ev_opt = prop_fn(scope, global, "Event").and_then(|ctor| {
                let lt = v8_str(scope, "load");
                ctor.new_instance(scope, &[lt.into()])
            });
            if let Some(cb) = idx_fn(scope, pst, PST_ONLOAD) {
                v8::tc_scope!(let tc, scope);
                if let Some(ev) = ev_opt {
                    let _ = cb.call(tc, h.into(), &[ev.into()]);
                }
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
            if let Some(arr) = idx_arr(scope, pst, PST_LOAD_LISTENERS) {
                let n = arr.length();
                let mut fns = Vec::with_capacity(n as usize);
                for i in 0..n {
                    if let Some(f) = idx_fn(scope, arr, i) {
                        fns.push(f);
                    }
                }
                pst.set_index(scope, PST_LOAD_LISTENERS, v8::Array::new(scope, 0).into());
                for f in fns {
                    v8::tc_scope!(let tc, scope);
                    if let Some(ev) = ev_opt {
                        let _ = f.call(tc, h.into(), &[ev.into()]);
                    }
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                    }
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
        21 | 22 => {
            // Dynamic `removeEventListener` (21) / `dispatchEvent` (22) on current aux iwin.
            if let Some(iwin) = idx_obj(scope, pst, PST_AUX_EL)
                .and_then(|el| prop_obj(scope, el, "_iframeWin"))
            {
                let et = crate::webidl::iframe::iframe_proxy::event_target_for_iframe_win(
                    scope, global, iwin,
                );
                let mname = if op == 21 {
                    "removeEventListener"
                } else {
                    "dispatchEvent"
                };
                let mut fwd = Vec::with_capacity(args.length() as usize);
                for i in 0..args.length() {
                    fwd.push(args.get(i));
                }
                rv_opt(&mut rv, call_method(scope, et, mname, &fwd));
            }
        }
        23 => {
            // `h.postMessage`: forward to in-isolate aux iwin when loaded locally, else CDP handle.
            let h_opt = idx_obj(scope, pst, PST_HANDLE);
            let mut fwd = Vec::with_capacity(args.length() as usize);
            for i in 0..args.length() {
                fwd.push(args.get(i));
            }
            if h_opt.is_some_and(|h| prop_bool(scope, h, "__ditingSkipCdpOpen"))
                && let Some(iwin) = idx_obj(scope, pst, PST_AUX_EL)
                    .and_then(|el| prop_obj(scope, el, "_iframeWin"))
                {
                    let _ = call_method(scope, iwin, "postMessage", &fwd);
                    return None;
                }
            if let Some(orig_pm) = h_opt.and_then(|h| {
                crate::webidl::core::v8_util::priv_get_fn(scope, h, b"diting#origPopupPostMsg")
            }) {
                let _ = orig_pm.call(scope, args.this().into(), &fwd);
            }
        }
        24 => {
            // `h.__ditingAdoptLocal(url)`: adopt a same-origin CDP popup into the
            // opener's in-isolate auxiliary browsing context once live `opener`
            // JS access is observed.
            if idx_bool(scope, pst, PST_LOAD_STARTED) {
                return None;
            }
            let h = idx_obj(scope, pst, PST_HANDLE)?;
            let aux_el = idx_obj(scope, pst, PST_AUX_EL)?;
            let arg_url = args
                .get(0)
                .is_string()
                .then(|| args.get(0).to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty());
            let href = arg_url.or_else(|| popup_href(scope, h))?;
            if href.is_empty() || href == "about:blank" || !is_same_origin_url(scope, global, &href)
            {
                return None;
            }
            pst.set_index(scope, PST_LOAD_STARTED, v8::Boolean::new(scope, true).into());
            set_prop_bool(scope, h, "__ditingSkipCdpOpen", true);
            if !prop_bool(scope, aux_el, "_ditingPopupLoadWired") {
                set_prop_bool(scope, aux_el, "_ditingPopupLoadWired", true);
                if let Some(on_aux_load) = mk_popup_cb(scope, pst, 20, "", 0) {
                    let lv = v8_str(scope, "load");
                    let _ = call_method(
                        scope,
                        aux_el,
                        "addEventListener",
                        &[lv.into(), on_aux_load.into()],
                    );
                }
            }
            crate::webidl::html::htmlelem_iframe::load_iframe_src_impl(
                scope, global, aux_el, &href, true,
            );
        }
        25 => {
            // `h.__ditingLocalNav(url)`: navigate an in-isolate auxiliary popup
            // when `w.location = ...` is assigned from the opener.
            let aux_el = idx_obj(scope, pst, PST_AUX_EL)?;
            let href = args.get(0).to_rust_string_lossy(scope);
            if href.is_empty() {
                return None;
            }
            if !prop_bool(scope, aux_el, "_ditingPopupLoadWired") {
                set_prop_bool(scope, aux_el, "_ditingPopupLoadWired", true);
                if let Some(on_aux_load) = mk_popup_cb(scope, pst, 20, "", 0) {
                    let lv = v8_str(scope, "load");
                    let _ = call_method(
                        scope,
                        aux_el,
                        "addEventListener",
                        &[lv.into(), on_aux_load.into()],
                    );
                }
            }
            crate::webidl::html::htmlelem_iframe::load_iframe_src_impl(
                scope, global, aux_el, &href, true,
            );
        }
        _ => {}
    }
});

/// Create a real in-isolate auxiliary browsing context backed by an off-DOM
/// `<iframe>` (`_IframeDocument` + `_IframeWindow` + inherited CSP Policy
/// Container) so `window.open()` for `about:blank`, `blob:`, `data:`,
/// `javascript:`, and transient same-origin popups share the single-stack
/// browsing context implementation.
pub(crate) fn create_aux_popup_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    name: &str,
    opener_enabled: bool,
    perf_opt: Option<Local<'_, v8::Object>>,
    stop_opt: Option<Local<'_, v8::Function>>,
    cdp_handle_opt: Option<Local<'_, v8::Object>>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    create_aux_popup_window_with_opener(
        scope,
        global,
        None,
        name,
        opener_enabled,
        perf_opt,
        stop_opt,
        cdp_handle_opt,
    )
}

/// FileAPI §8 / Blob URL Partitioning: true when `url` is a `blob:` URL owned
/// by a different storage partition than `opener_win_opt`. Top-level navigation
/// (`window.open` / `<a target="_blank">`) still succeeds, but MUST enforce
/// `noopener` (`window.open` returns `null`, opened document's `window.opener`
/// is `null`).
pub(crate) fn is_cross_partition_blob_nav(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    opener_win_opt: Option<Local<'_, v8::Object>>,
    url: &str,
) -> bool {
    if !url
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"blob:"))
    {
        return false;
    }
    let Some(entry) = crate::worker_bridge::blob_registry_get_any_partition(scope, url) else {
        return false;
    };
    let (co, cp) = crate::webidl::worker::worker_core::context_partition_key_for_win(
        scope,
        global,
        opener_win_opt,
    );
    !crate::worker_bridge::blob_access_allowed(&entry.origin, &entry.partition_key, &co, &cp)
}

/// Handle `iframe.contentWindow.open(url, target, features)` for local schemes
/// (`about:blank`, `blob:`, `data:`), enforcing cross-partition `blob:` `noopener`
/// and explicit `noopener` / `noreferrer` window features.
#[allow(clippy::too_many_arguments)] // Local iframe popup creation carries V8 scope, URL, name, features, and opener metadata
pub(crate) fn open_local_iframe_popup<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    opener: Local<'_, v8::Object>,
    trimmed: &str,
    target: &str,
    features: &str,
    base_url: &str,
) -> Option<Local<'s, v8::Value>> {
    let xp_blob = is_cross_partition_blob_nav(scope, global, Some(opener), trimmed);
    let feat_noopener = features
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .any(|tok| {
            let mut parts = tok.splitn(2, '=');
            let k = parts.next().unwrap_or("").trim().to_ascii_lowercase();
            if k != "noopener" && k != "noreferrer" {
                return false;
            }
            match parts.next() {
                None => true,
                Some(v) => {
                    let vl = v.trim().to_ascii_lowercase();
                    vl.is_empty()
                        || vl == "yes"
                        || vl == "true"
                        || vl.parse::<i32>().is_ok_and(|n| n != 0)
                }
            }
        });
    let noopener = xp_blob || feat_noopener;
    let (aux_el, aux_proxy) = create_aux_popup_window_with_opener(
        scope,
        global,
        Some(opener),
        target,
        !noopener,
        None,
        None,
        None,
    )?;
    if let Some(idoc) = prop_obj(scope, aux_el, "_iframeDoc")
        && !base_url.is_empty()
        && base_url != "about:blank"
    {
        let bv = v8_str(scope, base_url);
        crate::webidl::html::htmlelem_core::def_own_hidden(
            scope,
            idoc,
            "_fallbackBaseUrl",
            bv.into(),
        );
    }
    if !noopener && let Some(iwin) = prop_obj(scope, aux_el, "_iframeWin") {
        set_prop(scope, iwin, "opener", opener.into());
    }
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("blob:") || low.starts_with("data:") {
        crate::webidl::html::htmlelem_iframe::load_iframe_src_impl(
            scope, global, aux_el, trimmed, true,
        );
    }
    if noopener {
        Some(v8::null(scope).into())
    } else {
        Some(aux_proxy.into())
    }
}

#[allow(clippy::too_many_arguments)] // Auxiliary popup window creation carries V8 scope, URL, name, opener, and sandbox flags
pub(crate) fn create_aux_popup_window_with_opener<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    opener_win_opt: Option<Local<'_, v8::Object>>,
    name: &str,
    opener_enabled: bool,
    perf_opt: Option<Local<'_, v8::Object>>,
    stop_opt: Option<Local<'_, v8::Function>>,
    cdp_handle_opt: Option<Local<'_, v8::Object>>,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    let doc = prop_obj(scope, global, "document")?;
    let tag = v8_str(scope, "iframe");
    let aux_el = call_method(scope, doc, "createElement", &[tag.into()]).and_then(as_obj)?;
    let opener_win = opener_win_opt.unwrap_or(global);
    static AUX_SESS_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let sess_id = AUX_SESS_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let sess_v = v8_str(scope, &sess_id.to_string());
    let tv = v8::Boolean::new(scope, true);
    crate::webidl::html::htmlelem_core::def_own_hidden(scope, aux_el, "_isAuxPopup", tv.into());
    crate::webidl::html::htmlelem_core::def_own_hidden(
        scope,
        aux_el,
        "_auxSessionId",
        sess_v.into(),
    );
    crate::webidl::html::htmlelem_core::def_own_hidden(
        scope,
        aux_el,
        "_parentWin",
        opener_win.into(),
    );
    let opener_v: Local<v8::Value> = if opener_enabled {
        opener_win.into()
    } else {
        v8::null(scope).into()
    };
    crate::webidl::html::htmlelem_core::def_own_hidden(scope, aux_el, "_auxOpener", opener_v);
    if !name.is_empty() {
        let nv = v8_str(scope, name);
        crate::webidl::html::htmlelem_core::def_own_hidden(scope, aux_el, "_auxName", nv.into());
    }
    if let Some(perf) = perf_opt {
        crate::webidl::html::htmlelem_core::def_own_hidden(scope, aux_el, "_auxPerf", perf.into());
    }
    if let Some(stop_fn) = stop_opt {
        crate::webidl::html::htmlelem_core::def_own_hidden(
            scope,
            aux_el,
            "_auxStop",
            stop_fn.into(),
        );
    }
    if let Some(ch) = cdp_handle_opt {
        crate::webidl::html::htmlelem_core::def_own_hidden(
            scope,
            aux_el,
            "_cdpPopupHandle",
            ch.into(),
        );
    }
    crate::webidl::html::htmlelem_iframe::build_iframe_doc_win(
        scope,
        global,
        aux_el,
        "<!DOCTYPE html><html><head></head><body></body></html>",
        "about:blank",
        false,
    );
    crate::webidl::security::csp_report::init_iframe_csp_for_el(scope, global, aux_el);
    let aux_proxy =
        crate::webidl::iframe::iframe_proxy::frame_window_face_for(scope, global, aux_el)
            .and_then(as_obj)
            .or_else(|| prop_obj(scope, aux_el, "_iframeWin"))?;
    crate::webidl::html::htmlelem_core::def_own_hidden(
        scope,
        aux_el,
        "_auxPopupReturn",
        aux_proxy.into(),
    );
    if let Some(iwin) = prop_obj(scope, aux_el, "_iframeWin") {
        set_prop(scope, iwin, "top", aux_proxy.into());
        set_prop(scope, iwin, "parent", aux_proxy.into());
        set_prop(scope, iwin, "self", aux_proxy.into());
        set_prop(scope, iwin, "window", aux_proxy.into());
        set_prop_bool(scope, iwin, "__ditingAuxPopup", true);
        set_prop_bool(scope, iwin, "__ditingTimingAttached", true);
        if opener_enabled {
            // HTML §11.2.2: clone opener's current sessionStorage once on initial creation.
            v8::tc_scope!(let tc, scope);
            if let (Some(src_ss), Some(dst_ss)) = (
                prop_obj(tc, opener_win, "sessionStorage"),
                prop_obj(tc, iwin, "sessionStorage"),
            ) {
                let len = get_prop(tc, src_ss, "length")
                    .and_then(|v| v.uint32_value(tc))
                    .unwrap_or(0)
                    .min(4096);
                for i in 0..len {
                    let iv = v8::Integer::new_from_unsigned(tc, i);
                    if let Some(kv) =
                        call_method(tc, src_ss, "key", &[iv.into()]).filter(|v| v.is_string())
                        && let Some(vv) =
                            call_method(tc, src_ss, "getItem", &[kv]).filter(|v| v.is_string())
                    {
                        let _ = call_method(tc, dst_ss, "setItem", &[kv, vv]);
                    }
                }
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
    }
    Some((aux_el, aux_proxy))
}

webidl_cb!(fn cb_popup_open_wrap(scope, global, args, mut rv) -> Option<()> {
    let orig_open = as_fn(args.data())?;
    let argc = args.length().max(0) as usize;
    let mut call_args = Vec::with_capacity(argc);
    for i in 0..argc {
        call_args.push(args.get(i as i32));
    }
    let h_val = orig_open.call(scope, args.this().into(), &call_args)?;
    rv.set(h_val);
    if h_val.is_null() {
        // When `noopener` caused `window.open(blobUrl|dataUrl, ..., 'noopener')`
        // (or `<a href="blob:..." target="_blank">.click()`) to return `null`,
        // still open and navigate the local auxiliary browsing context.
        let raw_u = call_args
            .first()
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let trimmed = raw_u.trim();
        let low = trimmed.to_ascii_lowercase();
        if low.starts_with("blob:") || low.starts_with("data:") {
            let tgt = call_args
                .get(1)
                .filter(|v| !v.is_null_or_undefined())
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let nm = if tgt == "_blank" { "" } else { tgt.as_str() };
            if let Some((aux_el, _)) =
                create_aux_popup_window(scope, global, nm, false, None, None, None)
            {
                crate::webidl::html::htmlelem_iframe::load_iframe_src_impl(
                    scope, global, aux_el, trimmed, true,
                );
            }
        }
        return None;
    }
    let h = as_obj(h_val)?;
    if h.is_proxy()
        || crate::webidl::iframe::iframe_proxy::unwrap_window_proxy_el(scope, global, h).is_some()
        || h.strict_equals(global.into())
        || prop_bool(scope, h, "__ditingAuxPopup")
    {
        return None;
    }
    if prop_bool(scope, h, "__ditingTimingAttached") {
        // Re-navigating an existing (possibly formerly cross-origin) named popup
        // to a local scheme (`about:blank` / `blob:` / `data:`): materialize a
        // fresh in-isolate auxiliary document inheriting the initiator's CSP.
        let nav_raw = call_args
            .first()
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let nav_trim = nav_raw.trim();
        let nav_low = nav_trim.to_ascii_lowercase();
        let is_local_renav = nav_low == "about:blank"
            || nav_low.starts_with("blob:")
            || nav_low.starts_with("data:");
        if is_local_renav {
            let popup_name = get_prop(scope, h, "name")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            v8::tc_scope!(let tc, scope);
            if let Some((aux_el, _)) =
                create_aux_popup_window(tc, global, &popup_name, true, None, None, Some(h))
            {
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    tc,
                    aux_el,
                    "_auxPopupReturn",
                    h.into(),
                );
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    tc,
                    h,
                    "_ditingAuxEl",
                    aux_el.into(),
                );
                if let Some(pdoc) = prop_obj(tc, aux_el, "_iframeDoc") {
                    set_prop(tc, h, "document", pdoc.into());
                }
                if let Some(iwin) = prop_obj(tc, aux_el, "_iframeWin") {
                    set_prop(tc, iwin, "opener", global.into());
                    set_prop(tc, iwin, "top", h.into());
                    set_prop(tc, iwin, "parent", h.into());
                    set_prop(tc, iwin, "self", h.into());
                    set_prop(tc, iwin, "window", h.into());
                    for mname in ["eval", "setTimeout", "setInterval", "clearTimeout", "clearInterval"] {
                        if let Some(mfn) = prop_fn(tc, iwin, mname)
                            && let Some(bound) = call_method(tc, mfn.into(), "bind", &[iwin.into()]) {
                                set_prop(tc, h, mname, bound);
                            }
                    }
                }
                if nav_low.starts_with("blob:") || nav_low.starts_with("data:") {
                    crate::webidl::html::htmlelem_iframe::load_iframe_src_impl(
                        tc, global, aux_el, nav_trim, true,
                    );
                }
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
        return None;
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

    let pst = v8::Array::new(scope, 10);
    pst.set_index(scope, PST_ORIGIN, v8::Number::new(scope, origin).into());
    pst.set_index(scope, PST_MARKS, marks.into());
    pst.set_index(scope, PST_TIMING, timing.into());
    pst.set_index(scope, PST_NAV_ENTRY, nav_entry.into());
    pst.set_index(scope, PST_HANDLE, h.into());
    pst.set_index(scope, PST_ONLOAD, v8::null(scope).into());
    pst.set_index(scope, PST_LOAD_STARTED, v8::Boolean::new(scope, false).into());
    pst.set_index(scope, PST_AUX_EL, v8::null(scope).into());
    pst.set_index(scope, PST_LOAD_LISTENERS, v8::Array::new(scope, 0).into());
    pst.set_index(scope, PST_LOADED, v8::Boolean::new(scope, false).into());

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

    let stop_fn = mk_popup_cb(scope, pst, 16, "stop", 0);
    let initial_href = popup_href(scope, h)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "about:blank".to_string());
    let low_href = initial_href.to_ascii_lowercase();
    let is_local_scheme =
        low_href == "about:blank" || low_href.starts_with("blob:") || low_href.starts_with("data:");
    let popup_name = get_prop(scope, h, "name")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();

    if is_local_scheme {
        let cross_part_blob = is_cross_partition_blob_nav(scope, global, None, &initial_href);
        if let Some((aux_el, aux_proxy)) = create_aux_popup_window(
            scope,
            global,
            &popup_name,
            !cross_part_blob,
            Some(perf),
            stop_fn,
            Some(h),
        ) {
            pst.set_index(scope, PST_AUX_EL, aux_el.into());
            pst.set_index(scope, PST_HANDLE, aux_proxy.into());
            if !popup_name.is_empty() {
                let np_map = crate::webidl::core::v8_util::priv_ensure_map(
                    scope,
                    global,
                    b"diting#g:namedPopups",
                );
                let nk = v8_str(scope, &popup_name);
                let _ = np_map.set(scope, nk.into(), aux_proxy.into());
            }
            let _ = call_method(scope, h, "__ditingReplacePopupHandle", &[aux_proxy.into()]);
            if low_href.starts_with("blob:") || low_href.starts_with("data:") {
                crate::webidl::html::htmlelem_iframe::load_iframe_src_impl(
                    scope,
                    global,
                    aux_el,
                    &initial_href,
                    true,
                );
            }
            if cross_part_blob {
                rv.set_null();
            } else {
                rv.set(aux_proxy.into());
            }
            return None;
        }
    }

    if let Some(et_proto) =
        prop_obj(scope, global, "EventTarget").and_then(|c| prop_obj(scope, c, "prototype"))
    {
        let _ = h.set_prototype(scope, et_proto.into());
    }
    if let Some(sf) = stop_fn {
        set_prop(scope, h, "stop", sf.into());
    }
    if let Some(arr_ctor) = get_prop(scope, global, "Array") {
        set_prop(scope, h, "Array", arr_ctor);
    }
    set_prop(scope, h, "performance", perf.into());

    let same_origin = is_same_origin_url(scope, global, &initial_href);
    if same_origin {
        v8::tc_scope!(let tc, scope);
        if let Some((aux_el, _aux_proxy)) = create_aux_popup_window(
            tc,
            global,
            &popup_name,
            true,
            Some(perf),
            stop_fn,
            Some(h),
        ) {
            pst.set_index(tc, PST_AUX_EL, aux_el.into());
            crate::webidl::html::htmlelem_core::def_own_hidden(
                tc,
                aux_el,
                "_auxPopupReturn",
                h.into(),
            );
            crate::webidl::html::htmlelem_core::def_own_hidden(
                tc,
                h,
                "_ditingAuxEl",
                aux_el.into(),
            );
            if !popup_name.is_empty() {
                let np_map = crate::webidl::core::v8_util::priv_ensure_map(
                    tc,
                    global,
                    b"diting#g:namedPopups",
                );
                let nk = v8_str(tc, &popup_name);
                let _ = np_map.set(tc, nk.into(), h.into());
            }
            if let Some(js_nav_fn) = mk_popup_cb(tc, pst, 19, "__ditingJsNav", 1) {
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    tc,
                    h,
                    "__ditingJsNav",
                    js_nav_fn.into(),
                );
            }
            if let Some(adopt_fn) = mk_popup_cb(tc, pst, 24, "__ditingAdoptLocal", 1) {
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    tc,
                    h,
                    "__ditingAdoptLocal",
                    adopt_fn.into(),
                );
            }
            if let Some(local_nav_fn) = mk_popup_cb(tc, pst, 25, "__ditingLocalNav", 1) {
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    tc,
                    h,
                    "__ditingLocalNav",
                    local_nav_fn.into(),
                );
            }
            if let Some(pdoc) = prop_obj(tc, aux_el, "_iframeDoc") {
                set_prop(tc, h, "document", pdoc.into());
            }
            if let Some(iwin) = prop_obj(tc, aux_el, "_iframeWin") {
                set_prop(tc, iwin, "top", h.into());
                set_prop(tc, iwin, "parent", h.into());
                set_prop(tc, iwin, "self", h.into());
                set_prop(tc, iwin, "window", h.into());
                for mname in ["eval", "setTimeout", "setInterval", "clearTimeout", "clearInterval"] {
                    if let Some(mfn) = prop_fn(tc, iwin, mname)
                        && let Some(bound) = call_method(tc, mfn.into(), "bind", &[iwin.into()]) {
                            set_prop(tc, h, mname, bound);
                        }
                }
                for cname in ["SharedWorker", "Worker", "BroadcastChannel", "MessageChannel"] {
                    if let Some(cval) = get_prop(tc, iwin, cname) {
                        set_prop(tc, h, cname, cval);
                    }
                }
                if let Some(orig_close) = prop_fn(tc, h, "close") {
                    crate::webidl::core::v8_util::priv_set(
                        tc,
                        h,
                        b"diting#origPopupClose",
                        orig_close.into(),
                    );
                    if let Some(w_close) = mk_popup_cb(tc, pst, 17, "close", 0) {
                        set_prop(tc, h, "close", w_close.into());
                    }
                }
                if let Some(orig_add) = prop_fn(tc, h, "addEventListener") {
                    crate::webidl::core::v8_util::priv_set(
                        tc,
                        h,
                        b"diting#origPopupAddEv",
                        orig_add.into(),
                    );
                    if let Some(w_add) = mk_popup_cb(tc, pst, 18, "addEventListener", 2) {
                        set_prop(tc, h, "addEventListener", w_add.into());
                    }
                }
                if let Some(w_rm) = mk_popup_cb(tc, pst, 21, "removeEventListener", 2) {
                    set_prop(tc, h, "removeEventListener", w_rm.into());
                }
                if let Some(w_disp) = mk_popup_cb(tc, pst, 22, "dispatchEvent", 1) {
                    set_prop(tc, h, "dispatchEvent", w_disp.into());
                }
                if let Some(orig_pm) = prop_fn(tc, h, "postMessage") {
                    crate::webidl::core::v8_util::priv_set(
                        tc,
                        h,
                        b"diting#origPopupPostMsg",
                        orig_pm.into(),
                    );
                    if let Some(w_pm) = mk_popup_cb(tc, pst, 23, "postMessage", 2) {
                        set_prop(tc, h, "postMessage", w_pm.into());
                    }
                }
            }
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
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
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

pub(crate) fn wrap_window_open_for_popups(scope: &mut v8::PinScope<'_, '_>) {
    v8::tc_scope!(let tc, scope);
    let global = tc.get_current_context().global(tc);
    let Some(orig_open) = prop_fn(tc, global, "open") else {
        return;
    };
    if prop_bool(tc, orig_open.into(), "__ditingTimingWrapped") {
        return;
    }
    if let Some(wrapped) = make_native_fn(tc, cb_popup_open_wrap, "open", 0, Some(orig_open.into()))
    {
        set_prop_bool(tc, wrapped.into(), "__ditingTimingWrapped", true);
        set_prop(tc, global, "open", wrapped.into());
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}
