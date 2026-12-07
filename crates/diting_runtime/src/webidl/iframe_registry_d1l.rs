//! Phase D1l: Native iframe browsing-context registry, frame events,
//! numeric `window[idx]` indexing, `srcdoc`/fetched frame script runner,
//! and removal pruning.
//!
//! Replaces: `iframe_registry.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::mk_fn;
use super::finalize_window::RawCb;
use super::tail_dom_canvas::{alloc_patch_slot, read_patch_slot};

pub(crate) fn iframe_registry_d1l_external_refs() -> [RawCb; 8] {
    [
        cb_emit_frame_event,
        cb_find_iframe_by_id,
        cb_list_frames,
        cb_frame_idx_get,
        cb_register_iframe,
        cb_register_iframes_in,
        cb_prune_removed_frames,
        cb_run_srcdoc_cb,
    ]
}

// Shared state slot layout (Array len 4):
// 0: _iframeRegistry Array
// 1: _frameRegs Set (contains _iframeRegistry and per-frame child arrays)
// 2: _framesById Map (frameId -> iframeEl)
// 3: _OPS Object (Deno.core.ops captured at install time)

fn ir_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
) -> Option<Local<'s, v8::Array>> {
    read_patch_slot(scope, global, slot).and_then(|v| Local::<v8::Array>::try_from(v).ok())
}

fn frame_id_of(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> String {
    if let Some(nid) = get_prop(scope, el, "_nid").filter(|v| !v.is_null_or_undefined()) {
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
    let Some(pw) =
        get_prop(scope, el, "_parentWin").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return String::new();
    };
    if pw.strict_equals(global.into()) {
        return String::new();
    }
    if let Some(fe) =
        get_prop(scope, pw, "frameElement").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return frame_id_of(scope, fe);
    }
    String::new()
}

fn iframe_url_and_name(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> (String, String) {
    let doc_url = get_prop(scope, el, "_iframeDoc")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "_url"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope));
    let url = doc_url
        .or_else(|| {
            get_prop(scope, el, "_iframeLoadUrl")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .or_else(|| {
            get_prop(scope, el, "src")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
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
    v8::tc_scope!(let tc, scope);
    if let Some(json) = v8::json::stringify(tc, payload.into()) {
        if let Some(cons) =
            get_prop(tc, global, "console").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let msg = format!("\x00__diting_frame__:{}", json.to_rust_string_lossy(tc));
            let mv = v8_str(tc, &msg);
            let _ = call_method(tc, cons, "debug", &[mv.into()]);
        }
    }
}

unsafe extern "C" fn cb_emit_frame_event(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let kind = args.get(0).to_rust_string_lossy(scope);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(1)) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    emit_frame_event_impl(scope, global, &kind, el);
}

unsafe extern "C" fn cb_find_iframe_by_id(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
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
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        if let Some(el) = map.get(scope, fk.into()).filter(|v| !v.is_undefined()) {
            rv.set(el);
            return;
        }
    }
    rv.set_null();
}

unsafe extern "C" fn cb_list_frames(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let out = v8::Array::new(scope, 0);
    let Some(map) = ir_state(scope, global, slot)
        .and_then(|s| s.get_index(scope, 2))
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())
    else {
        rv.set(out.into());
        return;
    };
    let flat = map.as_array(scope);
    let mut oi = 0u32;
    let mut i = 0u32;
    while i + 1 < flat.length() {
        let fid_v = flat.get_index(scope, i);
        let el_v = flat
            .get_index(scope, i + 1)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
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
}

unsafe extern "C" fn cb_frame_idx_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(el) = Local::<v8::Object>::try_from(args.data()) else {
        rv.set_null();
        return;
    };
    let global = scope.get_current_context().global(scope);
    if get_prop(scope, el, "_iframeWin").is_none_or(|v| !v.boolean_value(scope)) {
        let _ = get_prop(scope, el, "contentWindow");
    }
    if get_prop(scope, global, "__diting_frameWindowFace").is_some_and(|v| v.is_function()) {
        if let Some(w) = call_global(scope, global, "__diting_frameWindowFace", &[el.into()]) {
            rv.set(w);
            return;
        }
    }
    if let Some(w) = get_prop(scope, el, "_iframeWin").filter(|v| v.boolean_value(scope)) {
        rv.set(w);
    } else {
        rv.set_null();
    }
}

fn define_frame_index<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    host: Local<'_, v8::Object>,
    idx: u32,
    el: Local<'s, v8::Object>,
) {
    let Some(oc) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let gf = mk_fn(scope, cb_frame_idx_get, "get", 0, el.into());
    let desc = v8::Object::new(scope);
    let tv = v8::Boolean::new(scope, true);
    let fl = v8::Boolean::new(scope, false);
    set_prop(scope, desc, "get", gf.into());
    set_prop(scope, desc, "configurable", tv.into());
    set_prop(scope, desc, "enumerable", fl.into());
    let iv = v8::Integer::new_from_unsigned(scope, idx);
    let _ = call_method(
        scope,
        oc,
        "defineProperty",
        &[host.into(), iv.into(), desc.into()],
    );
}

fn reindex_frames(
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
        if let Some(el) = reg
            .get_index(scope, j)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            define_frame_index(scope, global, host, j, el);
        }
    }
    let len_v = v8::Integer::new_from_unsigned(scope, reg.length());
    set_prop(scope, host, "length", len_v.into());
}

fn register_iframe_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    slot: i32,
    el: Local<'s, v8::Object>,
    host_win: Option<Local<'_, v8::Object>>,
) {
    if get_prop(scope, el, "_iframeRegistered").is_some_and(|v| v.boolean_value(scope)) {
        return;
    }
    let tv = v8::Boolean::new(scope, true);
    super::htmlelem_core_d2::def_own_hidden(scope, el, "_iframeRegistered", tv.into());
    let Some(st) = ir_state(scope, global, slot) else {
        return;
    };
    let host = host_win.unwrap_or(global);
    let reg = if host.strict_equals(global.into()) {
        st.get_index(scope, 0)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
    } else if let Some(existing) =
        get_prop(scope, host, "__ditingFrames").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    {
        Some(existing)
    } else {
        let fresh = v8::Array::new(scope, 0);
        if let Some(oc) =
            get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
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
        if let Some(fregs) = st
            .get_index(scope, 1)
            .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        {
            let _ = fregs.add(scope, fresh.into());
        }
        Some(fresh)
    };
    let Some(reg) = reg else {
        return;
    };
    super::htmlelem_core_d2::def_own_hidden(scope, el, "_parentWin", host.into());
    let idx = reg.length();
    reg.set_index(scope, idx, el.into());
    let fid = frame_id_of(scope, el);
    if !fid.is_empty() {
        if let Some(map) = st
            .get_index(scope, 2)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        {
            let fv = v8_str(scope, &fid);
            let _ = map.set(scope, fv.into(), el.into());
        }
    }
    let len_v = v8::Integer::new_from_unsigned(scope, reg.length());
    set_prop(scope, host, "length", len_v.into());
    define_frame_index(scope, global, host, idx, el);
    if !host.strict_equals(global.into()) {
        let (_, nm) = iframe_url_and_name(scope, el);
        if !nm.is_empty() {
            let nk = v8_str(scope, &nm);
            if !host.has_own_property(scope, nk.into()).unwrap_or(true) {
                if let Some(oc) = get_prop(scope, global, "Object")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
    }
    if get_prop(scope, global, "__diting_frameEvent").is_some_and(|v| v.is_function()) {
        let ak = v8_str(scope, "attached");
        v8::tc_scope!(let tc, scope);
        let _ = call_global(tc, global, "__diting_frameEvent", &[ak.into(), el.into()]);
    }
}

fn frame_load_allowed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    f: Local<'_, v8::Object>,
    url: &str,
) -> bool {
    let mut abs = url.to_string();
    {
        v8::tc_scope!(let tc, scope);
        let parent_base = get_prop(tc, f, "_parentWin")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|pw| !pw.strict_equals(global.into()))
            .and_then(|pw| {
                get_prop(tc, pw, "document")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|d| get_prop(tc, d, "baseURI"))
                    .filter(|v| v.is_string() && v.boolean_value(tc))
                    .or_else(|| {
                        get_prop(tc, pw, "location")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|l| get_prop(tc, l, "href"))
                            .filter(|v| v.is_string() && v.boolean_value(tc))
                    })
            })
            .or_else(|| get_prop(tc, f, "baseURI").filter(|v| v.is_string() && v.boolean_value(tc)))
            .or_else(|| call_global(tc, global, "_docBase", &[]));
        if let (Some(uct), Some(base)) = (
            get_prop(tc, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok()),
            parent_base,
        ) {
            let uv = v8_str(tc, url);
            if let Some(u) = uct.new_instance(tc, &[uv.into(), base]) {
                if let Some(h) = get_prop(tc, u, "href") {
                    abs = h.to_rust_string_lossy(tc);
                }
            }
        }
    }
    let abs_stripped = abs.split('#').next().unwrap_or("");
    let mut depth = 0u32;
    let mut cur =
        get_prop(scope, f, "_parentWin").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    while let Some(w) = cur {
        if w.strict_equals(global.into()) {
            break;
        }
        depth += 1;
        if depth > 8 {
            return false;
        }
        if let Some(href) = get_prop(scope, w, "location")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|l| get_prop(scope, l, "href"))
            .map(|v| v.to_rust_string_lossy(scope))
        {
            if href.split('#').next().unwrap_or("") == abs_stripped {
                return false;
            }
        }
        cur = get_prop(scope, w, "parent").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    }
    true
}

fn attach_frame_to<'s>(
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
        let _ = call_global(
            scope,
            global,
            "__diting_loadIframeSrc",
            &[f.into(), u.into()],
        );
        return;
    }
    let src_k = v8_str(scope, "src");
    let s = call_method(scope, f, "getAttribute", &[src_k.into()])
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope));
    if let Some(src_s) = s.filter(|s| s != "about:blank") {
        if frame_load_allowed(scope, global, f, &src_s) {
            let sv = v8_str(scope, &src_s);
            let _ = call_global(
                scope,
                global,
                "__diting_loadIframeSrc",
                &[f.into(), sv.into()],
            );
        }
    } else {
        let _ = call_global(scope, global, "__iframeBlankLoad", &[f.into()]);
    }
}

fn is_seq_live(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
) -> bool {
    if seq.is_undefined() {
        return true;
    }
    get_prop(scope, el, "_iframeLoadSeq").is_some_and(|v| v.strict_equals(seq))
}

fn adj_inflight_iframes(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    delta: i32,
) {
    let cur = get_prop(scope, global, "__diting_inflightIframes")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let next = (cur + delta).max(0);
    let nv = v8::Integer::new(scope, next);
    set_prop(scope, global, "__diting_inflightIframes", nv.into());
}

fn begin_srcdoc_inflight<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Array> {
    adj_inflight_iframes(scope, global, 1);
    let g = v8::Array::new(scope, 1);
    let t = v8::Boolean::new(scope, true);
    g.set_index(scope, 0, t.into());
    g
}

fn end_srcdoc_inflight(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    guard: Option<Local<'_, v8::Array>>,
) {
    let Some(guard) = guard else {
        return;
    };
    if guard
        .get_index(scope, 0)
        .is_some_and(|v| v.boolean_value(scope))
    {
        let f = v8::Boolean::new(scope, false);
        guard.set_index(scope, 0, f.into());
        adj_inflight_iframes(scope, global, -1);
    }
}

fn dispatch_script_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    script_el: Local<'_, v8::Object>,
    ev_type: &str,
) {
    if let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let ty = v8_str(scope, ev_type);
        v8::tc_scope!(let tc, scope);
        if let Some(ev) = ev_ctor.new_instance(tc, &[ty.into()]) {
            let _ = call_method(tc, script_el, "dispatchEvent", &[ev.into()]);
        }
    }
}

fn dispatch_frame_event(
    scope: &mut v8::PinScope<'_, '_>,
    ev_ctor: Local<'_, v8::Function>,
    target: Local<'_, v8::Object>,
    ev_type: &str,
    bubbles: bool,
) {
    let ty = v8_str(scope, ev_type);
    let init = v8::Object::new(scope);
    let b = v8::Boolean::new(scope, bubbles);
    let c = v8::Boolean::new(scope, false);
    set_prop(scope, init, "bubbles", b.into());
    set_prop(scope, init, "cancelable", c.into());
    v8::tc_scope!(let tc, scope);
    if let Some(ev) = ev_ctor.new_instance(tc, &[ty.into(), init.into()]) {
        let _ = call_method(tc, target, "dispatchEvent", &[ev.into()]);
    }
}

fn finish_srcdoc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
) {
    if !is_seq_live(scope, el, seq) {
        return;
    }
    let ev_ctor =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok());
    let doc = get_prop(scope, el, "_iframeDoc").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let win = get_prop(scope, el, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    if let (Some(doc), Some(win), Some(ev_ctor)) = (doc, win, ev_ctor) {
        let saved_inc = super::iframe_nav_d1n::swap_incumbent_window(scope, global, win.into());
        let inter = v8_str(scope, "interactive");
        set_prop(scope, doc, "_readyState", inter.into());
        dispatch_frame_event(scope, ev_ctor, doc, "readystatechange", false);
        if is_seq_live(scope, el, seq) {
            dispatch_frame_event(scope, ev_ctor, doc, "DOMContentLoaded", true);
        }
        if is_seq_live(scope, el, seq) {
            let comp = v8_str(scope, "complete");
            set_prop(scope, doc, "_readyState", comp.into());
            dispatch_frame_event(scope, ev_ctor, doc, "readystatechange", false);
            if get_prop(scope, win, "onload").is_none_or(|v| v.is_null_or_undefined()) {
                let onload_k = v8_str(scope, "onload");
                if let Some(code) = get_prop(scope, doc, "body")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|b| call_method(scope, b, "getAttribute", &[onload_k.into()]))
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .filter(|s| !s.trim().is_empty())
                {
                    let nl = v8::null(scope);
                    eval_in_frame(scope, global, el, doc, win, seq, nl.into(), &code);
                }
            }
            if is_seq_live(scope, el, seq) {
                dispatch_frame_event(scope, ev_ctor, win, "load", false);
            }
        }
        super::iframe_nav_d1n::restore_incumbent_window(scope, global, saved_inc);
    }
    if !is_seq_live(scope, el, seq) {
        return;
    }
    if get_prop(scope, global, "__diting_frameEvent").is_some_and(|v| v.is_function()) {
        let nk = v8_str(scope, "navigated");
        v8::tc_scope!(let tc, scope);
        let _ = call_global(tc, global, "__diting_frameEvent", &[nk.into(), el.into()]);
    }
    if let Some(ev_ctor) = ev_ctor {
        dispatch_frame_event(scope, ev_ctor, el, "load", false);
    }
}

#[allow(clippy::too_many_arguments)]
fn eval_in_frame(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    seq: Local<'_, v8::Value>,
    current_script: Local<'_, v8::Value>,
    code: &str,
) {
    if !is_seq_live(scope, el, seq) {
        return;
    }
    let code_s = v8_str(scope, code);
    let prev_cs = get_prop(scope, doc, "_currentScript").unwrap_or_else(|| v8::null(scope).into());
    let saved_inc = super::iframe_nav_d1n::swap_incumbent_window(scope, global, win.into());
    set_prop(scope, doc, "_currentScript", current_script);
    set_prop(scope, win, "frameElement", el.into());
    let caught = {
        v8::tc_scope!(let tc, scope);
        let _ = super::iframe_win_d1n::eval_code_in_iframe_window(tc, global, win, code_s.into());
        if tc.has_caught() {
            let ex = tc.exception();
            tc.reset();
            ex
        } else {
            None
        }
    };
    set_prop(scope, doc, "_currentScript", prev_cs);
    super::iframe_nav_d1n::restore_incumbent_window(scope, global, saved_inc);
    if let Some(e) = caught {
        if get_prop(scope, global, "__diting_reportUncaughtError").is_some_and(|v| v.is_function())
        {
            let _ = call_global(scope, global, "__diting_reportUncaughtError", &[e]);
        }
    }
}

fn run_srcdoc_step(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    rctx: Local<'_, v8::Array>,
) {
    // rctx: [0: kind, 1: slot, 2: el, 3: seq, 4: doc, 5: win, 6: base_str, 7: scripts_arr, 8: idx, 9: guard]
    let guard = rctx
        .get_index(scope, 9)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok());
    let (Some(el), Some(seq), Some(doc), Some(win), Some(scripts)) = (
        rctx.get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        rctx.get_index(scope, 3),
        rctx.get_index(scope, 4)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        rctx.get_index(scope, 5)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
        rctx.get_index(scope, 7)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
    ) else {
        end_srcdoc_inflight(scope, global, guard);
        return;
    };
    if !is_seq_live(scope, el, seq) {
        end_srcdoc_inflight(scope, global, guard);
        return;
    }
    let slot = rctx
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let base = rctx
        .get_index(scope, 6)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let slen = get_prop(scope, scripts, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);
    let mut idx = rctx
        .get_index(scope, 8)
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0);

    let k_type = v8_str(scope, "type");
    let k_nomod = v8_str(scope, "nomodule");
    let k_src = v8_str(scope, "src");

    while idx < slen {
        let cur_idx = idx;
        idx += 1;
        let iv = v8::Integer::new_from_unsigned(scope, idx);
        rctx.set_index(scope, 8, iv.into());
        let Some(s) = scripts
            .get_index(scope, cur_idx)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let ty = call_method(scope, s, "getAttribute", &[k_type.into()])
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_else(|| "text/javascript".to_string());
        if !matches!(
            ty.as_str(),
            "text/javascript" | "module" | "application/javascript" | "application/ecmascript"
        ) {
            continue;
        }
        if ty != "module"
            && call_method(scope, s, "hasAttribute", &[k_nomod.into()])
                .is_some_and(|v| v.boolean_value(scope))
        {
            continue;
        }
        let is_mod = ty == "module";
        let src_attr = call_method(scope, s, "getAttribute", &[k_src.into()])
            .filter(|v| v.boolean_value(scope))
            .map(|v| v8_str(scope, &v.to_rust_string_lossy(scope)));
        let Some(src_v) = src_attr else {
            let tc_str = get_prop(scope, s, "textContent")
                .filter(|v| v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let cs: Local<v8::Value> = if is_mod {
                v8::null(scope).into()
            } else {
                s.into()
            };
            eval_in_frame(scope, global, el, doc, win, seq, cs, &tc_str);
            continue;
        };
        let abs = {
            v8::tc_scope!(let tc, scope);
            get_prop(tc, global, "URL")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|u| {
                    let bv = v8_str(tc, &base);
                    u.new_instance(tc, &[src_v.into(), bv.into()])
                })
                .and_then(|u| get_prop(tc, u, "href"))
                .map(|v| v.to_rust_string_lossy(tc))
        };
        let Some(abs_s) = abs else {
            dispatch_script_event(scope, global, s, "error");
            continue;
        };
        let p_origin = {
            v8::tc_scope!(let tc, scope);
            get_prop(tc, global, "URL")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|u| {
                    let bv = v8_str(tc, &base);
                    u.new_instance(tc, &[bv.into()])
                })
                .and_then(|u| get_prop(tc, u, "origin"))
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_default()
        };
        if let Some(pctor) =
            get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(p0) = call_method(scope, pctor, "resolve", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let fctx = v8::Array::new(scope, 4);
                let k2 = v8::Integer::new(scope, 2);
                let sv = v8::Integer::new(scope, slot);
                let av = v8_str(scope, &abs_s);
                let ov = v8_str(scope, &p_origin);
                fctx.set_index(scope, 0, k2.into());
                fctx.set_index(scope, 1, sv.into());
                fctx.set_index(scope, 2, av.into());
                fctx.set_index(scope, 3, ov.into());
                let fetch_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, fctx.into());

                let ectx = v8::Array::new(scope, 4);
                let k3 = v8::Integer::new(scope, 3);
                let mv = v8::Boolean::new(scope, is_mod);
                ectx.set_index(scope, 0, k3.into());
                ectx.set_index(scope, 1, rctx.into());
                ectx.set_index(scope, 2, s.into());
                ectx.set_index(scope, 3, mv.into());
                let eval_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 1, ectx.into());

                let nctx = v8::Array::new(scope, 3);
                let k4 = v8::Integer::new(scope, 4);
                nctx.set_index(scope, 0, k4.into());
                nctx.set_index(scope, 1, rctx.into());
                nctx.set_index(scope, 2, s.into());
                let noop_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, nctx.into());

                let sctx = v8::Array::new(scope, 2);
                let k1 = v8::Integer::new(scope, 1);
                sctx.set_index(scope, 0, k1.into());
                sctx.set_index(scope, 1, rctx.into());
                let step_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, sctx.into());

                if let Some(p1) = call_method(scope, p0, "then", &[fetch_fn.into()])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    if let Some(p2) =
                        call_method(scope, p1, "then", &[eval_fn.into(), noop_fn.into()])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let _ = call_method(scope, p2, "then", &[step_fn.into()]);
                    }
                }
            }
        }
        return;
    }
    end_srcdoc_inflight(scope, global, guard);
    finish_srcdoc(scope, global, el, seq);
}

unsafe extern "C" fn cb_run_srcdoc_cb(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);

    // Entry point: _runSrcdocScripts(el, seq) carries Smi slot in data
    if args.data().is_int32() {
        let slot = args.data().int32_value(scope).unwrap_or(-1);
        let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
            return;
        };
        let seq = args.get(1);
        let guard = begin_srcdoc_inflight(scope, global);
        let doc =
            get_prop(scope, el, "_iframeDoc").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let win =
            get_prop(scope, el, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok());
        let (Some(doc), Some(win)) = (doc, win) else {
            let mut scheduled = false;
            if let Some(pctor) = get_prop(scope, global, "Promise")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(p) = call_method(scope, pctor, "resolve", &[])
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let fctx = v8::Array::new(scope, 4);
                    let k0 = v8::Integer::new(scope, 0);
                    fctx.set_index(scope, 0, k0.into());
                    fctx.set_index(scope, 1, el.into());
                    fctx.set_index(scope, 2, seq);
                    fctx.set_index(scope, 3, guard.into());
                    let f = mk_fn(scope, cb_run_srcdoc_cb, "", 0, fctx.into());
                    scheduled = call_method(scope, p, "then", &[f.into()]).is_some();
                }
            }
            if !scheduled {
                end_srcdoc_inflight(scope, global, Some(guard));
            }
            return;
        };
        let loading_s = v8_str(scope, "loading");
        set_prop(scope, doc, "_readyState", loading_s.into());
        let base = get_prop(scope, doc, "baseURI")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty() && s.contains("://"))
            .unwrap_or_else(|| {
                let doc_url = get_prop(scope, doc, "_url")
                    .filter(|v| v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                if doc_url == "about:srcdoc" || doc_url == "about:blank" || !doc_url.contains("://")
                {
                    call_global(scope, global, "_docBase", &[])
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default()
                } else {
                    doc_url
                }
            });
        if let Some(root) =
            get_prop(scope, doc, "_root").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            v8::tc_scope!(let tc, scope);
            let mut roots_to_scan = vec![root];
            let mut r_idx = 0usize;
            let frame_sel = v8_str(tc, "iframe, frame");
            let all_sel = v8_str(tc, "*");
            while r_idx < roots_to_scan.len() && roots_to_scan.len() <= 64 {
                let cur_root = roots_to_scan[r_idx];
                r_idx += 1;
                if let Some(nested) =
                    call_method(tc, cur_root, "querySelectorAll", &[frame_sel.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let nlen = get_prop(tc, nested, "length")
                        .and_then(|v| v.uint32_value(tc))
                        .unwrap_or(0);
                    for i in 0..nlen {
                        if let Some(nf) = nested
                            .get_index(tc, i)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            attach_frame_to(tc, global, slot, nf, win);
                        }
                    }
                }
                if let Some(all_els) =
                    call_method(tc, cur_root, "querySelectorAll", &[all_sel.into()])
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                {
                    let alen = get_prop(tc, all_els, "length")
                        .and_then(|v| v.uint32_value(tc))
                        .unwrap_or(0);
                    for i in 0..alen {
                        if let Some(sr) = all_els
                            .get_index(tc, i)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .and_then(|e| {
                                get_prop(tc, e, "_shadowRoot")
                                    .filter(|v| v.is_object() && !v.is_null())
                                    .or_else(|| {
                                        get_prop(tc, e, "shadowRoot")
                                            .filter(|v| v.is_object() && !v.is_null())
                                    })
                            })
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            roots_to_scan.push(sr);
                        }
                    }
                }
            }
        }
        let scripts: Local<v8::Value> = get_prop(scope, doc, "_root")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|r| {
                let sel = v8_str(scope, "script");
                call_method(scope, r, "querySelectorAll", &[sel.into()])
            })
            .unwrap_or_else(|| v8::Array::new(scope, 0).into());

        let rctx = v8::Array::new(scope, 10);
        let k1 = v8::Integer::new(scope, 1);
        let sv = v8::Integer::new(scope, slot);
        let bv = v8_str(scope, &base);
        let z = v8::Integer::new(scope, 0);
        rctx.set_index(scope, 0, k1.into());
        rctx.set_index(scope, 1, sv.into());
        rctx.set_index(scope, 2, el.into());
        rctx.set_index(scope, 3, seq);
        rctx.set_index(scope, 4, doc.into());
        rctx.set_index(scope, 5, win.into());
        rctx.set_index(scope, 6, bv.into());
        rctx.set_index(scope, 7, scripts);
        rctx.set_index(scope, 8, z.into());
        rctx.set_index(scope, 9, guard.into());

        let sctx = v8::Array::new(scope, 2);
        sctx.set_index(scope, 0, k1.into());
        sctx.set_index(scope, 1, rctx.into());
        let step_fn = mk_fn(scope, cb_run_srcdoc_cb, "", 0, sctx.into());
        let mut scheduled = false;
        if let Some(pctor) =
            get_prop(scope, global, "Promise").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(p) = call_method(scope, pctor, "resolve", &[])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                scheduled = call_method(scope, p, "then", &[step_fn.into()]).is_some();
            }
        }
        if !scheduled {
            end_srcdoc_inflight(scope, global, Some(guard));
        }
        return;
    }

    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let kind = ctx
        .get_index(scope, 0)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    match kind {
        // 0: finish()
        0 => {
            let guard = ctx
                .get_index(scope, 3)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok());
            end_srcdoc_inflight(scope, global, guard);
            if let (Some(el), Some(seq)) = (
                ctx.get_index(scope, 1)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                ctx.get_index(scope, 2),
            ) {
                finish_srcdoc(scope, global, el, seq);
            }
        }
        // 1: step()
        1 => {
            if let Some(rctx) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            {
                run_srcdoc_step(scope, global, rctx);
            }
        }
        // 2: op_fetch_url(...)
        2 => {
            let slot = ctx
                .get_index(scope, 1)
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(-1);
            let (Some(abs), Some(orig)) = (ctx.get_index(scope, 2), ctx.get_index(scope, 3)) else {
                return;
            };
            if let Some(ops) = ir_state(scope, global, slot)
                .and_then(|s| s.get_index(scope, 3))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let m = v8_str(scope, "GET");
                let h = v8_str(scope, "{}");
                let b = v8_str(scope, "");
                let mode = v8_str(scope, "no-cors");
                let cred = v8_str(scope, "include");
                let refp = v8_str(scope, "\0about:client");
                if let Some(res) = call_method(
                    scope,
                    ops,
                    "op_fetch_url",
                    &[
                        abs,
                        m.into(),
                        h.into(),
                        b.into(),
                        orig,
                        mode.into(),
                        cred.into(),
                        refp.into(),
                    ],
                ) {
                    rv.set(res);
                }
            }
        }
        // 3: parse fetched script body and evalInFrame
        3 => {
            let Some(rctx) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let s_el = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            let is_mod = ctx
                .get_index(scope, 3)
                .is_some_and(|v| v.boolean_value(scope));
            let (Some(el), Some(seq), Some(doc), Some(win)) = (
                rctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                rctx.get_index(scope, 3),
                rctx.get_index(scope, 4)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                rctx.get_index(scope, 5)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
            ) else {
                return;
            };
            if !is_seq_live(scope, el, seq) {
                return;
            }
            let body_s = {
                v8::tc_scope!(let tc, scope);
                args.get(0)
                    .to_string(tc)
                    .and_then(|s| v8::json::parse(tc, s))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|p| {
                        let st = get_prop(tc, p, "status")
                            .and_then(|v| v.int32_value(tc))
                            .unwrap_or(0);
                        if (200..=299).contains(&st) {
                            get_prop(tc, p, "body")
                                .filter(|v| v.is_string())
                                .map(|v| v.to_rust_string_lossy(tc))
                        } else {
                            None
                        }
                    })
            };
            if let Some(body) = body_s {
                let cs: Local<v8::Value> = match (is_mod, s_el) {
                    (false, Some(s)) => s.into(),
                    _ => v8::null(scope).into(),
                };
                eval_in_frame(scope, global, el, doc, win, seq, cs, &body);
                if let Some(s) = s_el {
                    dispatch_script_event(scope, global, s, "load");
                }
            } else if let Some(s) = s_el {
                dispatch_script_event(scope, global, s, "error");
            }
        }
        // 4: fetch rejection -> dispatch 'error' on script element
        4 => {
            let Some(rctx) = ctx
                .get_index(scope, 1)
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            else {
                return;
            };
            let Some(s_el) = ctx
                .get_index(scope, 2)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                return;
            };
            if let (Some(el), Some(seq)) = (
                rctx.get_index(scope, 2)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok()),
                rctx.get_index(scope, 3),
            ) {
                if is_seq_live(scope, el, seq) {
                    dispatch_script_event(scope, global, s_el, "error");
                }
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn cb_register_iframe(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let host = Local::<v8::Object>::try_from(args.get(1)).ok();
    let global = scope.get_current_context().global(scope);
    register_iframe_impl(scope, global, slot, el, host);
}

unsafe extern "C" fn cb_register_iframes_in(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(node) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    if !get_prop(scope, node, "querySelectorAll").is_some_and(|v| v.is_function()) {
        return;
    }
    let Ok(scan) = Local::<v8::Object>::try_from(args.get(1)) else {
        return;
    };
    let Some(f_arr) = get_prop(scope, scan, "f").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    if f_arr.length() == 0 {
        return;
    }
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let mut host = Some(global);
    let scan_c = get_prop(scope, scan, "c").is_some_and(|v| v.boolean_value(scope));
    if !scan_c
        && !call_global(scope, global, "_nodeInDocument", &[node.into()])
            .is_some_and(|v| v.boolean_value(scope))
    {
        host = None;
        let mut cur = Some(node);
        while let Some(n) = cur {
            if get_prop(scope, n, "_isIframeDocRoot").is_some_and(|v| v.boolean_value(scope)) {
                host = get_prop(scope, n, "_ownerDoc")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|d| get_prop(scope, d, "_iframeEl"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|ie| get_prop(scope, ie, "_iframeWin"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                break;
            }
            cur = get_prop(scope, n, "parentNode")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        }
    }
    let Some(host_win) = host else {
        return;
    };
    let mut frames = Vec::with_capacity(f_arr.length() as usize);
    for i in 0..f_arr.length() {
        if let Some(nid_v) = f_arr.get_index(scope, i) {
            let nid = nid_v.number_value(scope).unwrap_or(f64::NAN);
            let nv = v8::Number::new(scope, nid);
            if let Some(f) = call_global(scope, global, "_wrapEl", &[nv.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                frames.push(f);
            }
        }
    }
    for f in frames {
        attach_frame_to(scope, global, slot, f, host_win);
    }
}

unsafe extern "C" fn cb_prune_removed_frames(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(scan) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let Some(e_arr) = get_prop(scope, scan, "e").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let slot = args.data().int32_value(scope).unwrap_or(-1);
    let global = scope.get_current_context().global(scope);
    let Some(st) = ir_state(scope, global, slot) else {
        return;
    };
    let (Some(fregs), Some(by_id)) = (
        st.get_index(scope, 1)
            .and_then(|v| Local::<v8::Set>::try_from(v).ok()),
        st.get_index(scope, 2)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok()),
    ) else {
        return;
    };
    let regs_arr = fregs.as_array(scope);
    let mut any = false;
    for i in 0..regs_arr.length() {
        if regs_arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .is_some_and(|r| r.length() > 0)
        {
            any = true;
            break;
        }
    }
    if !any {
        return;
    }
    let gone = v8::Set::new(scope);
    for i in 0..e_arr.length() {
        if let Some(v) = e_arr.get_index(scope, i) {
            let _ = gone.add(scope, v);
        }
    }
    for ri in 0..regs_arr.length() {
        let Some(reg) = regs_arr
            .get_index(scope, ri)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        else {
            continue;
        };
        if reg.length() == 0 {
            continue;
        }
        let mut changed = false;
        let mut host: Option<Local<v8::Object>> = None;
        for i in (0..reg.length()).rev() {
            let Some(f) = reg
                .get_index(scope, i)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            else {
                continue;
            };
            let Some(nid) = get_prop(scope, f, "_nid") else {
                continue;
            };
            if !gone.has(scope, nid).unwrap_or(false) {
                continue;
            }
            host = Some(
                get_prop(scope, f, "_parentWin")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .unwrap_or(global),
            );
            let iv = v8::Integer::new_from_unsigned(scope, i);
            let one = v8::Integer::new(scope, 1);
            let _ = call_method(scope, reg.into(), "splice", &[iv.into(), one.into()]);
            let fid = frame_id_of(scope, f);
            if !fid.is_empty() {
                let fv = v8_str(scope, &fid);
                let _ = by_id.delete(scope, fv.into());
            }
            let fl = v8::Boolean::new(scope, false);
            super::htmlelem_core_d2::def_own_hidden(scope, f, "_iframeRegistered", fl.into());
            let next_seq = get_prop(scope, f, "_iframeLoadSeq")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0)
                + 1;
            let sv = v8::Integer::new(scope, next_seq);
            super::htmlelem_core_d2::def_own_hidden(scope, f, "_iframeLoadSeq", sv.into());
            let nv = v8::null(scope);
            super::htmlelem_core_d2::def_own_hidden(scope, f, "_iframeLoadUrl", nv.into());
            changed = true;
            if get_prop(scope, global, "__diting_frameEvent").is_some_and(|v| v.is_function()) {
                let dk = v8_str(scope, "detached");
                v8::tc_scope!(let tc, scope);
                let _ = call_global(tc, global, "__diting_frameEvent", &[dk.into(), f.into()]);
            }
        }
        if changed {
            if let Some(h) = host {
                reindex_frames(scope, global, h, reg);
            }
        }
    }
}

pub(crate) fn has_registered_frames_in_state(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Array>,
) -> bool {
    if st
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
        .is_some_and(|a| a.length() > 0)
    {
        return true;
    }
    let Some(fregs) = st
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
    else {
        return false;
    };
    if fregs.size() <= 1 {
        return false;
    }
    let regs_arr = fregs.as_array(scope);
    for i in 0..regs_arr.length() {
        if regs_arr
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Array>::try_from(v).ok())
            .is_some_and(|r| r.length() > 0)
        {
            return true;
        }
    }
    false
}

pub fn install_iframe_registry(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let state = v8::Array::new(scope, 4);
    let top_reg = v8::Array::new(scope, 0);
    let frame_regs = v8::Set::new(scope);
    let _ = frame_regs.add(scope, top_reg.into());
    let by_id = v8::Map::new(scope);
    state.set_index(scope, 0, top_reg.into());
    state.set_index(scope, 1, frame_regs.into());
    state.set_index(scope, 2, by_id.into());
    super::domcore_node_d2::cache_ir_state(scope, global, state);
    if let Some(ops) = get_prop(scope, global, "Deno")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "core"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "ops"))
    {
        state.set_index(scope, 3, ops);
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

    install_hidden_val(scope, global, "__diting_frameEvent", f_ev.into());
    install_hidden_val(scope, global, "__diting_findIframeById", f_find.into());
    install_hidden_val(scope, global, "__diting_listFrames", f_list.into());
    install_hidden_val(scope, global, "__diting_pruneRemovedFrames", f_prune.into());
    install_hidden_val(scope, global, "_registerIframe", f_reg.into());
    install_hidden_val(scope, global, "_registerIframesIn", f_reg_in.into());
    install_hidden_val(scope, global, "_runSrcdocScripts", f_srcdoc.into());
}
