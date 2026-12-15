//! Phase D1l: Native iframe browsing-context registry, frame events,
//! numeric `window[idx]` indexing, `srcdoc`/fetched frame script runner,
//! and removal pruning.
//!
//! Replaces: `iframe_registry.js`

use v8::{
    self, FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue,
};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::dom_wrap_sel_d1h::mk_fn;
use super::finalize_window::{
    alloc_patch_slot as alloc_patch_val, make_native_fn, read_patch_slot as read_patch_val, RawCb,
};
use super::iframe_runner_d1l::cb_run_srcdoc_cb;
use super::tail_dom_canvas::alloc_patch_slot;

pub(crate) fn iframe_registry_d1l_external_refs() -> [RawCb; 11] {
    [
        cb_emit_frame_event,
        cb_find_iframe_by_id,
        cb_list_frames,
        cb_frame_idx_get,
        cb_register_iframe,
        cb_register_iframes_in,
        cb_prune_removed_frames,
        cb_run_srcdoc_cb,
        cb_iframe_vp_v2,
        cb_iframe_box_v2,
        cb_iframe_mql_matches_get,
    ]
}

// Shared state slot layout (Array len 4):
// 0: _iframeRegistry Array
// 1: _frameRegs Set (contains _iframeRegistry and per-frame child arrays)
// 2: _framesById Map (frameId -> iframeEl)
// 3: _OPS Object (Deno.core.ops captured at install time)

pub(super) use super::v8_util::read_slot_arr as ir_state;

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

pub(super) fn attach_frame_to<'s>(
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
            if let Some(old_doc) =
                get_prop(scope, f, "_iframeDoc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                super::webmcp_api::on_iframe_doc_unload(scope, global, old_doc, true);
            }
            if let Some(old_win) =
                get_prop(scope, f, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                super::websocket_d1k::close_iframe_owned_websockets(scope, old_win);
            }
            super::htmlelem_core_d2::def_own_hidden(scope, f, "_iframeLoadUrl", nv.into());
            super::htmlelem_core_d2::def_own_hidden(scope, f, "_iframeWinProxy", nv.into());
            super::htmlelem_core_d2::def_own_hidden(scope, f, "_iframeWin", nv.into());
            super::htmlelem_core_d2::def_own_hidden(scope, f, "_iframeDoc", nv.into());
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

use super::v8_util::dom_raw_parse_arr as dom_raw_arr;

fn iframe_doc_of_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    call_global(scope, global, "_ditingIframeDoc", &[el.into()])
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

/// Recursively resolve an iframe document element's viewport `(w, h)` from its
/// host `<iframe>`'s pre-transform content box, supporting arbitrarily nested
/// and CSS-transformed iframes.
pub(super) fn iframe_vp_wh(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    depth: u8,
) -> (f64, f64) {
    if depth >= 8 {
        return (300.0, 150.0);
    }
    if let Some(doc) = iframe_doc_of_el(scope, global, el) {
        if let Some(ifr) =
            get_prop(scope, doc, "_iframeEl").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(nid_v) = get_prop(scope, ifr, "_nid").filter(|v| !v.is_null_or_undefined())
            {
                let nid = nid_v.int32_value(scope).unwrap_or(0);
                let parent_arg = if iframe_doc_of_el(scope, global, ifr).is_some() {
                    let (pw, ph) = iframe_vp_wh(scope, global, ifr, depth + 1);
                    format!("{pw},{ph}")
                } else {
                    String::new()
                };
                v8::tc_scope!(let tc, scope);
                if let Some(arr) = dom_raw_arr(
                    tc,
                    global,
                    "iframe_host_geom",
                    &nid.to_string(),
                    &parent_arg,
                ) {
                    if arr.length() >= 4 {
                        let cw = arr
                            .get_index(tc, 2)
                            .and_then(|v| v.number_value(tc))
                            .unwrap_or(0.0);
                        let ch = arr
                            .get_index(tc, 3)
                            .and_then(|v| v.number_value(tc))
                            .unwrap_or(0.0);
                        if cw > 0.0 && ch > 0.0 {
                            return (cw.round(), ch.round());
                        }
                    }
                } else {
                    // Check if the iframe or any ancestor has `display: none`; per CSSOM View
                    // (`matchMedia-display-none-iframe.html`) a non-rendered iframe has a 0x0 viewport.
                    let mut cur_opt = Some(ifr);
                    let mut hops = 0usize;
                    while let Some(cur) = cur_opt {
                        if hops > 64 {
                            break;
                        }
                        hops += 1;
                        if let Some(cs) = call_global(tc, global, "getComputedStyle", &[cur.into()])
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            let disp = get_prop(tc, cs, "display")
                                .map(|v| v.to_rust_string_lossy(tc))
                                .unwrap_or_default();
                            if disp.eq_ignore_ascii_case("none") {
                                return (0.0, 0.0);
                            }
                        }
                        cur_opt = get_prop(tc, cur, "parentElement")
                            .filter(|v| !v.is_null_or_undefined())
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    }
                }
            }
        }
    }
    (300.0, 150.0)
}

unsafe extern "C" fn cb_iframe_vp_v2(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let (w, h) = match Local::<v8::Object>::try_from(args.get(0)) {
        Ok(el) => iframe_vp_wh(scope, global, el, 0),
        Err(_) => (300.0, 150.0),
    };
    let out = v8::Object::new(scope);
    let wv = v8::Number::new(scope, w);
    let hv = v8::Number::new(scope, h);
    let av = v8_str(scope, &format!("{w},{h}"));
    set_prop(scope, out, "w", wv.into());
    set_prop(scope, out, "h", hv.into());
    set_prop(scope, out, "arg", av.into());
    rv.set(out.into());
}

fn query_box_arr<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'s, v8::Object>,
    local: bool,
) -> Option<(f64, f64, f64, f64)> {
    v8::tc_scope!(let tc, scope);
    let nid = get_prop(tc, el, "_nid")
        .filter(|v| !v.is_null_or_undefined())?
        .int32_value(tc)?;
    let in_iframe = iframe_doc_of_el(tc, global, el).is_some();
    let (op, a2) = if in_iframe {
        let (w, h) = iframe_vp_wh(tc, global, el, 0);
        (
            if local {
                "iframe_local_geom"
            } else {
                "iframe_layout_rect"
            },
            format!("{w},{h}"),
        )
    } else {
        (
            if local { "local_geom" } else { "layout_rect" },
            String::new(),
        )
    };
    let arr = dom_raw_arr(tc, global, op, &nid.to_string(), &a2)?;
    if arr.length() < 4 {
        return None;
    }
    let a0 = arr.get_index(tc, 0)?.number_value(tc)?;
    if !a0.is_finite() {
        return None;
    }
    let a1 = arr.get_index(tc, 1)?.number_value(tc)?;
    let a2 = arr.get_index(tc, 2)?.number_value(tc)?;
    let a3 = arr.get_index(tc, 3)?.number_value(tc)?;
    Some((a0, a1, a2, a3))
}

unsafe extern "C" fn cb_iframe_box_v2(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let want_local = args.data().int32_value(scope).unwrap_or(0) != 0;
    let global = scope.get_current_context().global(scope);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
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
}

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
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
    let cur_media = get_prop(scope, global, "__diting_emulatedMedia")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_else(|| "screen".to_string());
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
        if invert {
            !matched
        } else {
            matched
        }
    })
}

unsafe extern "C" fn cb_iframe_mql_matches_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_val(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        rv.set(v8::Boolean::new(scope, false).into());
        return;
    };
    let (vw, vh) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|win| get_prop(scope, win, "document"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|doc| get_prop(scope, doc, "documentElement"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .map(|de| iframe_vp_wh(scope, global, de, 0))
        .unwrap_or((300.0, 150.0));
    let q = cfg
        .get_index(scope, 1)
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let ok = eval_iframe_mq(scope, global, &q, vw, vh);
    rv.set(v8::Boolean::new(scope, ok).into());
}

pub(super) fn iframe_match_media<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    query_arg: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Value>> {
    let mql_v = call_global(scope, global, "matchMedia", &[query_arg])?;
    let Ok(mql) = Local::<v8::Object>::try_from(mql_v) else {
        return Some(mql_v);
    };
    let cfg = v8::Array::new(scope, 2);
    cfg.set_index(scope, 0, win.into());
    cfg.set_index(scope, 1, query_arg);
    let slot = alloc_patch_val(scope, global, cfg.into());
    if let Some(getter) = make_native_fn(
        scope,
        cb_iframe_mql_matches_get,
        "get matches",
        0,
        Some(slot),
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

pub(super) fn install_iframe_viewport_overrides(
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
