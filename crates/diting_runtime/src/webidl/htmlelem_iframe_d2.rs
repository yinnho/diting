//! Phase D2a: Native `HTMLIFrameElement` (`_loadIframeSrc` /
//! `__diting_loadIframeSrc`, `src`, `srcdoc`, `contentDocument`, `contentWindow`).
//!
//! Split out of `htmlelem_form_iframe_d2.rs` so `HTMLFormElement` and
//! `HTMLIFrameElement` each live in a single-responsibility module well below
//! the 1,500-line god-file cap.

use v8::{FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_global, call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::make_native_fn;
use super::htmlelem_core_d2::{
    cb_resolved_src_get, def_own_hidden, html_interface_impl, push_hide_list,
};
use super::htmlelem_form_iframe_d2::resolve_url_against;
use super::svg_values_d1q::{
    check_svg_iface, el_get_attr, el_has_attr, el_rm_attr, set_num, svg_dacc,
};

pub(super) unsafe extern "C" fn cb_iframe_unused(_: *const FunctionCallbackInfo) {}

pub(super) fn populate_iframe_doc_xml(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
    xml: &str,
    ct: &str,
) -> bool {
    let xv = v8_str(scope, xml);
    let Some(root) = call_global(scope, global, "_xmlBuildTree", &[xv.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    if let Some(old_root) =
        get_prop(scope, this, "_root").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let fl = v8::Boolean::new(scope, false);
        set_prop(scope, old_root, "_isIframeDocRoot", fl.into());
    }
    let null_v: Local<v8::Value> = v8::null(scope).into();
    set_prop(scope, this, "_doctype", null_v);
    let tr = v8::Boolean::new(scope, true);
    set_prop(scope, root, "_isIframeDocRoot", tr.into());
    set_prop(scope, root, "_ownerDoc", this.into());
    super::domcore_node_d2::raise_foreign_doc_state(
        scope,
        global,
        super::domcore_node_d2::FOREIGN_DOC_DETACHED,
    );
    set_prop(scope, this, "_root", root.into());
    if let Some(od) = get_prop(scope, global, "__diting_ownerDocs")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let _ = call_method(scope, od, "set", &[root.into(), this.into()]);
    }
    if ct == "application/xhtml+xml" {
        let hs = v8_str(scope, "head");
        let bs = v8_str(scope, "body, frameset");
        let head = call_method(scope, root, "querySelector", &[hs.into()]).unwrap_or(null_v);
        let body = call_method(scope, root, "querySelector", &[bs.into()]).unwrap_or(null_v);
        set_prop(scope, this, "_head", head);
        set_prop(scope, this, "_body", body);
    } else {
        set_prop(scope, this, "_head", null_v);
        set_prop(scope, this, "_body", null_v);
    }
    true
}

fn in_iframe_doc(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> bool {
    let mut cur: Option<Local<v8::Value>> = Some(el.into());
    for _ in 0..512 {
        let Some(cv) = cur.filter(|v| !v.is_null_or_undefined()) else {
            return false;
        };
        let Ok(co) = Local::<v8::Object>::try_from(cv) else {
            return false;
        };
        if get_prop(scope, co, "_isIframeDocRoot").is_some_and(|v| v.boolean_value(scope)) {
            return true;
        }
        cur = get_prop(scope, co, "parentNode");
    }
    false
}

fn build_iframe_doc_win(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    html: &str,
    url: &str,
    use_def_hidden: bool,
) {
    build_iframe_doc_win_ct(scope, global, el, html, url, use_def_hidden, "");
}

fn build_iframe_doc_win_ct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    html: &str,
    url: &str,
    use_def_hidden: bool,
    ct_essence: &str,
) {
    let Some(doc_ctor) = get_prop(scope, global, "_IframeDocument")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let Some(win_ctor) = get_prop(scope, global, "_IframeWindow")
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return;
    };
    let hv = v8_str(scope, html);
    let uv = v8_str(scope, url);
    if let Some(old_doc) =
        get_prop(scope, el, "_iframeDoc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        super::webmcp_api::on_iframe_doc_unload(scope, global, old_doc, false);
    }
    if let Some(old_win) =
        get_prop(scope, el, "_iframeWin").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        super::websocket_d1k::close_iframe_owned_websockets(scope, old_win);
    }
    if let Some(proxy) =
        get_prop(scope, el, "_iframeWinProxy").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        super::iframe_proxy_d1n::clear_window_proxy_listeners(scope, proxy);
    }
    let idoc = if ct_essence.is_empty() {
        doc_ctor.new_instance(scope, &[hv.into(), uv.into(), el.into()])
    } else {
        let ctv = v8_str(scope, ct_essence);
        doc_ctor.new_instance(scope, &[hv.into(), uv.into(), el.into(), ctv.into()])
    };
    let Some(idoc) = idoc else {
        return;
    };
    let Some(iwin) = win_ctor.new_instance(scope, &[idoc.into(), uv.into(), el.into()]) else {
        return;
    };
    def_own_hidden(scope, el, "_iframeDoc", idoc.into());
    def_own_hidden(scope, el, "_iframeWin", iwin.into());
    super::htmlelem_sub_d2::install_iframe_screen(scope, global, el, iwin);
    if let (Some(slot_v), Some(main_css_proto)) = (
        get_prop(scope, global, "__diting_ssWmSlot"),
        get_prop(scope, global, "CSSStyleSheet")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|c| get_prop(scope, c, "prototype")),
    ) {
        let pair = v8::Array::new(scope, 2);
        pair.set_index(scope, 0, slot_v);
        pair.set_index(scope, 1, idoc.into());
        if let Some(ctor) =
            v8::Function::builder_raw(super::cssom_sheets_d1h::cb_css_stylesheet_ctor)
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

fn finish_empty_iframe_load(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    fin_url: &str,
) {
    build_iframe_doc_win(
        scope,
        global,
        el,
        "<!DOCTYPE html><html><head></head><body></body></html>",
        fin_url,
        false,
    );
    let pwin = get_prop(scope, el, "_parentWin").unwrap_or_else(|| v8::undefined(scope).into());
    let _ = call_global(scope, global, "_registerIframe", &[el.into(), pwin]);
    {
        v8::tc_scope!(let tc, scope);
        let nav_s = v8_str(tc, "navigated");
        let _ = call_global(
            tc,
            global,
            "__diting_frameEvent",
            &[nav_s.into(), el.into()],
        );
    }
    if let Some(ev_ctor) =
        get_prop(scope, global, "Event").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let lv = v8_str(scope, "load");
        if let Some(ev) = ev_ctor.new_instance(scope, &[lv.into()]) {
            let _ = call_method(scope, el, "dispatchEvent", &[ev.into()]);
        }
    }
}

fn page_origin_str(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> String {
    v8::tc_scope!(let tc, scope);
    let cmd = v8_str(tc, "document_url");
    let raw = call_global(tc, global, "_domParse", &[cmd.into()])
        .filter(|v| v.boolean_value(tc))
        .and_then(|v| v.to_string(tc))
        .map(|s| s.to_rust_string_lossy(tc))
        .unwrap_or_else(|| "about:blank".to_string());
    let Some(url_ctor) =
        get_prop(tc, global, "URL").and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return String::new();
    };
    let uv = v8_str(tc, &raw);
    url_ctor
        .new_instance(tc, &[uv.into()])
        .and_then(|uo| get_prop(tc, uo, "origin"))
        .and_then(|v| v.to_string(tc))
        .map(|s| s.to_rust_string_lossy(tc))
        .unwrap_or_default()
}

fn iframe_ancestor_origins_json(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> String {
    let mut origins: Vec<String> = Vec::new();
    let mut cur_win =
        get_prop(scope, el, "_parentWin").and_then(|v| Local::<v8::Object>::try_from(v).ok());
    for _ in 0..32 {
        let Some(w) = cur_win else {
            break;
        };
        if w.strict_equals(global.into()) {
            origins.push(page_origin_str(scope, global));
            break;
        }
        let orig = super::iframe_nav_d1n::window_origin(scope, global, Some(w), "");
        origins.push(orig);
        let next_win = get_prop(scope, w, "_frameEl")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|fe| get_prop(scope, fe, "_parentWin"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok());
        cur_win = next_win;
    }
    if origins.is_empty() {
        origins.push(page_origin_str(scope, global));
    }
    let arr = v8::Array::new(scope, origins.len() as i32);
    for (idx, orig) in origins.iter().enumerate() {
        let ov = v8_str(scope, orig);
        arr.set_index(scope, idx as u32, ov.into());
    }
    v8::json::stringify(scope, arr.into())
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "[]".to_string())
}

fn wrap_text_plain_as_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 64);
    out.push_str("<!DOCTYPE html><html><head></head><body><pre>");
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out.push_str("</pre></body></html>");
    out
}

fn is_plain_text_ct(ct_lc: &str) -> bool {
    ct_lc.split(';').next().unwrap_or("").trim() == "text/plain"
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
    let Some(doc) = get_prop(scope, el, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    if get_prop(scope, doc, "_detachedDoc").is_some_and(|v| v.boolean_value(scope))
        || get_prop(scope, doc, "_isInertTemplateDoc").is_some_and(|v| v.boolean_value(scope))
    {
        return false;
    }
    if get_prop(scope, doc, "_iframeEl").is_some_and(|v| v.is_object() && !v.is_null())
        || get_prop(scope, doc, "_win").is_some_and(|v| v.is_object() && !v.is_null())
    {
        return true;
    }
    get_prop(scope, doc, "defaultView").is_some_and(|v| v.is_object() && !v.is_null())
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
    if !iframe_owner_doc_has_browsing_context(scope, el) {
        return;
    }
    let is_get = method.eq_ignore_ascii_case("GET");
    let srcdoc = el_get_attr(scope, el, "srcdoc");
    if is_get {
        if let (Some(sd), false) = (srcdoc, force) {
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
            if cur_u == "about:srcdoc" && cur_seq > 0.0 {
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
                tc.reset();
                let _ = call_global(tc, global, "__diting_reportUncaughtError", &[ex]);
            }
            return;
        }
    }

    // Resolve via WHATWG `new URL(url, base)` for all fetchable schemes —
    // including relative URLs whose query/fragment contains `"://"` (such as
    // `<iframe src="/embed?target=https://example.com">`).
    let mut full_url = url.to_string();
    if !has_non_fetch_iframe_scheme(&full_url) {
        let parent_win = get_prop(scope, el, "_parentWin")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .filter(|pw| !pw.strict_equals(global.into()));
        let parent_doc_base = parent_win
            .and_then(|pw| get_prop(scope, pw, "document"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|d| get_prop(scope, d, "baseURI"))
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| s.contains("://"));
        let parent_href = parent_doc_base
            .or_else(|| {
                parent_win
                    .and_then(|pw| get_prop(scope, pw, "location"))
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    .and_then(|loc| get_prop(scope, loc, "href"))
                    .filter(|v| !v.is_null_or_undefined())
                    .and_then(|v| v.to_string(scope))
                    .map(|s| s.to_rust_string_lossy(scope))
                    .filter(|s| s.contains("://"))
            })
            .or_else(|| {
                get_prop(scope, el, "baseURI")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .filter(|s| s.contains("://"))
            });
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
    let seq = cur_seq + 1.0;
    let seq_num = v8::Number::new(scope, seq);
    let fu_s = v8_str(scope, &full_url);
    def_own_hidden(scope, el, "_iframeLoadSeq", seq_num.into());
    def_own_hidden(scope, el, "_iframeLoadUrl", fu_s.into());
    let fl_blk = v8::Boolean::new(scope, false);
    def_own_hidden(scope, el, "_iframeBlocked", fl_blk.into());
    let pwin = get_prop(scope, el, "_parentWin").unwrap_or_else(|| v8::undefined(scope).into());
    let _ = call_global(scope, global, "_registerIframe", &[el.into(), pwin]);

    let trimmed_url = full_url.trim_start();
    if is_get && (trimmed_url.is_empty() || trimmed_url.eq_ignore_ascii_case("about:blank")) {
        finish_empty_iframe_load(scope, global, el, "about:blank");
        return;
    }
    if is_get
        && trimmed_url
            .as_bytes()
            .get(..5)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"data:"))
    {
        match super::script_prep_d1l::decode_data_url_bytes_rust(trimmed_url) {
            Ok((meta, raw_bytes)) => {
                let meta_ct: String = meta
                    .split(';')
                    .filter(|p| !p.trim().eq_ignore_ascii_case("base64"))
                    .collect::<Vec<_>>()
                    .join(";");
                let (html, doc_charset) = if meta_ct.to_ascii_lowercase().contains("charset=") {
                    let b64 = super::fetch_helpers_d1j::encode_base64(&raw_bytes);
                    let decoded_obj = get_prop(scope, global, "_OPS")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        .and_then(|ops| {
                            let bv = v8_str(scope, &b64);
                            let ctv = v8_str(scope, &meta_ct);
                            let pev = v8_str(scope, "");
                            call_method(
                                scope,
                                ops,
                                "op_decode_iframe_doc",
                                &[bv.into(), ctv.into(), pev.into()],
                            )
                        })
                        .and_then(|v| v.to_string(scope))
                        .and_then(|s| {
                            v8::tc_scope!(let tc, scope);
                            v8::json::parse(tc, s)
                        })
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
                    if let Some(dobj) = decoded_obj {
                        let txt = get_prop(scope, dobj, "text")
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        let cs = get_prop(scope, dobj, "charset")
                            .filter(|v| v.is_string() && v.boolean_value(scope))
                            .map(|v| v.to_rust_string_lossy(scope))
                            .unwrap_or_else(|| "UTF-8".to_string());
                        let pl =
                            get_prop(scope, dobj, "plain").is_some_and(|v| v.boolean_value(scope));
                        let body_html = if pl {
                            wrap_text_plain_as_html(&txt)
                        } else {
                            txt
                        };
                        (body_html, Some(cs))
                    } else {
                        (String::from_utf8_lossy(&raw_bytes).into_owned(), None)
                    }
                } else {
                    (String::from_utf8_lossy(&raw_bytes).into_owned(), None)
                };
                v8::tc_scope!(let tc, scope);
                build_iframe_doc_win(tc, global, el, &html, trimmed_url, false);
                if let Some(cs) = doc_charset {
                    if let Some(idoc) = get_prop(tc, el, "_iframeDoc")
                        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                    {
                        let csv = v8_str(tc, &cs);
                        super::iframe_doc_d1n::def_own_val(
                            tc,
                            global,
                            idoc,
                            "characterSet",
                            csv.into(),
                        );
                        super::iframe_doc_d1n::def_own_val(
                            tc,
                            global,
                            idoc,
                            "inputEncoding",
                            csv.into(),
                        );
                        super::iframe_doc_d1n::def_own_val(tc, global, idoc, "charset", csv.into());
                    }
                }
                let seq_v = v8::Number::new(tc, seq);
                let _ = call_global(tc, global, "_runSrcdocScripts", &[el.into(), seq_v.into()]);
                if let Some(ex) = tc.exception() {
                    tc.reset();
                    let _ = call_global(tc, global, "__diting_reportUncaughtError", &[ex]);
                }
            }
            Err(_) => {
                finish_empty_iframe_load(scope, global, el, trimmed_url);
            }
        }
        return;
    }
    if is_get
        && trimmed_url
            .as_bytes()
            .get(..5)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"blob:"))
    {
        let (caller_origin, caller_part) = super::worker_d1m::context_partition_key(scope, global);
        let base_no_frag = trimmed_url.split_once('#').map_or(trimmed_url, |(b, _)| b);
        let snap_html: Option<String> = if let Some(entry) =
            crate::worker_bridge::blob_registry_get_for_context(
                scope,
                trimmed_url,
                &caller_origin,
                &caller_part,
            ) {
            let ct_lc = entry.mime.to_ascii_lowercase();
            let raw = String::from_utf8_lossy(&entry.bytes).into_owned();
            let html = if is_plain_text_ct(&ct_lc) {
                wrap_text_plain_as_html(&raw)
            } else {
                raw
            };
            let bu = v8_str(scope, base_no_frag);
            let bh = v8_str(scope, &html);
            def_own_hidden(scope, el, "_blobIframeSnapUrl", bu.into());
            def_own_hidden(scope, el, "_blobIframeSnapHtml", bh.into());
            Some(html)
        } else if force {
            let cached_u = get_prop(scope, el, "_blobIframeSnapUrl")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope));
            if cached_u.as_deref() == Some(base_no_frag) {
                get_prop(scope, el, "_blobIframeSnapHtml")
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
            } else {
                None
            }
        } else {
            None
        };
        let pack = v8::Array::new(scope, 4);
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
        if let Some(cb) = v8::Function::builder(
            |sc: &mut v8::PinScope<'_, '_>,
             args: FunctionCallbackArguments<'_>,
             _rv: ReturnValue<'_>| {
                let global = sc.get_current_context().global(sc);
                let inflight = get_prop(sc, global, "__diting_inflightIframes")
                    .and_then(|v| v.number_value(sc))
                    .filter(|n| n.is_finite() && *n > 0.0)
                    .unwrap_or(0.0);
                set_num(
                    sc,
                    global,
                    "__diting_inflightIframes",
                    (inflight - 1.0).max(0.0),
                );
                let Ok(arr) = Local::<v8::Array>::try_from(args.data()) else {
                    return;
                };
                let Some(el) = arr
                    .get_index(sc, 0)
                    .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                else {
                    return;
                };
                let seq = arr
                    .get_index(sc, 1)
                    .and_then(|v| v.number_value(sc))
                    .unwrap_or(-1.0);
                let cur_seq = get_prop(sc, el, "_iframeLoadSeq")
                    .and_then(|v| v.number_value(sc))
                    .unwrap_or(-2.0);
                if cur_seq != seq {
                    return;
                }
                let fin_url = arr
                    .get_index(sc, 2)
                    .map(|v| v.to_rust_string_lossy(sc))
                    .unwrap_or_default();
                let html_v = arr.get_index(sc, 3);
                if let Some(hv) = html_v.filter(|v| v.is_string()) {
                    let html = hv.to_rust_string_lossy(sc);
                    build_iframe_doc_win(sc, global, el, &html, &fin_url, false);
                    let pwin =
                        get_prop(sc, el, "_parentWin").unwrap_or_else(|| v8::undefined(sc).into());
                    let _ = call_global(sc, global, "_registerIframe", &[el.into(), pwin]);
                    let seq_v = v8::Number::new(sc, seq);
                    let _ =
                        call_global(sc, global, "_runSrcdocScripts", &[el.into(), seq_v.into()]);
                } else {
                    finish_empty_iframe_load(sc, global, el, &fin_url);
                }
            },
        )
        .data(pack.into())
        .build(scope)
        {
            if let Some(st) = get_prop(scope, global, "setTimeout")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
            {
                let cnt = get_prop(scope, global, "__diting_inflightIframes")
                    .and_then(|v| v.number_value(scope))
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .unwrap_or(0.0);
                set_num(scope, global, "__diting_inflightIframes", cnt + 1.0);
                let z = v8::Integer::new(scope, 0);
                let _ = st.call(scope, global.into(), &[cb.into(), z.into()]);
            }
        }
        return;
    }

    let page_origin = page_origin_str(scope, global);

    let ctx = v8::Array::new(scope, 8);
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
    if let Some(p1) = p0.then(scope, f_start) {
        if p1.then2(scope, f_ok, f_err).is_some() {
            let cnt = get_prop(scope, global, "__diting_inflightIframes")
                .and_then(|v| v.number_value(scope))
                .filter(|n| n.is_finite() && *n >= 0.0)
                .unwrap_or(0.0);
            set_num(scope, global, "__diting_inflightIframes", cnt + 1.0);
        }
    }
}

pub(super) unsafe extern "C" fn cb_iframe_fetch_start(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(full_url) = ctx.get_index(scope, 2) else {
        return;
    };
    let Some(page_origin) = ctx.get_index(scope, 3) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let t0 = get_prop(scope, global, "performance")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|p| call_method(scope, p, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    ctx.set_index(scope, 7, v8::Number::new(scope, t0).into());
    let Some(ops) =
        get_prop(scope, global, "_OPS").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let method_v = ctx
        .get_index(scope, 4)
        .unwrap_or_else(|| v8_str(scope, "GET").into());
    let hdr_s = ctx
        .get_index(scope, 5)
        .unwrap_or_else(|| v8_str(scope, "{}").into());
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
            hdr_s,
            body_v,
            page_origin,
            mode_s.into(),
            cred_s.into(),
            ref_s.into(),
        ],
    ) {
        rv.set(p);
    }
}

pub(super) unsafe extern "C" fn cb_iframe_fetch_ok(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let inflight = get_prop(scope, global, "__diting_inflightIframes")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.0);
    set_num(
        scope,
        global,
        "__diting_inflightIframes",
        (inflight - 1.0).max(0.0),
    );
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(el) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let seq = ctx
        .get_index(scope, 1)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    let cur_seq = get_prop(scope, el, "_iframeLoadSeq")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-2.0);
    if cur_seq != seq {
        return;
    }
    let full_url = ctx
        .get_index(scope, 2)
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let t0 = ctx
        .get_index(scope, 7)
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite())
        .unwrap_or(0.0);
    let initiator = get_prop(scope, el, "tagName")
        .and_then(|v| v.to_string(scope))
        .map(|s| {
            if s.to_rust_string_lossy(scope).eq_ignore_ascii_case("frame") {
                "frame"
            } else {
                "iframe"
            }
        })
        .unwrap_or("iframe");

    let parsed = args
        .get(0)
        .to_string(scope)
        .and_then(|s| {
            v8::tc_scope!(let tc, scope);
            v8::json::parse(tc, s)
        })
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());

    // Record Resource Timing for the iframe/frame fetch BEFORE firing load.
    if !full_url.is_empty() && !full_url.starts_with("about:") {
        let opts = v8::Object::new(scope);
        let page_orig = ctx
            .get_index(scope, 3)
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let is_cross = {
            v8::tc_scope!(let tc, scope);
            get_prop(tc, global, "URL")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|uc| {
                    let uv = v8_str(tc, &full_url);
                    uc.new_instance(tc, &[uv.into()])
                })
                .and_then(|uo| get_prop(tc, uo, "origin"))
                .map(|v| v.to_rust_string_lossy(tc))
                .is_some_and(|o| !o.is_empty() && o != page_orig)
        };
        if is_cross {
            let tv = v8::Boolean::new(scope, true);
            set_prop(scope, opts, "isOpaqueNoCors", tv.into());
        }
        let t0v = v8::Number::new(scope, t0);
        let uv = v8_str(scope, &full_url);
        let iv = v8_str(scope, initiator);
        let pv: Local<v8::Value> = parsed
            .map(|p| p.into())
            .unwrap_or_else(|| v8::null(scope).into());
        v8::tc_scope!(let tc, scope);
        let _ = call_global(
            tc,
            global,
            "__recordFetchTiming",
            &[t0v.into(), uv.into(), iv.into(), pv, opts.into()],
        );
    }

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
        .unwrap_or(full_url);

    if (200..=399).contains(&status) {
        let mut ct = String::new();
        let mut csp_hdr = String::new();
        let mut xfo_hdr = String::new();
        if let Some(hdrs) = parsed
            .and_then(|p| get_prop(scope, p, "headers"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            if let Some(names) = hdrs.get_own_property_names(scope, Default::default()) {
                for i in 0..names.length() {
                    if let Some(k) = names.get_index(scope, i) {
                        let ks = k
                            .to_string(scope)
                            .map(|s| s.to_rust_string_lossy(scope))
                            .unwrap_or_default();
                        if ks.eq_ignore_ascii_case("content-type") {
                            ct = hdrs
                                .get(scope, k)
                                .and_then(|v| v.to_string(scope))
                                .map(|s| s.to_rust_string_lossy(scope).to_ascii_lowercase())
                                .unwrap_or_default();
                        } else if ks.eq_ignore_ascii_case("content-security-policy") {
                            csp_hdr = hdrs
                                .get(scope, k)
                                .and_then(|v| v.to_string(scope))
                                .map(|s| s.to_rust_string_lossy(scope))
                                .unwrap_or_default();
                        } else if ks.eq_ignore_ascii_case("x-frame-options") {
                            xfo_hdr = hdrs
                                .get(scope, k)
                                .and_then(|v| v.to_string(scope))
                                .map(|s| s.to_rust_string_lossy(scope))
                                .unwrap_or_default();
                        }
                    }
                }
            }
        }
        if !csp_hdr.is_empty() || !xfo_hdr.is_empty() {
            let anc_json = iframe_ancestor_origins_json(scope, global, el);
            let allowed = get_prop(scope, global, "_OPS")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .and_then(|ops| {
                    let c_v = v8_str(scope, &csp_hdr);
                    let x_v = v8_str(scope, &xfo_hdr);
                    let u_v = v8_str(scope, &fin_url);
                    let a_v = v8_str(scope, &anc_json);
                    call_method(
                        scope,
                        ops,
                        "op_csp_allows_framing",
                        &[c_v.into(), x_v.into(), u_v.into(), a_v.into()],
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
                return;
            }
        }
        if ct.contains("pdf") || ct.contains("wordprocessingml") || ct == "application/octet-stream"
        {
            finish_empty_iframe_load(scope, global, el, &fin_url);
            return;
        }
        let parent_enc = get_prop(scope, el, "_parentWin")
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
            .and_then(|pw| get_prop(scope, pw, "document"))
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
            let decoded_obj = get_prop(scope, global, "_OPS")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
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
                .and_then(|v| v.to_string(scope))
                .and_then(|s| {
                    v8::tc_scope!(let tc, scope);
                    v8::json::parse(tc, s)
                })
                .and_then(|v| Local::<v8::Object>::try_from(v).ok());
            if let Some(dobj) = decoded_obj {
                let txt = get_prop(scope, dobj, "text")
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let cs = get_prop(scope, dobj, "charset")
                    .filter(|v| v.is_string() && v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_else(|| "UTF-8".to_string());
                let pl = get_prop(scope, dobj, "plain").is_some_and(|v| v.boolean_value(scope));
                (txt, cs, pl)
            } else {
                let bytes = super::fetch_helpers_d1j::decode_base64_clean(&b64);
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
        let html = if wrap_plain {
            wrap_text_plain_as_html(&decoded_body)
        } else {
            decoded_body
        };
        let ct_essence = ct.split(';').next().unwrap_or("").trim();
        build_iframe_doc_win_ct(scope, global, el, &html, &fin_url, false, ct_essence);
        if let Some(idoc) =
            get_prop(scope, el, "_iframeDoc").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let csv = v8_str(scope, &doc_charset);
            super::iframe_doc_d1n::def_own_val(scope, global, idoc, "characterSet", csv.into());
            super::iframe_doc_d1n::def_own_val(scope, global, idoc, "inputEncoding", csv.into());
            super::iframe_doc_d1n::def_own_val(scope, global, idoc, "charset", csv.into());
            if !ct_essence.is_empty() {
                let ctv = v8_str(scope, ct_essence);
                super::iframe_doc_d1n::def_own_val(scope, global, idoc, "contentType", ctv.into());
                set_prop(scope, idoc, "_contentType", ctv.into());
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
        return;
    }
    finish_empty_iframe_load(scope, global, el, &fin_url);
}

pub(super) unsafe extern "C" fn cb_iframe_fetch_err(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let inflight = get_prop(scope, global, "__diting_inflightIframes")
        .and_then(|v| v.number_value(scope))
        .filter(|n| n.is_finite() && *n > 0.0)
        .unwrap_or(0.0);
    set_num(
        scope,
        global,
        "__diting_inflightIframes",
        (inflight - 1.0).max(0.0),
    );
    let Ok(ctx) = Local::<v8::Array>::try_from(args.data()) else {
        return;
    };
    let Some(el) = ctx
        .get_index(scope, 0)
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return;
    };
    let seq = ctx
        .get_index(scope, 1)
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-1.0);
    let cur_seq = get_prop(scope, el, "_iframeLoadSeq")
        .and_then(|v| v.number_value(scope))
        .unwrap_or(-2.0);
    if cur_seq != seq {
        return;
    }
    let full_url = ctx
        .get_index(scope, 2)
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if !full_url.is_empty() && !full_url.starts_with("about:") {
        let t0 = ctx
            .get_index(scope, 7)
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite())
            .unwrap_or(0.0);
        let initiator = get_prop(scope, el, "tagName")
            .and_then(|v| v.to_string(scope))
            .map(|s| {
                if s.to_rust_string_lossy(scope).eq_ignore_ascii_case("frame") {
                    "frame"
                } else {
                    "iframe"
                }
            })
            .unwrap_or("iframe");
        let t0v = v8::Number::new(scope, t0);
        let uv = v8_str(scope, &full_url);
        let iv = v8_str(scope, initiator);
        let nv = v8::null(scope);
        v8::tc_scope!(let tc, scope);
        let _ = call_global(
            tc,
            global,
            "__recordFetchTiming",
            &[t0v.into(), uv.into(), iv.into(), nv.into()],
        );
    }
    finish_empty_iframe_load(scope, global, el, &full_url);
}

pub(super) unsafe extern "C" fn cb_load_iframe_src_fn(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let Ok(el) = Local::<v8::Object>::try_from(args.get(0)) else {
        return;
    };
    let url = args
        .get(1)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let force = args.get(2).boolean_value(scope);
    let global = scope.get_current_context().global(scope);
    load_iframe_src_impl(scope, global, el, &url, force);
}

pub(super) unsafe extern "C" fn cb_iframe_src_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let v = args.get(0);
    let sk = v8_str(scope, "src");
    let global = scope.get_current_context().global(scope);
    super::domcore_elem_d2::set_element_attr_native(scope, global, this, sk.into(), v);
    if v.boolean_value(scope) {
        let Some(vs_js) = v.to_string(scope) else {
            return;
        };
        let vs = vs_js.to_rust_string_lossy(scope);
        if get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope))
            || in_iframe_doc(scope, this)
        {
            load_iframe_src_impl(scope, global, this, &vs, true);
        }
    }
}

pub(super) unsafe extern "C" fn cb_iframe_srcdoc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let s = el_get_attr(scope, args.this(), "srcdoc").unwrap_or_default();
    rv.set(v8_str(scope, &s).into());
}

pub(super) unsafe extern "C" fn cb_iframe_srcdoc_set(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    v8::callback_scope!(unsafe scope, info);
    let this = args.this();
    let v = args.get(0);
    if v.is_null_or_undefined() {
        el_rm_attr(scope, this, "srcdoc");
        return;
    }
    let sk = v8_str(scope, "srcdoc");
    let global = scope.get_current_context().global(scope);
    super::domcore_elem_d2::set_element_attr_native(scope, global, this, sk.into(), v);
    let is_conn = get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope));
    if !is_conn && in_iframe_doc(scope, this) {
        let nl = v8::null(scope);
        def_own_hidden(scope, this, "_iframeLoadUrl", nl.into());
        load_iframe_src_impl(scope, global, this, "about:srcdoc", false);
    }
}

fn ensure_lazy_iframe_pair(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    this: Local<'_, v8::Object>,
) {
    // While an async navigation is in flight (`_iframeLoadSeq > 0`), the
    // iframe still hosts its initial `about:blank` document until commit.
    // When no load was initiated (e.g., offline DOM fixtures), fall back to
    // the `src` attribute URL so origin checks see the declared frame origin.
    let load_in_flight = get_prop(scope, this, "_iframeLoadSeq")
        .and_then(|v| v.number_value(scope))
        .is_some_and(|n| n > 0.0);
    let lazy_url = if el_has_attr(scope, this, "srcdoc") {
        "about:srcdoc".to_string()
    } else if load_in_flight {
        "about:blank".to_string()
    } else {
        get_prop(scope, this, "src")
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .filter(|s| s.contains("://"))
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
}

pub(super) unsafe extern "C" fn cb_iframe_content_doc_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let iface_name = if args.data().is_string() {
        args.data().to_rust_string_lossy(scope)
    } else {
        "HTMLIFrameElement".to_string()
    };
    let Some(this) = check_svg_iface(scope, global, args.this().into(), &iface_name) else {
        return;
    };
    if (!get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope))
        && !in_iframe_doc(scope, this))
        || !iframe_owner_doc_has_browsing_context(scope, this)
        || get_prop(scope, this, "_ditingIframePending").is_some_and(|v| v.boolean_value(scope))
    {
        rv.set_null();
        return;
    }
    if get_prop(scope, this, "_iframeBlocked").is_some_and(|v| v.boolean_value(scope))
        || super::iframe_nav_d1n::is_sandboxed_opaque(scope, this)
    {
        rv.set_null();
        return;
    }
    if let Some(idoc) = get_prop(scope, this, "_iframeDoc")
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let page_origin = page_origin_str(scope, global);
        let doc_url = get_prop(scope, idoc, "_url")
            .filter(|v| v.boolean_value(scope))
            .or_else(|| get_prop(scope, this, "src").filter(|v| v.boolean_value(scope)))
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let iframe_origin = {
            v8::tc_scope!(let tc, scope);
            get_prop(tc, global, "URL")
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
                .and_then(|uc| {
                    let uv = v8_str(tc, &doc_url);
                    uc.new_instance(tc, &[uv.into()])
                })
                .and_then(|uo| get_prop(tc, uo, "origin"))
                .and_then(|v| v.to_string(tc))
                .map(|s| s.to_rust_string_lossy(tc))
                .unwrap_or_default()
        };
        if el_has_attr(scope, this, "srcdoc")
            || page_origin == iframe_origin
            || doc_url.is_empty()
            || doc_url == "about:blank"
            || doc_url == "about:srcdoc"
            || !doc_url.contains("://")
        {
            rv.set(idoc.into());
        } else {
            rv.set_null();
        }
        return;
    }
    ensure_lazy_iframe_pair(scope, global, this);
    if let Some(idoc) = get_prop(scope, this, "_iframeDoc") {
        rv.set(idoc);
    } else {
        rv.set_null();
    }
}

pub(super) unsafe extern "C" fn cb_iframe_content_win_get(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let iface_name = if args.data().is_string() {
        args.data().to_rust_string_lossy(scope)
    } else {
        "HTMLIFrameElement".to_string()
    };
    let Some(this) = check_svg_iface(scope, global, args.this().into(), &iface_name) else {
        return;
    };
    if (!get_prop(scope, this, "isConnected").is_some_and(|c| c.boolean_value(scope))
        && !in_iframe_doc(scope, this))
        || !iframe_owner_doc_has_browsing_context(scope, this)
        || get_prop(scope, this, "_ditingIframePending").is_some_and(|v| v.boolean_value(scope))
    {
        rv.set_null();
        return;
    }
    if get_prop(scope, this, "_iframeBlocked").is_some_and(|v| v.boolean_value(scope)) {
        rv.set_null();
        return;
    }
    if get_prop(scope, this, "_iframeWin")
        .filter(|v| !v.is_null_or_undefined() && v.boolean_value(scope))
        .is_none()
    {
        ensure_lazy_iframe_pair(scope, global, this);
    }
    if get_prop(scope, global, "__diting_frameWindowFace").is_some_and(|v| v.is_function()) {
        if let Some(face) = call_global(scope, global, "__diting_frameWindowFace", &[this.into()]) {
            rv.set(face);
            return;
        }
    }
    if let Some(w) = get_prop(scope, this, "_iframeWin") {
        rv.set(w);
    } else {
        rv.set_null();
    }
}

pub(super) fn install_iframe(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    install_hidden_val(
        scope,
        global,
        "__diting_inflightIframes",
        v8::Integer::new(scope, 0).into(),
    );
    push_hide_list(scope, global, "__diting_inflightIframes");
    if let Some(lf) = make_native_fn(scope, cb_load_iframe_src_fn, "_loadIframeSrc", 3, None) {
        install_hidden_val(scope, global, "__diting_loadIframeSrc", lf.into());
        push_hide_list(scope, global, "__diting_loadIframeSrc");
    }

    if let Some((ic, ip)) =
        html_interface_impl(scope, global, "HTMLIFrameElement", &["iframe"], None, None)
    {
        set_prop(scope, global, "HTMLIFrameElement", ic.into());
        svg_dacc(
            scope,
            ip,
            "src",
            cb_resolved_src_get,
            Some(cb_iframe_src_set),
            None,
        );
        svg_dacc(
            scope,
            ip,
            "srcdoc",
            cb_iframe_srcdoc_get,
            Some(cb_iframe_srcdoc_set),
            None,
        );
        svg_dacc(
            scope,
            ip,
            "contentDocument",
            cb_iframe_content_doc_get,
            None,
            None,
        );
        svg_dacc(
            scope,
            ip,
            "contentWindow",
            cb_iframe_content_win_get,
            None,
            None,
        );
    }

    if let Some((fc, fp)) =
        html_interface_impl(scope, global, "HTMLFrameElement", &["frame"], None, None)
    {
        set_prop(scope, global, "HTMLFrameElement", fc.into());
        let frame_tag: Local<v8::Value> = v8_str(scope, "HTMLFrameElement").into();
        svg_dacc(
            scope,
            fp,
            "src",
            cb_resolved_src_get,
            Some(cb_iframe_src_set),
            None,
        );
        svg_dacc(
            scope,
            fp,
            "contentDocument",
            cb_iframe_content_doc_get,
            None,
            Some(frame_tag),
        );
        svg_dacc(
            scope,
            fp,
            "contentWindow",
            cb_iframe_content_win_get,
            None,
            Some(frame_tag),
        );
    }
}
