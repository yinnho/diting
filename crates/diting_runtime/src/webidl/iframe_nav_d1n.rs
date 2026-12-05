//! Native WebIDL iframe `location`, `history`, and cross-origin Proxy (Phase D1n-2).
//! Split partner of `iframe_doc_d1n.rs` and `iframe_win_d1n.rs`.

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::new_dom_exception;
use super::finalize_window::{alloc_patch_slot, make_native_fn, read_patch_slot, RawCb};
use super::iframe_doc_d1n::def_own_val;
use super::value_families::{call_method, object_create};
use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, PropertyAttribute, ReturnValue};

pub(crate) fn iframe_nav_d1n_external_refs() -> [RawCb; 9] {
    [
        cb_frame_loc_acc,
        cb_frame_loc_method,
        cb_frame_hist_acc,
        cb_frame_hist_method,
        cb_frame_window_face,
        cb_xo_loc_trap,
        cb_xo_win_trap,
        cb_xo_loc_replace,
        cb_xo_empty_keys,
    ]
}

fn parse_url_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    raw: &str,
    base: Option<&str>,
) -> Option<Local<'s, v8::Object>> {
    v8::tc_scope!(let tc, scope);
    let url_ctor =
        get_prop(tc, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
    let rs = v8_str(tc, raw);
    let res = if let Some(b) = base {
        let bs = v8_str(tc, b);
        url_ctor.new_instance(tc, &[rs.into(), bs.into()])
    } else {
        url_ctor.new_instance(tc, &[rs.into()])
    };
    if tc.has_caught() {
        tc.reset();
        return None;
    }
    res
}

fn page_origin(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    fallback: &str,
) -> String {
    let k = v8_str(scope, "document_url");
    let du = call_global(scope, global, "_domParse", &[k.into()])
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "about:blank".to_string());
    parse_url_obj(scope, global, &du, None)
        .and_then(|u| get_prop(scope, u, "origin"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| fallback.to_string())
}

fn frame_loc_field(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    field: &str,
) -> String {
    let u = get_prop(scope, win, "_url")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "about:blank".to_string());
    if u == "about:srcdoc" {
        return match field {
            "href" => "about:srcdoc".to_string(),
            "origin" => page_origin(scope, global, ""),
            "protocol" => "about:".to_string(),
            "pathname" => "srcdoc".to_string(),
            _ => String::new(),
        };
    }
    if let Some(p) = parse_url_obj(scope, global, &u, None) {
        return get_prop(scope, p, field)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
    }
    match field {
        "href" => u,
        "pathname" => "/".to_string(),
        _ => String::new(),
    }
}

fn frame_loc_navigate(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    iframe_el: Option<Local<'_, v8::Object>>,
    raw: &str,
) {
    let wurl = get_prop(scope, win, "_url")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let base = if wurl.contains("://") {
        wurl
    } else {
        call_global(scope, global, "_docBase", &[])
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default()
    };
    let next = parse_url_obj(scope, global, raw, Some(&base))
        .and_then(|u| get_prop(scope, u, "href"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| raw.to_string());
    let has_loader = get_prop(scope, global, "__diting_loadIframeSrc")
        .map(|v| v.is_function())
        .unwrap_or(false);
    if let Some(el) = iframe_el {
        if has_loader {
            {
                v8::tc_scope!(let tc, scope);
                let sk = v8_str(tc, "src");
                let nv = v8_str(tc, &next);
                let _ = call_method(tc, el, "setAttribute", &[sk.into(), nv.into()]);
                if tc.has_caught() {
                    tc.reset();
                }
            }
            let nv = v8_str(scope, &next);
            let tr = v8::Boolean::new(scope, true);
            let _ = call_global(
                scope,
                global,
                "__diting_loadIframeSrc",
                &[el.into(), nv.into(), tr.into()],
            );
            return;
        }
    }
    let nv = v8_str(scope, &next);
    set_prop(scope, win, "_url", nv.into());
}

// data: [win, iframeEl, op]
// op: 0=href, 1=origin, 2=protocol, 3=host, 4=hostname, 5=port, 6=pathname, 7=search, 8=hash, 9=set href
unsafe extern "C" fn cb_frame_loc_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(win) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let iframe_el = cfg
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let op = cfg
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    if op == 9 {
        let raw = args.get(0).to_rust_string_lossy(scope);
        frame_loc_navigate(scope, global, win, iframe_el, &raw);
        return;
    }
    let field = match op {
        0 => "href",
        1 => "origin",
        2 => "protocol",
        3 => "host",
        4 => "hostname",
        5 => "port",
        6 => "pathname",
        7 => "search",
        8 => "hash",
        _ => return,
    };
    let val = frame_loc_field(scope, global, win, field);
    rv.set(v8_str(scope, &val).into());
}

// data: [win, iframeEl, op] (0=toString, 1=assign, 2=replace, 3=reload)
unsafe extern "C" fn cb_frame_loc_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(win) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let iframe_el = cfg
        .get_index(scope, 1)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let op = cfg
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    match op {
        0 => {
            let href = frame_loc_field(scope, global, win, "href");
            rv.set(v8_str(scope, &href).into());
        }
        1 | 2 => {
            let raw = args.get(0).to_rust_string_lossy(scope);
            frame_loc_navigate(scope, global, win, iframe_el, &raw);
        }
        3 => {
            let href = frame_loc_field(scope, global, win, "href");
            frame_loc_navigate(scope, global, win, iframe_el, &href);
        }
        _ => {}
    }
}

fn mk_loc_cfg_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    iframe_el: Local<'_, v8::Value>,
    op: i32,
) -> Local<'s, v8::Value> {
    let cfg = v8::Array::new(scope, 3);
    cfg.set_index(scope, 0, win.into());
    cfg.set_index(scope, 1, iframe_el);
    let ov = v8::Integer::new(scope, op);
    cfg.set_index(scope, 2, ov.into());
    alloc_patch_slot(scope, global, cfg.into())
}

pub(super) fn make_frame_location<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    iframe_el: Local<'_, v8::Value>,
) -> Local<'s, v8::Object> {
    let loc = v8::Object::new(scope);
    let Some(obj_ctor) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return loc;
    };
    let fields: [(&str, i32, bool); 9] = [
        ("href", 0, true),
        ("origin", 1, false),
        ("protocol", 2, false),
        ("host", 3, false),
        ("hostname", 4, false),
        ("port", 5, false),
        ("pathname", 6, false),
        ("search", 7, false),
        ("hash", 8, false),
    ];
    for (name, op, has_set) in fields {
        let slot = mk_loc_cfg_slot(scope, global, win, iframe_el, op);
        let gn = format!("get {name}");
        if let Some(gf) = make_native_fn(scope, cb_frame_loc_acc, &gn, 0, Some(slot)) {
            let desc = v8::Object::new(scope);
            let tr = v8::Boolean::new(scope, true);
            set_prop(scope, desc, "get", gf.into());
            if has_set {
                let sslot = mk_loc_cfg_slot(scope, global, win, iframe_el, 9);
                if let Some(sf) =
                    make_native_fn(scope, cb_frame_loc_acc, "set href", 1, Some(sslot))
                {
                    set_prop(scope, desc, "set", sf.into());
                }
            }
            set_prop(scope, desc, "enumerable", tr.into());
            set_prop(scope, desc, "configurable", tr.into());
            let k = v8_str(scope, name);
            let _ = call_method(
                scope,
                obj_ctor,
                "defineProperty",
                &[loc.into(), k.into(), desc.into()],
            );
        }
    }
    for (name, len, op) in [
        ("toString", 0, 0),
        ("assign", 1, 1),
        ("replace", 1, 2),
        ("reload", 0, 3),
    ] {
        let slot = mk_loc_cfg_slot(scope, global, win, iframe_el, op);
        if let Some(f) = make_native_fn(scope, cb_frame_loc_method, name, len, Some(slot)) {
            set_prop(scope, loc, name, f.into());
        }
    }
    loc
}

// History state object: { win, stack: [{state, url}], idx: 0, sr: 'auto' }
// cb_frame_hist_acc data: [hst, op] (0=length, 1=state, 2=get sr, 3=set sr)
unsafe extern "C" fn cb_frame_hist_acc(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(hst) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let op = cfg
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    match op {
        0 => {
            let len = get_prop(scope, hst, "stack")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .map(|a| a.length())
                .unwrap_or(0);
            rv.set(v8::Integer::new_from_unsigned(scope, len).into());
        }
        1 => {
            let idx = get_prop(scope, hst, "idx")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            if let Some(entry) = get_prop(scope, hst, "stack")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .and_then(|a| a.get_index(scope, idx))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(st) = get_prop(scope, entry, "state") {
                    rv.set(st);
                    return;
                }
            }
            rv.set(v8::null(scope).into());
        }
        2 => {
            if let Some(sr) = get_prop(scope, hst, "sr") {
                rv.set(sr);
            }
        }
        3 => {
            let s = args.get(0).to_rust_string_lossy(scope);
            if s == "auto" || s == "manual" {
                let sv = v8_str(scope, &s);
                set_prop(scope, hst, "sr", sv.into());
            }
        }
        _ => {}
    }
}

fn hist_resolve_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    url_val: Local<'_, v8::Value>,
) -> Option<String> {
    let cur = get_prop(scope, win, "_url")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "about:blank".to_string());
    if url_val.is_null() || url_val.is_undefined() {
        return Some(cur);
    }
    let raw = url_val.to_rust_string_lossy(scope);
    if (cur.starts_with("about:") || !cur.contains("://")) && raw.starts_with('#') {
        let base = cur.split('#').next().unwrap_or("");
        return Some(format!("{base}{raw}"));
    }
    let cur_origin = parse_url_obj(scope, global, &cur, None)
        .and_then(|u| get_prop(scope, u, "origin"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "null".to_string());
    let Some(resolved) = parse_url_obj(scope, global, &raw, Some(&cur)) else {
        let msg = format!(
            "A history state object with URL '{raw}' cannot be created in a document with origin '{cur_origin}'"
        );
        let exc = new_dom_exception(scope, &msg, "SecurityError");
        scope.throw_exception(exc);
        return None;
    };
    let res_origin = get_prop(scope, resolved, "origin")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let res_href = get_prop(scope, resolved, "href")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if res_origin != cur_origin {
        let msg = format!(
            "A history state object with URL '{res_href}' cannot be created in a document with origin '{cur_origin}'"
        );
        let exc = new_dom_exception(scope, &msg, "SecurityError");
        scope.throw_exception(exc);
        return None;
    }
    Some(res_href)
}

fn hist_sync_url(scope: &mut v8::PinScope<'_, '_>, win: Local<'_, v8::Object>, url: &str) {
    let uv = v8_str(scope, url);
    set_prop(scope, win, "_url", uv.into());
    if let Some(doc) =
        get_prop(scope, win, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        set_prop(scope, doc, "_url", uv.into());
    }
}

// cb_frame_hist_method data: [hst, op] (0=pushState, 1=replaceState, 2=back, 3=forward, 4=go)
unsafe extern "C" fn cb_frame_hist_method(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(hst) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(win) = get_prop(scope, hst, "win").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(stack) =
        get_prop(scope, hst, "stack").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let op = cfg
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    match op {
        0 | 1 => {
            let Some(next_url) = hist_resolve_url(scope, global, win, args.get(2)) else {
                return;
            };
            let st_val = if args.get(0).is_undefined() {
                v8::null(scope).into()
            } else {
                args.get(0)
            };
            let entry = v8::Object::new(scope);
            let uv = v8_str(scope, &next_url);
            set_prop(scope, entry, "state", st_val);
            set_prop(scope, entry, "url", uv.into());
            let idx = get_prop(scope, hst, "idx")
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(0);
            if op == 0 {
                let new_len = v8::Integer::new_from_unsigned(scope, idx + 1);
                set_prop(scope, stack.into(), "length", new_len.into());
                let _ = call_method(scope, stack.into(), "push", &[entry.into()]);
                let next_idx =
                    v8::Integer::new_from_unsigned(scope, stack.length().saturating_sub(1));
                set_prop(scope, hst, "idx", next_idx.into());
            } else {
                stack.set_index(scope, idx, entry.into());
            }
            hist_sync_url(scope, win, &next_url);
        }
        2 => {
            let d = v8::Integer::new(scope, -1);
            let _ = call_method(scope, args.this(), "go", &[d.into()]);
        }
        3 => {
            let d = v8::Integer::new(scope, 1);
            let _ = call_method(scope, args.this(), "go", &[d.into()]);
        }
        4 => {
            let delta = args.get(0).int32_value(scope).unwrap_or(0);
            let idx = get_prop(scope, hst, "idx")
                .and_then(|v| v.int32_value(scope))
                .unwrap_or(0);
            let target = idx + delta;
            if target < 0 || target >= stack.length() as i32 || target == idx {
                return;
            }
            let tv = v8::Integer::new(scope, target);
            set_prop(scope, hst, "idx", tv.into());
            if let Some(entry) = stack
                .get_index(scope, target as u32)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                if let Some(u) = get_prop(scope, entry, "url") {
                    let us = u.to_rust_string_lossy(scope);
                    hist_sync_url(scope, win, &us);
                }
            }
        }
        _ => {}
    }
}

fn mk_hist_cfg_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    hst: Local<'_, v8::Object>,
    op: i32,
) -> Local<'s, v8::Value> {
    let cfg = v8::Array::new(scope, 2);
    cfg.set_index(scope, 0, hst.into());
    let ov = v8::Integer::new(scope, op);
    cfg.set_index(scope, 1, ov.into());
    alloc_patch_slot(scope, global, cfg.into())
}

pub(super) fn make_frame_history<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let hst = v8::Object::new(scope);
    let init_url = get_prop(scope, win, "_url")
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| v8_str(scope, "about:blank").into());
    let first = v8::Object::new(scope);
    let nl = v8::null(scope);
    set_prop(scope, first, "state", nl.into());
    set_prop(scope, first, "url", init_url);
    let stack = v8::Array::new(scope, 1);
    stack.set_index(scope, 0, first.into());
    let z = v8::Integer::new(scope, 0);
    let auto_s = v8_str(scope, "auto");
    set_prop(scope, hst, "win", win.into());
    set_prop(scope, hst, "stack", stack.into());
    set_prop(scope, hst, "idx", z.into());
    set_prop(scope, hst, "sr", auto_s.into());

    let proto = get_prop(scope, global, "History")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    let h = proto
        .and_then(|p| object_create(scope, p))
        .unwrap_or_else(|| v8::Object::new(scope));

    let Some(obj_ctor) =
        get_prop(scope, global, "Object").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return h;
    };
    for (name, op, set_op) in [
        ("length", 0, None),
        ("state", 1, None),
        ("scrollRestoration", 2, Some(3)),
    ] {
        let gslot = mk_hist_cfg_slot(scope, global, hst, op);
        let gn = format!("get {name}");
        if let Some(gf) = make_native_fn(scope, cb_frame_hist_acc, &gn, 0, Some(gslot)) {
            let desc = v8::Object::new(scope);
            let tr = v8::Boolean::new(scope, true);
            set_prop(scope, desc, "get", gf.into());
            if let Some(sop) = set_op {
                let sslot = mk_hist_cfg_slot(scope, global, hst, sop);
                let sn = format!("set {name}");
                if let Some(sf) = make_native_fn(scope, cb_frame_hist_acc, &sn, 1, Some(sslot)) {
                    set_prop(scope, desc, "set", sf.into());
                }
            }
            set_prop(scope, desc, "enumerable", tr.into());
            set_prop(scope, desc, "configurable", tr.into());
            let k = v8_str(scope, name);
            let _ = call_method(
                scope,
                obj_ctor,
                "defineProperty",
                &[h.into(), k.into(), desc.into()],
            );
        }
    }
    for (name, len, op) in [
        ("pushState", 3, 0),
        ("replaceState", 3, 1),
        ("back", 0, 2),
        ("forward", 0, 3),
        ("go", 1, 4),
    ] {
        let slot = mk_hist_cfg_slot(scope, global, hst, op);
        if let Some(f) = make_native_fn(scope, cb_frame_hist_method, name, len, Some(slot)) {
            let k = v8_str(scope, name);
            let _ = h.define_own_property(scope, k.into(), f.into(), PropertyAttribute::NONE);
        }
    }
    h
}

fn is_xo_allowed(prop: &str) -> bool {
    matches!(
        prop,
        "postMessage"
            | "closed"
            | "frames"
            | "length"
            | "location"
            | "opener"
            | "parent"
            | "self"
            | "top"
            | "window"
            | "blur"
            | "close"
            | "focus"
            | "then"
    )
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn throw_xo_sec_err(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let po = page_origin(scope, global, "null");
    let msg = format!("Blocked a frame with origin \"{po}\" from accessing a cross-origin frame.");
    let exc = new_dom_exception(scope, &msg, "SecurityError");
    scope.throw_exception(exc);
}

fn is_same_origin_frame(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    if get_prop(scope, el, "hasAttribute")
        .map(|v| v.is_function())
        .unwrap_or(false)
    {
        let sd = v8_str(scope, "srcdoc");
        if call_method(scope, el, "hasAttribute", &[sd.into()])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            return true;
        }
    }
    let frame_url = get_prop(scope, el, "_iframeDoc")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "_url"))
        .filter(|v| v.boolean_value(scope))
        .or_else(|| get_prop(scope, el, "src").filter(|v| v.boolean_value(scope)))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if frame_url.is_empty()
        || frame_url == "about:blank"
        || frame_url == "about:srcdoc"
        || !frame_url.contains("://")
    {
        return true;
    }
    let po = page_origin(scope, global, "");
    let Some(fu) = parse_url_obj(scope, global, &frame_url, None) else {
        return true;
    };
    let fo = get_prop(scope, fu, "origin")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    po == fo
}

unsafe extern "C" fn cb_xo_loc_replace(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Some(target) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    if let Some(loc) =
        get_prop(scope, target, "location").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, loc, "replace", &[args.get(0)]);
    }
}

// data: [target, is_set_bool]
unsafe extern "C" fn cb_xo_loc_trap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let Some(target) = cfg
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let is_set = cfg
        .get_index(scope, 1)
        .map(|v| v.boolean_value(scope))
        .unwrap_or(false);
    let prop = args.get(1);
    if !is_set {
        if prop.is_string() {
            let ps = prop.to_rust_string_lossy(scope);
            if ps == "replace" {
                let tslot = alloc_patch_slot(scope, global, target.into());
                if let Some(f) = make_native_fn(scope, cb_xo_loc_replace, "replace", 1, Some(tslot))
                {
                    rv.set(f.into());
                }
                return;
            }
            if ps == "then" {
                rv.set(v8::undefined(scope).into());
                return;
            }
        }
        throw_xo_sec_err(scope, global);
    } else {
        if prop.is_string() && prop.to_rust_string_lossy(scope) == "href" {
            if let Some(loc) = get_prop(scope, target, "location")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                set_prop(scope, loc, "href", args.get(2));
            }
            rv.set(v8::Boolean::new(scope, true).into());
            return;
        }
        throw_xo_sec_err(scope, global);
    }
}

unsafe extern "C" fn cb_xo_empty_keys(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    rv.set(v8::Array::new(scope, 0).into());
}

// data: [xo_loc, proxy_holder_arr, op] (0=get, 1=set, 2=has, 3=getOwnPropertyDescriptor)
unsafe extern "C" fn cb_xo_win_trap(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Some(cfg) =
        read_patch_slot(scope, args.data()).and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    let op = cfg
        .get_index(scope, 2)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let prop = args.get(1);
    let prop_str = if prop.is_string() {
        Some(prop.to_rust_string_lossy(scope))
    } else {
        None
    };

    match op {
        0 => {
            if let Some(ps) = prop_str.as_deref() {
                if ps == "then" {
                    rv.set(v8::undefined(scope).into());
                    return;
                }
                if ps == "location" {
                    if let Some(xl) = cfg.get_index(scope, 0) {
                        rv.set(xl);
                    }
                    return;
                }
                if ps == "window" || ps == "self" || ps == "frames" {
                    if let Some(p) = cfg
                        .get_index(scope, 1)
                        .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                        .and_then(|a| a.get_index(scope, 0))
                    {
                        rv.set(p);
                    }
                    return;
                }
                if is_ascii_digits(ps) || is_xo_allowed(ps) {
                    if let Ok(t) = Local::<v8::Object>::try_from(args.get(0)) {
                        if let Some(v) = t.get(scope, prop) {
                            if let Ok(f) = Local::<v8::Object>::try_from(v) {
                                if v.is_function() {
                                    if let Some(bound) = call_method(scope, f, "bind", &[t.into()])
                                    {
                                        rv.set(bound);
                                        return;
                                    }
                                }
                            }
                            rv.set(v);
                            return;
                        }
                    }
                }
            }
            throw_xo_sec_err(scope, global);
        }
        1 => {
            if prop_str.as_deref() == Some("location") {
                if let Ok(t) = Local::<v8::Object>::try_from(args.get(0)) {
                    if let Some(loc) = get_prop(scope, t, "location")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        set_prop(scope, loc, "href", args.get(2));
                    }
                }
                rv.set(v8::Boolean::new(scope, true).into());
                return;
            }
            throw_xo_sec_err(scope, global);
        }
        2 => {
            let ok = prop_str
                .as_deref()
                .map(|ps| is_ascii_digits(ps) || is_xo_allowed(ps))
                .unwrap_or(false);
            rv.set(v8::Boolean::new(scope, ok).into());
        }
        3 => {
            if let Some(ps) = prop_str.as_deref() {
                if is_xo_allowed(ps) {
                    let desc = v8::Object::new(scope);
                    let tr = v8::Boolean::new(scope, true);
                    let fl = v8::Boolean::new(scope, false);
                    let und = v8::undefined(scope);
                    set_prop(scope, desc, "configurable", tr.into());
                    set_prop(scope, desc, "enumerable", fl.into());
                    set_prop(scope, desc, "writable", fl.into());
                    set_prop(scope, desc, "value", und.into());
                    rv.set(desc.into());
                    return;
                }
            }
            throw_xo_sec_err(scope, global);
        }
        _ => {}
    }
}

pub(super) unsafe extern "C" fn cb_frame_window_face(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        rv.set(v8::null(scope).into());
        return;
    };
    let Some(target) =
        get_prop(scope, el, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        rv.set(v8::null(scope).into());
        return;
    };
    if is_same_origin_frame(scope, global, el) {
        rv.set(target.into());
        return;
    }
    if let Some(cached) = get_prop(scope, el, "_iframeXWin") {
        if cached.boolean_value(scope) {
            rv.set(cached);
            return;
        }
    }
    let loc_handler = v8::Object::new(scope);
    let loc_get_cfg = v8::Array::new(scope, 2);
    loc_get_cfg.set_index(scope, 0, target.into());
    let fl = v8::Boolean::new(scope, false);
    loc_get_cfg.set_index(scope, 1, fl.into());
    let loc_get_slot = alloc_patch_slot(scope, global, loc_get_cfg.into());
    if let Some(f) = make_native_fn(scope, cb_xo_loc_trap, "get", 2, Some(loc_get_slot)) {
        set_prop(scope, loc_handler, "get", f.into());
    }
    let loc_set_cfg = v8::Array::new(scope, 2);
    loc_set_cfg.set_index(scope, 0, target.into());
    let tr = v8::Boolean::new(scope, true);
    loc_set_cfg.set_index(scope, 1, tr.into());
    let loc_set_slot = alloc_patch_slot(scope, global, loc_set_cfg.into());
    if let Some(f) = make_native_fn(scope, cb_xo_loc_trap, "set", 3, Some(loc_set_slot)) {
        set_prop(scope, loc_handler, "set", f.into());
    }
    let loc_target = v8::Object::new(scope);
    let Some(xo_loc) = v8::Proxy::new(scope, loc_target, loc_handler) else {
        return;
    };

    let holder = v8::Array::new(scope, 1);
    let win_handler = v8::Object::new(scope);
    for (tname, len, op) in [
        ("get", 2, 0),
        ("set", 3, 1),
        ("has", 2, 2),
        ("getOwnPropertyDescriptor", 2, 3),
    ] {
        let cfg = v8::Array::new(scope, 3);
        cfg.set_index(scope, 0, xo_loc.into());
        cfg.set_index(scope, 1, holder.into());
        let ov = v8::Integer::new(scope, op);
        cfg.set_index(scope, 2, ov.into());
        let slot = alloc_patch_slot(scope, global, cfg.into());
        if let Some(f) = make_native_fn(scope, cb_xo_win_trap, tname, len, Some(slot)) {
            set_prop(scope, win_handler, tname, f.into());
        }
    }
    if let Some(ok_fn) = make_native_fn(scope, cb_xo_empty_keys, "ownKeys", 0, None) {
        set_prop(scope, win_handler, "ownKeys", ok_fn.into());
    }
    let Some(proxy) = v8::Proxy::new(scope, target, win_handler) else {
        return;
    };
    holder.set_index(scope, 0, proxy.into());
    def_own_val(scope, global, el, "_iframeXWin", proxy.into());
    rv.set(proxy.into());
}
