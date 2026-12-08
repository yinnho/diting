//! Native WebIDL iframe `location`, `history`, and cross-origin Proxy (Phase D1n-2).
//! Split partner of `iframe_doc_d1n.rs` and `iframe_win_d1n.rs`.

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::new_dom_exception;
use super::finalize_window::{make_native_fn, read_patch_slot, RawCb};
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

pub(super) fn active_incumbent_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let cont = scope.get_continuation_preserved_embedder_data();
    if cont.is_object() && !cont.is_null() && !cont.strict_equals(global.into()) {
        if let Ok(w) = Local::<v8::Object>::try_from(cont) {
            return Some(w);
        }
    }
    get_prop(scope, global, "__diting_incumbentWindow")
        .filter(|v| v.is_object() && !v.is_null() && !v.strict_equals(global.into()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn swap_incumbent_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    next: Local<'_, v8::Value>,
) -> (Local<'s, v8::Value>, Local<'s, v8::Value>) {
    let prev_prop = get_prop(scope, global, "__diting_incumbentWindow")
        .unwrap_or_else(|| v8::undefined(scope).into());
    let prev_cont = scope.get_continuation_preserved_embedder_data();
    set_prop(scope, global, "__diting_incumbentWindow", next);
    scope.set_continuation_preserved_embedder_data(next);
    (prev_prop, prev_cont)
}

pub(super) fn restore_incumbent_window(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    saved: (Local<'_, v8::Value>, Local<'_, v8::Value>),
) {
    set_prop(scope, global, "__diting_incumbentWindow", saved.0);
    scope.set_continuation_preserved_embedder_data(saved.1);
}

pub(super) fn window_base_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
) -> String {
    if let Some(w) = win_opt {
        if let Some(bu) = get_prop(scope, w, "document")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|d| get_prop(scope, d, "baseURI"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| s.contains("://"))
        {
            return bu;
        }
        if let Some(wu) = get_prop(scope, w, "_url")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| s.contains("://"))
        {
            return wu;
        }
    }
    call_global(scope, global, "_docBase", &[])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "about:blank".to_string())
}

pub(super) fn window_origin(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    fallback: &str,
) -> String {
    if let Some(w) = win_opt {
        let u = get_prop(scope, w, "_url")
            .filter(|v| v.boolean_value(scope))
            .or_else(|| {
                get_prop(scope, w, "frameElement")
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|el| get_prop(scope, el, "src"))
                    .filter(|v| v.boolean_value(scope))
            })
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if u.is_empty() || u == "about:blank" || u == "about:srcdoc" || !u.contains("://") {
            return page_origin(scope, global, fallback);
        }
        if let Ok(parsed) = url::Url::parse(&u) {
            let o = parsed.origin().ascii_serialization();
            return if o.is_empty() {
                fallback.to_string()
            } else {
                o
            };
        }
        return parse_url_obj(scope, global, &u, None)
            .and_then(|uo| get_prop(scope, uo, "origin"))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_else(|| fallback.to_string());
    }
    page_origin(scope, global, fallback)
}

pub(super) fn parse_target_origin_arg(
    scope: &mut v8::PinScope<'_, '_>,
    arg: Local<'_, v8::Value>,
) -> Option<String> {
    if arg.is_null_or_undefined() {
        return Some("*".to_string());
    }
    if arg.is_string() {
        let s = arg.to_rust_string_lossy(scope);
        return (!s.is_empty()).then_some(s);
    }
    if let Ok(opts) = Local::<v8::Object>::try_from(arg) {
        let tk = v8_str(scope, "targetOrigin");
        let tv = opts.get(scope, tk.into())?;
        if tv.is_undefined() {
            return Some("/".to_string());
        }
        let s = tv.to_string(scope)?.to_rust_string_lossy(scope);
        return (!s.is_empty()).then_some(s);
    }
    None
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
    _global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    iframe_el: Local<'_, v8::Value>,
    op: i32,
) -> Local<'s, v8::Value> {
    let cfg = v8::Array::new(scope, 3);
    cfg.set_index(scope, 0, win.into());
    cfg.set_index(scope, 1, iframe_el);
    let ov = v8::Integer::new(scope, op);
    cfg.set_index(scope, 2, ov.into());
    cfg.into()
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
fn frame_hist_priv_key<'s>(scope: &mut v8::PinScope<'s, '_>) -> Local<'s, v8::Private> {
    let k = v8_str(scope, "diting.frameHistoryState");
    v8::Private::for_api(scope, Some(k))
}

pub(super) fn frame_hist_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    receiver: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pk = frame_hist_priv_key(scope);
    receiver
        .get_private(scope, pk)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn exec_frame_hist_acc(
    scope: &mut v8::PinScope<'_, '_>,
    hst: Local<'_, v8::Object>,
    op: i32,
    args: &FunctionCallbackArguments<'_>,
    rv: &mut ReturnValue<'_, v8::Value>,
) {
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

unsafe extern "C" fn cb_frame_hist_acc(info: *const FunctionCallbackInfo) {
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
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let this_obj = args.this();
    if let Some(hst) = frame_hist_state(scope, this_obj) {
        exec_frame_hist_acc(scope, hst, op, &args, &mut rv);
        return;
    }
    if super::history_mo_d1i::is_main_history(scope, this_obj) {
        super::history_mo_d1i::exec_main_hist_acc(scope, global, this_obj, op, &args, &mut rv);
        return;
    }
    super::convert::throw_type_error(scope, "Illegal invocation");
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

pub(super) fn exec_frame_hist_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    this_obj: Local<'s, v8::Object>,
    hst: Local<'s, v8::Object>,
    op: i32,
    args: &FunctionCallbackArguments<'s>,
) {
    let Some(win) = get_prop(scope, hst, "win").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let Some(stack) =
        get_prop(scope, hst, "stack").and_then(|v| Local::<v8::Array>::try_from(v).ok())
    else {
        return;
    };
    match op {
        0 | 1 => {
            if args.length() < 2 {
                super::convert::throw_type_error(
                    scope,
                    &format!(
                        "Failed to execute '{}' on 'History': 2 arguments required, but only {} present.",
                        if op == 0 { "pushState" } else { "replaceState" },
                        args.length()
                    ),
                );
                return;
            }
            let Some(st_val) =
                super::clone_worker_d1h::structured_clone_value(scope, global, args.get(0))
            else {
                return;
            };
            let Some(next_url) = hist_resolve_url(scope, global, win, args.get(2)) else {
                return;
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
            let _ = call_method(scope, this_obj, "go", &[d.into()]);
        }
        3 => {
            let d = v8::Integer::new(scope, 1);
            let _ = call_method(scope, this_obj, "go", &[d.into()]);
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
    let op = cfg
        .get_index(scope, 1)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(-1);
    let this_obj = args.this();
    if let Some(hst) = frame_hist_state(scope, this_obj) {
        exec_frame_hist_method(scope, global, this_obj, hst, op, &args);
        return;
    }
    if super::history_mo_d1i::is_main_history(scope, this_obj) {
        super::history_mo_d1i::exec_main_hist_method(scope, global, this_obj, op, &args);
        return;
    }
    super::convert::throw_type_error(scope, "Illegal invocation");
}

fn mk_hist_cfg_slot<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    hst: Local<'_, v8::Object>,
    op: i32,
) -> Local<'s, v8::Value> {
    let cfg = v8::Array::new(scope, 2);
    cfg.set_index(scope, 0, hst.into());
    let ov = v8::Integer::new(scope, op);
    cfg.set_index(scope, 1, ov.into());
    cfg.into()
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
    let pk = frame_hist_priv_key(scope);
    let _ = h.set_private(scope, pk, hst.into());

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
    let inc = active_incumbent_window(scope, global);
    let po = window_origin(scope, global, inc, "null");
    let msg = format!("Blocked a frame with origin \"{po}\" from accessing a cross-origin frame.");
    let exc = new_dom_exception(scope, &msg, "SecurityError");
    scope.throw_exception(exc);
}

fn is_same_origin_frame(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    let inc = active_incumbent_window(scope, global);
    let caller_origin = window_origin(scope, global, inc, "");
    if get_prop(scope, el, "hasAttribute")
        .map(|v| v.is_function())
        .unwrap_or(false)
    {
        let sd = v8_str(scope, "srcdoc");
        if call_method(scope, el, "hasAttribute", &[sd.into()])
            .map(|v| v.boolean_value(scope))
            .unwrap_or(false)
        {
            return caller_origin == page_origin(scope, global, "");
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
        return caller_origin == page_origin(scope, global, "");
    }
    let Some(fu) = parse_url_obj(scope, global, &frame_url, None) else {
        return true;
    };
    let fo = get_prop(scope, fu, "origin")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    caller_origin == fo
}

fn find_named_child_frame<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    want_name: &str,
) -> Option<Local<'s, v8::Value>> {
    if want_name.is_empty() {
        return None;
    }
    let frames = get_prop(scope, win, "__ditingFrames")
        .and_then(|v| Local::<v8::Array>::try_from(v).ok())?;
    let nk = v8_str(scope, "name");
    for i in 0..frames.length() {
        let Some(el) = frames
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let nm = call_method(scope, el, "getAttribute", &[nk.into()])
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if nm == want_name {
            return frame_window_face_for(scope, global, el);
        }
    }
    None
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
                if let Some(cached) =
                    get_prop(scope, target, "_xoReplaceFn").filter(|v| v.is_function())
                {
                    rv.set(cached);
                    return;
                }
                if let Some(f) =
                    make_native_fn(scope, cb_xo_loc_replace, "replace", 1, Some(target.into()))
                {
                    def_own_val(scope, global, target, "_xoReplaceFn", f.into());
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
                if let Ok(t) = Local::<v8::Object>::try_from(args.get(0)) {
                    if is_ascii_digits(ps) || is_xo_allowed(ps) {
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
                    if let Some(named_child) = find_named_child_frame(scope, global, t, ps) {
                        rv.set(named_child);
                        return;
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
                .map(|ps| {
                    is_ascii_digits(ps)
                        || is_xo_allowed(ps)
                        || Local::<v8::Object>::try_from(args.get(0))
                            .ok()
                            .and_then(|t| find_named_child_frame(scope, global, t, ps))
                            .is_some()
                })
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

pub(super) fn ensure_xo_window_proxy<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Option<Local<'_, v8::Object>>,
    target: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    if let Some(el) = el {
        if let Some(cached) = get_prop(scope, el, "_iframeXWin") {
            if cached.boolean_value(scope) {
                return Some(cached);
            }
        }
    }
    let loc_handler = v8::Object::new(scope);
    let loc_get_cfg = v8::Array::new(scope, 2);
    loc_get_cfg.set_index(scope, 0, target.into());
    let fl = v8::Boolean::new(scope, false);
    loc_get_cfg.set_index(scope, 1, fl.into());
    if let Some(f) = make_native_fn(scope, cb_xo_loc_trap, "get", 2, Some(loc_get_cfg.into())) {
        set_prop(scope, loc_handler, "get", f.into());
    }
    let loc_set_cfg = v8::Array::new(scope, 2);
    loc_set_cfg.set_index(scope, 0, target.into());
    let tr = v8::Boolean::new(scope, true);
    loc_set_cfg.set_index(scope, 1, tr.into());
    if let Some(f) = make_native_fn(scope, cb_xo_loc_trap, "set", 3, Some(loc_set_cfg.into())) {
        set_prop(scope, loc_handler, "set", f.into());
    }
    let loc_target = v8::Object::new(scope);
    let xo_loc = v8::Proxy::new(scope, loc_target, loc_handler)?;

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
        if let Some(f) = make_native_fn(scope, cb_xo_win_trap, tname, len, Some(cfg.into())) {
            set_prop(scope, win_handler, tname, f.into());
        }
    }
    if let Some(ok_fn) = make_native_fn(scope, cb_xo_empty_keys, "ownKeys", 0, None) {
        set_prop(scope, win_handler, "ownKeys", ok_fn.into());
    }
    let proxy = v8::Proxy::new(scope, target, win_handler)?;
    holder.set_index(scope, 0, proxy.into());
    if let Some(el) = el {
        def_own_val(scope, global, el, "_iframeXWin", proxy.into());
    }
    Some(proxy.into())
}

pub(super) fn frame_window_face_for<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let target =
        get_prop(scope, el, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok())?;
    if !get_prop(scope, el, "_iframeBlocked").is_some_and(|v| v.boolean_value(scope))
        && is_same_origin_frame(scope, global, el)
    {
        return Some(target.into());
    }
    ensure_xo_window_proxy(scope, global, Some(el), target)
}

pub(super) fn window_proxy_for_receiver<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    sender_win: Option<Local<'s, v8::Object>>,
    receiver_win: Option<Local<'_, v8::Object>>,
) -> Local<'s, v8::Value> {
    let Some(sw) = sender_win else {
        return global.into();
    };
    let sender_origin = window_origin(scope, global, Some(sw), "");
    let recv_origin = window_origin(scope, global, receiver_win, "");
    if !sender_origin.is_empty() && sender_origin == recv_origin {
        return sw.into();
    }
    let fe =
        get_prop(scope, sw, "frameElement").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    ensure_xo_window_proxy(scope, global, fe, sw).unwrap_or_else(|| sw.into())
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
    if let Some(face) = frame_window_face_for(scope, global, el) {
        rv.set(face);
    } else {
        rv.set(v8::null(scope).into());
    }
}
