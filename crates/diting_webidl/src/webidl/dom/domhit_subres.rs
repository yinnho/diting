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
        let opts = v8::Object::new(scope);
        if let Some(el) = el_opt {
            let (tp, po, ph) = crate::webidl::perf::perf_rt::owner_rt_context(scope, global, el);
            crate::webidl::perf::perf_rt::apply_owner_rt_opts(scope, opts, tp, &po, &ph);
        }
        {
            v8::tc_scope!(let tc, scope);
            let _ = call_global(
                tc,
                global,
                "__recordFetchTiming",
                &[t0, abs_v.into(), init_v.into(), parsed.into(), opts.into()],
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
    let subres_dest = match initiator {
        "css" | "img" | "image" | "use" => "image",
        "font" => "font",
        "link" | "style" => "style",
        "script" => "script",
        _ => "",
    };
    let hdr_v = v8_str(
        scope,
        match subres_dest {
            "image" => r#"{"__diting_resource_type":"Image"}"#,
            "font" => r#"{"__diting_resource_type":"Font"}"#,
            "style" => r#"{"__diting_resource_type":"Stylesheet"}"#,
            "script" => r#"{"__diting_resource_type":"Script"}"#,
            _ => "{}",
        },
    );
    let emp_v = v8_str(scope, "");
    let po_v = v8_str(scope, &page_origin);
    let m_v = v8_str(scope, mode_str);
    let c_v = v8_str(scope, "same-origin");
    let rf_v = v8_str(scope, "\u{0000}about:client");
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

fn strip_at_font_face_blocks(css: &str) -> String {
    let bytes = css.as_bytes();
    let mut out = String::with_capacity(css.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'@'
            && bytes
                .get(i..i + 10)
                .is_some_and(|w| w.eq_ignore_ascii_case(b"@font-face"))
        {
            let mut j = i + 10;
            while j < bytes.len() && bytes[j] != b'{' {
                j += 1;
            }
            if j < bytes.len() {
                let mut depth = 0usize;
                while j < bytes.len() {
                    if bytes[j] == b'{' {
                        depth += 1;
                    } else if bytes[j] == b'}' {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            j += 1;
                            break;
                        }
                    }
                    j += 1;
                }
            }
            i = j;
            continue;
        }
        let ch = css[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub(super) fn fetch_style_css_urls(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    if crate::realm_state::is_css_disabled(scope) {
        return;
    }
    let css = get_prop(scope, el, "textContent")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if !css.contains("url(") && !css.contains("URL(") {
        return;
    }
    // `@font-face` URLs are loaded in CORS mode exclusively via `FontFaceSet`
    // (CSS Fonts 4 §4.1); skip them here so they are never double-fetched no-cors.
    let non_font_css = strip_at_font_face_blocks(&css);
    for raw in extract_css_urls(&non_font_css) {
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
        if let Some(abs) = resolve_css_url_abs(scope, global, base_url, &raw)
            && let Some(body) = crate::document::ext_sheets(scope)
                .and_then(|v| v.into_iter().find_map(|(k, b)| (k == abs).then_some(b)))
        {
            let sub = expand_cached_imports_for_style(scope, global, &body, &abs, depth + 1);
            if !sub.is_empty() {
                parts.push(sub);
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
    let t0 = ctx
        .get_index(scope, 5)
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let is_rb = crate::webidl::core::v8_util::idx_bool(scope, ctx, 6);
    let parent_origin_clean = ctx
        .get_index(scope, 7)
        .is_none_or(|v| v.is_undefined() || v.boolean_value(scope));
    if let Some(parsed) = parsed_opt {
        let (tp, po, ph) = crate::webidl::perf::perf_rt::owner_rt_context(scope, global, el);
        if parent_origin_clean {
            let abs_v = v8_str(scope, &abs);
            let init_v = v8_str(scope, "css");
            let opts = v8::Object::new(scope);
            crate::webidl::core::v8_util::set_prop_bool(scope, opts, "renderBlocking", is_rb);
            crate::webidl::perf::perf_rt::apply_owner_rt_opts(scope, opts, tp, &po, &ph);
            {
                v8::tc_scope!(let tc, scope);
                let _ = crate::webidl::fetch::blob_form::call_global(
                    tc,
                    global,
                    "__recordFetchTiming",
                    &[t0, abs_v.into(), init_v.into(), parsed.into(), opts.into()],
                );
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
        }
        let status = prop_f64(scope, parsed, "status").unwrap_or(0.0);
        if (200.0..=299.0).contains(&status) {
            let final_u = prop_str(scope, parsed, "final_url").unwrap_or_else(|| abs.clone());
            let same_origin_child = !crate::webidl::core::v8_util::prop_bool(scope, parsed, "corsTainted")
                && url::Url::parse(&abs)
                    .ok()
                    .is_some_and(|u| u.origin().ascii_serialization() == po)
                && url::Url::parse(&final_u)
                    .ok()
                    .is_some_and(|u| u.origin().ascii_serialization() == po);
            let child_origin_clean = parent_origin_clean && same_origin_child;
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
                                child_origin_clean,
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
        if crate::webidl::core::v8_util::prop_bool(scope, state, "isLink") {
            if !boot_doc_css_resources_for_link(scope, global, el) {
                crate::webidl::core::v8_util::set_prop_bool(scope, el, "_ditingLinkPending", false);
                fire_link_event(scope, global, el, "load");
            }
        } else {
            finish_style_import_load(scope, global, el, &style_base);
        }
    }
});

#[allow(clippy::too_many_arguments)] // Dynamic @import fetch queueing carries scope, global, owner, URL, and CSP flags
fn queue_one_style_import(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    abs: &str,
    style_base: &str,
    depth: i32,
    state: Local<'_, v8::Object>,
    parent_origin_clean: bool,
) {
    if !(abs.starts_with("http://") || abs.starts_with("https://")) {
        return;
    }
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return;
    };
    let (owner_perf, owner_origin, _) =
        crate::webidl::perf::perf_rt::owner_rt_context(scope, global, el);
    let page_origin = if !owner_origin.is_empty() {
        owner_origin
    } else {
        resolve_css_url_abs(scope, global, style_base, style_base)
            .and_then(|u| url::Url::parse(&u).ok())
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_default()
    };
    let abs_v = v8_str(scope, abs);
    let owner_doc_imp = crate::webidl::core::v8_util::owner_doc_get(scope, el.into())
        .and_then(as_obj)
        .or_else(|| prop_obj(scope, el, "ownerDocument"));
    let imp_allowed = if let Some(od) =
        owner_doc_imp.filter(|d| prop_obj(scope, *d, "_iframeEl").is_some())
    {
        crate::webidl::security::csp_report::check_iframe_subresource_csp(
            scope, global, od, None, "style", abs,
        )
    } else {
        let kv = v8_str(scope, "style");
        let ev = v8_str(scope, "");
        let ok = call_method(
            scope,
            ops,
            "op_csp_allows_url",
            &[kv.into(), abs_v.into(), ev.into()],
        )
        .is_none_or(|v| v.boolean_value(scope));
        crate::webidl::security::csp_report::flush_csp_violations_with_target(scope, global, None);
        ok
    };
    if !imp_allowed {
        return;
    }
    let get_v = v8_str(scope, "GET");
    let hdr_v = v8_str(scope, r#"{"__diting_resource_type":"Stylesheet"}"#);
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
    let t0 = owner_perf
        .or_else(|| prop_obj(tc, global, "performance"))
        .and_then(|p| call_method(tc, p, "now", &[]))
        .unwrap_or_else(|| v8::Number::new(tc, 0.0).into());
    let is_rb = if crate::webidl::core::v8_util::prop_bool(tc, state, "isLink") {
        crate::webidl::core::v8_util::prop_bool(tc, state, "isRb")
    } else {
        crate::webidl::perf::perf_api::elem_is_blocking_render(tc, el)
    };
    let ctx = v8::Array::new(tc, 8);
    ctx.set_index(tc, 0, el.into());
    ctx.set_index(tc, 1, abs_v.into());
    let sb_v = v8_str(tc, style_base);
    ctx.set_index(tc, 2, sb_v.into());
    let dv = v8::Integer::new(tc, depth);
    ctx.set_index(tc, 3, dv.into());
    ctx.set_index(tc, 4, state.into());
    ctx.set_index(tc, 5, t0);
    let rbv = v8::Boolean::new(tc, is_rb);
    ctx.set_index(tc, 6, rbv.into());
    let ocv = v8::Boolean::new(tc, parent_origin_clean);
    ctx.set_index(tc, 7, ocv.into());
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
    if crate::realm_state::is_css_disabled(scope) {
        return false;
    }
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
    let sheets_map = prop_obj(scope, global, "_extSheetsMap");
    let mut any_cached = false;
    for raw in imports {
        if let Some(abs) = resolve_css_url_abs(scope, global, &base, &raw) {
            let already_loaded = sheets_map.is_some_and(|m| {
                let ak = v8_str(scope, &abs);
                m.get(scope, ak.into()).is_some_and(|v| v.is_string())
            });
            if already_loaded {
                any_cached = true;
                continue;
            }
            queue_one_style_import(scope, global, el, &abs, &base, 0, state, true);
        }
    }
    if crate::webidl::core::v8_util::prop_i32(scope, state, "pending").unwrap_or(0) > 0 {
        return true;
    }
    if any_cached {
        finish_style_import_load(scope, global, el, &base);
        return true;
    }
    false
}

/// Expand `@import` rules inside a dynamically fetched `<link rel="stylesheet">`,
/// propagating `sheet_origin_clean` and `is_rb`, and delaying `link.onload`
/// until all imported stylesheets settle.
pub(super) fn start_dynamic_link_imports(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    link: Local<'_, v8::Object>,
    sheet_abs: &str,
    css: &str,
    sheet_origin_clean: bool,
    is_rb: bool,
) -> bool {
    if !css.to_ascii_lowercase().contains("@import") {
        return false;
    }
    let imports = extract_import_urls(css);
    if imports.is_empty() {
        return false;
    }
    let state = v8::Object::new(scope);
    crate::webidl::core::v8_util::set_prop_i32(scope, state, "pending", 0);
    crate::webidl::core::v8_util::set_prop_bool(scope, state, "isLink", true);
    crate::webidl::core::v8_util::set_prop_bool(scope, state, "isRb", is_rb);
    for raw in imports {
        if let Some(abs) = resolve_css_url_abs(scope, global, sheet_abs, &raw) {
            queue_one_style_import(
                scope,
                global,
                link,
                &abs,
                sheet_abs,
                0,
                state,
                sheet_origin_clean,
            );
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
    if crate::webidl::core::v8_util::priv_get_bool(scope, global, b"diting#g:shadowEver")
        && crate::dom_direct::with_dom_tree_ref(scope, |h| h.0.has_shadow_roots()).unwrap_or(true)
    {
        super::domhit_prep::run_shadow_scripts_in_subtree(scope, global, el.into());
    }
}

pub(crate) fn maybe_prepare_object_or_embed(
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
    if prop_str(scope, el, "_ditingObjFetched").as_deref() == Some(raw.as_str()) {
        return;
    }
    set_prop_str(scope, el, "_ditingObjFetched", &raw);
    crate::webidl::core::v8_util::set_prop_bool(scope, el, "_ditingRtBooted", true);
    let tk = v8_str(scope, "type");
    let ty = call_method(scope, el, "getAttribute", &[tk.into()])
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope).trim().to_ascii_lowercase())
        .unwrap_or_default();
    let is_media_type = ty.starts_with("image/")
        || ty.starts_with("audio/")
        || ty.starts_with("video/")
        || ty.starts_with("font/");
    if !is_media_type
        && crate::webidl::core::v8_util::priv_get_fn(scope, global, b"diting#g:loadIframeSrc")
            .is_some()
    {
        let owner_win = crate::webidl::core::v8_util::owner_doc_get(scope, el.into())
            .and_then(as_obj)
            .or_else(|| prop_obj(scope, el, "ownerDocument"))
            .and_then(|d| {
                prop_obj(scope, d, "defaultView").or_else(|| {
                    prop_obj(scope, d, "_iframeEl").and_then(|fe| prop_obj(scope, fe, "_iframeWin"))
                })
            })
            .unwrap_or_else(|| Local::new(scope, global));
        let _ = call_global(
            scope,
            global,
            "_registerIframe",
            &[el.into(), owner_win.into()],
        );
        let rv = v8_str(scope, &raw);
        let tr = v8::Boolean::new(scope, true);
        let _ = crate::webidl::core::v8_util::priv_call(
            scope,
            global,
            b"diting#g:loadIframeSrc",
            &[el.into(), rv.into(), tr.into()],
        );
        return;
    }
    fetch_subres_for_rt(scope, global, Some(el), &raw, &ln, "no-cors");
}

// ctx = [0: linkOrNull, 1: abs, 2: win, 3: t0, 4: initiator, 5: hasCo, 6: parentOriginClean, 7: depth, 8: state]
webidl_cb!(pub(super) fn cb_iframe_sheet_settled(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let link_opt = idx_obj(scope, ctx, 0);
    let abs = idx_str_lossy(scope, ctx, 1).unwrap_or_default();
    let win = idx_obj(scope, ctx, 2)?;
    let t0 = ctx
        .get_index(scope, 3)
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let initiator = idx_str_lossy(scope, ctx, 4).unwrap_or_else(|| "link".to_string());
    let has_co = crate::webidl::core::v8_util::idx_bool(scope, ctx, 5);
    let parent_origin_clean = crate::webidl::core::v8_util::idx_bool(scope, ctx, 6);
    let depth = idx_i32(scope, ctx, 7).unwrap_or(0);
    let state = idx_obj(scope, ctx, 8)?;
    let parsed_opt = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0));
    let (tp, po, ph) = crate::webidl::perf::perf_rt::owner_rt_context(scope, global, win);
    if let Some(parsed) = parsed_opt {
        if parent_origin_clean {
            let opts = v8::Object::new(scope);
            crate::webidl::perf::perf_rt::apply_owner_rt_opts(scope, opts, tp, &po, &ph);
            let av = v8_str(scope, &abs);
            let iv = v8_str(scope, &initiator);
            v8::tc_scope!(let tc, scope);
            let _ = call_global(
                tc,
                global,
                "__recordFetchTiming",
                &[t0, av.into(), iv.into(), parsed.into(), opts.into()],
            );
        }
        let status = prop_f64(scope, parsed, "status").unwrap_or(0.0);
        let ok = (200.0..=299.0).contains(&status);
        if ok {
            let final_u = prop_str(scope, parsed, "final_url").unwrap_or_else(|| abs.clone());
            let same_origin = !crate::webidl::core::v8_util::prop_bool(scope, parsed, "corsTainted")
                && url::Url::parse(&abs)
                    .ok()
                    .is_some_and(|u| u.origin().ascii_serialization() == po)
                && url::Url::parse(&final_u)
                    .ok()
                    .is_some_and(|u| u.origin().ascii_serialization() == po);
            let sheet_origin_clean = parent_origin_clean && (same_origin || has_co);
            if !sheet_origin_clean {
                let dk = format!("\u{0}dirty_sheet:{abs}");
                crate::document::ext_sheet_put(scope, &dk, "1");
            }
            if let Some(body_v) = get_prop(scope, parsed, "body").filter(|v| v.is_string()) {
                let body_s = body_v.to_rust_string_lossy(scope);
                crate::document::ext_sheet_put(scope, &abs, &body_s);
                if depth < 3 && body_s.to_ascii_lowercase().contains("@import") {
                    for imp_raw in extract_import_urls(&body_s) {
                        if let Some(imp_abs) = resolve_css_url_abs(scope, global, &abs, &imp_raw) {
                            queue_iframe_sheet_fetch(
                                scope,
                                global,
                                None,
                                &imp_abs,
                                win,
                                "css",
                                false,
                                "no-cors",
                                "same-origin",
                                sheet_origin_clean,
                                depth + 1,
                                state,
                            );
                        }
                    }
                }
            }
        }
        if let Some(link) = link_opt {
            fire_link_event(scope, global, link, if ok { "load" } else { "error" });
        }
    } else if let Some(link) = link_opt {
        fire_link_event(scope, global, link, "error");
    }
    let rem = crate::webidl::core::v8_util::prop_i32(scope, state, "pending").unwrap_or(1) - 1;
    crate::webidl::core::v8_util::set_prop_i32(scope, state, "pending", rem);
    if rem <= 0
        && let Some(cb) = prop_fn(scope, state, "onDone") {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            crate::webidl::fetch::blob_form::set_prop(scope, state, "onDone", undef);
            v8::tc_scope!(let tc, scope);
            let _ = cb.call(tc, global.into(), &[]);
        }
});

#[allow(clippy::too_many_arguments)] // Iframe stylesheet fetch queueing carries scope, global, frame, link, and CSP flags
fn queue_iframe_sheet_fetch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    link_opt: Option<Local<'_, v8::Object>>,
    abs: &str,
    win: Local<'_, v8::Object>,
    initiator: &str,
    has_co: bool,
    mode_str: &str,
    cred_str: &str,
    parent_origin_clean: bool,
    depth: i32,
    state: Local<'_, v8::Object>,
) {
    if !(abs.starts_with("http://") || abs.starts_with("https://")) {
        return;
    }
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return;
    };
    let (tp, po, _) = crate::webidl::perf::perf_rt::owner_rt_context(scope, global, win);
    let t0 = tp
        .or_else(|| prop_obj(scope, global, "performance"))
        .and_then(|p| call_method(scope, p, "now", &[]))
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let abs_v = v8_str(scope, abs);
    let get_v = v8_str(scope, "GET");
    let hdr_v = v8_str(scope, r#"{"__diting_resource_type":"Stylesheet"}"#);
    let emp_v = v8_str(scope, "");
    let po_v = v8_str(scope, &po);
    let m_v = v8_str(scope, mode_str);
    let c_v = v8_str(scope, cred_str);
    let rf_v = v8_str(scope, "\u{0000}about:client");
    v8::tc_scope!(let tc, scope);
    let Some(p) = call_method(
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
    let prev = crate::webidl::core::v8_util::prop_i32(tc, state, "pending").unwrap_or(0);
    crate::webidl::core::v8_util::set_prop_i32(tc, state, "pending", prev + 1);
    let ctx = v8::Array::new(tc, 9);
    if let Some(link) = link_opt {
        ctx.set_index(tc, 0, link.into());
    }
    ctx.set_index(tc, 1, abs_v.into());
    ctx.set_index(tc, 2, win.into());
    ctx.set_index(tc, 3, t0);
    let iv = v8_str(tc, initiator);
    ctx.set_index(tc, 4, iv.into());
    ctx.set_index(tc, 5, v8::Boolean::new(tc, has_co).into());
    ctx.set_index(tc, 6, v8::Boolean::new(tc, parent_origin_clean).into());
    ctx.set_index(tc, 7, v8::Integer::new(tc, depth).into());
    ctx.set_index(tc, 8, state.into());
    let cb = mk_fn(tc, cb_iframe_sheet_settled, "", 1, ctx.into());
    let _ = call_method(tc, p, "then", &[cb.into(), cb.into()]);
}

// ctx = [0: state, 1: fired_bool_box]
webidl_cb!(pub(super) fn cb_iframe_pending_link_tick(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let state = idx_obj(scope, ctx, 0)?;
    let box_o = idx_obj(scope, ctx, 1)?;
    if crate::webidl::core::v8_util::prop_bool(scope, box_o, "done") {
        return None;
    }
    crate::webidl::core::v8_util::set_prop_bool(scope, box_o, "done", true);
    let rem = crate::webidl::core::v8_util::prop_i32(scope, state, "pending").unwrap_or(1) - 1;
    crate::webidl::core::v8_util::set_prop_i32(scope, state, "pending", rem);
    if rem <= 0
        && let Some(cb) = prop_fn(scope, state, "onDone") {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            crate::webidl::fetch::blob_form::set_prop(scope, state, "onDone", undef);
            v8::tc_scope!(let tc, scope);
            let _ = cb.call(tc, global.into(), &[]);
        }
});

/// Boot parser-discovered `<link rel="stylesheet">` elements inside an iframe
/// subdocument (including nested `@import` with origin-clean RT gating).
/// Returns `true` if async sheet fetches are in flight and will invoke `on_done`.
pub(crate) fn boot_iframe_stylesheets(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    win: Local<'_, v8::Object>,
    on_done: Local<'_, v8::Function>,
) -> bool {
    let Some(root) = prop_obj(scope, doc, "_root") else {
        return false;
    };
    let base = crate::webidl::iframe::iframe_scripts::iframe_doc_base_url(scope, global, doc);
    if !base.is_empty()
        && let Some((rnid, _)) = crate::dom_wrapper::dom_node_nid_and_brand(scope, root)
        && rnid >= 0
    {
        let bk = format!("\u{0}iframe_base:{rnid}");
        crate::document::ext_sheet_put(scope, &bk, &base);
    }
    let sel = v8_str(scope, "link[href]");
    let Some(list) = call_method(scope, root, "querySelectorAll", &[sel.into()]).and_then(as_obj)
    else {
        return false;
    };
    let len = crate::webidl::core::v8_util::prop_u32(scope, list, "length").unwrap_or(0);
    if len == 0 {
        return false;
    }
    let state = v8::Object::new(scope);
    crate::webidl::core::v8_util::set_prop_i32(scope, state, "pending", 0);
    crate::webidl::fetch::blob_form::set_prop(scope, state, "onDone", on_done.into());
    let rk = v8_str(scope, "rel");
    let hk = v8_str(scope, "href");
    let dk = v8_str(scope, "disabled");
    let ck = v8_str(scope, "crossorigin");
    for i in 0..len {
        let Some(link) = idx_obj(scope, list, i) else {
            continue;
        };
        if crate::webidl::core::v8_util::prop_bool(scope, link, "_ditingIframeSheetBooted") {
            if crate::webidl::core::v8_util::prop_bool(scope, link, "_ditingLinkPending") {
                let prev =
                    crate::webidl::core::v8_util::prop_i32(scope, state, "pending").unwrap_or(0);
                crate::webidl::core::v8_util::set_prop_i32(scope, state, "pending", prev + 1);
                let box_o = v8::Object::new(scope);
                let tctx = v8::Array::new(scope, 2);
                tctx.set_index(scope, 0, state.into());
                tctx.set_index(scope, 1, box_o.into());
                let tick = mk_fn(scope, cb_iframe_pending_link_tick, "", 0, tctx.into());
                let lk = v8_str(scope, "load");
                let ek = v8_str(scope, "error");
                let _ = call_method(scope, link, "addEventListener", &[lk.into(), tick.into()]);
                let _ = call_method(scope, link, "addEventListener", &[ek.into(), tick.into()]);
            }
            continue;
        }
        if call_method(scope, link, "hasAttribute", &[dk.into()])
            .is_some_and(|v| v.boolean_value(scope))
        {
            continue;
        }
        let rel = call_method(scope, link, "getAttribute", &[rk.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default();
        let is_sheet = rel.split_ascii_whitespace().any(|t| t == "stylesheet")
            && !rel.split_ascii_whitespace().any(|t| t == "alternate");
        if !is_sheet {
            continue;
        }
        let raw_href = call_method(scope, link, "getAttribute", &[hk.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        if raw_href.trim().is_empty() {
            continue;
        }
        let Some(abs) = resolve_css_url_abs(scope, global, &base, &raw_href) else {
            continue;
        };
        crate::webidl::core::v8_util::set_prop_bool(scope, link, "_ditingIframeSheetBooted", true);
        let has_co = call_method(scope, link, "hasAttribute", &[ck.into()])
            .is_some_and(|v| v.boolean_value(scope));
        let (mode_str, cred_str) = if !has_co {
            ("no-cors", "same-origin")
        } else {
            let cv = call_method(scope, link, "getAttribute", &[ck.into()])
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope).trim().to_ascii_lowercase())
                .unwrap_or_default();
            if cv == "use-credentials" {
                ("cors", "include")
            } else {
                ("cors", "same-origin")
            }
        };
        queue_iframe_sheet_fetch(
            scope,
            global,
            Some(link),
            &abs,
            win,
            "link",
            has_co,
            mode_str,
            cred_str,
            true,
            0,
            state,
        );
    }
    crate::webidl::core::v8_util::prop_i32(scope, state, "pending").unwrap_or(0) > 0
}

// ctx = [0: doc, 1: abs_url, 2: t0, 3: origin_clean, 4: is_cors, 5: state]
webidl_cb!(pub(super) fn cb_css_res_settled(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let doc = idx_obj(scope, ctx, 0)?;
    let abs = idx_str_lossy(scope, ctx, 1).unwrap_or_default();
    let t0 = ctx
        .get_index(scope, 2)
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let origin_clean = crate::webidl::core::v8_util::idx_bool(scope, ctx, 3);
    let is_cors = crate::webidl::core::v8_util::idx_bool(scope, ctx, 4);
    let state = idx_obj(scope, ctx, 5)?;
    let parsed_opt = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0));
    if origin_clean
        && let Some(parsed) = parsed_opt {
            let cors_err = get_prop(scope, parsed, "corsError")
                .is_some_and(|v| v.boolean_value(scope));
            let st = prop_f64(scope, parsed, "status").unwrap_or(0.0);
            if !is_cors || (!cors_err && (200.0..=299.0).contains(&st)) {
                let (tp, po, ph) =
                    crate::webidl::perf::perf_rt::owner_rt_context(scope, global, doc);
                let opts = v8::Object::new(scope);
                crate::webidl::perf::perf_rt::apply_owner_rt_opts(scope, opts, tp, &po, &ph);
                let uv = v8_str(scope, &abs);
                let iv = v8_str(scope, "css");
                v8::tc_scope!(let tc, scope);
                let _ = call_global(
                    tc,
                    global,
                    "__recordFetchTiming",
                    &[t0, uv.into(), iv.into(), parsed.into(), opts.into()],
                );
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                }
            }
        }
    let rem = crate::webidl::core::v8_util::prop_i32(scope, state, "pending").unwrap_or(1) - 1;
    crate::webidl::core::v8_util::set_prop_i32(scope, state, "pending", rem);
    if rem <= 0
        && let Some(cb) = prop_fn(scope, state, "onDone") {
            let undef: Local<v8::Value> = v8::undefined(scope).into();
            crate::webidl::fetch::blob_form::set_prop(scope, state, "onDone", undef);
            v8::tc_scope!(let tc, scope);
            let _ = cb.call(tc, global.into(), &[]);
        }
});

webidl_cb!(pub(super) fn cb_link_css_res_done(scope, global, args) -> Option<()> {
    let link = as_obj(args.data())?;
    crate::webidl::core::v8_util::set_prop_bool(scope, link, "_ditingLinkPending", false);
    fire_link_event(scope, global, link, "load");
});

/// Demand-load matched CSS images (`list-style-image`, `background-image`) and
/// external SVG resources (`clip-path`, `filter`, `backdrop-filter`, `fill`,
/// `stroke`, `marker-*`) for `doc`, gating Resource Timing emission on each
/// declaring stylesheet's `origin_clean` flag.
pub(crate) fn boot_doc_css_resources(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    on_done: Option<Local<'_, v8::Function>>,
) -> bool {
    if crate::realm_state::is_css_disabled(scope) {
        return false;
    }
    let doc_nid: u32 = if let Some(root) = prop_obj(scope, doc, "_root") {
        crate::dom_wrapper::dom_node_nid(scope, root)
            .and_then(|n| u32::try_from(n).ok())
            .unwrap_or(0)
    } else {
        0
    };
    let items = crate::layout_host::with_layout_host(scope, |h| h.css_demand_resources(doc_nid))
        .unwrap_or_default();
    if items.is_empty() {
        return false;
    }
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return false;
    };
    let seen = get_prop(scope, doc, "_ditingCssResSeen")
        .and_then(|v| Local::<v8::Set>::try_from(v).ok())
        .unwrap_or_else(|| {
            let s = v8::Set::new(scope);
            crate::webidl::fetch::blob_form::set_prop(scope, doc, "_ditingCssResSeen", s.into());
            s
        });
    let (tp, po, _) = crate::webidl::perf::perf_rt::owner_rt_context(scope, global, doc);
    let state = v8::Object::new(scope);
    crate::webidl::core::v8_util::set_prop_i32(scope, state, "pending", 0);
    if let Some(cb) = on_done {
        crate::webidl::fetch::blob_form::set_prop(scope, state, "onDone", cb.into());
    }
    let is_iframe_doc = prop_obj(scope, doc, "_iframeEl").is_some();
    for (abs, is_cors, origin_clean) in items {
        let key_s = format!("{abs}\0{}", u8::from(is_cors));
        let kv = v8_str(scope, &key_s);
        if seen.has(scope, kv.into()).unwrap_or(false) {
            continue;
        }
        let _ = seen.add(scope, kv.into());
        let csp_ok = if is_iframe_doc {
            crate::webidl::security::csp_report::check_iframe_subresource_csp(
                scope, global, doc, None, "img", &abs,
            )
        } else {
            let ck = v8_str(scope, "img");
            let cu = v8_str(scope, &abs);
            let ce = v8_str(scope, "");
            let ok = call_method(
                scope,
                ops,
                "op_csp_allows_url",
                &[ck.into(), cu.into(), ce.into()],
            )
            .is_none_or(|v| v.boolean_value(scope));
            crate::webidl::security::csp_report::flush_csp_violations_with_target(
                scope, global, None,
            );
            ok
        };
        if !csp_ok {
            continue;
        }
        let t0 = tp
            .or_else(|| prop_obj(scope, global, "performance"))
            .and_then(|p| call_method(scope, p, "now", &[]))
            .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
        let av = v8_str(scope, &abs);
        let gv = v8_str(scope, "GET");
        let hv = v8_str(scope, r#"{"__diting_resource_type":"Image"}"#);
        let ev = v8_str(scope, "");
        let pv = v8_str(scope, &po);
        let mv = v8_str(scope, if is_cors { "cors" } else { "no-cors" });
        let cv = v8_str(scope, "same-origin");
        let rv = v8_str(scope, "\u{0000}about:client");
        let doc_root = prop_obj(scope, doc, "_root");
        let sw_p = crate::webidl::worker::service_worker_fetch::sw_entry_for_element_or_incumbent(
            scope, global, doc_root,
        )
        .and_then(|(sw_entry, cid)| {
            crate::webidl::worker::service_worker_fetch::try_dispatch_sw_for_op_fetch(
                scope,
                global,
                sw_entry,
                &abs,
                "GET",
                if is_cors { "cors" } else { "no-cors" },
                "image",
                false,
                false,
                &cid,
            )
        })
        .and_then(as_obj);
        v8::tc_scope!(let tc, scope);
        let Some(p) = sw_p.or_else(|| {
            call_method(
                tc,
                ops,
                "op_fetch_url",
                &[
                    av.into(),
                    gv.into(),
                    hv.into(),
                    ev.into(),
                    pv.into(),
                    mv.into(),
                    cv.into(),
                    rv.into(),
                ],
            )
            .and_then(as_obj)
        }) else {
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
            }
            continue;
        };
        let prev = crate::webidl::core::v8_util::prop_i32(tc, state, "pending").unwrap_or(0);
        crate::webidl::core::v8_util::set_prop_i32(tc, state, "pending", prev + 1);
        let ctx = v8::Array::new(tc, 6);
        ctx.set_index(tc, 0, doc.into());
        ctx.set_index(tc, 1, av.into());
        ctx.set_index(tc, 2, t0);
        ctx.set_index(tc, 3, v8::Boolean::new(tc, origin_clean).into());
        ctx.set_index(tc, 4, v8::Boolean::new(tc, is_cors).into());
        ctx.set_index(tc, 5, state.into());
        let cb = mk_fn(tc, cb_css_res_settled, "", 1, ctx.into());
        let _ = call_method(tc, p, "then", &[cb.into(), cb.into()]);
    }
    crate::webidl::core::v8_util::prop_i32(scope, state, "pending").unwrap_or(0) > 0
}

pub(crate) fn schedule_doc_css_resources_microtask(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) {
    if crate::webidl::core::v8_util::prop_bool(scope, doc, "_ditingCssResQueued") {
        return;
    }
    crate::webidl::core::v8_util::set_prop_bool(scope, doc, "_ditingCssResQueued", true);
    if let Some(cb) = v8::Function::builder_raw(cb_doc_css_res_microtask)
        .data(doc.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let _ = call_global(scope, global, "queueMicrotask", &[cb.into()]);
    }
}

webidl_cb!(fn cb_doc_css_res_microtask(scope, global, args) -> Option<()> {
    let doc = as_obj(args.data())?;
    crate::webidl::core::v8_util::set_prop_bool(scope, doc, "_ditingCssResQueued", false);
    let _ = boot_doc_css_resources(scope, global, doc, None);
});

pub(super) fn boot_doc_css_resources_for_link(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    link: Local<'_, v8::Object>,
) -> bool {
    let Some(owner_doc) = crate::webidl::core::v8_util::owner_doc_get(scope, link.into())
        .and_then(as_obj)
        .or_else(|| prop_obj(scope, link, "ownerDocument"))
        .or_else(|| prop_obj(scope, global, "document"))
    else {
        return false;
    };
    let link_l = Local::new(scope, link);
    let done_cb = mk_fn(scope, cb_link_css_res_done, "", 0, link_l.into());
    boot_doc_css_resources(scope, global, owner_doc, Some(done_cb))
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
