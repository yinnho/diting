//! `HTMLIFrameElement` document/window pair construction, empty/lazy load
//! commitment, and O(1) same-origin `contentDocument` fast path.
//!
//! Split out of `htmlelem_iframe.rs` to keep both modules comfortably below
//! the 1,500-line production ceiling.

use crate::webidl::core::v8_util::{
    as_obj, istr, owner_doc_get, priv_call, priv_get, priv_get_bool, priv_get_obj, prop_bool,
    prop_f64, prop_fn, prop_obj, prop_str, prop_to_str,
};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::svg::svg_values::el_has_attr;
use v8::Local;

use super::super::htmlelem_core::def_own_hidden;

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
    let pair = (|| {
        let idoc = if ct_essence.is_empty() {
            doc_ctor.new_instance(scope, &[hv.into(), uv.into(), el.into()])
        } else {
            let ctv = v8_str(scope, ct_essence);
            doc_ctor.new_instance(scope, &[hv.into(), uv.into(), el.into(), ctv.into()])
        }?;
        let iwin = win_ctor.new_instance(scope, &[idoc.into(), uv.into(), el.into()])?;
        Some((idoc, iwin))
    })();
    crate::webidl::core::v8_util::priv_set_bool(scope, el, b"diting#iframeBuilding", false);
    let Some((idoc, iwin)) = pair else {
        let nl = v8::null(scope);
        def_own_hidden(scope, el, "_iframeDoc", nl.into());
        def_own_hidden(scope, el, "_iframeWin", nl.into());
        crate::webidl::iframe::iframe_cleanup_extra::post_replace_dispose_old_win(scope, old_win_g);
        return;
    };
    def_own_hidden(scope, el, "_iframeDoc", idoc.into());
    def_own_hidden(scope, el, "_iframeWin", iwin.into());
    if url == "about:blank" || url == "about:srcdoc" {
        crate::webidl::core::v8_util::priv_set_bool(scope, idoc, b"diting#iframeLocalBlank", true);
    }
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
    super::super::htmlelem_sub::install_iframe_screen(scope, global, el, iwin);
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

pub(in crate::webidl::html) fn finish_empty_iframe_load(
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

pub(super) fn ensure_lazy_iframe_pair(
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

#[inline]
pub(super) fn iframe_doc_same_origin_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    idoc: Local<'_, v8::Object>,
) -> bool {
    if crate::webidl::iframe::iframe_context::any_iframe_domain_set(scope)
        || priv_get_bool(scope, this, b"diting#isAuxPopup")
    {
        return false;
    }
    // fast-path: non-packed / proxy / sandboxed / cross-origin fall back to `is_same_origin_frame`.
    let Some((nid, _)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(this) else {
        return false;
    };
    if nid < 0
        || crate::dom_wrapper::with_fast_dom_tree(scope, |h| !h.has_attribute(nid, "sandbox"))
            != Some(true)
    {
        return false;
    }
    let main_clean = crate::dom_wrapper::cached_main_doc_fast(scope).is_some_and(|md| {
        let dk = istr(scope, b"_domainSet");
        md.has_own_property(scope, dk.into()) != Some(true)
    });
    if !main_clean {
        return false;
    }
    if let Some(iw) = crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global) {
        if priv_get(scope, this, b"diting#iframeWin").is_some_and(|tw| iw.strict_equals(tw)) {
            return true;
        }
        return priv_get_bool(scope, idoc, b"diting#iframeLocalBlank")
            && owner_doc_get(scope, this.into())
                .and_then(as_obj)
                .and_then(|od| priv_get_obj(scope, od, b"diting#iframeEl"))
                .and_then(|pfe| priv_get(scope, pfe, b"diting#iframeWin"))
                .is_some_and(|pw| iw.strict_equals(pw));
    }
    if crate::dom_wrapper::with_fast_dom_tree(scope, |h| h.is_connected(nid)) != Some(true) {
        return false;
    }
    (priv_get_bool(scope, idoc, b"diting#iframeLocalBlank")
        && owner_doc_get(scope, this.into()).is_none())
        || priv_get_obj(scope, this, b"diting#iframeWin").is_some_and(|w| {
            crate::dom_wrapper::iframe_fast_is_win_xo_or_sb(scope, w) == Some(false)
        })
}
