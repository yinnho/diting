//! Native WebIDL iframe `location`, `history`, and cross-origin Proxy.
//! Split partner of `iframe_doc_d1n.rs` and `iframe_win_d1n.rs`.

pub(crate) use super::iframe_origin::{
    compute_iframe_coi, find_named_child_frame, is_ascii_digits, is_same_origin_domain_windows,
    is_same_origin_frame, is_same_origin_with_host, is_xo_allowed, parent_frame_el,
    throw_xo_sec_err,
};
pub(crate) use super::iframe_proxy::{
    cb_frame_window_face, cb_xo_empty_keys, cb_xo_loc_replace, cb_xo_loc_trap, cb_xo_win_trap,
    window_proxy_for_receiver,
};
use crate::webidl::core::convert::new_dom_exception;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_i32, idx_obj, idx_str_lossy, priv_call, priv_get, priv_get_fn,
    priv_get_i32, priv_set, priv_set_i32, prop_arr, prop_bool, prop_fn, prop_i32, prop_obj,
    prop_str, prop_str_lossy, prop_u32, set_prop_bool, set_prop_i32, set_prop_str, webidl_cb,
};
use crate::webidl::core::value_families::{call_method, object_create};
use crate::webidl::fetch::blob_form::{call_global, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{make_native_fn, read_patch_slot};
use v8::{FunctionCallbackArguments, Local, PropertyAttribute, ReturnValue};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_frame_loc_acc, cb_frame_loc_method, cb_frame_hist_acc, cb_frame_hist_method,
    cb_frame_window_face, cb_xo_loc_trap, cb_xo_win_trap, cb_xo_loc_replace, cb_xo_empty_keys,
);

fn parse_url_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    raw: &str,
    base: Option<&str>,
) -> Option<Local<'s, v8::Object>> {
    v8::tc_scope!(let tc, scope);
    let url_ctor = prop_fn(tc, global, "URL")?;
    let rs = v8_str(tc, raw);
    let res = if let Some(b) = base {
        let bs = v8_str(tc, b);
        url_ctor.new_instance(tc, &[rs.into(), bs.into()])
    } else {
        url_ctor.new_instance(tc, &[rs.into()])
    };
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
        return None;
    }
    res
}

pub(crate) fn page_origin(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    fallback: &str,
) -> String {
    if prop_str(scope, global, "origin").as_deref() == Some("null") {
        return "null".to_string();
    }
    if get_prop(scope, global, "document").is_none_or(|v| v.is_null_or_undefined()) {
        if let Some(orig) =
            crate::webidl::core::v8_util::priv_get(scope, global, b"diting#workerOrigin")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| !s.is_empty())
        {
            return orig;
        }
        if let Some(loc_orig) = prop_obj(scope, global, "location")
            .and_then(|l| get_prop(scope, l, "origin"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty())
        {
            return loc_orig;
        }
        if let Some(orig) = prop_str(scope, global, "origin").filter(|s| !s.is_empty()) {
            return orig;
        }
    }
    let du = crate::document::document_url(scope)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "about:blank".to_string());
    parse_url_obj(scope, global, &du, None)
        .and_then(|u| get_prop(scope, u, "origin"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| fallback.to_string())
}

fn unwrap_incumbent_obj<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    w: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if w.is_proxy() {
        let fe = super::iframe_proxy::unwrap_window_proxy_el(scope, global, w)?;
        let iw = crate::webidl::core::v8_util::priv_get_obj(scope, fe, b"diting#iframeWin")
            .or_else(|| prop_obj(scope, fe, "_iframeWin"))?;
        return (!iw.strict_equals(global.into())).then_some(iw);
    }
    (!w.strict_equals(global.into())).then_some(w)
}

pub(crate) fn active_incumbent_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let cont = scope.get_continuation_preserved_embedder_data();
    if cont.is_object()
        && !cont.is_null()
        && !cont.strict_equals(global.into())
        && let Some(w) = as_obj(cont)
    {
        return unwrap_incumbent_obj(scope, global, w);
    }
    priv_get(scope, global, b"diting#g:incumbentWindow")
        .filter(|v| v.is_object() && !v.is_null() && !v.strict_equals(global.into()))
        .and_then(as_obj)
        .and_then(|w| unwrap_incumbent_obj(scope, global, w))
}

/// Resolve the calling script's window for navigation initiator CSP inheritance
/// (HTML §8.1.7.3): inspects the top JS stack frame's script URL first so a
/// helper defined in the parent window (`parent.navigate_test_iframe()`) maps
/// to the parent window even when invoked from a child iframe.
pub(crate) fn resolve_script_caller_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let top_script = v8::StackTrace::current_stack_trace(scope, 4)
        .and_then(|st| {
            (st.get_frame_count() > 0)
                .then(|| st.get_frame(scope, 0))
                .flatten()
        })
        .and_then(|f| f.get_script_name(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && !s.starts_with('<'));
    if let Some(sname) = top_script {
        let s_base = sname.split('#').next().unwrap_or(&sname);
        let top_href = prop_obj(scope, global, "location")
            .and_then(|l| get_prop(scope, l, "href"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if !top_href.is_empty() && top_href.split('#').next().unwrap_or(&top_href) == s_base {
            return Local::new(scope, global);
        }
        if let Some(doc) = prop_obj(scope, global, "document") {
            let sel = v8_str(scope, "iframe,frame");
            if let Some(list) =
                call_method(scope, doc, "querySelectorAll", &[sel.into()]).and_then(as_obj)
            {
                let len = prop_u32(scope, list, "length").unwrap_or(0);
                for i in 0..len {
                    if let Some(fe) = idx_obj(scope, list, i)
                        && let Some(iw) = prop_obj(scope, fe, "_iframeWin")
                    {
                        let iu = prop_str(scope, iw, "_url").unwrap_or_default();
                        if !iu.is_empty() && iu.split('#').next().unwrap_or(&iu) == s_base {
                            return iw;
                        }
                    }
                }
            }
        }
    }
    active_incumbent_window(scope, global).unwrap_or_else(|| Local::new(scope, global))
}

pub(crate) fn swap_incumbent_window<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    next: Local<'_, v8::Value>,
) -> (Local<'s, v8::Value>, Local<'s, v8::Value>) {
    let prev_prop = priv_get(scope, global, b"diting#g:incumbentWindow")
        .unwrap_or_else(|| v8::undefined(scope).into());
    let prev_cont = scope.get_continuation_preserved_embedder_data();
    priv_set(scope, global, b"diting#g:incumbentWindow", next);
    scope.set_continuation_preserved_embedder_data(next);
    (prev_prop, prev_cont)
}

pub(crate) fn restore_incumbent_window(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    saved: (Local<'_, v8::Value>, Local<'_, v8::Value>),
) {
    priv_set(scope, global, b"diting#g:incumbentWindow", saved.0);
    scope.set_continuation_preserved_embedder_data(saved.1);
}

pub(crate) fn window_base_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
) -> String {
    if let Some(w) = win_opt {
        let real_w = if w.is_proxy() {
            super::iframe_proxy::unwrap_window_proxy_el(scope, global, w).and_then(|fe| {
                crate::webidl::core::v8_util::priv_get_obj(scope, fe, b"diting#iframeWin")
                    .or_else(|| prop_obj(scope, fe, "_iframeWin"))
            })
        } else {
            Some(Local::new(scope, w))
        };
        if let Some(rw) = real_w {
            if let Some(bu) = prop_obj(scope, rw, "document")
                .and_then(|d| get_prop(scope, d, "baseURI"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| s.contains("://"))
            {
                return bu;
            }
            if let Some(wu) = prop_str(scope, rw, "_url").filter(|s| s.contains("://")) {
                return wu;
            }
        }
    } else if get_prop(scope, global, "document").is_none_or(|v| v.is_null_or_undefined())
        && let Some(href) = prop_obj(scope, global, "location")
            .and_then(|l| get_prop(scope, l, "href"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty())
    {
        return href;
    }
    call_global(scope, global, "_docBase", &[])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "about:blank".to_string())
}

/// Read attribute `attr_name` on DOM element `el` directly from the Rust
/// `DomTree` when available (preventing untrusted page JS from bypassing
/// `sandbox` / `srcdoc` security checks by overriding `el.getAttribute` /
/// `el.hasAttribute`), falling back to JS attribute methods only for detached
/// JS-only iframe objects.
pub(crate) fn el_attr_native(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    attr_name: &str,
) -> Option<String> {
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el)
        && let Some(val) =
            crate::dom_direct::with_dom_tree_ref(scope, |d| d.get_attribute(nid, attr_name))
    {
        return val;
    }
    let ak = v8_str(scope, attr_name);
    if get_prop(scope, el, "hasAttribute").is_some_and(|v| v.is_function()) {
        if !call_method(scope, el, "hasAttribute", &[ak.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
            return None;
        }
    } else {
        return None;
    }
    let val = call_method(scope, el, "getAttribute", &[ak.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    Some(val)
}

/// True when `u` is a frame URL that inherits its parent browsing context's
/// origin (`""`, `"about:blank"`, `"about:srcdoc"`, or a schemeless relative
/// URL). Explicitly returns `false` for `data:`, `blob:`, `javascript:`,
/// `file:`, `http:`, `https:`, and any other scheme-bearing URL.
pub(crate) fn url_inherits_parent_origin(u: &str) -> bool {
    let trimmed = u.trim();
    let base = trimmed.split(['#', '?']).next().unwrap_or(trimmed);
    if trimmed.is_empty()
        || base.eq_ignore_ascii_case("about:blank")
        || base.eq_ignore_ascii_case("about:srcdoc")
        || trimmed
            .as_bytes()
            .get(..11)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"javascript:"))
    {
        return true;
    }
    if let Some(colon) = trimmed.find(':') {
        let scheme = &trimmed[..colon];
        if !scheme.is_empty()
            && scheme.as_bytes()[0].is_ascii_alphabetic()
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        {
            return false;
        }
    }
    !trimmed.contains("://")
}

/// Parse `u` with Rust `url::Url` (immune to `globalThis.URL` tampering) and
/// return its serialized origin. Returns `None` on parse failure (fail-closed).
pub(crate) fn parse_origin_rust(u: &str) -> Option<String> {
    let parsed = url::Url::parse(u.trim()).ok()?;
    let o = parsed.origin().ascii_serialization();
    (!o.is_empty()).then_some(o)
}

pub(crate) fn is_sandboxed_opaque(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let Some(val) = el_attr_native(scope, el, "sandbox") else {
        return false;
    };
    !val.split_ascii_whitespace()
        .any(|tok| tok.eq_ignore_ascii_case("allow-same-origin"))
}

/// True when `<iframe sandbox>` is present and lacks the `allow-scripts` token
/// (HTML §4.8.5 sandboxed scripts browsing context flag).
pub(crate) fn is_sandboxed_no_scripts(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let Some(val) = el_attr_native(scope, el, "sandbox") else {
        return false;
    };
    !val.split_ascii_whitespace()
        .any(|tok| tok.eq_ignore_ascii_case("allow-scripts"))
}

pub(crate) const PRIV_FRAME_EL: &[u8] = b"diting#iframeFrameEl";

pub(crate) fn frame_el_of_win<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    win: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let win = super::iframe_context::unwrap_iframe_win(scope, Local::new(scope, win));
    if win.is_proxy() {
        let global = scope.get_current_context().global(scope);
        return super::iframe_proxy::unwrap_window_proxy_el(scope, global, win);
    }
    crate::webidl::core::v8_util::priv_get_obj(scope, win, PRIV_FRAME_EL).or_else(|| {
        get_prop(scope, win, "frameElement")
            .filter(|v| v.is_object() && !v.is_null())
            .and_then(as_obj)
    })
}

pub(crate) fn window_origin(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    fallback: &str,
) -> String {
    window_origin_depth(scope, global, win_opt, fallback, 0)
}

fn window_origin_depth(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    win_opt: Option<Local<'_, v8::Object>>,
    fallback: &str,
    depth: u8,
) -> String {
    if let Some(w) = win_opt {
        let fe = frame_el_of_win(scope, w);
        if let Some(fe) = fe
            && is_sandboxed_opaque(scope, fe)
        {
            return "null".to_string();
        }
        let target_w = if w.is_proxy() {
            fe.and_then(|el| get_prop(scope, el, "_iframeWin"))
                .and_then(as_obj)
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
        if url_inherits_parent_origin(&u) {
            if depth < 16 {
                let parent_w = target_w
                    .and_then(|tw| prop_obj(scope, tw, "_parentWin"))
                    .or_else(|| fe.and_then(|el| prop_obj(scope, el, "_parentWin")))
                    .or_else(|| {
                        fe.and_then(|el| parent_frame_el(scope, el))
                            .and_then(|pfe| prop_obj(scope, pfe, "_iframeWin"))
                    });
                if let Some(pw) = parent_w
                    && !pw.strict_equals(global.into())
                    && target_w.is_none_or(|tw| !pw.strict_equals(tw.into()))
                {
                    return window_origin_depth(scope, global, Some(pw), fallback, depth + 1);
                }
            }
            return page_origin(scope, global, fallback);
        }
        if let Some(o) = parse_origin_rust(&u) {
            return o;
        }
        return if fallback.is_empty() {
            "null".to_string()
        } else {
            fallback.to_string()
        };
    }
    page_origin(scope, global, fallback)
}

pub(crate) fn parse_target_origin_arg(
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
    if let Some(opts) = as_obj(arg) {
        let tv = get_prop(scope, opts, "targetOrigin")?;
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
        return prop_str_lossy(scope, p, field).unwrap_or_default();
    }
    match field {
        "href" => u,
        "pathname" => "/".to_string(),
        _ => String::new(),
    }
}

pub(crate) fn frame_loc_navigate(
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
        wurl.clone()
    } else {
        call_global(scope, global, "_docBase", &[])
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default()
    };
    let Some(next) = parse_url_obj(scope, global, raw, Some(&base))
        .and_then(|u| get_prop(scope, u, "href"))
        .map(|v| v.to_rust_string_lossy(scope))
    else {
        let msg =
            format!("Failed to set the 'href' property on 'Location': '{raw}' is not a valid URL.");
        let err: Local<v8::Value> = prop_fn(scope, win, "DOMException")
            .and_then(|ctor| {
                let mv = v8_str(scope, &msg);
                let nv = v8_str(scope, "SyntaxError");
                ctor.new_instance(scope, &[mv.into(), nv.into()])
            })
            .map(Into::into)
            .unwrap_or_else(|| new_dom_exception(scope, &msg, "SyntaxError"));
        scope.throw_exception(err);
        return;
    };
    // HTML §7.4.2.2: same-document fragment navigation updates location.href /
    // hash synchronously without triggering a full navigable fetch or reload.
    let is_reload = iframe_el.is_some_and(|el| prop_bool(scope, el, "_ditingNavIsReload"));
    if !is_reload && next.contains('#') {
        let cur_no_frag = wurl.split('#').next().unwrap_or(&wurl);
        let next_no_frag = next.split('#').next().unwrap_or(&next);
        if !cur_no_frag.is_empty() && cur_no_frag == next_no_frag {
            let old_url = wurl;
            hist_sync_url(scope, win, &next);
            if old_url != next {
                if let Some(idoc) = prop_obj(scope, win, "document") {
                    crate::webidl::window::window_shims::loc_scroll_to_fragment_on(
                        scope, global, idoc, &next, true,
                    );
                }
                if let Some(hc_ctor) = prop_fn(scope, global, "HashChangeEvent") {
                    let win_et =
                        super::iframe_proxy::event_target_for_iframe_win(scope, global, win);
                    let saved_inc = swap_incumbent_window(scope, global, win.into());
                    {
                        v8::tc_scope!(let tc, scope);
                        let ty = v8_str(tc, "hashchange");
                        let init = v8::Object::new(tc);
                        let ou = v8_str(tc, &old_url);
                        let nu = v8_str(tc, &next);
                        set_prop(tc, init, "oldURL", ou.into());
                        set_prop(tc, init, "newURL", nu.into());
                        if let Some(ev) = hc_ctor.new_instance(tc, &[ty.into(), init.into()]) {
                            let _ = call_method(tc, win_et, "dispatchEvent", &[ev.into()]);
                        }
                    }
                    restore_incumbent_window(scope, global, saved_inc);
                }
            }
            return;
        }
    }
    // HTML §7.4.2.2: fire cancelable `beforeunload` on the iframe window before
    // navigating to a different document (e.g. `iframe.contentWindow.location.href = ...`).
    if let Some(ev_ctor) =
        prop_fn(scope, global, "BeforeUnloadEvent").or_else(|| prop_fn(scope, global, "Event"))
    {
        let win_et = super::iframe_proxy::event_target_for_iframe_win(scope, global, win);
        let saved_inc = swap_incumbent_window(scope, global, win.into());
        {
            v8::tc_scope!(let tc, scope);
            let ty = v8_str(tc, "beforeunload");
            let init = v8::Object::new(tc);
            set_prop_bool(tc, init, "cancelable", true);
            let ev_opt = ev_ctor
                .new_instance(tc, &[ty.into(), init.into()])
                .or_else(|| {
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                    }
                    prop_fn(tc, global, "Event")
                        .and_then(|ec| ec.new_instance(tc, &[ty.into(), init.into()]))
                });
            if let Some(ev) = ev_opt {
                let _ = call_method(tc, win_et, "dispatchEvent", &[ev.into()]);
            }
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
        }
        restore_incumbent_window(scope, global, saved_inc);
    }
    let has_loader = priv_get_fn(scope, global, b"diting#g:loadIframeSrc").is_some();
    if let Some(el) = iframe_el
        && has_loader
    {
        // Resource Timing §4.5: child-initiated self-navigations must NOT
        // mutate the container's `src` attribute nor emit a parent RT entry.
        set_prop_bool(scope, el, "_ditingSuppressNextRt", true);
        let ini_win = resolve_script_caller_window(scope, global);
        crate::webidl::html::htmlelem_core::def_own_hidden(
            scope,
            el,
            "_ditingNavInitiatorWin",
            ini_win.into(),
        );
        let nv = v8_str(scope, &next);
        let tr = v8::Boolean::new(scope, true);
        let _ = priv_call(
            scope,
            global,
            b"diting#g:loadIframeSrc",
            &[el.into(), nv.into(), tr.into()],
        );
        return;
    }
    set_prop_str(scope, win, "_url", &next);
}

// data: [win, iframeEl, op]
// op: 0=href, 1=origin, 2=protocol, 3=host, 4=hostname, 5=port, 6=pathname, 7=search, 8=hash,
//     9=set href, 10=set protocol, 11=set host, 12=set hostname, 13=set port,
//     14=set pathname, 15=set search, 16=set hash
webidl_cb!(fn cb_frame_loc_acc(scope, global, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let win = idx_obj(scope, cfg, 0)?;
    let iframe_el = idx_obj(scope, cfg, 1);
    let op = idx_i32(scope, cfg, 2).unwrap_or(-1);
    if op == 9 {
        let raw = args.get(0).to_rust_string_lossy(scope);
        frame_loc_navigate(scope, global, win, iframe_el, &raw);
        return None;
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
            _ => return None,
        };
        let vs = args.get(0).to_string(scope)?;
        let raw = vs.to_rust_string_lossy(scope);
        if part == "protocol" && !crate::webidl::window::window_shims::is_valid_url_scheme_input(&raw) {
            crate::webidl::core::convert::throw_dom_exception(
                scope,
                "Failed to set the 'protocol' property on 'Location': The scheme of the URL is invalid.",
                "SyntaxError",
            );
            return None;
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
            prop_str_lossy(scope, u, "href").unwrap_or(cur_href)
        } else {
            cur_href
        };
        frame_loc_navigate(scope, global, win, iframe_el, &next_href);
        return None;
    }
    if op == 17 {
        let ao = super::iframe_xo_parity::build_frame_ancestor_origins_list(scope, global, win);
        rv.set(ao.into());
        return None;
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
        _ => return None,
    };
    let val = frame_loc_field(scope, global, win, field);
    rv.set(v8_str(scope, &val).into());
});

// data: [win, iframeEl, op] (0=toString, 1=assign, 2=replace, 3=reload)
webidl_cb!(fn cb_frame_loc_method(scope, global, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let win = idx_obj(scope, cfg, 0)?;
    let iframe_el = idx_obj(scope, cfg, 1);
    let op = idx_i32(scope, cfg, 2).unwrap_or(-1);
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
            if let Some(el) = iframe_el {
                set_prop_bool(scope, el, "_ditingNavIsReload", true);
            }
            let href = frame_loc_field(scope, global, win, "href");
            frame_loc_navigate(scope, global, win, iframe_el, &href);
        }
        _ => {}
    }
});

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

pub(crate) fn make_frame_location<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    iframe_el: Local<'_, v8::Value>,
) -> Local<'s, v8::Object> {
    let loc = v8::Object::new(scope);
    let Some(obj_ctor) = prop_obj(scope, global, "Object") else {
        return loc;
    };
    let fields: [(&str, i32, Option<i32>); 10] = [
        ("ancestorOrigins", 17, None),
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

pub(crate) fn frame_hist_state<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    receiver: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let pk = frame_hist_priv_key(scope);
    receiver.get_private(scope, pk).and_then(as_obj)
}

pub(crate) fn exec_frame_hist_acc(
    scope: &mut v8::PinScope<'_, '_>,
    hst: Local<'_, v8::Object>,
    op: i32,
    args: &FunctionCallbackArguments<'_>,
    rv: &mut ReturnValue<'_, v8::Value>,
) {
    match op {
        0 => {
            let own_len = prop_arr(scope, hst, "stack")
                .map(|a| a.length())
                .unwrap_or(0);
            let global = scope.get_current_context().global(scope);
            let top_len = prop_obj(scope, global, "history")
                .and_then(|h| get_prop(scope, h, "length"))
                .and_then(|v| v.uint32_value(scope))
                .unwrap_or(1);
            let joint = top_len.max(own_len);
            rv.set_uint32(joint);
        }
        1 => {
            let idx = prop_u32(scope, hst, "idx").unwrap_or(0);
            if let Some(entry) = prop_arr(scope, hst, "stack")
                .and_then(|a| a.get_index(scope, idx))
                .and_then(as_obj)
                && let Some(st) = get_prop(scope, entry, "state")
            {
                rv.set(st);
                return;
            }
            rv.set_null();
        }
        2 => {
            if let Some(sr) = get_prop(scope, hst, "sr") {
                rv.set(sr);
            }
        }
        3 => {
            let s = args.get(0).to_rust_string_lossy(scope);
            if s == "auto" || s == "manual" {
                set_prop_str(scope, hst, "sr", &s);
            }
        }
        _ => {}
    }
}

webidl_cb!(fn cb_frame_hist_acc(scope, global, args, mut rv) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let op = idx_i32(scope, cfg, 1).unwrap_or(-1);
    let this_obj = args.this();
    if let Some(hst) = frame_hist_state(scope, this_obj) {
        exec_frame_hist_acc(scope, hst, op, &args, &mut rv);
        return None;
    }
    if crate::webidl::perf::history_mo::is_main_history(scope, this_obj) {
        crate::webidl::perf::history_mo::exec_main_hist_acc(scope, global, this_obj, op, &args, &mut rv);
        return None;
    }
    crate::webidl::core::convert::throw_type_error(scope, "Illegal invocation");
});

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
    let res_origin = prop_str_lossy(scope, resolved, "origin").unwrap_or_default();
    let res_href = prop_str_lossy(scope, resolved, "href").unwrap_or_default();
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
    if let Some(doc) = prop_obj(scope, win, "document") {
        set_prop(scope, doc, "_url", uv.into());
    }
}

/// HTML §7.4.2.2 same-document fragment navigation for `iframe.src = cur + "#hash"`:
/// keeps the existing Window/Document intact, pushes a same-document history entry,
/// and dispatches `popstate` + `hashchange` on the iframe window.
pub(crate) fn try_iframe_same_doc_hash_nav(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    cur_u: &str,
    full_url: &str,
) -> bool {
    if cur_u.is_empty()
        || cur_u == full_url
        || !full_url.contains('#')
        || prop_bool(scope, el, "_iframeBlocked")
    {
        return false;
    }
    let cur_base = cur_u.split('#').next().unwrap_or("");
    let next_base = full_url.split('#').next().unwrap_or("");
    if cur_base.is_empty() || cur_base != next_base {
        return false;
    }
    let Some(win) = prop_obj(scope, el, "_iframeWin") else {
        return false;
    };
    let fu_v = v8_str(scope, full_url);
    crate::webidl::html::htmlelem_core::def_own_hidden(scope, el, "_iframeLoadUrl", fu_v.into());
    hist_sync_url(scope, win, full_url);
    if let Some(hist) = prop_obj(scope, win, "history")
        && let Some(hst) = frame_hist_state(scope, hist)
        && let Some(stack) = prop_arr(scope, hst, "stack")
    {
        let idx = prop_u32(scope, hst, "idx").unwrap_or(0);
        let cur_doc_id = idx_obj(scope, stack, idx)
            .and_then(|e| prop_i32(scope, e, "docId"))
            .unwrap_or(1);
        let entry = v8::Object::new(scope);
        let nl = v8::null(scope);
        set_prop(scope, entry, "state", nl.into());
        set_prop(scope, entry, "url", fu_v.into());
        set_prop_i32(scope, entry, "docId", cur_doc_id);
        let new_len = v8::Integer::new_from_unsigned(scope, idx + 1);
        set_prop(scope, stack.into(), "length", new_len.into());
        let _ = call_method(scope, stack.into(), "push", &[entry.into()]);
        let next_idx = v8::Integer::new_from_unsigned(scope, stack.length().saturating_sub(1));
        set_prop(scope, hst, "idx", next_idx.into());
    }
    if let Some(idoc) = prop_obj(scope, win, "document") {
        crate::webidl::window::window_shims::loc_scroll_to_fragment_on(
            scope, global, idoc, full_url, true,
        );
    }
    let win_et = super::iframe_proxy::event_target_for_iframe_win(scope, global, win);
    let saved_inc = swap_incumbent_window(scope, global, win.into());
    {
        v8::tc_scope!(let tc, scope);
        if let Some(ps_ctor) = prop_fn(tc, global, "PopStateEvent") {
            let ty = v8_str(tc, "popstate");
            let init = v8::Object::new(tc);
            let nl = v8::null(tc);
            set_prop(tc, init, "state", nl.into());
            if let Some(ev) = ps_ctor.new_instance(tc, &[ty.into(), init.into()]) {
                let _ = call_method(tc, win_et, "dispatchEvent", &[ev.into()]);
            }
        }
        if let Some(hc_ctor) = prop_fn(tc, global, "HashChangeEvent") {
            let ty = v8_str(tc, "hashchange");
            let init = v8::Object::new(tc);
            let ou = v8_str(tc, cur_u);
            let nu = v8_str(tc, full_url);
            set_prop(tc, init, "oldURL", ou.into());
            set_prop(tc, init, "newURL", nu.into());
            if let Some(ev) = hc_ctor.new_instance(tc, &[ty.into(), init.into()]) {
                let _ = call_method(tc, win_et, "dispatchEvent", &[ev.into()]);
            }
        }
        if tc.has_caught() {
            diting_runtime::tc_reset_safe!(tc);
        }
    }
    restore_incumbent_window(scope, global, saved_inc);
    true
}

pub(crate) fn exec_frame_hist_method<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    this_obj: Local<'s, v8::Object>,
    hst: Local<'s, v8::Object>,
    op: i32,
    args: &FunctionCallbackArguments<'s>,
) {
    let Some(win) = prop_obj(scope, hst, "win") else {
        return;
    };
    let Some(stack) = prop_arr(scope, hst, "stack") else {
        return;
    };
    match op {
        0 | 1 => {
            if args.length() < 2 {
                crate::webidl::core::convert::throw_type_error(
                    scope,
                    &format!(
                        "Failed to execute '{}' on 'History': 2 arguments required, but only {} present.",
                        if op == 0 { "pushState" } else { "replaceState" },
                        args.length()
                    ),
                );
                return;
            }
            let Some(st_val) = crate::webidl::worker::clone_worker::structured_clone_value(
                scope,
                global,
                args.get(0),
            ) else {
                return;
            };
            let Some(next_url) = hist_resolve_url(scope, global, win, args.get(2)) else {
                return;
            };
            let from_entry =
                super::iframe_nav_api::frame_nav_prepare_history_change(scope, global, win);
            let entry = v8::Object::new(scope);
            let uv = v8_str(scope, &next_url);
            let cur_h_idx = prop_u32(scope, hst, "idx").unwrap_or(0);
            let cur_doc_id = idx_obj(scope, stack, cur_h_idx)
                .and_then(|e| prop_i32(scope, e, "docId"))
                .unwrap_or(1);
            set_prop(scope, entry, "state", st_val);
            set_prop(scope, entry, "url", uv.into());
            set_prop_i32(scope, entry, "docId", cur_doc_id);
            let idx = prop_u32(scope, hst, "idx").unwrap_or(0);
            if op == 0 {
                let new_len = v8::Integer::new_from_unsigned(scope, idx + 1);
                set_prop(scope, stack.into(), "length", new_len.into());
                let _ = call_method(scope, stack.into(), "push", &[entry.into()]);
                let next_idx =
                    v8::Integer::new_from_unsigned(scope, stack.length().saturating_sub(1));
                set_prop(scope, hst, "idx", next_idx.into());
                let cur_j = priv_get_i32(scope, global, b"diting#g:jointHistDelta").unwrap_or(0);
                priv_set_i32(scope, global, b"diting#g:jointHistDelta", cur_j + 1);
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
            let idx = prop_i32(scope, hst, "idx").unwrap_or(0);
            let target = idx + delta;
            if target < 0 || target >= stack.length() as i32 || target == idx {
                return;
            }
            let cur_entry = idx_obj(scope, stack, idx as u32);
            let tgt_entry = idx_obj(scope, stack, target as u32);
            let cur_doc_id = cur_entry
                .and_then(|e| prop_i32(scope, e, "docId"))
                .unwrap_or(1);
            let tgt_doc_id = tgt_entry
                .and_then(|e| prop_i32(scope, e, "docId"))
                .unwrap_or(1);
            if let Some(ce) = cur_entry
                && let Some(ic) = prop_obj(scope, win, "__diting_iframeCsp")
            {
                set_prop(scope, ce, "iframeCsp", ic.into());
            }
            if cur_doc_id != tgt_doc_id
                && let (Some(fe), Some(te)) = (frame_el_of_win(scope, win), tgt_entry)
            {
                set_prop_i32(scope, hst, "idx", target);
                let target_url = prop_str_lossy(scope, te, "url").unwrap_or_default();
                let saved_srcdoc = get_prop(scope, te, "srcdoc").filter(|v| v.is_string());
                let saved_csp = prop_obj(scope, te, "iframeCsp");
                let fire_cfg = v8::Array::new(scope, 6);
                let op6 = v8::Integer::new(scope, 6);
                let tu_v = v8_str(scope, &target_url);
                let sd_v = saved_srcdoc.unwrap_or_else(|| v8::null(scope).into());
                let sc_v = saved_csp
                    .map(Local::<v8::Value>::from)
                    .unwrap_or_else(|| v8::null(scope).into());
                fire_cfg.set_index(scope, 0, hst.into());
                fire_cfg.set_index(scope, 1, op6.into());
                fire_cfg.set_index(scope, 2, fe.into());
                fire_cfg.set_index(scope, 3, tu_v.into());
                fire_cfg.set_index(scope, 4, sd_v);
                fire_cfg.set_index(scope, 5, sc_v);
                if let Some(fire_fn) =
                    make_native_fn(scope, cb_frame_hist_method, "", 0, Some(fire_cfg.into()))
                {
                    if get_prop(scope, global, "_runAsMacrotask").is_some_and(|v| v.is_function()) {
                        let _ = call_global(scope, global, "_runAsMacrotask", &[fire_fn.into()]);
                    } else {
                        let z = v8::Integer::new(scope, 0);
                        let _ =
                            call_global(scope, global, "setTimeout", &[fire_fn.into(), z.into()]);
                    }
                }
                return;
            }
            let from_entry =
                super::iframe_nav_api::frame_nav_prepare_history_change(scope, global, win);
            let old_url = idx_obj(scope, stack, idx as u32)
                .and_then(|e| get_prop(scope, e, "url"))
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            set_prop_i32(scope, hst, "idx", target);
            let (new_url, new_state) = if let Some(entry) = idx_obj(scope, stack, target as u32) {
                let us = prop_str_lossy(scope, entry, "url").unwrap_or_default();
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
webidl_cb!(fn cb_frame_hist_method(scope, global, args) -> Option<()> {
    let cfg = read_patch_slot(scope, args.data()).and_then(as_arr)?;
    let op = idx_i32(scope, cfg, 1).unwrap_or(-1);
    if op == 5 {
        let win = idx_obj(scope, cfg, 2)?;
        let old_url = idx_str_lossy(scope, cfg, 3).unwrap_or_default();
        let new_url = idx_str_lossy(scope, cfg, 4).unwrap_or_default();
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
            crate::webidl::worker::clone_worker::structured_clone_value(scope, global, raw_state)
                .unwrap_or_else(|| v8::null(scope).into());
        let win_et = super::iframe_proxy::event_target_for_iframe_win(scope, global, win);
        if let Some(ps_ctor) = prop_fn(scope, global, "PopStateEvent") {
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
            if let Some(idoc) = prop_obj(scope, win, "document") {
                crate::webidl::window::window_shims::loc_scroll_to_fragment_on(
                    scope, global, idoc, &new_url, true,
                );
            }
            if let Some(hc_ctor) = prop_fn(scope, global, "HashChangeEvent") {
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
        return None;
    }
    if op == 6 {
        let fe = idx_obj(scope, cfg, 2)?;
        let target_url = idx_str_lossy(scope, cfg, 3).unwrap_or_default();
        let saved_srcdoc = cfg
            .get_index(scope, 4)
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope));
        let saved_csp = idx_obj(scope, cfg, 5);
        set_prop_bool(scope, fe, "_ditingHistTraversing", true);
        let is_local_target = saved_srcdoc.is_some()
            || target_url.is_empty()
            || target_url == "about:blank"
            || target_url == "about:srcdoc"
            || target_url.starts_with("blob:")
            || target_url.starts_with("data:");
        if is_local_target
            && let Some(sc) = saved_csp {
                set_prop(scope, fe, "_ditingRestoredIframeCsp", sc.into());
            }
        if let Some(sd) = saved_srcdoc {
            let cur_seq = get_prop(scope, fe, "_iframeLoadSeq")
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite())
                .unwrap_or(0.0);
            let seq = cur_seq + 1.0;
            let seq_v = v8::Number::new(scope, seq);
            let sd_u = v8_str(scope, "about:srcdoc");
            crate::webidl::html::htmlelem_core::def_own_hidden(
                scope,
                fe,
                "_iframeLoadSeq",
                seq_v.into(),
            );
            crate::webidl::html::htmlelem_core::def_own_hidden(
                scope,
                fe,
                "_iframeLoadUrl",
                sd_u.into(),
            );
            crate::webidl::html::htmlelem_iframe::build_iframe_doc_win(
                scope,
                global,
                fe,
                &sd,
                "about:srcdoc",
                false,
            );
            let pwin =
                get_prop(scope, fe, "_parentWin").unwrap_or_else(|| v8::undefined(scope).into());
            let _ = call_global(scope, global, "_registerIframe", &[fe.into(), pwin]);
            let _ = call_global(scope, global, "_runSrcdocScripts", &[fe.into(), seq_v.into()]);
        } else {
            set_prop_bool(scope, fe, "_ditingSuppressNextRt", true);
            if !is_local_target {
                crate::webidl::security::csp_report::record_pending_iframe_csp(
                    scope,
                    global,
                    fe,
                    &target_url,
                );
            }
            crate::webidl::html::htmlelem_iframe::load_iframe_src_impl(
                scope,
                global,
                fe,
                &target_url,
                true,
            );
        }
        set_prop_bool(scope, fe, "_ditingHistTraversing", false);
        return None;
    }
    let this_obj = args.this();
    if let Some(hst) = frame_hist_state(scope, this_obj) {
        exec_frame_hist_method(scope, global, this_obj, hst, op, &args);
        return None;
    }
    if crate::webidl::perf::history_mo::is_main_history(scope, this_obj) {
        crate::webidl::perf::history_mo::exec_main_hist_method(scope, global, this_obj, op, &args);
        return None;
    }
    crate::webidl::core::convert::throw_type_error(scope, "Illegal invocation");
});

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

pub(crate) fn make_frame_history<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let init_url = get_prop(scope, win, "_url")
        .filter(|v| v.boolean_value(scope))
        .unwrap_or_else(|| v8_str(scope, "about:blank").into());
    let init_url_s = init_url.to_rust_string_lossy(scope);
    let fe_opt = frame_el_of_win(scope, win);
    let sess_pk = {
        let k = v8_str(scope, "diting.iframeSessionHist");
        v8::Private::for_api(scope, Some(k))
    };
    let hst = if let Some(fe) = fe_opt {
        let existing = fe.get_private(scope, sess_pk).and_then(as_obj);
        if let Some(ex) = existing {
            set_prop(scope, ex, "win", win.into());
            let traversing = prop_bool(scope, fe, "_ditingHistTraversing");
            if !traversing && let Some(stack) = prop_arr(scope, ex, "stack") {
                let cur_idx = prop_u32(scope, ex, "idx").unwrap_or(0);
                if let Some(prev_entry) = idx_obj(scope, stack, cur_idx)
                    && let Some(prev_csp) = prop_obj(scope, fe, "_iframeDoc")
                        .and_then(|d| prop_obj(scope, d, "__diting_iframeCsp"))
                {
                    set_prop(scope, prev_entry, "iframeCsp", prev_csp.into());
                }
                let next_doc_id = prop_i32(scope, ex, "nextDocId").unwrap_or(2);
                set_prop_i32(scope, ex, "nextDocId", next_doc_id + 1);
                let entry = v8::Object::new(scope);
                let nl = v8::null(scope);
                set_prop(scope, entry, "state", nl.into());
                set_prop(scope, entry, "url", init_url);
                set_prop_i32(scope, entry, "docId", next_doc_id);
                if init_url_s == "about:srcdoc"
                    && let Some(sd) = el_attr_native(scope, fe, "srcdoc")
                {
                    let sdv = v8_str(scope, &sd);
                    set_prop(scope, entry, "srcdoc", sdv.into());
                }
                let prev_is_initial_blank = stack.length() == 1
                    && idx_obj(scope, stack, 0)
                        .is_some_and(|e| prop_bool(scope, e, "isInitialBlank"));
                if prev_is_initial_blank {
                    stack.set_index(scope, 0, entry.into());
                    set_prop_i32(scope, ex, "idx", 0);
                } else {
                    let new_len = v8::Integer::new_from_unsigned(scope, cur_idx + 1);
                    set_prop(scope, stack.into(), "length", new_len.into());
                    let _ = call_method(scope, stack.into(), "push", &[entry.into()]);
                    let next_idx =
                        v8::Integer::new_from_unsigned(scope, stack.length().saturating_sub(1));
                    set_prop(scope, ex, "idx", next_idx.into());
                }
                let active_idx = prop_u32(scope, ex, "idx").unwrap_or(0);
                super::iframe_cleanup_extra::clear_hist_stack_nav_wrappers(
                    scope,
                    stack,
                    Some(active_idx),
                );
            } else if traversing && let Some(stack) = prop_arr(scope, ex, "stack") {
                let active_idx = prop_u32(scope, ex, "idx").unwrap_or(0);
                super::iframe_cleanup_extra::clear_hist_stack_nav_wrappers(
                    scope,
                    stack,
                    Some(active_idx),
                );
            }
            ex
        } else {
            let ex = v8::Object::new(scope);
            let first = v8::Object::new(scope);
            let nl = v8::null(scope);
            set_prop(scope, first, "state", nl.into());
            set_prop(scope, first, "url", init_url);
            set_prop_i32(scope, first, "docId", 1);
            if init_url_s == "about:blank" {
                set_prop_bool(scope, first, "isInitialBlank", true);
            } else if init_url_s == "about:srcdoc"
                && let Some(sd) = el_attr_native(scope, fe, "srcdoc")
            {
                let sdv = v8_str(scope, &sd);
                set_prop(scope, first, "srcdoc", sdv.into());
            }
            let stack = v8::Array::new(scope, 1);
            stack.set_index(scope, 0, first.into());
            let z = v8::Integer::new(scope, 0);
            let auto_s = v8_str(scope, "auto");
            set_prop(scope, ex, "win", win.into());
            set_prop(scope, ex, "stack", stack.into());
            set_prop(scope, ex, "idx", z.into());
            set_prop(scope, ex, "sr", auto_s.into());
            set_prop_i32(scope, ex, "nextDocId", 2);
            let _ = fe.set_private(scope, sess_pk, ex.into());
            ex
        }
    } else {
        let hst = v8::Object::new(scope);
        let first = v8::Object::new(scope);
        let nl = v8::null(scope);
        set_prop(scope, first, "state", nl.into());
        set_prop(scope, first, "url", init_url);
        set_prop_i32(scope, first, "docId", 1);
        let stack = v8::Array::new(scope, 1);
        stack.set_index(scope, 0, first.into());
        let z = v8::Integer::new(scope, 0);
        let auto_s = v8_str(scope, "auto");
        set_prop(scope, hst, "win", win.into());
        set_prop(scope, hst, "stack", stack.into());
        set_prop(scope, hst, "idx", z.into());
        set_prop(scope, hst, "sr", auto_s.into());
        set_prop_i32(scope, hst, "nextDocId", 2);
        hst
    };

    let proto = prop_obj(scope, global, "History")
        .and_then(|c| get_prop(scope, c, "prototype"))
        .and_then(as_obj);
    let h = proto
        .and_then(|p| object_create(scope, p))
        .unwrap_or_else(|| v8::Object::new(scope));
    let pk = frame_hist_priv_key(scope);
    let _ = h.set_private(scope, pk, hst.into());

    let Some(obj_ctor) = prop_obj(scope, global, "Object") else {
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
