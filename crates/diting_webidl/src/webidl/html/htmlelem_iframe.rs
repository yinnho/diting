//! Native `HTMLIFrameElement` (`_loadIframeSrc` /
//! `__diting_loadIframeSrc`, `src`, `srcdoc`, `contentDocument`, `contentWindow`).
//!
//! Split out of `htmlelem_form_iframe_d2.rs` so `HTMLFormElement` and
//! `HTMLIFrameElement` each live in a single-responsibility module well below
//! the 1,500-line god-file cap.

use crate::webidl::core::v8_helpers::priv_set_fn;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_f64, idx_obj, idx_str_lossy, istr, priv_call, priv_get, priv_set,
    prop_bool, prop_f64, prop_fn, prop_obj, prop_str, prop_str_lossy, prop_to_str, webidl_cb,
};

#[inline]
fn iget<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    obj: Local<'_, v8::Object>,
    key: &[u8],
) -> Option<Local<'s, v8::Value>> {
    let k = istr(scope, key);
    obj.get(scope, k.into())
}

#[inline]
fn iget_bool(scope: &mut v8::PinScope<'_, '_>, obj: Local<'_, v8::Object>, key: &[u8]) -> bool {
    iget(scope, obj, key).is_some_and(|v| v.boolean_value(scope))
}

#[inline]
fn check_iframe_iface<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    args: &FunctionCallbackArguments<'s>,
) -> Option<Local<'s, v8::Object>> {
    let owned;
    let iface: &str = if args.data().is_string() {
        owned = args.data().to_rust_string_lossy(scope);
        &owned
    } else {
        "HTMLIFrameElement"
    };
    check_svg_iface(scope, global, args.this().into(), iface)
}

#[inline]
fn iframe_ready(scope: &mut v8::PinScope<'_, '_>, this: Local<'_, v8::Object>) -> bool {
    (iget_bool(scope, this, b"isConnected") || in_iframe_doc(scope, this))
        && iframe_owner_doc_has_browsing_context(scope, this)
        && !iget_bool(scope, this, b"_ditingIframePending")
        && !priv_get(scope, this, b"diting#iframeBlocked").is_some_and(|v| v.boolean_value(scope))
}
use v8::{FunctionCallbackArguments, Local, ReturnValue};

use super::htmlelem_core::{cb_resolved_src_get, def_own_hidden, html_interface_impl};
use super::htmlelem_form_iframe::resolve_url_against;
pub(crate) use super::htmlelem_sub::populate_iframe_doc_xml;
use super::htmlelem_sub::{
    decode_iframe_bytes_with_charset, iframe_ancestor_origins, is_plain_text_ct, page_origin_str,
    wrap_text_plain_as_html,
};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::svg::svg_values::{
    check_svg_iface, el_get_attr, el_has_attr, el_rm_attr, svg_dacc,
};

use super::htmlelem_form_iframe::in_iframe_doc;

pub(crate) fn build_iframe_doc_win(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    html: &str,
    url: &str,
    use_def_hidden: bool,
) {
    build_iframe_doc_win_ct(scope, global, el, html, url, use_def_hidden, "");
}

pub(crate) fn build_iframe_doc_win_ct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    html: &str,
    url: &str,
    use_def_hidden: bool,
    ct_essence: &str,
) {
    crate::dom_wrapper::mark_child_iframes_present(scope);
    let Some(doc_ctor) = prop_fn(scope, global, "_IframeDocument") else {
        return;
    };
    let Some(win_ctor) = prop_fn(scope, global, "_IframeWindow") else {
        return;
    };
    let hv = v8_str(scope, html);
    let uv = v8_str(scope, url);
    let old_is_init_blank = prop_obj(scope, el, "_iframeDoc")
        .and_then(|d| prop_str(scope, d, "_url"))
        .is_some_and(|u| u == "about:blank");
    let url_low = url.trim_start().to_ascii_lowercase();
    let preserve_init_handlers =
        old_is_init_blank && (url_low.starts_with("blob:") || url_low.starts_with("data:"));
    let (old_win_g, saved_handlers) =
        crate::webidl::iframe::iframe_cleanup_extra::pre_replace_iframe_win(
            scope,
            global,
            el,
            preserve_init_handlers,
        );
    crate::webidl::core::v8_util::priv_set_bool(scope, el, b"diting#iframeBuilding", true);
    let idoc = if ct_essence.is_empty() {
        doc_ctor.new_instance(scope, &[hv.into(), uv.into(), el.into()])
    } else {
        let ctv = v8_str(scope, ct_essence);
        doc_ctor.new_instance(scope, &[hv.into(), uv.into(), el.into(), ctv.into()])
    };
    let Some(idoc) = idoc else {
        crate::webidl::core::v8_util::priv_set_bool(scope, el, b"diting#iframeBuilding", false);
        let nl = v8::null(scope);
        def_own_hidden(scope, el, "_iframeDoc", nl.into());
        def_own_hidden(scope, el, "_iframeWin", nl.into());
        crate::webidl::iframe::iframe_cleanup_extra::post_replace_dispose_old_win(scope, old_win_g);
        return;
    };
    let Some(iwin) = win_ctor.new_instance(scope, &[idoc.into(), uv.into(), el.into()]) else {
        crate::webidl::core::v8_util::priv_set_bool(scope, el, b"diting#iframeBuilding", false);
        let nl = v8::null(scope);
        def_own_hidden(scope, el, "_iframeDoc", nl.into());
        def_own_hidden(scope, el, "_iframeWin", nl.into());
        crate::webidl::iframe::iframe_cleanup_extra::post_replace_dispose_old_win(scope, old_win_g);
        return;
    };
    crate::webidl::core::v8_util::priv_set_bool(scope, el, b"diting#iframeBuilding", false);
    def_own_hidden(scope, el, "_iframeDoc", idoc.into());
    def_own_hidden(scope, el, "_iframeWin", iwin.into());
    crate::webidl::iframe::iframe_runner::init_iframe_nav_url(scope, global, iwin, url);
    if let Some(proxy) = prop_obj(scope, el, "_iframeWinProxy") {
        crate::webidl::iframe::iframe_proxy::update_window_proxy_target(scope, proxy, iwin);
    }
    crate::webidl::iframe::iframe_cleanup_extra::post_replace_dispose_old_win(scope, old_win_g);
    for (k, vg) in saved_handlers {
        let v = Local::new(scope, &vg);
        set_prop(scope, iwin, k, v);
    }
    if prop_bool(scope, el, "_isAuxPopup") {
        let opener_v = get_prop(scope, el, "_auxOpener")
            .filter(|v| !v.is_undefined())
            .unwrap_or_else(|| v8::null(scope).into());
        let null_v: Local<v8::Value> = v8::null(scope).into();
        let aux_face = prop_obj(scope, el, "_auxPopupReturn")
            .map(Local::<v8::Value>::from)
            .unwrap_or_else(|| iwin.into());
        set_prop(scope, iwin, "opener", opener_v);
        set_prop(scope, iwin, "top", aux_face);
        set_prop(scope, iwin, "parent", aux_face);
        set_prop(scope, iwin, "self", aux_face);
        set_prop(scope, iwin, "window", aux_face);
        set_prop(scope, iwin, "frameElement", null_v);
        if let Some(perf) = prop_obj(scope, el, "_auxPerf") {
            set_prop(scope, iwin, "performance", perf.into());
        }
        if let Some(stop_fn) = prop_fn(scope, el, "_auxStop") {
            set_prop(scope, iwin, "stop", stop_fn.into());
        }
        if let Some(nm) = prop_str(scope, el, "_auxName").filter(|s| !s.is_empty()) {
            let nsv = v8_str(scope, &nm);
            set_prop(scope, iwin, "name", nsv.into());
        }
    }
    super::htmlelem_sub::install_iframe_screen(scope, global, el, iwin);
    if let (Some(slot_v), Some(main_css_proto)) = (
        priv_get(scope, global, b"diting#g:ssWmSlot"),
        prop_obj(scope, global, "CSSStyleSheet").and_then(|c| get_prop(scope, c, "prototype")),
    ) {
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, slot_v);
        pair.set_index(scope, 1, idoc.into());
        if let Some(ctor) =
            v8::Function::builder_raw(crate::webidl::cssom::cssom_sheets::cb_css_stylesheet_ctor)
                .data(pair.into())
                .build(scope)
        {
            let pk = v8_str(scope, "prototype");
            let _ = ctor.set(scope, pk.into(), main_css_proto);
            let ck = v8_str(scope, "CSSStyleSheet");
            let _ = iwin.set(scope, ck.into(), ctor.into());
        }
    }
    let _ = use_def_hidden;
}

pub(super) fn finish_empty_iframe_load(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    fin_url: &str,
) {
    let had_prev_doc = prop_obj(scope, el, "_iframeDoc").is_some();
    build_iframe_doc_win(
        scope,
        global,
        el,
        "<!DOCTYPE html><html><head></head><body></body></html>",
        fin_url,
        false,
    );
    if !had_prev_doc
        && fin_url.eq_ignore_ascii_case("about:blank")
        && let Some(idoc) = prop_obj(scope, el, "_iframeDoc")
    {
        let tr = v8::Boolean::new(scope, true);
        def_own_hidden(scope, idoc, "_isInitialAboutBlank", tr.into());
    }
    let pwin = get_prop(scope, el, "_parentWin").unwrap_or_else(|| v8::undefined(scope).into());
    let _ = call_global(scope, global, "_registerIframe", &[el.into(), pwin]);
    if fin_url != "data:text/html," {
        crate::webidl::security::csp_report::init_iframe_csp_for_el(scope, global, el);
    }
    {
        v8::tc_scope!(let tc, scope);
        let nav_s = v8_str(tc, "navigated");
        let _ = priv_call(
            tc,
            global,
            b"diting#g:frameEvent",
            &[nav_s.into(), el.into()],
        );
    }
    crate::webidl::dom::webmcp_api::on_iframe_doc_ready(scope, global, el);
    if let Some(ev_ctor) = prop_fn(scope, global, "Event") {
        let lv = v8_str(scope, "load");
        if let Some(ev) = ev_ctor.new_instance(scope, &[lv.into()]) {
            let owner_win = crate::webidl::iframe::iframe_origin::parent_frame_el(scope, el)
                .and_then(|pfe| prop_obj(scope, pfe, "_iframeWin"));
            let next_inc: Local<v8::Value> = owner_win
                .map(Local::<v8::Value>::from)
                .unwrap_or_else(|| v8::undefined(scope).into());
            let saved =
                crate::webidl::iframe::iframe_nav::swap_incumbent_window(scope, global, next_inc);
            let _ = call_method(scope, el, "dispatchEvent", &[ev.into()]);
            crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, saved);
        }
    }
}

fn has_non_fetch_iframe_scheme(url: &str) -> bool {
    let trimmed = url.trim_start();
    trimmed
        .as_bytes()
        .get(..6)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"about:"))
        || trimmed
            .as_bytes()
            .get(..5)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"data:") || b.eq_ignore_ascii_case(b"blob:"))
        || trimmed
            .as_bytes()
            .get(..11)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"javascript:"))
}

pub(crate) fn load_iframe_src_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    url: &str,
    force: bool,
) {
    load_iframe_request_impl(scope, global, el, url, "GET", "{}", "", force);
}

fn iframe_owner_doc_has_browsing_context(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) -> bool {
    let Some(doc) = iget(scope, el, b"ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(as_obj)
    else {
        return false;
    };
    if iget_bool(scope, doc, b"_detachedDoc") || iget_bool(scope, doc, b"_isInertTemplateDoc") {
        return false;
    }
    if priv_get(scope, doc, b"diting#iframeEl").is_some_and(|v| v.is_object() && !v.is_null())
        || iget(scope, doc, b"_win").is_some_and(|v| v.is_object() && !v.is_null())
    {
        return true;
    }
    iget(scope, doc, b"defaultView").is_some_and(|v| v.is_object() && !v.is_null())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn load_iframe_request_impl(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    url: &str,
    method: &str,
    headers_json: &str,
    body: &str,
    force: bool,
) {
    if !prop_bool(scope, el, "_isAuxPopup") && !iframe_owner_doc_has_browsing_context(scope, el) {
        return;
    }
    let is_get = method.eq_ignore_ascii_case("GET");
    let srcdoc = el_get_attr(scope, el, "srcdoc");
    if is_get
        && let Some(sd) = srcdoc
        && (!force || url.trim().eq_ignore_ascii_case("about:srcdoc"))
    {
        let cur_u = get_prop(scope, el, "_iframeLoadUrl")
            .filter(|v| !v.is_null_or_undefined())
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let cur_seq = get_prop(scope, el, "_iframeLoadSeq")
            .filter(|v| v.is_number())
            .and_then(|v| v.number_value(scope))
            .filter(|n| !n.is_nan())
            .unwrap_or(0.0);
        if !force && cur_u == "about:srcdoc" && cur_seq > 0.0 {
            return;
        }
        let seq = cur_seq + 1.0;
        let seq_num = v8::Number::new(scope, seq);
        let sd_url = v8_str(scope, "about:srcdoc");
        def_own_hidden(scope, el, "_iframeLoadSeq", seq_num.into());
        def_own_hidden(scope, el, "_iframeLoadUrl", sd_url.into());
        v8::tc_scope!(let tc, scope);
        build_iframe_doc_win(tc, global, el, &sd, "about:srcdoc", false);
        let pwin = get_prop(tc, el, "_parentWin").unwrap_or_else(|| v8::undefined(tc).into());
        let _ = call_global(tc, global, "_registerIframe", &[el.into(), pwin]);
        let seq_v = v8::Number::new(tc, seq);
        let _ = call_global(tc, global, "_runSrcdocScripts", &[el.into(), seq_v.into()]);
        if let Some(ex) = tc.exception() {
            diting_runtime::tc_reset_safe!(tc);
            let _ = crate::webidl::core::v8_util::priv_call(
                tc,
                global,
                b"diting#g:reportUncaughtError",
                &[ex],
            );
        }
        return;
    }

    // Resolve via WHATWG `new URL(url, base)` for all fetchable schemes —
    // including relative URLs whose query/fragment contains `"://"` (such as
    // `<iframe src="/embed?target=https://example.com">`).
    let mut full_url = url.to_string();
    if !has_non_fetch_iframe_scheme(&full_url) {
        let owner_iframe_base = prop_obj(scope, el, "ownerDocument")
            .filter(|d| prop_obj(scope, *d, "_iframeEl").is_some())
            .and_then(|d| get_prop(scope, d, "baseURI"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| s.contains("://"));
        let parent_win =
            prop_obj(scope, el, "_parentWin").filter(|pw| !pw.strict_equals(global.into()));
        let parent_doc_base = owner_iframe_base.or_else(|| {
            parent_win
                .and_then(|pw| get_prop(scope, pw, "document"))
                .and_then(as_obj)
                .and_then(|d| get_prop(scope, d, "baseURI"))
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .filter(|s| s.contains("://"))
        });
        let parent_href = parent_doc_base
            .or_else(|| {
                parent_win
                    .and_then(|pw| get_prop(scope, pw, "location"))
                    .and_then(as_obj)
                    .and_then(|loc| get_prop(scope, loc, "href"))
                    .filter(|v| !v.is_null_or_undefined())
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .filter(|s| s.contains("://"))
            })
            .or_else(|| prop_str(scope, el, "baseURI").filter(|s| s.contains("://")));
        let base = parent_href.unwrap_or_else(|| {
            call_global(scope, global, "_docBase", &[])
                .filter(|v| !v.is_null_or_undefined())
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default()
        });
        if let Some(res) = resolve_url_against(scope, global, url, &base) {
            full_url = res;
        }
    }

    let cur_u = get_prop(scope, el, "_iframeLoadUrl")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let cur_seq = get_prop(scope, el, "_iframeLoadSeq")
        .filter(|v| v.is_number())
        .and_then(|v| v.number_value(scope))
        .filter(|n| !n.is_nan())
        .unwrap_or(0.0);
    if !force && cur_u == full_url && cur_seq > 0.0 {
        return;
    }
    if is_get
        && !force
        && !prop_bool(scope, el, "_ditingNavIsReload")
        && crate::webidl::iframe::iframe_nav::try_iframe_same_doc_hash_nav(
            scope, global, el, &cur_u, &full_url,
        )
    {
        return;
    }
    let seq = cur_seq + 1.0;
    let seq_num = v8::Number::new(scope, seq);
    let fu_s = v8_str(scope, &full_url);
    def_own_hidden(scope, el, "_iframeLoadSeq", seq_num.into());
    def_own_hidden(scope, el, "_iframeLoadUrl", fu_s.into());
    let _ = super::html_form_submit::next_planned_nav_seq(scope, el);
    let fl_blk = v8::Boolean::new(scope, false);
    def_own_hidden(scope, el, "_iframeBlocked", fl_blk.into());
    let pwin = get_prop(scope, el, "_parentWin").unwrap_or_else(|| v8::undefined(scope).into());
    let _ = call_global(scope, global, "_registerIframe", &[el.into(), pwin]);

    let trimmed_url = full_url.trim_start();
    let is_about_blank = trimmed_url.is_empty()
        || (trimmed_url.len() >= 11
            && trimmed_url.is_char_boundary(11)
            && trimmed_url[..11].eq_ignore_ascii_case("about:blank")
            && matches!(
                trimmed_url.as_bytes().get(11),
                None | Some(b'?') | Some(b'#')
            ));
    if is_get && is_about_blank {
        let blank_url = if trimmed_url.is_empty() {
            "about:blank"
        } else {
            trimmed_url
        };
        // HTML §7.4.2.2: navigating an existing non-initial document to
        // `about:blank` commits asynchronously (keeping it fully active across
        // synchronous script blocks), whereas navigating an initial
        // `about:blank` document to `about:blank` replaces it synchronously.
        let cur_is_initial_blank = prop_obj(scope, el, "_iframeDoc")
            .is_some_and(|d| prop_bool(scope, d, "_isInitialAboutBlank"));
        if force
            && !cur_is_initial_blank
            && prop_obj(scope, el, "_iframeWin").is_some()
            && super::htmlelem_sub::schedule_async_empty_iframe_load(
                scope, global, el, seq, blank_url,
            )
        {
            return;
        }
        finish_empty_iframe_load(scope, global, el, blank_url);
        return;
    }
    if is_get
        && trimmed_url
            .as_bytes()
            .get(..11)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"javascript:"))
    {
        crate::webidl::perf::js_nav::schedule_js_url_nav_iframe(scope, global, el, trimmed_url);
        return;
    }
    if trimmed_url
        .as_bytes()
        .get(..5)
        .is_some_and(|b| b.eq_ignore_ascii_case(b"data:"))
    {
        let decoded: Option<(String, Option<String>)> =
            match super::script_prep::decode_data_url_bytes_rust(trimmed_url) {
                Ok((meta, raw_bytes)) => {
                    let meta_ct: String = meta
                        .split(';')
                        .filter(|p| !p.trim().eq_ignore_ascii_case("base64"))
                        .collect::<Vec<_>>()
                        .join(";");
                    let (html, doc_charset) =
                        decode_iframe_bytes_with_charset(scope, global, &raw_bytes, &meta_ct);
                    Some((html, doc_charset))
                }
                Err(_) => None,
            };
        // Per HTML §7.4.2, `data:` iframe navigation commits asynchronously so
        // the initial same-origin `about:blank` document remains synchronously
        // observable right after insertion (e.g. DOMParser-parseFromString-regression).
        let pack = v8::Array::new(scope, 5);
        pack.set_index(scope, 0, el.into());
        let sv = v8::Number::new(scope, seq);
        pack.set_index(scope, 1, sv.into());
        let uv = v8_str(scope, trimmed_url);
        pack.set_index(scope, 2, uv.into());
        match decoded {
            Some((html, doc_charset)) => {
                let hv = v8_str(scope, &html);
                pack.set_index(scope, 3, hv.into());
                let cv: Local<v8::Value> = match doc_charset {
                    Some(cs) => v8_str(scope, &cs).into(),
                    None => v8::null(scope).into(),
                };
                pack.set_index(scope, 4, cv);
            }
            None => {
                let nl: Local<v8::Value> = v8::null(scope).into();
                pack.set_index(scope, 3, nl);
                pack.set_index(scope, 4, nl);
            }
        }
        if let Some(cb) = v8::Function::builder(
            |sc: &mut v8::PinScope<'_, '_>,
             args: FunctionCallbackArguments<'_>,
             rv: ReturnValue<'_>| {
                diting_runtime::op_reg::guard_v8_fn(sc, args, rv, |sc, args, _rv| {
                    let global = sc.get_current_context().global(sc);
                    let inflight = priv_get(sc, global, b"diting#g:inflightIframes")
                        .and_then(|v| v.number_value(sc))
                        .filter(|n| n.is_finite() && *n > 0.0)
                        .unwrap_or(0.0);
                    let nv: Local<v8::Value> =
                        v8::Number::new(sc, (inflight - 1.0).max(0.0)).into();
                    priv_set(sc, global, b"diting#g:inflightIframes", nv);
                    let Some(arr) = as_arr(args.data()) else {
                        return;
                    };
                    let Some(el) = idx_obj(sc, arr, 0) else {
                        return;
                    };
                    let seq = idx_f64(sc, arr, 1).unwrap_or(-1.0);
                    let cur_seq = prop_f64(sc, el, "_iframeLoadSeq").unwrap_or(-2.0);
                    if cur_seq != seq {
                        return;
                    }
                    let fin_url = idx_str_lossy(sc, arr, 2).unwrap_or_default();
                    let html_v = arr.get_index(sc, 3).filter(|v| v.is_string());
                    let cs_v = arr.get_index(sc, 4).filter(|v| v.is_string());
                    if let Some(hv) = html_v {
                        let html = hv.to_rust_string_lossy(sc);
                        v8::tc_scope!(let tc, sc);
                        build_iframe_doc_win(tc, global, el, &html, &fin_url, false);
                        if let Some(csv) = cs_v
                            && let Some(idoc) = prop_obj(tc, el, "_iframeDoc")
                        {
                            crate::webidl::iframe::iframe_doc::def_own_val(
                                tc,
                                global,
                                idoc,
                                "characterSet",
                                csv,
                            );
                            crate::webidl::iframe::iframe_doc::def_own_val(
                                tc,
                                global,
                                idoc,
                                "inputEncoding",
                                csv,
                            );
                            crate::webidl::iframe::iframe_doc::def_own_val(
                                tc, global, idoc, "charset", csv,
                            );
                        }
                        let seq_v = v8::Number::new(tc, seq);
                        let _ = call_global(
                            tc,
                            global,
                            "_runSrcdocScripts",
                            &[el.into(), seq_v.into()],
                        );
                        if let Some(ex) = tc.exception() {
                            diting_runtime::tc_reset_safe!(tc);
                            let _ = crate::webidl::core::v8_util::priv_call(
                                tc,
                                global,
                                b"diting#g:reportUncaughtError",
                                &[ex],
                            );
                        }
                    } else {
                        finish_empty_iframe_load(sc, global, el, &fin_url);
                    }
                });
            },
        )
        .data(pack.into())
        .build(scope)
            && let Some(st) = prop_fn(scope, global, "setTimeout")
        {
            let cnt = priv_get(scope, global, b"diting#g:inflightIframes")
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite() && *n >= 0.0)
                .unwrap_or(0.0);
            let nv: Local<v8::Value> = v8::Number::new(scope, cnt + 1.0).into();
            priv_set(scope, global, b"diting#g:inflightIframes", nv);
            let z = v8::Integer::new(scope, 0);
            let _ = st.call(scope, global.into(), &[cb.into(), z.into()]);
        }
        return;
    }
    if is_get
        && trimmed_url
            .as_bytes()
            .get(..5)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"blob:"))
    {
        let (caller_origin, caller_part) =
            crate::webidl::worker::worker_core::context_partition_key(scope, global);
        let base_no_frag = trimmed_url.split_once('#').map_or(trimmed_url, |(b, _)| b);
        let mut snap_charset: Option<String> = None;
        let is_aux_popup = prop_bool(scope, el, "_isAuxPopup");
        let blob_entry = crate::worker_bridge::blob_registry_get_for_context(
            scope,
            trimmed_url,
            &caller_origin,
            &caller_part,
        )
        .or_else(|| {
            is_aux_popup
                .then(|| crate::worker_bridge::blob_registry_get_any_partition(scope, trimmed_url))
                .flatten()
        });
        let snap_html: Option<String> = if let Some(entry) = blob_entry {
            let (html, cs_opt) =
                decode_iframe_bytes_with_charset(scope, global, &entry.bytes, &entry.mime);
            snap_charset = cs_opt;
            let bu = v8_str(scope, base_no_frag);
            let bh = v8_str(scope, &html);
            let bp = v8_str(scope, &caller_part);
            def_own_hidden(scope, el, "_blobIframeSnapUrl", bu.into());
            def_own_hidden(scope, el, "_blobIframeSnapHtml", bh.into());
            def_own_hidden(scope, el, "_blobCreatorPart", bp.into());
            Some(html)
        } else if force {
            let cached_u = prop_str(scope, el, "_blobIframeSnapUrl");
            if cached_u.as_deref() == Some(base_no_frag) {
                prop_str(scope, el, "_blobIframeSnapHtml")
            } else {
                None
            }
        } else {
            None
        };
        let pack = v8::Array::new(scope, 5);
        pack.set_index(scope, 0, el.into());
        let sv = v8::Number::new(scope, seq);
        pack.set_index(scope, 1, sv.into());
        let uv = v8_str(scope, trimmed_url);
        pack.set_index(scope, 2, uv.into());
        let hv: Local<v8::Value> = match snap_html {
            Some(h) => v8_str(scope, &h).into(),
            None => v8::null(scope).into(),
        };
        pack.set_index(scope, 3, hv);
        let cv: Local<v8::Value> = match snap_charset {
            Some(c) => v8_str(scope, &c).into(),
            None => v8::null(scope).into(),
        };
        pack.set_index(scope, 4, cv);
        if let Some(cb) = v8::Function::builder(
            |sc: &mut v8::PinScope<'_, '_>,
             args: FunctionCallbackArguments<'_>,
             rv: ReturnValue<'_>| {
                diting_runtime::op_reg::guard_v8_fn(sc, args, rv, |sc, args, _rv| {
                    let global = sc.get_current_context().global(sc);
                    let inflight = priv_get(sc, global, b"diting#g:inflightIframes")
                        .and_then(|v| v.number_value(sc))
                        .filter(|n| n.is_finite() && *n > 0.0)
                        .unwrap_or(0.0);
                    let nv: Local<v8::Value> =
                        v8::Number::new(sc, (inflight - 1.0).max(0.0)).into();
                    priv_set(sc, global, b"diting#g:inflightIframes", nv);
                    let Some(arr) = as_arr(args.data()) else {
                        return;
                    };
                    let Some(el) = idx_obj(sc, arr, 0) else {
                        return;
                    };
                    let seq = idx_f64(sc, arr, 1).unwrap_or(-1.0);
                    let cur_seq = prop_f64(sc, el, "_iframeLoadSeq").unwrap_or(-2.0);
                    if cur_seq != seq {
                        return;
                    }
                    let fin_url = idx_str_lossy(sc, arr, 2).unwrap_or_default();
                    let html_v = arr.get_index(sc, 3);
                    if let Some(hv) = html_v.filter(|v| v.is_string()) {
                        let html = hv.to_rust_string_lossy(sc);
                        build_iframe_doc_win(sc, global, el, &html, &fin_url, false);
                        if let Some(cs_v) = arr.get_index(sc, 4).filter(|v| v.is_string())
                            && let Some(idoc) = prop_obj(sc, el, "_iframeDoc")
                        {
                            crate::webidl::iframe::iframe_doc::def_own_val(
                                sc,
                                global,
                                idoc,
                                "characterSet",
                                cs_v,
                            );
                            crate::webidl::iframe::iframe_doc::def_own_val(
                                sc, global, idoc, "charset", cs_v,
                            );
                        }
                        let pwin = get_prop(sc, el, "_parentWin")
                            .unwrap_or_else(|| v8::undefined(sc).into());
                        let _ = call_global(sc, global, "_registerIframe", &[el.into(), pwin]);
                        let seq_v = v8::Number::new(sc, seq);
                        let _ = call_global(
                            sc,
                            global,
                            "_runSrcdocScripts",
                            &[el.into(), seq_v.into()],
                        );
                    } else {
                        finish_empty_iframe_load(sc, global, el, &fin_url);
                    }
                });
            },
        )
        .data(pack.into())
        .build(scope)
            && let Some(st) = prop_fn(scope, global, "setTimeout")
        {
            let cnt = priv_get(scope, global, b"diting#g:inflightIframes")
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite() && *n >= 0.0)
                .unwrap_or(0.0);
            let nv: Local<v8::Value> = v8::Number::new(scope, cnt + 1.0).into();
            priv_set(scope, global, b"diting#g:inflightIframes", nv);
            let z = v8::Integer::new(scope, 0);
            let _ = st.call(scope, global.into(), &[cb.into(), z.into()]);
        }
        return;
    }

    let page_origin = page_origin_str(scope, global);
    let site_chain = crate::webidl::iframe::iframe_proxy::collect_ancestor_chain_urls(
        scope,
        global,
        Some(el),
        None,
    );
    let initiator_url = if let Some(iw) =
        crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global)
    {
        crate::webidl::iframe::iframe_proxy::iframe_window_site_url(scope, iw).unwrap_or_default()
    } else if let Some(pw) =
        prop_obj(scope, el, "_parentWin").filter(|w| !w.strict_equals(global.into()))
    {
        crate::webidl::iframe::iframe_proxy::iframe_window_site_url(scope, pw).unwrap_or_default()
    } else {
        String::new()
    };

    let suppress_rt = prop_bool(scope, el, "_ditingSuppressNextRt");
    if suppress_rt {
        let fl = v8::Boolean::new(scope, false);
        def_own_hidden(scope, el, "_ditingSuppressNextRt", fl.into());
    }
    let is_reload = prop_bool(scope, el, "_ditingNavIsReload");
    if is_reload {
        let fl = v8::Boolean::new(scope, false);
        def_own_hidden(scope, el, "_ditingNavIsReload", fl.into());
    }
    let is_history = prop_bool(scope, el, "_ditingHistTraversing");
    let report_rt = !suppress_rt && !is_reload && !is_history;
    let nav_flags = (is_reload as i32) | ((is_history as i32) << 1) | ((report_rt as i32) << 2);

    let ctx = v8::Array::new(scope, 11);
    ctx.set_index(scope, 0, el.into());
    let sv = v8::Number::new(scope, seq);
    ctx.set_index(scope, 1, sv.into());
    let fuv = v8_str(scope, &full_url);
    ctx.set_index(scope, 2, fuv.into());
    let pov = v8_str(scope, &page_origin);
    ctx.set_index(scope, 3, pov.into());
    let mv = v8_str(scope, method);
    ctx.set_index(scope, 4, mv.into());
    let hv = v8_str(scope, headers_json);
    ctx.set_index(scope, 5, hv.into());
    let bv = v8_str(scope, body);
    ctx.set_index(scope, 6, bv.into());
    let z = v8::Number::new(scope, 0.0);
    ctx.set_index(scope, 7, z.into());
    let scv = v8_str(scope, &site_chain);
    ctx.set_index(scope, 8, scv.into());
    let iuv = v8_str(scope, &initiator_url);
    ctx.set_index(scope, 9, iuv.into());
    let nfv = v8::Integer::new(scope, nav_flags);
    ctx.set_index(scope, 10, nfv.into());

    let Some(res0) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let p0 = res0.get_promise(scope);
    let u = v8::undefined(scope);
    let _ = res0.resolve(scope, u.into());
    let (Some(f_start), Some(f_ok), Some(f_err)) = (
        v8::Function::builder_raw(cb_iframe_fetch_start)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
        v8::Function::builder_raw(cb_iframe_fetch_ok)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
        v8::Function::builder_raw(cb_iframe_fetch_err)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
    ) else {
        return;
    };
    if let Some(p1) = p0.then(scope, f_start)
        && p1.then2(scope, f_ok, f_err).is_some()
    {
        let cnt = priv_get(scope, global, b"diting#g:inflightIframes")
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n >= 0.0)
            .unwrap_or(0.0);
        let nv: Local<v8::Value> = v8::Number::new(scope, cnt + 1.0).into();
        priv_set(scope, global, b"diting#g:inflightIframes", nv);
    }
}

webidl_cb!(pub(crate) fn cb_iframe_fetch_start(scope, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let el = idx_obj(scope, ctx, 0)?;
    let full_url = ctx.get_index(scope, 2)?;
    let page_origin = ctx.get_index(scope, 3)?;
    let global = scope.get_current_context().global(scope);
    let (owner_perf, _, _) = crate::webidl::perf::perf_rt::owner_rt_context(scope, global, el);
    let t0 = owner_perf
        .or_else(|| prop_obj(scope, global, "performance"))
        .and_then(|p| call_method(scope, p, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    ctx.set_index(scope, 7, v8::Number::new(scope, t0).into());
    let method_v = ctx
        .get_index(scope, 4)
        .unwrap_or_else(|| v8_str(scope, "GET").into());
    let full_url_s = full_url.to_rust_string_lossy(scope);
    let method_s = method_v.to_rust_string_lossy(scope);
    let nav_flags = ctx
        .get_index(scope, 10)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let is_reload = (nav_flags & 1) != 0;
    let is_history = (nav_flags & 2) != 0;
    let dest = crate::webidl::iframe::iframe_runner::navigable_initiator_of_el(scope, el);
    if let Some(sw_entry) = crate::webidl::worker::service_worker_fetch::find_active_sw_entry_for_url(
        scope,
        global,
        &full_url_s,
    ) {
        def_own_hidden(scope, el, "_ditingPendingSwEntry", sw_entry.into());
        if let Some(sw_p) =
            crate::webidl::worker::service_worker_fetch::try_dispatch_sw_for_op_fetch(
                scope,
                global,
                sw_entry,
                &full_url_s,
                &method_s,
                "navigate",
                dest,
                is_reload,
                is_history,
                "client-document-1",
            )
        {
            rv.set(sw_p);
            return None;
        }
    } else {
        let nl = v8::null(scope);
        def_own_hidden(scope, el, "_ditingPendingSwEntry", nl.into());
    }
    crate::webidl::security::csp_report::ensure_ops_fetch_hooked(scope, global);
    let ops = prop_obj(scope, global, "_OPS")?;
    let hdr_s = ctx
        .get_index(scope, 5)
        .unwrap_or_else(|| v8_str(scope, "{}").into());
    let hdr_obj = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, hdr_s)
        .unwrap_or_else(|| v8::Object::new(scope));
    if let Some(sc_v) = ctx
        .get_index(scope, 8)
        .filter(|v| v.is_string() && v.boolean_value(scope))
    {
        set_prop(scope, hdr_obj, "__diting_site_chain", sc_v);
    }
    if let Some(iu_v) = ctx
        .get_index(scope, 9)
        .filter(|v| v.is_string() && v.boolean_value(scope))
    {
        set_prop(scope, hdr_obj, "__diting_initiator_url", iu_v);
    }
    if crate::webidl::iframe::iframe_origin::parent_frame_el(scope, el).is_some() {
        crate::webidl::core::v8_util::set_prop_str(scope, hdr_obj, "__diting_skip_doc_csp", "1");
    } else if get_prop(scope, hdr_obj, "__diting_csp_kind").is_none_or(|v| !v.is_string()) {
        let kind = if matches!(dest, "object" | "embed") {
            "object"
        } else {
            "frame"
        };
        crate::webidl::core::v8_util::set_prop_str(scope, hdr_obj, "__diting_csp_kind", kind);
    }
    let body_v = ctx
        .get_index(scope, 6)
        .unwrap_or_else(|| v8_str(scope, "").into());
    let mode_s = v8_str(scope, "navigate");
    let cred_s = v8_str(scope, "include");
    let ref_s = v8_str(scope, "\0about:client");
    if let Some(p) = call_method(
        scope,
        ops,
        "op_fetch_url",
        &[
            full_url,
            method_v,
            hdr_obj.into(),
            body_v,
            page_origin,
            mode_s.into(),
            cred_s.into(),
            ref_s.into(),
        ],
    ) {
        rv.set(p);
    }
});

webidl_cb!(pub(crate) fn cb_iframe_fetch_ok(scope, global, args) -> Option<()> {
    let inflight = priv_get(scope, global, b"diting#g:inflightIframes")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.0);
    let nv: Local<v8::Value> = v8::Number::new(scope, (inflight - 1.0).max(0.0)).into();
    priv_set(scope, global, b"diting#g:inflightIframes", nv);
    let ctx = as_arr(args.data())?;
    let el = idx_obj(scope, ctx, 0)?;
    let seq = idx_f64(scope, ctx, 1).unwrap_or(-1.0);
    let cur_seq = prop_f64(scope, el, "_iframeLoadSeq").unwrap_or(-2.0);
    if cur_seq != seq {
        return None;
    }
    let full_url = ctx
        .get_index(scope, 2)
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let t0 = idx_f64(scope, ctx, 7)
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let nav_flags = ctx
        .get_index(scope, 10)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(4);
    let report_rt = (nav_flags & 4) != 0;
    let page_orig = idx_str_lossy(scope, ctx, 3).unwrap_or_default();
    let parsed = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0));
    let status = parsed
        .and_then(|p| get_prop(scope, p, "status"))
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    let fin_url = parsed
        .and_then(|p| {
            get_prop(scope, p, "final_url")
                .filter(|v| v.boolean_value(scope))
                .or_else(|| get_prop(scope, p, "url").filter(|v| v.boolean_value(scope)))
        })
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| full_url.clone());
    let nav_initiator = crate::webidl::iframe::iframe_runner::navigable_initiator_of_el(scope, el);
    if matches!(nav_initiator, "object" | "embed")
        && (200..=399).contains(&status)
        && !crate::webidl::security::csp_report::check_object_or_embed_fetch_response(
            scope, global, el, &full_url, parsed,
        )
    {
        finish_empty_iframe_load(scope, global, el, "data:text/html,");
        let tr_blk = v8::Boolean::new(scope, true);
        def_own_hidden(scope, el, "_iframeBlocked", tr_blk.into());
        return None;
    }
    let (ct, cd_hdr, csp_hdr, xfo_hdr) =
        crate::webidl::iframe::iframe_runner::extract_iframe_resp_headers(scope, parsed);
    match crate::webidl::iframe::iframe_runner::handle_iframe_fetch_rt_and_disposition(
        scope, global, el, &full_url, &page_orig, t0, report_rt, status, parsed, &ct, &cd_hdr,
    ) {
        crate::webidl::iframe::iframe_runner::IframeFetchDisposition::Download => {
            finish_empty_iframe_load(scope, global, el, &fin_url);
            return None;
        }
        crate::webidl::iframe::iframe_runner::IframeFetchDisposition::NonDocSubres => {
            if let Some(ev_ctor) = prop_fn(scope, global, "Event") {
                let ty = v8_str(scope, "load");
                v8::tc_scope!(let tc, scope);
                if let Some(ev) = ev_ctor.new_instance(tc, &[ty.into()]) {
                    let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
                }
            }
            return None;
        }
        crate::webidl::iframe::iframe_runner::IframeFetchDisposition::CommitDoc => {}
    }

    if (200..=399).contains(&status) {
        let (rep_ep, rep_to) =
            crate::webidl::iframe::iframe_runner::extract_iframe_reporting_headers(scope, parsed);
        if !csp_hdr.is_empty() || !xfo_hdr.is_empty() {
            let anc_arr = iframe_ancestor_origins(scope, global, el);
            let allowed = prop_obj(scope, global, "_OPS")
                .and_then(|ops| {
                    if !rep_ep.is_empty() || !rep_to.is_empty() {
                        let u_v = v8_str(scope, &fin_url);
                        let emp_v = v8_str(scope, "");
                        let ep_v = v8_str(scope, &rep_ep);
                        let rt_v = v8_str(scope, &rep_to);
                        let st_v = v8::Integer::new(scope, status);
                        let _ = call_method(
                            scope,
                            ops,
                            "op_csp_report_frame_ancestors",
                            &[
                                u_v.into(),
                                emp_v.into(),
                                ep_v.into(),
                                rt_v.into(),
                                st_v.into(),
                                anc_arr.into(),
                            ],
                        );
                    }
                    let c_v = v8_str(scope, &csp_hdr);
                    let x_v = v8_str(scope, &xfo_hdr);
                    let u_v = v8_str(scope, &fin_url);
                    call_method(
                        scope,
                        ops,
                        "op_csp_allows_framing",
                        &[c_v.into(), x_v.into(), u_v.into(), anc_arr.into()],
                    )
                })
                .is_none_or(|v| v.boolean_value(scope));
            if !allowed {
                // Blocked by CSP `frame-ancestors` or `X-Frame-Options`: commit an
                // opaque blank error document so parent `contentDocument` returns `null`
                // and `contentWindow` exposes only the cross-origin restricted face.
                finish_empty_iframe_load(scope, global, el, "data:text/html,");
                let tr_blk = v8::Boolean::new(scope, true);
                def_own_hidden(scope, el, "_iframeBlocked", tr_blk.into());
                return None;
            }
        }
        let parent_enc = prop_obj(scope, el, "_parentWin")
            .and_then(|pw| get_prop(scope, pw, "document"))
            .and_then(as_obj)
            .and_then(|d| get_prop(scope, d, "characterSet"))
            .filter(|v| v.is_string() && v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .or_else(|| {
                call_global(scope, global, "_docEncoding", &[])
                    .filter(|v| v.is_string() && v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
            })
            .unwrap_or_default();
        let b64_opt = parsed
            .and_then(|p| get_prop(scope, p, "bodyBase64"))
            .filter(|v| v.is_string())
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope));
        let (decoded_body, doc_charset, wrap_plain) = if let Some(b64) = b64_opt {
            let decoded_obj = prop_obj(scope, global, "_OPS")
                .and_then(|ops| {
                    let bv = v8_str(scope, &b64);
                    let ctv = v8_str(scope, &ct);
                    let pev = v8_str(scope, &parent_enc);
                    call_method(
                        scope,
                        ops,
                        "op_decode_iframe_doc",
                        &[bv.into(), ctv.into(), pev.into()],
                    )
                })
                .and_then(|v| crate::webidl::core::v8_util::as_obj_or_parse_json(scope, v));
            if let Some(dobj) = decoded_obj {
                let txt = prop_str_lossy(scope, dobj, "text").unwrap_or_default();
                let cs = get_prop(scope, dobj, "charset")
                    .filter(|v| v.is_string() && v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_else(|| "UTF-8".to_string());
                let pl = prop_bool(scope, dobj, "plain");
                (txt, cs, pl)
            } else {
                let bytes = crate::webidl::fetch::fetch_helpers::decode_base64_clean(&b64);
                (
                    String::from_utf8_lossy(&bytes).into_owned(),
                    "UTF-8".to_string(),
                    is_plain_text_ct(&ct),
                )
            }
        } else {
            let raw = parsed
                .and_then(|p| get_prop(scope, p, "body"))
                .filter(|v| v.is_string())
                .and_then(|v| v.to_string(scope))
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            (raw, "UTF-8".to_string(), is_plain_text_ct(&ct))
        };
        let ct_essence = ct.split(';').next().unwrap_or("").trim();
        let html = if wrap_plain {
            wrap_text_plain_as_html(&decoded_body)
        } else if let Some(img_doc) =
            crate::webidl::iframe::iframe_runner::synthesize_image_doc_html(ct_essence, &fin_url)
        {
            img_doc
        } else {
            decoded_body
        };
        build_iframe_doc_win_ct(scope, global, el, &html, &fin_url, false, ct_essence);
        crate::webidl::iframe::iframe_runner::stamp_iframe_http_timing(
            scope, global, el, &fin_url, t0, status, nav_flags, parsed, ct_essence,
        );
        if let Some(iwin) = prop_obj(scope, el, "_iframeWin") {
            let sw_entry = get_prop(scope, el, "_ditingPendingSwEntry")
                .and_then(as_arr)
                .or_else(|| {
                    crate::webidl::worker::service_worker_fetch::find_active_sw_entry_for_url(
                        scope, global, &fin_url,
                    )
                });
            crate::webidl::worker::service_worker_fetch::attach_iframe_sw_controller(
                scope, global, el, iwin, &fin_url, sw_entry,
            );
        }
        if let Some(idoc) = prop_obj(scope, el, "_iframeDoc") {
            let csv = v8_str(scope, &doc_charset);
            crate::webidl::iframe::iframe_doc::def_own_val(scope, global, idoc, "characterSet", csv.into());
            crate::webidl::iframe::iframe_doc::def_own_val(scope, global, idoc, "inputEncoding", csv.into());
            crate::webidl::iframe::iframe_doc::def_own_val(scope, global, idoc, "charset", csv.into());
            if !ct_essence.is_empty() {
                let ctv = v8_str(scope, ct_essence);
                crate::webidl::iframe::iframe_doc::def_own_val(scope, global, idoc, "contentType", ctv.into());
                set_prop(scope, idoc, "_contentType", ctv.into());
            }
            let init_ref = ctx
                .get_index(scope, 9)
                .filter(|v| v.is_string() && v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
                .or_else(|| {
                    prop_obj(scope, el, "ownerDocument")
                        .and_then(|d| get_prop(scope, d, "URL"))
                        .filter(|v| v.is_string() && v.boolean_value(scope))
                        .map(|v| v.to_rust_string_lossy(scope))
                })
                .or_else(|| {
                    prop_obj(scope, global, "document")
                        .and_then(|d| get_prop(scope, d, "URL"))
                        .filter(|v| v.is_string() && v.boolean_value(scope))
                        .map(|v| v.to_rust_string_lossy(scope))
                })
                .unwrap_or_default();
            if !init_ref.is_empty() && !init_ref.starts_with("about:") {
                let clean_ref = init_ref.split('#').next().unwrap_or(&init_ref);
                let rv_s = v8_str(scope, clean_ref);
                set_prop(scope, idoc, "_referrer", rv_s.into());
            }
        }
        let pwin = get_prop(scope, el, "_parentWin").unwrap_or_else(|| v8::undefined(scope).into());
        let _ = call_global(scope, global, "_registerIframe", &[el.into(), pwin]);
        let seq_v = v8::Number::new(scope, seq);
        let _ = call_global(
            scope,
            global,
            "_runSrcdocScripts",
            &[el.into(), seq_v.into()],
        );
        return None;
    }
    finish_non_ok_navigable_load(scope, global, el, &fin_url);
});

fn finish_non_ok_navigable_load(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    url: &str,
) {
    let init = crate::webidl::iframe::iframe_runner::navigable_initiator_of_el(scope, el);
    if init == "object" || init == "embed" {
        if let Some(ev_ctor) = prop_fn(scope, global, "Event") {
            let ty = v8_str(scope, "error");
            v8::tc_scope!(let tc, scope);
            if let Some(ev) = ev_ctor.new_instance(tc, &[ty.into()]) {
                let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
            }
        }
        return;
    }
    finish_empty_iframe_load(scope, global, el, url);
}

webidl_cb!(pub(crate) fn cb_iframe_fetch_err(scope, global, args) -> Option<()> {
    let inflight = priv_get(scope, global, b"diting#g:inflightIframes")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.0);
    let nv: Local<v8::Value> = v8::Number::new(scope, (inflight - 1.0).max(0.0)).into();
    priv_set(scope, global, b"diting#g:inflightIframes", nv);
    let ctx = as_arr(args.data())?;
    let el = idx_obj(scope, ctx, 0)?;
    let seq = idx_f64(scope, ctx, 1).unwrap_or(-1.0);
    let cur_seq = prop_f64(scope, el, "_iframeLoadSeq").unwrap_or(-2.0);
    if cur_seq != seq {
        return None;
    }
    let full_url = ctx
        .get_index(scope, 2)
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let nav_flags = ctx
        .get_index(scope, 10)
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(4);
    let report_rt = (nav_flags & 4) != 0;
    if report_rt && !full_url.is_empty() && !full_url.starts_with("about:") {
        let t0 = idx_f64(scope, ctx, 7)
            .filter(|n| n.is_finite())
            .unwrap_or(0.0);
        let initiator = crate::webidl::iframe::iframe_runner::navigable_initiator_of_el(scope, el);
        let opts = v8::Object::new(scope);
        let (tp, po, ph) = crate::webidl::perf::perf_rt::owner_rt_context(scope, global, el);
        crate::webidl::perf::perf_rt::apply_owner_rt_opts(scope, opts, tp, &po, &ph);
        let t0v = v8::Number::new(scope, t0);
        let uv = v8_str(scope, &full_url);
        let iv = v8_str(scope, initiator);
        let nv = v8::null(scope);
        v8::tc_scope!(let tc, scope);
        let _ = call_global(
            tc,
            global,
            "__recordFetchTiming",
            &[t0v.into(), uv.into(), iv.into(), nv.into(), opts.into()],
        );
    }
    finish_non_ok_navigable_load(scope, global, el, &full_url);
});

webidl_cb!(pub(crate) fn cb_load_iframe_src_fn(scope, args) -> Option<()> {
    let el = as_obj(args.get(0))?;
    let url = args
        .get(1)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let force = args.get(2).boolean_value(scope);
    let global = scope.get_current_context().global(scope);
    load_iframe_src_impl(scope, global, el, &url, force);
});

webidl_cb!(pub(crate) fn cb_iframe_src_set(scope, args) -> Option<()> {
    let (this, v) = (args.this(), args.get(0));
    let (sk, global) = (v8_str(scope, "src"), scope.get_current_context().global(scope));
    let prev_url = prop_str(scope, this, "_iframeLoadUrl");
    let prev_seq = prop_f64(scope, this, "_iframeLoadSeq").unwrap_or(0.0);
    crate::webidl::dom::domcore_elem::set_element_attr_native(scope, global, this, sk.into(), v);
    if v.boolean_value(scope)
        && (prop_bool(scope, this, "isConnected") || in_iframe_doc(scope, this))
        && !prop_bool(scope, this, "_iframeBlocked")
        && prop_str(scope, this, "_iframeLoadUrl") == prev_url
        && prop_f64(scope, this, "_iframeLoadSeq").unwrap_or(0.0) == prev_seq
    {
        let vs_js = v.to_string(scope)?;
        let tr = v8::Boolean::new(scope, true);
        if priv_call(
            scope,
            global,
            b"diting#g:loadIframeSrc",
            &[this.into(), vs_js.into(), tr.into()],
        )
        .is_none()
        {
            let vs = vs_js.to_rust_string_lossy(scope);
            load_iframe_src_impl(scope, global, this, &vs, true);
        }
    }
});

webidl_cb!(pub(crate) fn cb_iframe_srcdoc_get(scope, args, mut rv) {
    let s = el_get_attr(scope, args.this(), "srcdoc").unwrap_or_default();
    rv.set(v8_str(scope, &s).into());
});

webidl_cb!(pub(crate) fn cb_iframe_srcdoc_set(scope, args) {
    let this = args.this();
    let v = args.get(0);
    if v.is_null_or_undefined() {
        el_rm_attr(scope, this, "srcdoc");
        return;
    }
    let sk = v8_str(scope, "srcdoc");
    let global = scope.get_current_context().global(scope);
    crate::webidl::dom::domcore_elem::set_element_attr_native(scope, global, this, sk.into(), v);
    let is_conn = prop_bool(scope, this, "isConnected");
    if !is_conn && in_iframe_doc(scope, this) {
        let nl = v8::null(scope);
        def_own_hidden(scope, this, "_iframeLoadUrl", nl.into());
        load_iframe_src_impl(scope, global, this, "about:srcdoc", false);
    }
});

fn ensure_lazy_iframe_pair(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) {
    // While an async navigation is in flight (`_iframeLoadSeq > 0`), the
    // iframe still hosts its initial `about:blank` document until commit.
    // When no load was initiated (e.g., offline DOM fixtures), fall back to
    // the `src` attribute URL so origin checks see the declared frame origin.
    let load_in_flight = prop_f64(scope, this, "_iframeLoadSeq").is_some_and(|n| n > 0.0);
    let lazy_url = if el_has_attr(scope, this, "srcdoc") {
        "about:srcdoc".to_string()
    } else if load_in_flight {
        "about:blank".to_string()
    } else {
        prop_to_str(scope, this, "src")
            .map(|s| s.trim().to_string())
            .filter(|s| {
                s.contains("://")
                    || s.get(..5).is_some_and(|p| {
                        p.eq_ignore_ascii_case("data:") || p.eq_ignore_ascii_case("blob:")
                    })
            })
            .unwrap_or_else(|| "about:blank".to_string())
    };
    build_iframe_doc_win(
        scope,
        global,
        this,
        "<!DOCTYPE html><html><head></head><body></body></html>",
        &lazy_url,
        true,
    );
    let low = lazy_url.to_ascii_lowercase();
    if low == "about:blank"
        && let Some(idoc) = prop_obj(scope, this, "_iframeDoc")
    {
        let tr = v8::Boolean::new(scope, true);
        def_own_hidden(scope, idoc, "_isInitialAboutBlank", tr.into());
    }
    if low == "about:blank"
        || low == "about:srcdoc"
        || low.starts_with("blob:")
        || low.starts_with("data:")
    {
        crate::webidl::security::csp_report::init_iframe_csp_for_el(scope, global, this);
    }
}

webidl_cb!(pub(crate) fn cb_iframe_content_doc_get(scope, global, args, mut rv) -> Option<()> {
    let this = check_iframe_iface(scope, global, &args)?;
    if !iframe_ready(scope, this) {
        rv.set_null();
        return None;
    }
    let mut idoc = priv_get(scope, this, b"diting#iframeDoc")
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .and_then(as_obj);
    if idoc.is_none() {
        if crate::webidl::core::v8_util::priv_get_bool(scope, this, b"diting#iframeBuilding")
            || crate::webidl::iframe::iframe_nav::is_sandboxed_opaque(scope, this)
        {
            rv.set_null();
            return None;
        }
        ensure_lazy_iframe_pair(scope, global, this);
        idoc = priv_get(scope, this, b"diting#iframeDoc").and_then(as_obj);
    }
    if let Some(idoc) = idoc
        && crate::webidl::iframe::iframe_nav::is_same_origin_frame(scope, global, this)
    {
        crate::webidl::dom::named_access::sync_detached_doc_named_items(scope, global, idoc);
        rv.set(idoc.into());
    } else {
        rv.set_null();
    }
});

webidl_cb!(pub(crate) fn cb_iframe_content_win_get(scope, global, args, mut rv) -> Option<()> {
    let this = check_iframe_iface(scope, global, &args)?;
    if priv_get(scope, this, b"diting#isAuxPopup").is_some_and(|v| v.boolean_value(scope)) {
        if priv_get(scope, this, b"diting#iframeWin")
            .and_then(as_obj)
            .is_some_and(|w| iget_bool(scope, w, b"closed"))
        {
            rv.set_null();
            return None;
        }
        let ret = iget(scope, this, b"_auxPopupReturn")
            .filter(|v| !v.is_null_or_undefined())
            .or_else(|| priv_get(scope, this, b"diting#iframeWin"))
            .unwrap_or_else(|| v8::null(scope).into());
        rv.set(ret);
        return None;
    }
    if !iframe_ready(scope, this) {
        rv.set_null();
        return None;
    }
    if priv_get(scope, this, b"diting#iframeWin")
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .is_none()
    {
        if crate::webidl::core::v8_util::priv_get_bool(scope, this, b"diting#iframeBuilding") {
            rv.set_null();
            return None;
        }
        ensure_lazy_iframe_pair(scope, global, this);
    }
    if let Some(face) = priv_call(scope, global, b"diting#g:frameWindowFace", &[this.into()]) {
        rv.set(face);
        return None;
    }
    rv.set(priv_get(scope, this, b"diting#iframeWin").unwrap_or_else(|| v8::null(scope).into()));
});

pub(crate) fn install_iframe(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    use crate::webidl::finalize::finalize_window::RawCb;
    let z: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    priv_set(scope, global, b"diting#g:inflightIframes", z);
    priv_set_fn(
        scope,
        global,
        b"diting#g:loadIframeSrc",
        "_loadIframeSrc",
        3,
        cb_load_iframe_src_fn,
    );

    if let Some((ic, ip)) =
        html_interface_impl(scope, global, "HTMLIFrameElement", &["iframe"], None, None)
    {
        set_prop(scope, global, "HTMLIFrameElement", ic.into());
        for (prop, get, set) in [
            (
                "src",
                cb_resolved_src_get as RawCb,
                Some(cb_iframe_src_set as RawCb),
            ),
            (
                "srcdoc",
                cb_iframe_srcdoc_get as RawCb,
                Some(cb_iframe_srcdoc_set as RawCb),
            ),
            ("contentDocument", cb_iframe_content_doc_get as RawCb, None),
            ("contentWindow", cb_iframe_content_win_get as RawCb, None),
        ] {
            svg_dacc(scope, ip, prop, get, set, None);
        }
    }

    if let Some((fc, fp)) =
        html_interface_impl(scope, global, "HTMLFrameElement", &["frame"], None, None)
    {
        set_prop(scope, global, "HTMLFrameElement", fc.into());
        let frame_tag: Local<v8::Value> = v8_str(scope, "HTMLFrameElement").into();
        for (prop, get, set, data) in [
            (
                "src",
                cb_resolved_src_get as RawCb,
                Some(cb_iframe_src_set as RawCb),
                None,
            ),
            (
                "contentDocument",
                cb_iframe_content_doc_get as RawCb,
                None,
                Some(frame_tag),
            ),
            (
                "contentWindow",
                cb_iframe_content_win_get as RawCb,
                None,
                Some(frame_tag),
            ),
        ] {
            svg_dacc(scope, fp, prop, get, set, data);
        }
    }
}
