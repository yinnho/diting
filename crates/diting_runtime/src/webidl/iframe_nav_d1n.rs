//! Native WebIDL iframe `location`, `history`, and cross-origin Proxy (Phase D1n-2).
//! Split partner of `iframe_doc_d1n.rs` and `iframe_win_d1n.rs`.

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::new_dom_exception;
use super::finalize_window::{make_native_fn, read_patch_slot, RawCb};
pub(super) use super::iframe_proxy_d1n::{
    cb_frame_window_face, cb_xo_empty_keys, cb_xo_loc_replace, cb_xo_loc_trap, cb_xo_win_trap,
    frame_window_face_for, window_proxy_for_receiver,
};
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
    if get_prop(scope, global, "document").is_none_or(|v| v.is_null_or_undefined()) {
        if let Some(orig) = get_prop(scope, global, "origin")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty())
        {
            return orig;
        }
        if let Some(loc_orig) = get_prop(scope, global, "location")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|l| get_prop(scope, l, "origin"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty())
        {
            return loc_orig;
        }
    }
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
    } else if get_prop(scope, global, "document").is_none_or(|v| v.is_null_or_undefined()) {
        if let Some(href) = get_prop(scope, global, "location")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|l| get_prop(scope, l, "href"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty())
        {
            return href;
        }
    }
    call_global(scope, global, "_docBase", &[])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "about:blank".to_string())
}

pub(super) fn is_sandboxed_opaque(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let sk = v8_str(scope, "sandbox");
    let has_sb = get_prop(scope, el, "hasAttribute").is_some_and(|v| v.is_function())
        && call_method(scope, el, "hasAttribute", &[sk.into()])
            .is_some_and(|v| v.boolean_value(scope));
    if !has_sb {
        return false;
    }
    let val = call_method(scope, el, "getAttribute", &[sk.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    !val.split_ascii_whitespace()
        .any(|tok| tok.eq_ignore_ascii_case("allow-same-origin"))
}

pub(super) fn frame_el_of_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if win.is_proxy() {
        let global = scope.get_current_context().global(scope);
        return super::iframe_proxy_d1n::unwrap_window_proxy_el(scope, global, win);
    }
    get_prop(scope, win, "_frameEl")
        .filter(|v| v.is_object() && !v.is_null())
        .or_else(|| get_prop(scope, win, "frameElement").filter(|v| v.is_object() && !v.is_null()))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

pub(super) fn window_origin(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    fallback: &str,
) -> String {
    if let Some(w) = win_opt {
        let fe = frame_el_of_win(scope, w);
        if let Some(fe) = fe {
            if is_sandboxed_opaque(scope, fe) {
                return "null".to_string();
            }
        }
        let target_w = if w.is_proxy() {
            fe.and_then(|el| get_prop(scope, el, "_iframeWin"))
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        } else {
            Some(Local::new(scope, w))
        };
        let u = target_w
            .and_then(|tw| get_prop(scope, tw, "_url"))
            .filter(|v| v.boolean_value(scope))
            .or_else(|| {
                fe.and_then(|el| get_prop(scope, el, "src"))
                    .filter(|v| v.boolean_value(scope))
            })
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if u.as_bytes()
            .get(..5)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"data:"))
        {
            return "null".to_string();
        }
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
    if field == "origin"
        && frame_el_of_win(scope, win).is_some_and(|fe| is_sandboxed_opaque(scope, fe))
    {
        return "null".to_string();
    }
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
    // HTML §7.4.2.2: fire cancelable `beforeunload` on the iframe window before
    // navigating to a different document (e.g. `iframe.contentWindow.location.href = ...`).
    if let Some(ev_ctor) = get_prop(scope, global, "BeforeUnloadEvent")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        .or_else(|| {
            get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
        })
    {
        let win_et = super::iframe_proxy_d1n::event_target_for_iframe_win(scope, global, win);
        let saved_inc = swap_incumbent_window(scope, global, win.into());
        {
            v8::tc_scope!(let tc, scope);
            let ty = v8_str(tc, "beforeunload");
            let init = v8::Object::new(tc);
            let tr = v8::Boolean::new(tc, true);
            set_prop(tc, init, "cancelable", tr.into());
            let ev_opt = ev_ctor
                .new_instance(tc, &[ty.into(), init.into()])
                .or_else(|| {
                    if tc.has_caught() {
                        tc.reset();
                    }
                    get_prop(tc, global, "Event")
                        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                        .and_then(|ec| ec.new_instance(tc, &[ty.into(), init.into()]))
                });
            if let Some(ev) = ev_opt {
                let _ = call_method(tc, win_et, "dispatchEvent", &[ev.into()]);
            }
            if tc.has_caught() {
                tc.reset();
            }
        }
        restore_incumbent_window(scope, global, saved_inc);
    }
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
// op: 0=href, 1=origin, 2=protocol, 3=host, 4=hostname, 5=port, 6=pathname, 7=search, 8=hash,
//     9=set href, 10=set protocol, 11=set host, 12=set hostname, 13=set port,
//     14=set pathname, 15=set search, 16=set hash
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
    if (10..=16).contains(&op) {
        let part = match op {
            10 => "protocol",
            11 => "host",
            12 => "hostname",
            13 => "port",
            14 => "pathname",
            15 => "search",
            16 => "hash",
            _ => return,
        };
        let Some(vs) = args.get(0).to_string(scope) else {
            return;
        };
        let raw = vs.to_rust_string_lossy(scope);
        if part == "protocol" && !super::window_shims_d1d::is_valid_url_scheme_input(&raw) {
            super::convert::throw_dom_exception(
                scope,
                "Failed to set the 'protocol' property on 'Location': The scheme of the URL is invalid.",
                "SyntaxError",
            );
            return;
        }
        let cur_href = frame_loc_field(scope, global, win, "href");
        let next_href = if let Some(u) = parse_url_obj(scope, global, &cur_href, None) {
            let pk = v8_str(scope, part);
            let vv = if part == "hash" {
                let stripped = raw.strip_prefix('#').unwrap_or(&raw);
                v8_str(scope, &format!("#{stripped}"))
            } else {
                v8_str(scope, &raw)
            };
            let _ = u.set(scope, pk.into(), vv.into());
            get_prop(scope, u, "href")
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or(cur_href)
        } else {
            cur_href
        };
        frame_loc_navigate(scope, global, win, iframe_el, &next_href);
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
    let fields: [(&str, i32, Option<i32>); 9] = [
        ("href", 0, Some(9)),
        ("origin", 1, None),
        ("protocol", 2, Some(10)),
        ("host", 3, Some(11)),
        ("hostname", 4, Some(12)),
        ("port", 5, Some(13)),
        ("pathname", 6, Some(14)),
        ("search", 7, Some(15)),
        ("hash", 8, Some(16)),
    ];
    for (name, op, set_op) in fields {
        let slot = mk_loc_cfg_slot(scope, global, win, iframe_el, op);
        let gn = format!("get {name}");
        if let Some(gf) = make_native_fn(scope, cb_frame_loc_acc, &gn, 0, Some(slot)) {
            let desc = v8::Object::new(scope);
            let tr = v8::Boolean::new(scope, true);
            set_prop(scope, desc, "get", gf.into());
            if let Some(sop) = set_op {
                let sslot = mk_loc_cfg_slot(scope, global, win, iframe_el, sop);
                let sn = format!("set {name}");
                if let Some(sf) = make_native_fn(scope, cb_frame_loc_acc, &sn, 1, Some(sslot)) {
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
            let own_len = get_prop(scope, hst, "stack")
                .and_then(|v| Local::<v8::Array>::try_from(v).ok())
                .map(|a| a.length())
                .unwrap_or(0);
            let global = scope.get_current_context().global(scope);
            let top_len = get_prop(scope, global, "history")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|h| get_prop(scope, h, "length"))
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(1);
            let joint = top_len.max(own_len);
            rv.set(v8::Integer::new_from_unsigned(scope, joint).into());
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
            let from_entry =
                super::iframe_nav_api::frame_nav_prepare_history_change(scope, global, win);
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
                let cur_j = get_prop(scope, global, "__diting_jointHistDelta")
                    .and_then(|v| v.int32_value(scope))
                    .unwrap_or(0);
                set_prop(
                    scope,
                    global,
                    "__diting_jointHistDelta",
                    v8::Integer::new(scope, cur_j + 1).into(),
                );
            } else {
                stack.set_index(scope, idx, entry.into());
            }
            hist_sync_url(scope, win, &next_url);
            super::iframe_nav_api::frame_nav_notify_history_change(
                scope,
                global,
                win,
                if op == 0 { "push" } else { "replace" },
                from_entry,
            );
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
            let from_entry =
                super::iframe_nav_api::frame_nav_prepare_history_change(scope, global, win);
            let old_url = stack
                .get_index(scope, idx as u32)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|e| get_prop(scope, e, "url"))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let tv = v8::Integer::new(scope, target);
            set_prop(scope, hst, "idx", tv.into());
            let (new_url, new_state) = if let Some(entry) = stack
                .get_index(scope, target as u32)
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            {
                let us = get_prop(scope, entry, "url")
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                hist_sync_url(scope, win, &us);
                let st = get_prop(scope, entry, "state").unwrap_or_else(|| v8::null(scope).into());
                (us, st)
            } else {
                (String::new(), v8::null(scope).into())
            };
            let fire_cfg = v8::Array::new(scope, 7);
            fire_cfg.set_index(scope, 0, hst.into());
            let op5 = v8::Integer::new(scope, 5);
            fire_cfg.set_index(scope, 1, op5.into());
            fire_cfg.set_index(scope, 2, win.into());
            let ou = v8_str(scope, &old_url);
            let nu = v8_str(scope, &new_url);
            fire_cfg.set_index(scope, 3, ou.into());
            fire_cfg.set_index(scope, 4, nu.into());
            fire_cfg.set_index(scope, 5, new_state);
            fire_cfg.set_index(scope, 6, from_entry);
            if let Some(fire_fn) =
                make_native_fn(scope, cb_frame_hist_method, "", 0, Some(fire_cfg.into()))
            {
                if get_prop(scope, global, "_runAsMacrotask").is_some_and(|v| v.is_function()) {
                    let _ = call_global(scope, global, "_runAsMacrotask", &[fire_fn.into()]);
                } else {
                    let z = v8::Integer::new(scope, 0);
                    let _ = call_global(scope, global, "setTimeout", &[fire_fn.into(), z.into()]);
                }
            }
        }
        _ => {}
    }
}

// cb_frame_hist_method data: [hst, op] (0=pushState, 1=replaceState, 2=back, 3=forward, 4=go, 5=fire popstate/hashchange)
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
    if op == 5 {
        let Some(win) = cfg
            .get_index(scope, 2)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            return;
        };
        let old_url = cfg
            .get_index(scope, 3)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let new_url = cfg
            .get_index(scope, 4)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let raw_state = cfg
            .get_index(scope, 5)
            .unwrap_or_else(|| v8::null(scope).into());
        let from_entry = cfg
            .get_index(scope, 6)
            .unwrap_or_else(|| v8::null(scope).into());
        let saved_inc = swap_incumbent_window(scope, global, win.into());
        super::iframe_nav_api::frame_nav_notify_history_change(
            scope, global, win, "traverse", from_entry,
        );
        let cloned_state =
            super::clone_worker_d1h::structured_clone_value(scope, global, raw_state)
                .unwrap_or_else(|| v8::null(scope).into());
        let win_et = super::iframe_proxy_d1n::event_target_for_iframe_win(scope, global, win);
        if let Some(ps_ctor) = get_prop(scope, global, "PopStateEvent")
            .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        {
            let ty = v8_str(scope, "popstate");
            let init = v8::Object::new(scope);
            set_prop(scope, init, "state", cloned_state);
            if let Some(ev) = ps_ctor.new_instance(scope, &[ty.into(), init.into()]) {
                let _ = call_method(scope, win_et, "dispatchEvent", &[ev.into()]);
            }
        }
        let old_base = old_url.split('#').next().unwrap_or(&old_url);
        let new_base = new_url.split('#').next().unwrap_or(&new_url);
        let old_hash = old_url.split_once('#').map(|(_, h)| h).unwrap_or("");
        let new_hash = new_url.split_once('#').map(|(_, h)| h).unwrap_or("");
        if old_base == new_base && old_hash != new_hash {
            if let Some(hc_ctor) = get_prop(scope, global, "HashChangeEvent")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let ty = v8_str(scope, "hashchange");
                let init = v8::Object::new(scope);
                let ou = v8_str(scope, &old_url);
                let nu = v8_str(scope, &new_url);
                set_prop(scope, init, "oldURL", ou.into());
                set_prop(scope, init, "newURL", nu.into());
                if let Some(ev) = hc_ctor.new_instance(scope, &[ty.into(), init.into()]) {
                    let _ = call_method(scope, win_et, "dispatchEvent", &[ev.into()]);
                }
            }
        }
        restore_incumbent_window(scope, global, saved_inc);
        return;
    }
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

pub(super) fn is_xo_allowed(prop: &str) -> bool {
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

pub(super) use super::v8_util::is_ascii_digits;

pub(super) fn throw_xo_sec_err(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let inc = active_incumbent_window(scope, global);
    let po = window_origin(scope, global, inc, "null");
    let msg = format!("Blocked a frame with origin \"{po}\" from accessing a cross-origin frame.");
    let exc = new_dom_exception(scope, &msg, "SecurityError");
    scope.throw_exception(exc);
}

pub(super) fn is_same_origin_with_host(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    if is_sandboxed_opaque(scope, el) {
        return false;
    }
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
    let host_origin = page_origin(scope, global, "");
    if host_origin == "null" {
        return false;
    }
    let Some(fu) = parse_url_obj(scope, global, &frame_url, None) else {
        return true;
    };
    let fo = get_prop(scope, fu, "origin")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    host_origin == fo
}

pub(super) fn is_same_origin_frame(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    if is_sandboxed_opaque(scope, el) {
        return false;
    }
    let inc = active_incumbent_window(scope, global);
    let caller_origin = window_origin(scope, global, inc, "");
    let host_origin = page_origin(scope, global, "");
    let caller_is_host_realm = inc.is_none_or(|w| w.strict_equals(global.into()));
    let inherits_parent_origin = {
        let has_srcdoc = get_prop(scope, el, "hasAttribute")
            .map(|v| v.is_function())
            .unwrap_or(false)
            && {
                let sd = v8_str(scope, "srcdoc");
                call_method(scope, el, "hasAttribute", &[sd.into()])
                    .map(|v| v.boolean_value(scope))
                    .unwrap_or(false)
            };
        if has_srcdoc {
            true
        } else {
            let frame_url = get_prop(scope, el, "_iframeDoc")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|d| get_prop(scope, d, "_url"))
                .filter(|v| v.boolean_value(scope))
                .or_else(|| get_prop(scope, el, "src").filter(|v| v.boolean_value(scope)))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            frame_url.is_empty()
                || frame_url == "about:blank"
                || frame_url == "about:srcdoc"
                || !frame_url.contains("://")
        }
    };
    if inherits_parent_origin {
        if caller_origin == "null" {
            return host_origin == "null"
                && (caller_is_host_realm
                    || inc.is_some_and(|w| {
                        get_prop(scope, w, "frameElement")
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                            .is_some_and(|fe| !is_sandboxed_opaque(scope, fe))
                    }));
        }
        return caller_origin == host_origin;
    }
    if caller_origin == "null" {
        return false;
    }
    let frame_url = get_prop(scope, el, "_iframeDoc")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|d| get_prop(scope, d, "_url"))
        .filter(|v| v.boolean_value(scope))
        .or_else(|| get_prop(scope, el, "src").filter(|v| v.boolean_value(scope)))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let Some(fu) = parse_url_obj(scope, global, &frame_url, None) else {
        return true;
    };
    let fo = get_prop(scope, fu, "origin")
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    caller_origin == fo
}

pub(super) fn find_named_child_frame<'s>(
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

pub(super) fn compute_iframe_coi(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    owner_el: Local<'_, v8::Value>,
    frame_origin: &str,
) -> bool {
    let parent_coi =
        get_prop(scope, global, "crossOriginIsolated").is_some_and(|v| v.boolean_value(scope));
    if !parent_coi || frame_origin == "null" {
        return false;
    }
    let parent_origin = get_prop(scope, global, "origin")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if parent_origin.is_empty() || frame_origin != parent_origin {
        return false;
    }
    let allow_attr = Local::<v8::Object>::try_from(owner_el)
        .ok()
        .and_then(|o| {
            let ak = v8_str(scope, "allow");
            call_method(scope, o, "getAttribute", &[ak.into()])
        })
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
        .unwrap_or_default();
    !allow_attr.split(';').any(|part| {
        let mut toks = part.split_ascii_whitespace();
        toks.next() == Some("cross-origin-isolated") && toks.any(|t| t == "'none'")
    })
}
