//! CSS `url(...)`, `<object>`/`<embed>` subresource Resource Timing, and
//! HTML §2.6.9 insertion-time cryptographic nonce hiding helpers for `domhit_prep.rs`.

use v8::{self, Local};

use super::dom_wrap_sel::mk_fn;
use super::domhit_prep::fire_link_event;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, idx_str_lossy, prop_f64, prop_fn, prop_obj, prop_str, set_prop_str,
    webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};

fn extract_css_urls(css: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes = css.as_bytes();
    let mut i = 0;
    while i + 4 < bytes.len() && out.len() < 16 {
        if bytes[i..i + 4].eq_ignore_ascii_case(b"url(")
            && (i == 0 || !bytes[i - 1].is_ascii_alphanumeric())
        {
            i += 4;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            let quote = if matches!(bytes[i], b'"' | b'\'') {
                let q = bytes[i];
                i += 1;
                Some(q)
            } else {
                None
            };
            let start = i;
            while i < bytes.len() {
                if let Some(q) = quote {
                    if bytes[i] == q {
                        break;
                    }
                } else if bytes[i] == b')' || bytes[i].is_ascii_whitespace() {
                    break;
                }
                i += 1;
            }
            let raw = css[start..i].trim();
            if !raw.is_empty()
                && !raw.starts_with('#')
                && !raw
                    .get(..5)
                    .is_some_and(|p| p.eq_ignore_ascii_case("data:"))
                && !raw
                    .get(..5)
                    .is_some_and(|p| p.eq_ignore_ascii_case("blob:"))
            {
                out.push(raw.to_string());
            }
        }
        i += 1;
    }
    out
}

webidl_cb!(pub(super) fn cb_subres_rt_settled(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let abs = idx_str_lossy(scope, ctx, 0).unwrap_or_default();
    let t0 = ctx
        .get_index(scope, 1)
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let init_s = idx_str_lossy(scope, ctx, 2).unwrap_or_else(|| "other".to_string());
    let el_opt = idx_obj(scope, ctx, 3);
    let parsed_opt = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0));
    if let Some(parsed) = parsed_opt {
        let abs_v = v8_str(scope, &abs);
        let init_v = v8_str(scope, &init_s);
        {
            v8::tc_scope!(let tc, scope);
            let _ = call_global(
                tc,
                global,
                "__recordFetchTiming",
                &[t0, abs_v.into(), init_v.into(), parsed.into()],
            );
        }
        if let Some(el) = el_opt {
            let status = prop_f64(scope, parsed, "status").unwrap_or(0.0);
            let ok = (200.0..=299.0).contains(&status);
            fire_link_event(scope, global, el, if ok { "load" } else { "error" });
        }
    } else if let Some(el) = el_opt {
        fire_link_event(scope, global, el, "error");
    }
});

pub(super) fn fetch_subres_for_rt(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el_opt: Option<Local<'_, v8::Object>>,
    raw_url: &str,
    initiator: &str,
    mode_str: &str,
) {
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return;
    };
    let Some(url_ctor) = prop_fn(scope, global, "URL") else {
        return;
    };
    let base = prop_obj(scope, global, "document")
        .and_then(|d| get_prop(scope, d, "baseURI"))
        .filter(|v| v.boolean_value(scope))
        .or_else(|| {
            prop_obj(scope, global, "location")
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.boolean_value(scope))
        })
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "about:blank".to_string());
    let abs_url = {
        v8::tc_scope!(let tc, scope);
        let rv = v8_str(tc, raw_url);
        let bv = v8_str(tc, &base);
        url_ctor
            .new_instance(tc, &[rv.into(), bv.into()])
            .and_then(|u| get_prop(tc, u, "href"))
            .map(|v| v.to_rust_string_lossy(tc))
    };
    let Some(abs) = abs_url.filter(|u| u.starts_with("http://") || u.starts_with("https://"))
    else {
        return;
    };
    let page_origin = {
        v8::tc_scope!(let tc, scope);
        let bv = v8_str(tc, &base);
        url_ctor
            .new_instance(tc, &[bv.into()])
            .and_then(|u| get_prop(tc, u, "origin"))
            .map(|v| v.to_rust_string_lossy(tc))
            .unwrap_or_default()
    };
    let t0 = prop_obj(scope, global, "performance")
        .and_then(|p| call_method(scope, p, "now", &[]))
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let abs_v = v8_str(scope, &abs);
    let get_v = v8_str(scope, "GET");
    let hdr_v = v8_str(scope, "{}");
    let emp_v = v8_str(scope, "");
    let po_v = v8_str(scope, &page_origin);
    let m_v = v8_str(scope, mode_str);
    let c_v = v8_str(scope, "same-origin");
    let rf_v = v8_str(scope, "\u{0000}about:client");
    v8::tc_scope!(let tc, scope);
    let Some(po) = call_method(
        tc,
        ops,
        "op_fetch_url",
        &[
            abs_v.into(),
            get_v.into(),
            hdr_v.into(),
            emp_v.into(),
            po_v.into(),
            m_v.into(),
            c_v.into(),
            rf_v.into(),
        ],
    )
    .and_then(as_obj) else {
        return;
    };
    let ctx = v8::Array::new(tc, 4);
    ctx.set_index(tc, 0, abs_v.into());
    ctx.set_index(tc, 1, t0);
    let init_v = v8_str(tc, initiator);
    ctx.set_index(tc, 2, init_v.into());
    if let Some(el) = el_opt {
        ctx.set_index(tc, 3, el.into());
    }
    let cb = mk_fn(tc, cb_subres_rt_settled, "", 1, ctx.into());
    let _ = call_method(tc, po, "then", &[cb.into(), cb.into()]);
}

pub(super) fn fetch_style_css_urls(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    let css = get_prop(scope, el, "textContent")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if !css.contains("url(") && !css.contains("URL(") {
        return;
    }
    for raw in extract_css_urls(&css) {
        fetch_subres_for_rt(scope, global, None, &raw, "css", "no-cors");
    }
}

pub(crate) fn on_connected_fast_insert(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    is_elem: bool,
) {
    if !is_elem {
        return;
    }
    maybe_hide_inserted_nonce(scope, el);
    let is_obj_or_embed = crate::dom_wrapper::dom_node_nid(scope, el)
        .and_then(|nid| {
            crate::dom_direct::with_dom_tree_ref(scope, |d| {
                let tag = d.raw_tag_name(nid);
                tag.eq_ignore_ascii_case("object") || tag.eq_ignore_ascii_case("embed")
            })
        })
        .unwrap_or(false);
    if is_obj_or_embed {
        maybe_prepare_object_or_embed(scope, global, el.into());
    }
}

pub(super) fn maybe_prepare_object_or_embed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Value>,
) {
    let Some(el) = as_obj(root) else {
        return;
    };
    let ln = prop_str(scope, el, "localName").unwrap_or_default();
    let attr_name = if ln == "object" {
        "data"
    } else if ln == "embed" {
        "src"
    } else {
        return;
    };
    let ak = v8_str(scope, attr_name);
    let raw = call_method(scope, el, "getAttribute", &[ak.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if raw.trim().is_empty() {
        return;
    }
    if prop_str(scope, el, "_ditingObjFetched").as_deref() == Some(raw.as_str())
        || crate::webidl::core::v8_util::prop_bool(scope, el, "_ditingRtBooted")
    {
        return;
    }
    set_prop_str(scope, el, "_ditingObjFetched", &raw);
    crate::webidl::core::v8_util::set_prop_bool(scope, el, "_ditingRtBooted", true);
    fetch_subres_for_rt(scope, global, Some(el), &raw, &ln, "no-cors");
}

pub(crate) fn maybe_hide_inserted_nonce(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
) {
    let has_hdr_csp =
        crate::layout_host::with_layout_host(scope, |h| h.has_header_csp()).unwrap_or(false);
    if !has_hdr_csp {
        return;
    }
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) {
        crate::dom_direct::with_dom_tree_ref(scope, |d| {
            d.hide_nonce_if_present(nid);
            // Also hide nonces on element descendants when a subtree/fragment is inserted.
            d.hide_nonces_in_subtree(nid);
        });
    }
}
