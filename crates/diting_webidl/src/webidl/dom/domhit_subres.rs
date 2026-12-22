//! CSS `url(...)`, `<object>`/`<embed>` subresource Resource Timing, and
//! HTML §2.6.9 insertion-time cryptographic nonce hiding helpers for `domhit_prep.rs`.

use v8::{self, Local};

use super::dom_wrap_sel::mk_fn;
use super::domhit_prep::fire_link_event;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_i32, idx_obj, idx_str_lossy, prop_f64, prop_fn, prop_obj, prop_str,
    set_prop_str, webidl_cb,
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
    let base = el_opt
        .and_then(|el| get_prop(scope, el, "baseURI"))
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .or_else(|| {
            el_opt
                .and_then(|el| prop_obj(scope, el, "ownerDocument"))
                .and_then(|d| get_prop(scope, d, "baseURI"))
                .filter(|v| v.is_string() && v.boolean_value(scope))
        })
        .or_else(|| {
            prop_obj(scope, global, "document")
                .and_then(|d| get_prop(scope, d, "baseURI"))
                .filter(|v| v.boolean_value(scope))
        })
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
    let subres_dest = match initiator {
        "css" | "img" | "image" | "use" => "image",
        "font" => "font",
        "link" | "style" => "style",
        "script" => "script",
        _ => "",
    };
    let sw_po = crate::webidl::worker::service_worker_fetch::sw_entry_for_element_or_incumbent(
        scope, global, el_opt,
    )
    .and_then(|(sw_entry, cid)| {
        crate::webidl::worker::service_worker_fetch::try_dispatch_sw_for_op_fetch(
            scope,
            global,
            sw_entry,
            &abs,
            "GET",
            mode_str,
            subres_dest,
            false,
            false,
            &cid,
        )
    })
    .and_then(as_obj);
    v8::tc_scope!(let tc, scope);
    let Some(po) = sw_po.or_else(|| {
        call_method(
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
        .and_then(as_obj)
    }) else {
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

/// Extract `@import` target URLs from a CSS text block (simple leading `@import`
/// rules, supporting both `@import url("...")` and `@import "..."`).
fn extract_import_urls(css: &str) -> Vec<String> {
    let mut out = Vec::new();
    let lower = css.to_ascii_lowercase();
    let mut pos = 0usize;
    while let Some(rel) = lower[pos..].find("@import") {
        let idx = pos + rel + 7;
        let rest = css[idx..].trim_start();
        let target_rest = if let Some(u) = rest
            .strip_prefix("url(")
            .or_else(|| rest.strip_prefix("URL("))
        {
            u.trim_start()
        } else {
            rest
        };
        let bytes = target_rest.as_bytes();
        if let Some(&first) = bytes.first() {
            let url = if first == b'"' || first == b'\'' {
                let end = target_rest[1..].find(first as char).unwrap_or(0);
                &target_rest[1..1 + end]
            } else {
                let end = target_rest
                    .find(|c: char| c == ')' || c == ';' || c.is_ascii_whitespace())
                    .unwrap_or(target_rest.len());
                &target_rest[..end]
            };
            let trimmed = url.trim();
            if !trimmed.is_empty() && out.len() < 16 {
                out.push(trimmed.to_string());
            }
        }
        pos = idx;
    }
    out
}

fn resolve_css_url_abs(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    base_url: &str,
    raw_url: &str,
) -> Option<String> {
    let url_ctor = prop_fn(scope, global, "URL")?;
    v8::tc_scope!(let tc, scope);
    let rv = v8_str(tc, raw_url);
    let bv = v8_str(tc, base_url);
    url_ctor
        .new_instance(tc, &[rv.into(), bv.into()])
        .and_then(|u| get_prop(tc, u, "href"))
        .map(|v| v.to_rust_string_lossy(tc))
}

fn expand_cached_imports_for_style(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    css: &str,
    base_url: &str,
    depth: u8,
) -> String {
    if depth >= 4 || !css.to_ascii_lowercase().contains("@import") {
        return css.to_string();
    }
    let mut parts: Vec<String> = Vec::new();
    for raw in extract_import_urls(css) {
        if let Some(abs) = resolve_css_url_abs(scope, global, base_url, &raw) {
            if let Some(body) = crate::document::ext_sheets(scope)
                .and_then(|v| v.into_iter().find_map(|(k, b)| (k == abs).then_some(b)))
            {
                let sub = expand_cached_imports_for_style(scope, global, &body, &abs, depth + 1);
                if !sub.is_empty() {
                    parts.push(sub);
                }
            }
        }
    }
    parts.push(css.to_string());
    parts.join("\n")
}

fn finish_style_import_load(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    base_url: &str,
) {
    let raw_css = get_prop(scope, el, "textContent")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let expanded = expand_cached_imports_for_style(scope, global, &raw_css, base_url, 0);
    if let Some(nid) = crate::dom_wrapper::dom_node_nid(scope, el) {
        let key = format!("\u{0}style_imp:{nid}");
        crate::document::ext_sheet_put(scope, &key, &expanded);
    }
    fire_link_event(scope, global, el, "load");
}

webidl_cb!(pub(super) fn cb_style_import_settled(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let el = idx_obj(scope, ctx, 0)?;
    let abs = idx_str_lossy(scope, ctx, 1).unwrap_or_default();
    let style_base = idx_str_lossy(scope, ctx, 2).unwrap_or_default();
    let depth = idx_i32(scope, ctx, 3).unwrap_or(0);
    let state = idx_obj(scope, ctx, 4)?;
    let parsed_opt = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0));
    if let Some(parsed) = parsed_opt {
        let status = prop_f64(scope, parsed, "status").unwrap_or(0.0);
        if (200.0..=299.0).contains(&status) {
            if let Some(body_v) = get_prop(scope, parsed, "body").filter(|v| v.is_string()) {
                let body_s = body_v.to_rust_string_lossy(scope);
                crate::document::ext_sheet_put(scope, &abs, &body_s);
                if let Some(map) = prop_obj(scope, global, "_extSheetsMap") {
                    let av = v8_str(scope, &abs);
                    let _ = map.set(scope, av.into(), body_v);
                }
                if depth < 3 && body_s.to_ascii_lowercase().contains("@import") {
                    for nested_raw in extract_import_urls(&body_s) {
                        if let Some(nested_abs) =
                            resolve_css_url_abs(scope, global, &abs, &nested_raw)
                        {
                            queue_one_style_import(
                                scope,
                                global,
                                el,
                                &nested_abs,
                                &style_base,
                                depth + 1,
                                state,
                            );
                        }
                    }
                }
            }
        }
    }
    let rem = crate::webidl::core::v8_util::prop_i32(scope, state, "pending").unwrap_or(1) - 1;
    crate::webidl::core::v8_util::set_prop_i32(scope, state, "pending", rem);
    if rem <= 0 {
        finish_style_import_load(scope, global, el, &style_base);
    }
});

fn queue_one_style_import(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    abs: &str,
    style_base: &str,
    depth: i32,
    state: Local<'_, v8::Object>,
) {
    if !(abs.starts_with("http://") || abs.starts_with("https://")) {
        return;
    }
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return;
    };
    let page_origin = resolve_css_url_abs(scope, global, style_base, style_base)
        .and_then(|u| url::Url::parse(&u).ok())
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default();
    let abs_v = v8_str(scope, abs);
    let get_v = v8_str(scope, "GET");
    let hdr_v = v8_str(scope, "{}");
    let emp_v = v8_str(scope, "");
    let po_v = v8_str(scope, &page_origin);
    let m_v = v8_str(scope, "no-cors");
    let c_v = v8_str(scope, "same-origin");
    let rf_v = v8_str(scope, "\u{0000}about:client");
    let sw_po = crate::webidl::worker::service_worker_fetch::sw_entry_for_element_or_incumbent(
        scope,
        global,
        Some(el),
    )
    .and_then(|(sw_entry, cid)| {
        crate::webidl::worker::service_worker_fetch::try_dispatch_sw_for_op_fetch(
            scope, global, sw_entry, abs, "GET", "no-cors", "style", false, false, &cid,
        )
    })
    .and_then(as_obj);
    v8::tc_scope!(let tc, scope);
    let Some(po) = sw_po.or_else(|| {
        call_method(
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
        .and_then(as_obj)
    }) else {
        return;
    };
    let prev = crate::webidl::core::v8_util::prop_i32(tc, state, "pending").unwrap_or(0);
    crate::webidl::core::v8_util::set_prop_i32(tc, state, "pending", prev + 1);
    let ctx = v8::Array::new(tc, 5);
    ctx.set_index(tc, 0, el.into());
    ctx.set_index(tc, 1, abs_v.into());
    let sb_v = v8_str(tc, style_base);
    ctx.set_index(tc, 2, sb_v.into());
    let dv = v8::Integer::new(tc, depth);
    ctx.set_index(tc, 3, dv.into());
    ctx.set_index(tc, 4, state.into());
    let cb = mk_fn(tc, cb_style_import_settled, "", 1, ctx.into());
    let _ = call_method(tc, po, "then", &[cb.into(), cb.into()]);
}

/// If `el` (`<style>`) declares `@import` rules, asynchronously fetch imported
/// stylesheets (recursively), populate `ext_sheets` and `\0style_imp:{nid}`,
/// and fire `load` once settled. Returns `true` when async `@import` fetches
/// were kicked off (caller must NOT synchronously fire `load`).
pub(super) fn start_dynamic_style_imports(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> bool {
    let css = get_prop(scope, el, "textContent")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if !css.to_ascii_lowercase().contains("@import") {
        return false;
    }
    let imports = extract_import_urls(&css);
    if imports.is_empty() {
        return false;
    }
    let base = get_prop(scope, el, "baseURI")
        .filter(|v| v.is_string() && v.boolean_value(scope))
        .or_else(|| {
            prop_obj(scope, el, "ownerDocument")
                .and_then(|d| get_prop(scope, d, "baseURI"))
                .filter(|v| v.is_string() && v.boolean_value(scope))
        })
        .or_else(|| {
            prop_obj(scope, global, "document")
                .and_then(|d| get_prop(scope, d, "baseURI"))
                .filter(|v| v.boolean_value(scope))
        })
        .or_else(|| {
            prop_obj(scope, global, "location")
                .and_then(|l| get_prop(scope, l, "href"))
                .filter(|v| v.boolean_value(scope))
        })
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "about:blank".to_string());
    let state = v8::Object::new(scope);
    crate::webidl::core::v8_util::set_prop_i32(scope, state, "pending", 0);
    for raw in imports {
        if let Some(abs) = resolve_css_url_abs(scope, global, &base, &raw) {
            queue_one_style_import(scope, global, el, &abs, &base, 0, state);
        }
    }
    crate::webidl::core::v8_util::prop_i32(scope, state, "pending").unwrap_or(0) > 0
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
