//! Native iframe browsing-context registry, frame events,
//! numeric `window[idx]` indexing, `srcdoc`/fetched frame script runner,
//! and removal pruning.
//!
//! Replaces: `iframe_registry.js`

use crate::webidl::core::v8_util::{priv_call, priv_get, priv_set};
use v8::{self, Local, PropertyAttribute};

use super::iframe_module::cb_iframe_mod_step;
use super::iframe_runner::cb_run_srcdoc_cb;
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::dom::dom_wrap_sel::mk_fn;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::window::tail_dom_canvas::alloc_patch_slot;

crate::webidl::core::v8_util::ext_refs!(=>
    cb_emit_frame_event, cb_find_iframe_by_id, cb_list_frames, cb_frame_idx_get,
    cb_register_iframe, cb_register_iframes_in, cb_prune_removed_frames, cb_dispatch_page_unload,
    cb_run_srcdoc_cb, cb_iframe_mod_step, cb_iframe_vp_v2, cb_iframe_box_v2,
    cb_iframe_mql_matches_get,
);

// Shared state slot layout (Array len 4):
// 0: _iframeRegistry Array
// 1: _frameRegs Set (contains _iframeRegistry and per-frame child arrays)
// 2: _framesById Map (frameId -> iframeEl)
// 3: _OPS Object (Deno.core.ops captured at install time)

pub(crate) use crate::webidl::core::v8_util::read_slot_arr as ir_state;

fn frame_id_of(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    if let Some(n) = crate::dom_wrapper::dom_node_nid(scope, el) {
        format!("iframe-{n}")
    } else if let Some(nid) = crate::dom_wrapper::dom_node_nid_opt(scope, el) {
        format!("iframe-{}", nid.to_rust_string_lossy(scope))
    } else {
        String::new()
    }
}

fn parent_frame_id_of(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> String {
    let Some(pw) = prop_obj(scope, el, "_parentWin") else {
        return String::new();
    };
    if pw.strict_equals(global.into()) {
        return String::new();
    }
    if let Some(fe) = prop_obj(scope, pw, "frameElement") {
        return frame_id_of(scope, fe);
    }
    String::new()
}

fn raw_frame_src_attr(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> Option<String> {
    if !get_prop(scope, el, "getAttribute").is_some_and(|v| v.is_function()) {
        return None;
    }
    let is_obj = get_prop(scope, el, "localName")
        .or_else(|| get_prop(scope, el, "tagName"))
        .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("object"));
    let attr = v8_str(scope, if is_obj { "data" } else { "src" });
    call_method(scope, el, "getAttribute", &[attr.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
}

fn compute_planned_nav(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> (bool, bool) {
    if get_prop(scope, el, "hasAttribute").is_some_and(|v| v.is_function()) {
        let sd = v8_str(scope, "srcdoc");
        if call_method(scope, el, "hasAttribute", &[sd.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
            return (true, false);
        }
    }
    let Some(raw) = raw_frame_src_attr(scope, el) else {
        return (false, false);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
        return (false, false);
    }
    if !frame_load_allowed(scope, global, el, trimmed) {
        return (false, true);
    }
    (true, false)
}

fn iframe_url_and_name(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> (String, String) {
    let doc_url = crate::webidl::core::v8_util::priv_get_obj(scope, el, b"diting#iframeDoc")
        .or_else(|| prop_obj(scope, el, "_iframeDoc"))
        .and_then(|d| {
            priv_get(scope, d, b"diting#iframeUrl").or_else(|| get_prop(scope, d, "_url"))
        })
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope));
    let url = doc_url
        .or_else(|| {
            get_prop(scope, el, "_iframeLoadUrl")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .or_else(|| {
            let raw = raw_frame_src_attr(scope, el)?;
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("about:blank") {
                return None;
            }
            get_prop(scope, el, "src")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .or(Some(trimmed.to_string()))
        })
        .unwrap_or_else(|| "about:blank".to_string());
    let name = if get_prop(scope, el, "getAttribute").is_some_and(|v| v.is_function()) {
        let ns = v8_str(scope, "name");
        call_method(scope, el, "getAttribute", &[ns.into()])
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default()
    } else {
        String::new()
    };
    (url, name)
}

fn inflight_iframes_count(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> i32 {
    priv_get(scope, global, b"diting#g:inflightIframes")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0)
        .max(0)
}

fn emit_frame_event_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    kind: &str,
    el: Local<'_, v8::Object>,
) {
    let fid = frame_id_of(scope, el);
    if fid.is_empty() {
        return;
    }
    let (url, name) = iframe_url_and_name(scope, el);
    let pfid = parent_frame_id_of(scope, global, el);
    let payload = v8::Object::new(scope);
    let kv = v8_str(scope, kind);
    let fv = v8_str(scope, &fid);
    let pfv = v8_str(scope, &pfid);
    let uv = v8_str(scope, &url);
    let nv = v8_str(scope, &name);
    set_prop(scope, payload, "kind", kv.into());
    set_prop(scope, payload, "frameId", fv.into());
    set_prop(scope, payload, "parentFrameId", pfv.into());
    set_prop(scope, payload, "url", uv.into());
    set_prop(scope, payload, "name", nv.into());
    if let Some(pv) = get_prop(scope, el, "_iframePlannedNav").filter(|v| v.is_boolean()) {
        set_prop(scope, payload, "planned", pv);
    }
    if prop_bool(scope, el, "_iframeAncestorBlocked") {
        let bv = v8::Boolean::new(scope, true);
        set_prop(scope, payload, "blocked", bv.into());
    }
    let inf_cnt = inflight_iframes_count(scope, global);
    let inf = v8::Integer::new(scope, inf_cnt);
    set_prop(scope, payload, "inflight", inf.into());
    v8::tc_scope!(let tc, scope);
    if let Some(json) = v8::json::stringify(tc, payload.into())
        && let Some(ops) = crate::webidl::core::v8_util::ops_obj(tc, global)
    {
        let dl = v8_str(tc, "debug");
        let msg = format!("\x00__diting_frame__:{}", json.to_rust_string_lossy(tc));
        let mv = v8_str(tc, &msg);
        let _ = call_method(tc, ops, "op_console_msg", &[dl.into(), mv.into()]);
    }
}

webidl_cb!(fn cb_emit_frame_event(scope, args) -> Option<()> {
    let kind = args.get(0).to_rust_string_lossy(scope);
    let el = as_obj(args.get(1))?;
    let global = scope.get_current_context().global(scope);
    emit_frame_event_impl(scope, global, &kind, el);
});

webidl_cb!(fn cb_find_iframe_by_id(scope, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let fid_s = if args.get(0).boolean_value(scope) {
        args.get(0).to_rust_string_lossy(scope)
    } else {
        String::new()
    };
    let fk = v8_str(scope, &fid_s);
    if let Some(map) = ir_state(scope, global, slot)
        .and_then(|s| s.get_index(scope, 2))
        .and_then(as_map)
        && let Some(el) = map.get(scope, fk.into()).filter(|v| !v.is_undefined()) {
            rv.set(el);
            return;
        }
    rv.set_null();
});

webidl_cb!(fn cb_list_frames(scope, args, mut rv) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if args.get(0).is_string() && args.get(0).to_rust_string_lossy(scope) == "inflight" {
        rv.set_int32(inflight_iframes_count(scope, global));
        return;
    }
    let out = v8::Array::new(scope, 0);
    let Some(map) = ir_state(scope, global, slot)
        .and_then(|s| s.get_index(scope, 2))
        .and_then(as_map)
    else {
        rv.set(out.into());
        return;
    };
    let flat = map.as_array(scope);
    let mut oi = 0u32;
    let mut i = 0u32;
    while i + 1 < flat.length() {
        let fid_v = flat.get_index(scope, i);
        let el_v = idx_obj(scope, flat, i + 1);
        if let (Some(fv), Some(el)) = (fid_v, el_v) {
            let (url, name) = iframe_url_and_name(scope, el);
            let pfid = parent_frame_id_of(scope, global, el);
            let item = v8::Object::new(scope);
            let pfv = v8_str(scope, &pfid);
            let uv = v8_str(scope, &url);
            let nv = v8_str(scope, &name);
            set_prop(scope, item, "frameId", fv);
            set_prop(scope, item, "parentFrameId", pfv.into());
            set_prop(scope, item, "url", uv.into());
            set_prop(scope, item, "name", nv.into());
            out.set_index(scope, oi, item.into());
            oi += 1;
        }
        i += 2;
    }
    rv.set(out.into());
});

webidl_cb!(fn cb_frame_idx_get(scope, args, mut rv) {
    let Some(el) = as_obj(args.data()) else {
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    if crate::webidl::core::v8_util::priv_get_obj(scope, el, b"diting#iframeWin").is_none()
        && get_prop(scope, el, "_iframeWin").is_none_or(|v| !v.boolean_value(scope))
    {
        let _ = get_prop(scope, el, "contentWindow");
    }
    if let Some(w) = super::iframe_proxy::frame_window_face_for(scope, global, el) {
        rv.set(w);
        return;
    }
    if let Some(w) = get_prop(scope, el, "_iframeWin").filter(|v| v.boolean_value(scope)) {
        rv.set(w);
    } else {
        rv.set_null();
    }
});

fn define_frame_index<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    host: Local<'_, v8::Object>,
    idx: u32,
    el: Local<'s, v8::Object>,
) {
    let gf = mk_fn(scope, cb_frame_idx_get, "get", 0, el.into());
    let mut desc = v8::PropertyDescriptor::new_from_get_set(gf.into(), v8::undefined(scope).into());
    desc.set_configurable(true);
    desc.set_enumerable(false);
    let k = v8_str(scope, &idx.to_string());
    let _ = host.define_property(scope, k.into(), &desc);
}

fn aux_popup_face_of<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    host: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let fe = prop_obj(scope, host, "_iframeEl")?;
    let face = prop_obj(scope, fe, "_auxPopupReturn")?;
    (!face.strict_equals(host.into())).then_some(face)
}

fn reindex_frames_on(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    host: Local<'_, v8::Object>,
    reg: Local<'_, v8::Array>,
) {
    let mut i = reg.length();
    loop {
        let k = v8_str(scope, &i.to_string());
        if !host.has_own_property(scope, k.into()).unwrap_or(false) {
            break;
        }
        {
            v8::tc_scope!(let tc, scope);
            let _ = host.delete_index(tc, i);
        }
        i += 1;
    }
    for j in 0..reg.length() {
        if let Some(el) = idx_obj(scope, reg, j) {
            define_frame_index(scope, global, host, j, el);
        }
    }
    let len_v = v8::Integer::new_from_unsigned(scope, reg.length());
    set_prop(scope, host, "length", len_v.into());
}

fn reindex_frames(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    host: Local<'_, v8::Object>,
    reg: Local<'_, v8::Array>,
) {
    reindex_frames_on(scope, global, host, reg);
    if let Some(face) = aux_popup_face_of(scope, host) {
        reindex_frames_on(scope, global, face, reg);
    }
}

fn register_iframe_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    el: Local<'s, v8::Object>,
    host_win: Option<Local<'_, v8::Object>>,
) {
    if prop_bool(scope, el, "_iframeRegistered") {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    crate::webidl::html::htmlelem_core::def_own_hidden(scope, el, "_iframeRegistered", tv.into());
    let Some(st) = ir_state(scope, global, slot) else {
        return;
    };
    let host = host_win.unwrap_or(global);
    let reg = if host.strict_equals(global.into()) {
        idx_arr(scope, st, 0)
    } else if let Some(existing) = prop_arr(scope, host, "__ditingFrames") {
        Some(existing)
    } else {
        let fresh = v8::Array::new(scope, 0);
        if let Some(oc) = prop_obj(scope, global, "Object") {
            let desc = v8::Object::new(scope);
            let fl = v8::Boolean::new(scope, false);
            set_prop(scope, desc, "value", fresh.into());
            set_prop(scope, desc, "writable", tv.into());
            set_prop(scope, desc, "enumerable", fl.into());
            set_prop(scope, desc, "configurable", tv.into());
            let ks = v8_str(scope, "__ditingFrames");
            let _ = call_method(
                scope,
                oc,
                "defineProperty",
                &[host.into(), ks.into(), desc.into()],
            );
        }
        if let Some(fregs) = idx_set(scope, st, 1) {
            let _ = fregs.add(scope, fresh.into());
        }
        Some(fresh)
    };
    let Some(reg) = reg else {
        return;
    };
    crate::webidl::html::htmlelem_core::def_own_hidden(scope, el, "_parentWin", host.into());
    let (planned_nav, ancestor_blocked) = compute_planned_nav(scope, global, el);
    let pv = v8::Boolean::new(scope, planned_nav);
    crate::webidl::html::htmlelem_core::def_own_hidden(scope, el, "_iframePlannedNav", pv.into());
    let abv = v8::Boolean::new(scope, ancestor_blocked);
    crate::webidl::html::htmlelem_core::def_own_hidden(
        scope,
        el,
        "_iframeAncestorBlocked",
        abv.into(),
    );
    let idx = reg.length();
    reg.set_index(scope, idx, el.into());
    let el_nid = crate::dom_wrapper::dom_node_nid(scope, el).filter(|&n| n >= 0);
    super::iframe_context::set_registered_frame_nid(scope, el_nid, true);
    let fid = frame_id_of(scope, el);
    if !fid.is_empty()
        && let Some(map) = idx_map(scope, st, 2)
    {
        let fv = v8_str(scope, &fid);
        let _ = map.set(scope, fv.into(), el.into());
    }
    let len_v = v8::Integer::new_from_unsigned(scope, reg.length());
    set_prop(scope, host, "length", len_v.into());
    define_frame_index(scope, global, host, idx, el);
    if let Some(face) = aux_popup_face_of(scope, host) {
        set_prop(scope, face, "length", len_v.into());
        define_frame_index(scope, global, face, idx, el);
    }
    if !host.strict_equals(global.into()) {
        let (_, nm) = iframe_url_and_name(scope, el);
        if !nm.is_empty() {
            let nk = v8_str(scope, &nm);
            if !host.has_own_property(scope, nk.into()).unwrap_or(true)
                && let Some(oc) = prop_obj(scope, global, "Object")
            {
                let gf = mk_fn(scope, cb_frame_idx_get, "get", 0, el.into());
                let desc = v8::Object::new(scope);
                let tv = v8::Boolean::new(scope, true);
                let fl = v8::Boolean::new(scope, false);
                set_prop(scope, desc, "get", gf.into());
                set_prop(scope, desc, "configurable", tv.into());
                set_prop(scope, desc, "enumerable", fl.into());
                let _ = call_method(
                    scope,
                    oc,
                    "defineProperty",
                    &[host.into(), nk.into(), desc.into()],
                );
            }
        }
    }
    if priv_get(scope, global, b"diting#g:frameEvent").is_some_and(|v| v.is_function()) {
        let ak = v8_str(scope, "attached");
        v8::tc_scope!(let tc, scope);
        let _ = priv_call(tc, global, b"diting#g:frameEvent", &[ak.into(), el.into()]);
    }
}

pub(crate) fn frame_load_allowed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    f: Local<'_, v8::Object>,
    url: &str,
) -> bool {
    let mut abs = url.to_string();
    {
        v8::tc_scope!(let tc, scope);
        let parent_base = prop_obj(tc, f, "_parentWin")
            .filter(|pw| !pw.strict_equals(global.into()))
            .and_then(|pw| {
                prop_obj(tc, pw, "document")
                    .and_then(|d| get_prop(tc, d, "baseURI"))
                    .filter(|v| v.is_string() && v.boolean_value(tc))
                    .or_else(|| {
                        prop_obj(tc, pw, "location")
                            .and_then(|l| get_prop(tc, l, "href"))
                            .filter(|v| v.is_string() && v.boolean_value(tc))
                    })
            })
            .or_else(|| get_prop(tc, f, "baseURI").filter(|v| v.is_string() && v.boolean_value(tc)))
            .or_else(|| call_global(tc, global, "_docBase", &[]));
        if let (Some(uct), Some(base)) = (prop_fn(tc, global, "URL"), parent_base) {
            let uv = v8_str(tc, url);
            if let Some(u) = uct.new_instance(tc, &[uv.into(), base])
                && let Some(h) = get_prop(tc, u, "href")
            {
                abs = h.to_rust_string_lossy(tc);
            }
        }
    }
    let abs_stripped = abs.split('#').next().unwrap_or("");
    let mut depth = 0u32;
    let mut matches = 0u32;
    let mut cur = prop_obj(scope, f, "_parentWin");
    while let Some(w) = cur {
        depth += 1;
        if depth > 8 {
            return false;
        }
        if !abs_stripped.is_empty()
            && let Some(href) = prop_obj(scope, w, "location")
                .and_then(|l| get_prop(scope, l, "href"))
                .map(|v| v.to_rust_string_lossy(scope))
            && href.split('#').next().unwrap_or("") == abs_stripped
        {
            matches += 1;
            if matches >= 2 {
                return false;
            }
        }
        if w.strict_equals(global.into()) {
            break;
        }
        cur = super::iframe_nav::frame_el_of_win(scope, w)
            .and_then(|fe| prop_obj(scope, fe, "_parentWin"));
    }
    true
}

pub(crate) fn attach_frame_to<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    f: Local<'s, v8::Object>,
    host: Local<'_, v8::Object>,
) {
    register_iframe_impl(scope, global, slot, f, Some(host));
    let sd_k = v8_str(scope, "srcdoc");
    if call_method(scope, f, "hasAttribute", &[sd_k.into()]).is_some_and(|v| v.boolean_value(scope))
    {
        let u = v8_str(scope, "about:srcdoc");
        let _ = priv_call(
            scope,
            global,
            b"diting#g:loadIframeSrc",
            &[f.into(), u.into()],
        );
        return;
    }
    let src_k = v8_str(scope, "src");
    let s = call_method(scope, f, "getAttribute", &[src_k.into()])
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope));
    if let Some(src_s) = s.filter(|s| {
        let t = s.trim();
        !t.is_empty() && !t.eq_ignore_ascii_case("about:blank")
    }) {
        if frame_load_allowed(scope, global, f, &src_s) {
            let sv = v8_str(scope, &src_s);
            let _ = priv_call(
                scope,
                global,
                b"diting#g:loadIframeSrc",
                &[f.into(), sv.into()],
            );
        }
    } else {
        let _ = call_global(scope, global, "__iframeBlankLoad", &[f.into()]);
    }
}

webidl_cb!(fn cb_register_iframe(scope, args) -> Option<()> {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let el = as_obj(args.get(0))?;
    let host = as_obj(args.get(1));
    let global = scope.get_current_context().global(scope);
    register_iframe_impl(scope, global, slot, el, host);
});

webidl_cb!(fn cb_register_iframes_in(scope, args) -> Option<()> {
    let node = as_obj(args.get(0))?;
    if !get_prop(scope, node, "querySelectorAll").is_some_and(|v| v.is_function()) {
        return None;
    }
    let scan = as_obj(args.get(1))?;
    let f_arr = prop_arr(scope, scan, "f")?;
    if f_arr.length() == 0 {
        return None;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let mut host = Some(global);
    let scan_c = prop_bool(scope, scan, "c");
    if !scan_c
        && !call_global(scope, global, "_nodeInDocument", &[node.into()])
            .is_some_and(|v| v.boolean_value(scope))
    {
        host = None;
        let mut cur = Some(node);
        while let Some(n) = cur {
            if prop_bool(scope, n, "_isIframeDocRoot") {
                host = prop_obj(scope, n, "_ownerDoc")
                    .and_then(|d| get_prop(scope, d, "_iframeEl"))
                    .and_then(as_obj)
                    .and_then(|ie| get_prop(scope, ie, "_iframeWin"))
                    .and_then(as_obj);
                break;
            }
            cur = prop_obj(scope, n, "parentNode");
        }
    }
    let host_win = host?;
    let mut frames = Vec::with_capacity(f_arr.length() as usize);
    for i in 0..f_arr.length() {
        if let Some(nid_v) = f_arr.get_index(scope, i) {
            let nid = nid_v.number_value(scope).unwrap_or(f64::NAN);
            let nv = v8::Number::new(scope, nid);
            if let Some(f) = crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, nv.into()) {
                frames.push(f);
            }
        }
    }
    for f in frames {
        attach_frame_to(scope, global, slot, f, host_win);
    }
});

/// Pure-Rust O(1) / O(k * depth) check whether any registered `<iframe>`/`<frame>`
/// lives inside the removed subtree `root_nid` (or in `removed_eids`).
/// Returns `false` in O(1) without touching V8 or `DomTree` when no frames are
/// registered, or in ~1 integer compare when `removed_eids` is small (`<= 32`),
/// or by walking UP from each registered frame's `NodeId` (~3 hops to root).
pub(crate) fn any_registered_frame_in_removed_subtree(
    scope: &v8::PinScope<'_, '_>,
    root_nid: Option<i32>,
    removed_eids: Option<&[i32]>,
) -> bool {
    let mut stack_nids = [0i32; 8];
    let mut overflow_nids: Vec<i32> = Vec::new();
    let (count, non_nid, fast_hit) =
        match super::iframe_context::with_registered_frames_fast(scope, |nids, non_nid| {
            if nids.is_empty() && non_nid == 0 {
                return (0usize, 0u32, Some(false));
            }
            if non_nid > 0 {
                return (0usize, non_nid, Some(true));
            }
            if let Some(eids) = removed_eids {
                if eids.is_empty() {
                    return (0usize, 0u32, Some(false));
                }
                if eids.len() <= 32 {
                    return (
                        0usize,
                        0u32,
                        Some(nids.iter().any(|fnid| eids.contains(fnid))),
                    );
                }
            }
            let len = nids.len();
            if len <= stack_nids.len() {
                stack_nids[..len].copy_from_slice(nids);
            } else {
                overflow_nids.extend_from_slice(nids);
            }
            (len, 0u32, None)
        }) {
            Some(v) => v,
            None => return false,
        };
    if let Some(hit) = fast_hit {
        return hit;
    }
    let _ = non_nid;
    let fnids: &[i32] = if count <= stack_nids.len() {
        &stack_nids[..count]
    } else {
        &overflow_nids
    };
    let Some(rnid) = root_nid.filter(|&n| n >= 0) else {
        return match removed_eids {
            Some(eids) => fnids.iter().any(|fnid| eids.contains(fnid)),
            None => true,
        };
    };
    if fnids.contains(&rnid) {
        return true;
    }
    let target = diting_dom::NodeId::new(rnid as u32);
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let view = h.0.read_view();
        let doc_id = view.document();
        let has_shadow = view.has_shadow_roots();
        for &fnid in fnids {
            let mut cur = diting_dom::NodeId::new(fnid as u32);
            let mut exceeded = true;
            for _ in 0..256 {
                if cur == target {
                    return true;
                }
                if cur == doc_id {
                    exceeded = false;
                    break;
                }
                let Some(node) = view.get(cur) else {
                    exceeded = false;
                    break;
                };
                if let Some(p) = node.parent {
                    cur = p;
                    continue;
                }
                if has_shadow && let Some(host) = view.shadow_host(cur) {
                    cur = host;
                    continue;
                }
                exceeded = false;
                break;
            }
            if exceeded && removed_eids.is_none_or(|eids| eids.contains(&fnid)) {
                return true;
            }
        }
        false
    })
    .unwrap_or(true)
}

/// Direct Rust entry point for pruning removed frames (avoids `priv_call` FFI).
pub(crate) fn prune_removed_frames_direct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    sr_arr: Option<Local<'_, v8::Array>>,
    scan: Local<'_, v8::Object>,
) {
    let Some(st) = sr_arr.and_then(|a| idx_arr(scope, a, 5)).or_else(|| {
        crate::webidl::dom::domcore_node::sr_slot_arr(scope, global)
            .and_then(|a| idx_arr(scope, a, 5))
    }) else {
        return;
    };
    let Some(e_arr) = prop_arr(scope, scan, "e") else {
        return;
    };
    prune_removed_frames_impl(scope, global, st, e_arr);
}

fn prune_removed_frames_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Array>,
    e_arr: Local<'_, v8::Array>,
) {
    let e_len = e_arr.length();
    if e_len == 0 {
        return;
    }
    // Fast Rust pre-filter: skip `fregs.as_array()` and `gone` set allocation
    // whenever no registered frame's NodeId appears in `e_arr`.
    let mut stack_fnids = [0i32; 8];
    let mut over_fnids: Vec<i32> = Vec::new();
    let precheck = super::iframe_context::with_registered_frames_fast(scope, |nids, non_nid| {
        if nids.is_empty() && non_nid == 0 {
            return (0usize, true, false);
        }
        if non_nid > 0 {
            return (0usize, false, true);
        }
        let len = nids.len();
        if len <= stack_fnids.len() {
            stack_fnids[..len].copy_from_slice(nids);
        } else {
            over_fnids.extend_from_slice(nids);
        }
        (len, false, false)
    });
    let mut gone_nids: Vec<i32> = Vec::new();
    let mut gone_set_opt: Option<std::collections::HashSet<i32>> = None;
    let mut has_non_int_e = false;
    let mut collect_e = |sc: &mut v8::PinScope<'_, '_>, filter_fnids: Option<&[i32]>| -> bool {
        let mut matched = filter_fnids.is_none();
        if e_len <= 32 {
            gone_nids.reserve(e_len as usize);
            for i in 0..e_len {
                if let Some(v) = e_arr.get_index(sc, i) {
                    if let Some(n) = v.int32_value(sc) {
                        if filter_fnids.is_some_and(|f| f.contains(&n)) {
                            matched = true;
                        }
                        gone_nids.push(n);
                    } else {
                        has_non_int_e = true;
                        matched = true;
                        break;
                    }
                }
            }
        } else {
            let mut hs = std::collections::HashSet::with_capacity(e_len as usize);
            for i in 0..e_len {
                if let Some(v) = e_arr.get_index(sc, i) {
                    if let Some(n) = v.int32_value(sc) {
                        if filter_fnids.is_some_and(|f| f.contains(&n)) {
                            matched = true;
                        }
                        hs.insert(n);
                    } else {
                        has_non_int_e = true;
                        matched = true;
                        break;
                    }
                }
            }
            if !has_non_int_e {
                gone_set_opt = Some(hs);
            }
        }
        matched
    };
    match precheck {
        Some((_, true, _)) => {
            if !has_registered_frames_in_state(scope, st) {
                return;
            }
            let _ = collect_e(scope, None);
        }
        Some((count, false, false)) if count > 0 => {
            let fnids: &[i32] = if count <= stack_fnids.len() {
                &stack_fnids[..count]
            } else {
                &over_fnids
            };
            if !collect_e(scope, Some(fnids)) {
                return;
            }
        }
        _ => {
            let _ = collect_e(scope, None);
        }
    }

    let (Some(fregs), Some(by_id)) = (idx_set(scope, st, 1), idx_map(scope, st, 2)) else {
        return;
    };
    let regs_arr = fregs.as_array(scope);
    let mut any = false;
    for i in 0..regs_arr.length() {
        if idx_arr(scope, regs_arr, i).is_some_and(|r| r.length() > 0) {
            any = true;
            break;
        }
    }
    if !any {
        return;
    }
    let gone_js_opt = if has_non_int_e {
        let gone = v8::Set::new(scope);
        for i in 0..e_len {
            if let Some(v) = e_arr.get_index(scope, i) {
                let _ = gone.add(scope, v);
            }
        }
        Some(gone)
    } else {
        None
    };

    let mut need_gc = false;
    for ri in 0..regs_arr.length() {
        let Some(reg) = idx_arr(scope, regs_arr, ri) else {
            continue;
        };
        if reg.length() == 0 {
            continue;
        }
        let mut changed = false;
        let mut host: Option<Local<v8::Object>> = None;
        for i in (0..reg.length()).rev() {
            let Some(f) = idx_obj(scope, reg, i) else {
                continue;
            };
            let fnid_i32 = crate::dom_wrapper::dom_node_nid(scope, f);
            let is_gone = if let Some(gone) = gone_js_opt {
                crate::dom_wrapper::dom_node_nid_opt(scope, f)
                    .is_some_and(|nid| gone.has(scope, nid).unwrap_or(false))
            } else if let Some(n) = fnid_i32 {
                match &gone_set_opt {
                    Some(hs) => hs.contains(&n),
                    None => gone_nids.contains(&n),
                }
            } else {
                false
            };
            if !is_gone {
                continue;
            }
            host = Some(prop_obj(scope, f, "_parentWin").unwrap_or(global));
            {
                v8::scope!(let fscope, scope);
                super::iframe_context::set_registered_frame_nid(
                    fscope,
                    fnid_i32.filter(|&n| n >= 0),
                    false,
                );
                if let Some(old_win) = prop_obj(fscope, f, "_iframeWin") {
                    super::iframe_win::dispatch_win_unload_events(fscope, global, old_win);
                    super::iframe_nav_api::abort_frame_navigation(fscope, global, old_win);
                }
                let iv = v8::Integer::new_from_unsigned(fscope, i);
                let one = v8::Integer::new(fscope, 1);
                let _ = call_method(fscope, reg.into(), "splice", &[iv.into(), one.into()]);
                let fid = frame_id_of(fscope, f);
                if !fid.is_empty() {
                    let fv = v8_str(fscope, &fid);
                    let _ = by_id.delete(fscope, fv.into());
                }
                let fl = v8::Boolean::new(fscope, false);
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    fscope,
                    f,
                    "_iframeRegistered",
                    fl.into(),
                );
                let next_seq = prop_i32(fscope, f, "_iframeLoadSeq").unwrap_or(0) + 1;
                let sv = v8::Integer::new(fscope, next_seq);
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    fscope,
                    f,
                    "_iframeLoadSeq",
                    sv.into(),
                );
                let nv = v8::null(fscope);
                let old_proxy = prop_obj(fscope, f, "_iframeWinProxy");
                let old_win_opt = prop_obj(fscope, f, "_iframeWin");
                let old_doc_opt = prop_obj(fscope, f, "_iframeDoc");
                if let Some(old_win) = old_win_opt {
                    crate::webidl::fetch::xhr_helpers::terminate_window_xhrs(
                        fscope, global, old_win,
                    );
                }
                if let Some(old_doc) = old_doc_opt {
                    crate::webidl::dom::webmcp_api::on_iframe_doc_unload(
                        fscope, global, old_doc, true,
                    );
                    super::iframe_proto::cleanup_unloaded_iframe_doc(fscope, old_doc);
                }
                if let Some(old_win) = old_win_opt {
                    crate::webidl::perf::dom_ua::revoke_blobs_for_window(fscope, global, old_win);
                    crate::webidl::perf::navigator_subs::release_locks_for_window(
                        fscope, global, old_win,
                    );
                    crate::webidl::streams::websocket::close_iframe_owned_websockets(
                        fscope, old_win,
                    );
                    super::iframe_context::snapshot_user_props_before_dispose(fscope, old_win);
                    crate::webidl::core::v8_util::set_prop_bool(fscope, old_win, "closed", true);
                }
                // Clear WindowProxy listeners and detach frame element references BEFORE
                // disposing, while preserving `holder[2]` so existing detached
                // `WindowProxy` references remain readable (`closed === true`, etc.).
                if let Some(proxy) = old_proxy {
                    super::iframe_proxy::clear_window_proxy_listeners(fscope, proxy);
                }
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    fscope,
                    f,
                    "_iframeLoadUrl",
                    nv.into(),
                );
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    fscope,
                    f,
                    "_iframeWinProxy",
                    nv.into(),
                );
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    fscope,
                    f,
                    "_iframeWin",
                    nv.into(),
                );
                crate::webidl::html::htmlelem_core::def_own_hidden(
                    fscope,
                    f,
                    "_iframeDoc",
                    nv.into(),
                );
                if let Some(old_win) = old_win_opt
                    && super::iframe_context::dispose_for_win_safe_no_gc_ex(
                        fscope,
                        old_win,
                        old_doc_opt,
                    )
                {
                    need_gc = true;
                }
                changed = true;
                if priv_get(fscope, global, b"diting#g:frameEvent").is_some_and(|v| v.is_function())
                {
                    let dk = v8_str(fscope, "detached");
                    v8::tc_scope!(let tc, fscope);
                    let _ = priv_call(tc, global, b"diting#g:frameEvent", &[dk.into(), f.into()]);
                }
            }
        }
        if changed && let Some(h) = host {
            reindex_frames(scope, global, h, reg);
        }
    }
    if need_gc {
        super::iframe_context::run_iframe_gc_pressure(scope);
    }
}

webidl_cb!(fn cb_prune_removed_frames(scope, args) -> Option<()> {
    let scan = as_obj(args.get(0))?;
    let e_arr = prop_arr(scope, scan, "e")?;
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let st = ir_state(scope, global, slot)?;
    prune_removed_frames_impl(scope, global, st, e_arr);
});

pub(crate) fn top_frames_array<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Array>> {
    crate::webidl::core::v8_util::priv_get_arr(scope, global, b"diting#g:topFrames")
}

pub(crate) fn has_registered_frames_in_state(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
) -> bool {
    if idx_arr(scope, st, 0).is_some_and(|a| a.length() > 0) {
        return true;
    }
    let Some(fregs) = idx_set(scope, st, 1) else {
        return false;
    };
    if fregs.size() <= 1 {
        return false;
    }
    let regs_arr = fregs.as_array(scope);
    for i in 0..regs_arr.length() {
        if idx_arr(scope, regs_arr, i).is_some_and(|r| r.length() > 0) {
            return true;
        }
    }
    false
}

webidl_cb!(fn cb_dispatch_page_unload(scope, args) {
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    if let Some(st) = ir_state(scope, global, slot)
        && let Some(top_reg) = idx_arr(scope, st, 0) {
            for i in 0..top_reg.length() {
                if let Some(w) = idx_obj(scope, top_reg, i)
                    .and_then(|fe| prop_obj(scope, fe, "_iframeWin"))
                {
                    super::iframe_win::dispatch_win_unload_events(scope, global, w);
                    crate::webidl::streams::websocket::close_iframe_owned_websockets(scope, w);
                }
            }
        }
    super::iframe_win::dispatch_win_unload_events(scope, global, global);
    crate::webidl::streams::websocket::close_iframe_owned_websockets(scope, global);
});

pub fn install_iframe_registry(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let state = v8::Array::new(scope, 4);
    let top_reg = v8::Array::new(scope, 0);
    let frame_regs = v8::Set::new(scope);
    let _ = frame_regs.add(scope, top_reg.into());
    let by_id = v8::Map::new(scope);
    state.set_index(scope, 0, top_reg.into());
    state.set_index(scope, 1, frame_regs.into());
    state.set_index(scope, 2, by_id.into());
    priv_set(scope, global, b"diting#g:topFrames", top_reg.into());
    crate::webidl::dom::domcore_node::cache_ir_state(scope, global, state);
    if let Some(ops) = crate::webidl::core::v8_util::ops_obj(scope, global) {
        state.set_index(scope, 3, ops.into());
    }
    let slot = alloc_patch_slot(scope, global, state.into());
    let slot_v: Local<v8::Value> = v8::Integer::new(scope, slot).into();

    let f_ev = mk_fn(scope, cb_emit_frame_event, "_emitFrameEvent", 2, slot_v);
    let f_find = mk_fn(scope, cb_find_iframe_by_id, "", 1, slot_v);
    let f_list = mk_fn(scope, cb_list_frames, "", 0, slot_v);
    let f_prune = mk_fn(
        scope,
        cb_prune_removed_frames,
        "_pruneRemovedFrames",
        1,
        slot_v,
    );
    let f_reg = mk_fn(scope, cb_register_iframe, "_registerIframe", 2, slot_v);
    let f_reg_in = mk_fn(
        scope,
        cb_register_iframes_in,
        "_registerIframesIn",
        2,
        slot_v,
    );
    let f_srcdoc = mk_fn(scope, cb_run_srcdoc_cb, "_runSrcdocScripts", 2, slot_v);
    let f_unload = mk_fn(
        scope,
        cb_dispatch_page_unload,
        "__ditingDispatchPageUnload",
        0,
        slot_v,
    );

    priv_set(scope, global, b"diting#g:frameEvent", f_ev.into());
    priv_set(scope, global, b"diting#g:findIframeById", f_find.into());
    crate::webidl::core::v8_util::cdp_ns_set(scope, global, "findIframeById", f_find.into());
    priv_set(scope, global, b"diting#g:listFrames", f_list.into());
    crate::webidl::core::v8_util::cdp_ns_set(scope, global, "listFrames", f_list.into());
    crate::webidl::core::v8_util::cdp_ns_set(scope, global, "dispatchPageUnload", f_unload.into());
    priv_set(
        scope,
        global,
        b"diting#g:pruneRemovedFrames",
        f_prune.into(),
    );
    install_hidden_val(scope, global, "__ditingDispatchPageUnload", f_unload.into());
    install_hidden_val(scope, global, "_registerIframe", f_reg.into());
    install_hidden_val(scope, global, "_registerIframesIn", f_reg_in.into());
    install_hidden_val(scope, global, "_runSrcdocScripts", f_srcdoc.into());
}

use crate::webidl::core::v8_util::{
    as_arr, as_map, as_obj, idx_arr, idx_map, idx_obj, idx_set, idx_str_lossy, prop_arr, prop_bool,
    prop_fn, prop_i32, prop_obj, prop_str_lossy, webidl_cb,
};

fn iframe_doc_of_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    call_global(scope, global, "_ditingIframeDoc", &[el.into()])
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj)
}

fn iframe_has_scrolling_no(scope: &mut v8::PinScope<'_, '_>, ifr: Local<'_, v8::Object>) -> bool {
    let sk = v8_str(scope, "scrolling");
    call_method(scope, ifr, "getAttribute", &[sk.into()])
        .filter(|v| v.is_string())
        .is_some_and(|v| {
            let s = v.to_rust_string_lossy(scope);
            let t = s.trim();
            t.eq_ignore_ascii_case("no")
                || t.eq_ignore_ascii_case("noscroll")
                || t.eq_ignore_ascii_case("off")
        })
}

pub(crate) fn iframe_vp_wh_opts(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    depth: u8,
) -> (f64, f64, bool) {
    if depth >= 8 {
        return (300.0, 150.0, false);
    }
    if let Some(doc) = iframe_doc_of_el(scope, global, el)
        && let Some(ifr) = prop_obj(scope, doc, "_iframeEl")
    {
        let no_scroll = iframe_has_scrolling_no(scope, ifr);
        if let Some(nid_v) = crate::dom_wrapper::dom_node_nid_opt(scope, ifr) {
            let nid = nid_v.int32_value(scope).unwrap_or(0);
            let parent_arg = if iframe_doc_of_el(scope, global, ifr).is_some() {
                let (pw, ph, pns) = iframe_vp_wh_opts(scope, global, ifr, depth + 1);
                if pns {
                    format!("{pw},{ph},noscroll")
                } else {
                    format!("{pw},{ph}")
                }
            } else {
                String::new()
            };
            if let Some(g) = crate::layout_host::with_layout_host_ref(scope, |h| {
                h.iframe_host_geom(nid, &parent_arg)
            })
            .flatten()
            {
                let cw = g[2];
                let ch = g[3];
                if cw > 0.0 && ch > 0.0 {
                    return (cw.round(), ch.round(), no_scroll);
                }
            } else {
                v8::tc_scope!(let tc, scope);
                // Check if the iframe or any ancestor has `display: none`; per CSSOM View
                // (`matchMedia-display-none-iframe.html`) a non-rendered iframe has a 0x0 viewport.
                let mut cur_opt = Some(ifr);
                let mut hops = 0usize;
                while let Some(cur) = cur_opt {
                    if hops > 64 {
                        break;
                    }
                    hops += 1;
                    if let Some(cs) =
                        call_global(tc, global, "getComputedStyle", &[cur.into()]).and_then(as_obj)
                    {
                        let disp = prop_str_lossy(tc, cs, "display").unwrap_or_default();
                        if disp.eq_ignore_ascii_case("none") {
                            return (0.0, 0.0, no_scroll);
                        }
                    }
                    cur_opt = get_prop(tc, cur, "parentElement")
                        .filter(|v| !v.is_null_or_undefined())
                        .and_then(as_obj);
                }
            }
        }
        return (300.0, 150.0, no_scroll);
    }
    (300.0, 150.0, false)
}

/// Recursively resolve an iframe document element's viewport `(w, h)` from its
/// host `<iframe>`'s pre-transform content box, supporting arbitrarily nested
/// and CSS-transformed iframes.
pub(crate) fn iframe_vp_wh(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    depth: u8,
) -> (f64, f64) {
    let (w, h, _) = iframe_vp_wh_opts(scope, global, el, depth);
    (w, h)
}

webidl_cb!(fn cb_iframe_vp_v2(scope, global, args, mut rv) {
    let (w, h, no_scroll) = match Local::<v8::Object>::try_from(args.get(0)) {
        Ok(el) => iframe_vp_wh_opts(scope, global, el, 0),
        Err(_) => (300.0, 150.0, false),
    };
    let out = v8::Object::new(scope);
    let wv = v8::Number::new(scope, w);
    let hv = v8::Number::new(scope, h);
    let av = if no_scroll {
        v8_str(scope, &format!("{w},{h},noscroll"))
    } else {
        v8_str(scope, &format!("{w},{h}"))
    };
    set_prop(scope, out, "w", wv.into());
    set_prop(scope, out, "h", hv.into());
    set_prop(scope, out, "arg", av.into());
    crate::webidl::core::v8_util::set_prop_bool(scope, out, "noScroll", no_scroll);
    rv.set(out.into());
});

fn query_box_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'s, v8::Object>,
    local: bool,
) -> Option<(f64, f64, f64, f64)> {
    v8::tc_scope!(let tc, scope);
    let nid = crate::dom_wrapper::dom_node_nid_opt(tc, el)?.int32_value(tc)?;
    let in_iframe = iframe_doc_of_el(tc, global, el).is_some();
    let vp = in_iframe.then(|| {
        let (w, h, no_scroll) = iframe_vp_wh_opts(tc, global, el, 0);
        (w as f32, h as f32, no_scroll)
    });
    if local {
        let g =
            crate::layout_host::with_layout_host_ref(tc, |h| h.local_geom(nid, vp)).flatten()?;
        if !g[0].is_finite() {
            return None;
        }
        Some((g[0], g[1], g[2], g[3]))
    } else {
        let r =
            crate::layout_host::with_layout_host_ref(tc, |h| h.layout_rect(nid, vp)).flatten()?;
        if !r[0].is_finite() {
            return None;
        }
        Some((r[0], r[1], r[2], r[3]))
    }
}

webidl_cb!(fn cb_iframe_box_v2(scope, args, mut rv) {
    let want_local = args.data().int32_value(scope).unwrap_or(0) != 0;
    let global = scope.get_current_context().global(scope);
    let Some(el) = as_obj(args.get(0)) else {
        rv.set_null();
        return;
    };
    let rect = if want_local {
        query_box_arr(scope, global, el, true).or_else(|| query_box_arr(scope, global, el, false))
    } else {
        query_box_arr(scope, global, el, false)
    };
    if let Some((x, y, w, h)) = rect {
        let out = v8::Object::new(scope);
        let xv = v8::Number::new(scope, x);
        let yv = v8::Number::new(scope, y);
        let wv = v8::Number::new(scope, w);
        let hv = v8::Number::new(scope, h);
        set_prop(scope, out, "x", xv.into());
        set_prop(scope, out, "y", yv.into());
        set_prop(scope, out, "w", wv.into());
        set_prop(scope, out, "h", hv.into());
        rv.set(out.into());
    } else {
        rv.set_null();
    }
});

fn parse_mq_px(raw: &str) -> Option<f64> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(n) = s.strip_suffix("px") {
        n.trim().parse::<f64>().ok()
    } else if let Some(n) = s.strip_suffix("rem").or_else(|| s.strip_suffix("em")) {
        n.trim().parse::<f64>().ok().map(|v| v * 16.0)
    } else {
        s.parse::<f64>().ok()
    }
}

fn eval_iframe_mq_feature(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    inner: &str,
    vw: f64,
    vh: f64,
) -> bool {
    let t = inner.trim();
    if let Some((k_raw, v_raw)) = t.split_once(':') {
        let k = k_raw.trim().to_ascii_lowercase();
        let v = v_raw.trim().to_ascii_lowercase();
        match k.as_str() {
            "min-width" => return parse_mq_px(&v).is_some_and(|n| vw >= n),
            "max-width" => return parse_mq_px(&v).is_some_and(|n| vw <= n),
            "width" => return parse_mq_px(&v).is_some_and(|n| (vw - n).abs() < 0.5),
            "min-height" => return parse_mq_px(&v).is_some_and(|n| vh >= n),
            "max-height" => return parse_mq_px(&v).is_some_and(|n| vh <= n),
            "height" => return parse_mq_px(&v).is_some_and(|n| (vh - n).abs() < 0.5),
            "orientation" => {
                return match v.as_str() {
                    "portrait" => vh >= vw,
                    "landscape" => vw > vh,
                    _ => false,
                };
            }
            _ => {}
        }
    }
    let qs = v8_str(scope, &format!("({t})"));
    call_global(scope, global, "matchMedia", &[qs.into()])
        .and_then(as_obj)
        .and_then(|o| get_prop(scope, o, "matches"))
        .is_some_and(|v| v.boolean_value(scope))
}

fn eval_iframe_mq(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    query: &str,
    vw: f64,
    vh: f64,
) -> bool {
    let s = query.trim();
    if s.is_empty() {
        return true;
    }
    let cur_media = "screen";
    s.split(',').any(|clause| {
        let mut c = clause.trim();
        if c.is_empty() {
            return false;
        }
        let mut invert = false;
        if let Some(rest) = c.strip_prefix("not ").or_else(|| c.strip_prefix("NOT ")) {
            invert = true;
            c = rest.trim_start();
        } else if let Some(rest) = c.strip_prefix("only ").or_else(|| c.strip_prefix("ONLY ")) {
            c = rest.trim_start();
        }
        let mut matched = true;
        for part in c.split(" and ") {
            let p = part.trim();
            if p.is_empty() {
                continue;
            }
            if p.starts_with('(') && p.ends_with(')') {
                if !eval_iframe_mq_feature(scope, global, &p[1..p.len() - 1], vw, vh) {
                    matched = false;
                    break;
                }
            } else {
                let mt = p.to_ascii_lowercase();
                if mt != "all" && mt != cur_media {
                    matched = false;
                    break;
                }
            }
        }
        if invert { !matched } else { matched }
    })
}

webidl_cb!(fn cb_iframe_mql_matches_get(scope, global, args, mut rv) {
    let Some(cfg) = as_arr(args.data()) else {
        rv.set_bool(false);
        return;
    };
    let (vw, vh) = idx_obj(scope, cfg, 0)
        .and_then(|win| get_prop(scope, win, "document"))
        .and_then(as_obj)
        .and_then(|doc| get_prop(scope, doc, "documentElement"))
        .and_then(as_obj)
        .map(|de| iframe_vp_wh(scope, global, de, 0))
        .unwrap_or((300.0, 150.0));
    let q = idx_str_lossy(scope, cfg, 1).unwrap_or_default();
    let ok = eval_iframe_mq(scope, global, &q, vw, vh);
    rv.set_bool(ok);
});

pub(crate) fn iframe_match_media<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    query_arg: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let mql_v = call_global(scope, global, "matchMedia", &[query_arg])?;
    let Some(mql) = as_obj(mql_v) else {
        return Some(mql_v);
    };
    crate::webidl::core::v8_util::priv_set(scope, mql, b"diting#mql:ownerWin", win.into());
    super::iframe_proto::reproto_host_obj_to_iframe(scope, global, win, mql);
    let cfg = v8::Array::new(scope, 2);
    cfg.set_index(scope, 0, win.into());
    cfg.set_index(scope, 1, query_arg);
    if let Some(getter) = make_native_fn(
        scope,
        cb_iframe_mql_matches_get,
        "get matches",
        0,
        Some(cfg.into()),
    ) {
        let mk = v8_str(scope, "matches");
        let mut desc =
            v8::PropertyDescriptor::new_from_get_set(getter.into(), v8::undefined(scope).into());
        desc.set_enumerable(true);
        desc.set_configurable(true);
        let _ = mql.define_property(scope, mk.into(), &desc);
    }
    Some(mql.into())
}

pub(crate) fn install_iframe_viewport_overrides(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let replace = |sc: &mut v8::PinScope<'_, '_>, name: &str, f: Local<'_, v8::Function>| {
        let k = v8_str(sc, name);
        let _ = global.define_own_property(sc, k.into(), f.into(), PropertyAttribute::DONT_ENUM);
    };
    if let Some(f) = make_native_fn(scope, cb_iframe_vp_v2, "_ditingIframeViewport", 1, None) {
        replace(scope, "_ditingIframeViewport", f);
    }
    let zero = v8::Integer::new(scope, 0);
    if let Some(f) = make_native_fn(
        scope,
        cb_iframe_box_v2,
        "_ditingLayoutBox",
        1,
        Some(zero.into()),
    ) {
        replace(scope, "_ditingLayoutBox", f);
    }
    let one = v8::Integer::new(scope, 1);
    if let Some(f) = make_native_fn(
        scope,
        cb_iframe_box_v2,
        "_ditingLocalBox",
        1,
        Some(one.into()),
    ) {
        replace(scope, "_ditingLocalBox", f);
    }
}
