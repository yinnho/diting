//! DOM hit-testing candidate machinery and dynamic insertion preparation pipeline.
//!
//! Replaces:
//! - `domhit.js`
//! - `insertion_prep.js`

use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_obj, idx_str_lossy, priv_get_map, priv_set, prop_arr, prop_bool, prop_fn,
    prop_i32, prop_obj, prop_str, set_prop_bool, set_prop_i32, tc_reset_safe, webidl_cb,
};
use std::collections::HashSet;
use v8::{self, Local};

use super::dom_shims_core::install_hidden_val;
use super::dom_wrap_sel::mk_fn;
pub use super::domhit::install_domhit;
use super::domhit::{cb_hit_candidates, cb_hit_target, cb_point_args};
use super::domhit_prep_sheet::{cb_sheet_fetch_rejected, cb_sheet_fetch_settled};
pub(crate) use super::domhit_subres::maybe_hide_inserted_nonce;
use super::domhit_subres::{
    cb_css_res_settled, cb_iframe_pending_link_tick, cb_iframe_sheet_settled, cb_link_css_res_done,
    cb_style_import_settled, cb_subres_rt_settled, fetch_style_css_urls,
    maybe_prepare_object_or_embed, start_dynamic_style_imports,
};
use crate::webidl::cssom::geometry_utils::cb_doc_or_sr_from_point;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::svg::svg_values::{svg_dmth, svg_proto};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_point_args, cb_hit_candidates, cb_hit_target, cb_prepare_inserted_subtree,
    cb_prepare_inserted_styles_in, cb_prepare_inserted_stylesheet_links_in,
    cb_prepare_inserted_stylesheet_link, cb_prepare_initial_stylesheets,
    cb_fire_parser_script_event, cb_style_load_timer, cb_fire_link_event_timer,
    cb_sheet_fetch_settled, cb_sheet_fetch_rejected, cb_doc_or_sr_from_point,
    cb_subres_rt_settled, cb_style_import_settled, cb_iframe_sheet_settled,
    cb_iframe_pending_link_tick, cb_css_res_settled, cb_link_css_res_done,
);

fn flush_csp_violations(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if let Some(f) =
        crate::webidl::core::v8_util::priv_get_fn(scope, global, b"diting#g:flushCspViolations")
    {
        v8::tc_scope!(let tc, scope);
        let _ = f.call(tc, global.into(), &[]);
        if tc.has_caught() {
            tc_reset_safe!(tc);
        }
    }
}

// =========================================================================
// insertion_prep.js: dynamic insertion pipeline & parser script events
// =========================================================================

pub(super) fn fire_link_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    ev_type: &str,
) {
    let Some(ev_ctor) = prop_fn(scope, global, "Event") else {
        return;
    };
    let ts = v8_str(scope, ev_type);
    v8::tc_scope!(let tc, scope);
    if let Some(ev) = ev_ctor.new_instance(tc, &[ts.into()]) {
        let _ = crate::webidl::core::v8_util::priv_call(
            tc,
            global,
            b"diting#g:markTrusted",
            &[ev.into()],
        );
        let _ = call_method(tc, el, "dispatchEvent", &[ev.into()]);
    }
}

fn schedule_zero_timeout(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
) {
    let zero = v8::Integer::new(scope, 0);
    let _ = call_global(scope, global, "setTimeout", &[cb.into(), zero.into()]);
}

webidl_cb!(fn cb_style_load_timer(scope, global, args) -> Option<()> {
    let el = as_obj(args.data())?;
    let in_doc = call_global(scope, global, "_nodeInDocument", &[el.into()])
        .is_some_and(|v| v.boolean_value(scope));
    if in_doc {
        let allowed = if prop_bool(scope, el, "_ditingStyleCspChecked") {
            !prop_bool(scope, el, "_ditingCspBlockedStyle")
        } else {
            let ok = prop_obj(scope, global, "_OPS")
                .and_then(|ops| {
                    let nonce_s = prop_str(scope, el, "nonce")
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            let nk = v8_str(scope, "nonce");
                            call_method(scope, el, "getAttribute", &[nk.into()])
                                .filter(|v| v.is_string())
                                .map(|v| v.to_rust_string_lossy(scope))
                        })
                        .unwrap_or_default();
                    let nonce = v8_str(scope, &nonce_s);
                    let txt = get_prop(scope, el, "textContent")
                        .filter(|v| v.is_string())
                        .unwrap_or_else(|| v8_str(scope, "").into());
                    let kv = v8_str(scope, "style");
                    call_method(
                        scope,
                        ops,
                        "op_csp_allows_inline",
                        &[kv.into(), nonce.into(), txt],
                    )
                })
                .is_none_or(|v| v.boolean_value(scope));
            flush_csp_violations(scope, global);
            ok
        };
        if allowed {
            if start_dynamic_style_imports(scope, global, el) {
                return None;
            }
            fetch_style_css_urls(scope, global, el);
            let style_mentions_font = get_prop(scope, el, "textContent")
                .filter(|v| v.is_string())
                .map(|v| v.to_rust_string_lossy(scope))
                .is_some_and(|s| {
                    let b = s.as_bytes();
                    let mut i = 0usize;
                    while i + 4 <= b.len() {
                        let Some(rel) = b[i..].iter().position(|&c| c == b'f' || c == b'F') else {
                            return false;
                        };
                        let pos = i + rel;
                        if pos + 4 <= b.len() && b[pos..pos + 4].eq_ignore_ascii_case(b"font") {
                            return true;
                        }
                        i = pos + 1;
                    }
                    false
                });
            if style_mentions_font
                && let Some(owner_doc) = prop_obj(scope, el, "ownerDocument")
                    .or_else(|| prop_obj(scope, global, "document"))
                {
                    crate::webidl::cssom::fontfaceset_api::trigger_demand_font_loads_for_doc(
                        scope, global, owner_doc,
                    );
                }
        }
        fire_link_event(scope, global, el, if allowed { "load" } else { "error" });
    }
});

fn bump_link_load_gen(scope: &mut v8::PinScope<'_, '_>, link: Local<'_, v8::Object>) -> i32 {
    let next = prop_i32(scope, link, "_ditingLinkLoadGen")
        .unwrap_or(0)
        .wrapping_add(1);
    set_prop_i32(scope, link, "_ditingLinkLoadGen", next);
    next
}

pub(super) fn is_stale_link_load(
    scope: &mut v8::PinScope<'_, '_>,
    link: Local<'_, v8::Object>,
    expected_gen: Option<i32>,
) -> bool {
    let Some(exp) = expected_gen else {
        return false;
    };
    let cur = prop_i32(scope, link, "_ditingLinkLoadGen").unwrap_or(0);
    if cur != exp {
        return true;
    }
    !prop_bool(scope, link, "isConnected")
}

webidl_cb!(fn cb_fire_link_event_timer(scope, global, args) -> Option<()> {
    let arr = as_arr(args.data())?;
    let el = idx_obj(scope, arr, 0)?;
    let ev_type = idx_str_lossy(scope, arr, 1).unwrap_or_else(|| "load".to_string());
    let expected_gen = arr
        .get_index(scope, 2)
        .filter(|v| v.is_int32())
        .and_then(|v| v.int32_value(scope));
    if is_stale_link_load(scope, el, expected_gen) {
        return None;
    }
    set_prop_bool(scope, el, "_ditingLinkPending", false);
    fire_link_event(scope, global, el, &ev_type);
});

fn prepare_styles_in(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Value>,
    conn_known: bool,
    scan_list: Local<'_, v8::Value>,
) {
    if !root.boolean_value(scope) || !conn_known {
        return;
    }
    let Some(list) = as_arr(scan_list) else {
        return;
    };
    let mut seen: HashSet<i64> = HashSet::new();
    let mut styles: Vec<Local<v8::Object>> = Vec::new();
    let len = list.length();
    for i in 0..len {
        let Some(v) = list.get_index(scope, i) else {
            continue;
        };
        let nid = v.number_value(scope).unwrap_or(0.0) as i64;
        if seen.contains(&nid) {
            continue;
        }
        let nv = v8::Number::new(scope, nid as f64);
        if let Some(el) =
            crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, nv.into())
        {
            styles.push(el);
            seen.insert(nid);
        }
    }
    for el in styles {
        // CSSOM §6.1: latch the document's preferred stylesheet set name to the
        // first connected titled `<style>` element (insertion order, not tree order).
        let tk = v8_str(scope, "title");
        if let Some(title_s) = call_method(scope, el, "getAttribute", &[tk.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty())
            && !crate::document::has_ext_sheet(scope, "\u{0}pref_title")
        {
            crate::document::ext_sheet_put(scope, "\u{0}pref_title", &title_s);
        }
        if !prop_bool(scope, el, "_ditingStyleCspChecked")
            && let Some(ops) = prop_obj(scope, global, "_OPS")
            && call_method(scope, ops, "op_csp_has_policies", &[])
                .is_some_and(|v| v.boolean_value(scope))
        {
            let nonce_s = prop_str(scope, el, "nonce")
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    let nk = v8_str(scope, "nonce");
                    call_method(scope, el, "getAttribute", &[nk.into()])
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(scope))
                })
                .unwrap_or_default();
            let nonce = v8_str(scope, &nonce_s);
            let txt = get_prop(scope, el, "textContent")
                .filter(|v| v.is_string())
                .unwrap_or_else(|| v8_str(scope, "").into());
            let kv = v8_str(scope, "style");
            let _ = call_method(
                scope,
                ops,
                "op_csp_allows_inline",
                &[kv.into(), nonce.into(), txt],
            );
            flush_csp_violations(scope, global);
        }
        let cb = mk_fn(scope, cb_style_load_timer, "", 0, el.into());
        schedule_zero_timeout(scope, global, cb);
    }
}

fn schedule_link_event(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    ev_type: &str,
    expected_gen: Option<i32>,
) {
    let pair = v8::Array::new(scope, if expected_gen.is_some() { 3 } else { 2 });
    pair.set_index(scope, 0, el.into());
    let ts = v8_str(scope, ev_type);
    pair.set_index(scope, 1, ts.into());
    if let Some(g) = expected_gen {
        let gv = v8::Integer::new(scope, g);
        pair.set_index(scope, 2, gv.into());
    }
    let cb = mk_fn(scope, cb_fire_link_event_timer, "", 0, pair.into());
    schedule_zero_timeout(scope, global, cb);
}

pub(super) fn report_sheet_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    link: Local<'_, v8::Object>,
    abs: &str,
    msg: &str,
) {
    if let Some(cons) = prop_obj(scope, global, "console") {
        let pfx = v8_str(scope, &format!("Dynamic stylesheet fetch error ({abs}):"));
        let mv = v8_str(scope, msg);
        v8::tc_scope!(let tc, scope);
        let _ = call_method(tc, cons, "error", &[pfx.into(), mv.into()]);
    }
    fire_link_event(scope, global, link, "error");
}

fn ensure_script_preload_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Map> {
    if let Some(m) = priv_get_map(scope, global, b"diting#g:scriptPreloads") {
        return m;
    }
    let m = v8::Map::new(scope);
    priv_set(scope, global, b"diting#g:scriptPreloads", m.into());
    m
}

pub(super) fn evict_script_preload(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    cache_key: &str,
) {
    if cache_key.is_empty() {
        return;
    }
    if let Some(m) = priv_get_map(scope, global, b"diting#g:scriptPreloads") {
        let kv = v8_str(scope, cache_key);
        let _ = m.delete(scope, kv.into());
    }
}

fn prepare_stylesheet_link(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    link_val: Local<'_, v8::Value>,
    initial_parse: bool,
    from_attr_mutation: bool,
) {
    let Some(link) = as_obj(link_val) else {
        return;
    };
    let Some(nid_v) = crate::dom_wrapper::dom_node_nid_opt(scope, link) else {
        return;
    };
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return;
    };
    let Some(prep) = call_method(scope, ops, "op_sheet_prepare", &[nid_v])
        .and_then(|v| crate::webidl::core::v8_util::as_obj_or_parse_json(scope, v))
    else {
        return;
    };
    let kind = get_prop(scope, prep, "kind")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "inert".to_string());
    if kind == "sheet_disabled" {
        let load_gen = bump_link_load_gen(scope, link);
        set_prop_bool(scope, link, "_ditingLinkPending", false);
        schedule_link_event(scope, global, link, "load", Some(load_gen));
        return;
    }
    let rel_attr = {
        let rk = v8_str(scope, "rel");
        call_method(scope, link, "getAttribute", &[rk.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default()
    };
    let is_prefetch = !initial_parse && rel_attr.split_ascii_whitespace().any(|t| t == "prefetch");
    // HTML §4.6.6.7 / W3C Web App Manifest §8: mutating `href`/`rel` on an
    // existing `<link rel="manifest">` invalidates the manifest cache rather
    // than firing duplicate synchronous fetches per intermediate `setAttribute`.
    let is_manifest = !initial_parse
        && !from_attr_mutation
        && rel_attr.split_ascii_whitespace().any(|t| t == "manifest");
    let is_icon = !initial_parse
        && !from_attr_mutation
        && rel_attr.split_ascii_whitespace().any(|t| t == "icon");
    if kind != "sheet"
        && kind != "preload"
        && kind != "modulepreload"
        && !is_prefetch
        && !is_manifest
        && !is_icon
    {
        let _ = bump_link_load_gen(scope, link);
        set_prop_bool(scope, link, "_ditingLinkPending", false);
        return;
    }
    let is_sheet = kind == "sheet";
    let is_preload = kind == "preload";
    let is_modulepreload = kind == "modulepreload";
    let as_dest = get_prop(scope, prep, "as")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let cache_as_sheet = is_sheet || (!is_modulepreload && as_dest == "style");
    let cache_as_script = !is_sheet && !is_modulepreload && as_dest == "script";
    // HTML §4.6.6.11 / W3C Preload §3: initial-document `<link rel="modulepreload">`
    // is already preloaded in Rust by `diting_page` (for `DitingModuleLoader`),
    // and non-style/non-script `<link rel="preload">` hints (fonts, images, etc.)
    // are not cached here; re-fetching them via `op_fetch_url` during initial
    // sheet prep duplicates wire traffic and stalls settle loops.
    if initial_parse && !cache_as_sheet && !cache_as_script {
        return;
    }
    let raw = get_prop(scope, prep, "href")
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .or_else(|| {
            let hk = v8_str(scope, "href");
            call_method(scope, link, "getAttribute", &[hk.into()])
                .filter(|v| v.is_string() && v.boolean_value(scope))
                .map(|v| v.to_rust_string_lossy(scope))
        })
        .unwrap_or_default();
    let nonce_s = prop_str(scope, link, "nonce")
        .filter(|s| !s.is_empty())
        .or_else(|| prop_str(scope, prep, "nonce"))
        .unwrap_or_default();
    let integrity_s = prop_str(scope, prep, "integrity").unwrap_or_default();

    let owner_doc_opt = crate::webidl::core::v8_util::owner_doc_get(scope, link.into())
        .and_then(as_obj)
        .or_else(|| prop_obj(scope, link, "ownerDocument"));
    let iframe_base = owner_doc_opt
        .filter(|d| prop_obj(scope, *d, "_iframeEl").is_some())
        .map(|d| crate::webidl::iframe::iframe_scripts::iframe_doc_base_url(scope, global, d))
        .filter(|s| !s.is_empty());
    let base = iframe_base.unwrap_or_else(|| {
        get_prop(scope, link, "baseURI")
            .filter(|v| v.is_string() && v.boolean_value(scope))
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
            .unwrap_or_else(|| "http://localhost/".to_string())
    });

    let Some(url_ctor) = prop_fn(scope, global, "URL") else {
        return;
    };
    let raw_v = v8_str(scope, &raw);
    let base_v = v8_str(scope, &base);
    let abs_url = {
        v8::tc_scope!(let tc, scope);
        url_ctor
            .new_instance(tc, &[raw_v.into(), base_v.into()])
            .and_then(|u| get_prop(tc, u, "href"))
            .map(|v| v.to_rust_string_lossy(tc))
    };
    let Some(abs) = abs_url else {
        return;
    };
    let load_gen = bump_link_load_gen(scope, link);
    set_prop_bool(scope, link, "_ditingIframeSheetBooted", true);

    if !is_icon
        && let Some(bodies) = call_global(scope, global, "_extSheetBodies", &[]).and_then(as_obj)
    {
        let ak = v8_str(scope, &abs);
        if let Some(cached_body) = bodies
            .get(scope, ak.into())
            .filter(|v| !v.is_null_or_undefined())
        {
            if is_sheet {
                let bs = cached_body.to_rust_string_lossy(scope);
                if bs.to_ascii_lowercase().contains("@font-face")
                    && let Some(owner_doc) =
                        owner_doc_opt.or_else(|| prop_obj(scope, global, "document"))
                {
                    let is_uninit_iframe = prop_obj(scope, owner_doc, "_iframeEl").is_some()
                        && prop_obj(scope, owner_doc, "__diting_iframeCsp").is_none();
                    if !is_uninit_iframe {
                        crate::webidl::cssom::fontfaceset_api::trigger_demand_font_loads_for_doc(
                            scope, global, owner_doc,
                        );
                    }
                }
            }
            schedule_link_event(scope, global, link, "load", Some(load_gen));
            return;
        }
        let rk = v8_str(scope, &format!("\u{0}rejected_sheet:{abs}"));
        if bodies
            .get(scope, rk.into())
            .is_some_and(|v| !v.is_null_or_undefined())
        {
            schedule_link_event(scope, global, link, "error", Some(load_gen));
            return;
        }
    }
    let csp_kind = if is_icon {
        Some("img")
    } else if cache_as_sheet {
        Some("style")
    } else if cache_as_script || is_modulepreload {
        Some("script-elem")
    } else if as_dest == "font" {
        Some("font")
    } else if as_dest == "image" {
        Some("image")
    } else if matches!(as_dest.as_str(), "audio" | "video" | "track") {
        Some("media")
    } else {
        None
    };
    if let Some(kind) = csp_kind {
        let kv = v8_str(scope, kind);
        let uv_csp = v8_str(scope, &abs);
        let nv_csp = v8_str(scope, &nonce_s);
        let url_blocked = call_method(
            scope,
            ops,
            "op_csp_allows_url",
            &[kv.into(), uv_csp.into(), nv_csp.into()],
        )
        .is_some_and(|v| !v.boolean_value(scope));
        flush_csp_violations(scope, global);
        if is_icon {
            schedule_link_event(
                scope,
                global,
                link,
                if url_blocked { "error" } else { "load" },
                Some(load_gen),
            );
            return;
        }
        if url_blocked {
            schedule_link_event(scope, global, link, "error", Some(load_gen));
            return;
        }
    }
    if abs
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"data:"))
    {
        match crate::webidl::html::script_prep::decode_data_text_url_rust(&abs) {
            Ok(decoded) => {
                if !integrity_s.trim().is_empty() {
                    let body_v = v8_str(scope, &decoded);
                    let fv = v8::Boolean::new(scope, false);
                    let iv = v8_str(scope, &integrity_s);
                    let ok = call_method(
                        scope,
                        ops,
                        "op_sri_verify",
                        &[body_v.into(), fv.into(), iv.into()],
                    )
                    .is_none_or(|v| v.boolean_value(scope));
                    if !ok {
                        report_sheet_error(
                            scope,
                            global,
                            link,
                            &abs,
                            "Subresource Integrity check failed",
                        );
                        return;
                    }
                }
                if cache_as_sheet {
                    let abs_v = v8_str(scope, &abs);
                    let body = v8_str(scope, &decoded);
                    crate::document::ext_sheet_put(scope, &abs, &decoded);
                    if let Some(map) = prop_obj(scope, global, "_extSheetsMap") {
                        map.set(scope, abs_v.into(), body.into());
                    }
                }
                schedule_link_event(scope, global, link, "load", Some(load_gen));
            }
            Err(msg) => {
                report_sheet_error(scope, global, link, &abs, msg);
            }
        }
        return;
    }

    let loc_href = prop_obj(scope, global, "location")
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| "about:blank".to_string());
    let lh_v = v8_str(scope, &loc_href);
    let page_origin = {
        v8::tc_scope!(let tc, scope);
        url_ctor
            .new_instance(tc, &[lh_v.into()])
            .and_then(|u| get_prop(tc, u, "origin"))
            .map(|v| v.to_rust_string_lossy(tc))
            .unwrap_or_default()
    };

    let (owner_perf, _, _) = crate::webidl::perf::perf_rt::owner_rt_context(scope, global, link);
    let t0 = owner_perf
        .or_else(|| prop_obj(scope, global, "performance"))
        .and_then(|p| call_method(scope, p, "now", &[]))
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());

    let co_k = v8_str(scope, "crossorigin");
    let has_co = call_method(scope, link, "hasAttribute", &[co_k.into()])
        .is_some_and(|v| v.boolean_value(scope));
    let co_val = if has_co {
        call_method(scope, link, "getAttribute", &[co_k.into()])
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope).trim().to_ascii_lowercase())
            .unwrap_or_default()
    } else {
        String::new()
    };
    let (mode_str, cred_str) = if !has_co {
        if is_modulepreload {
            ("cors", "same-origin")
        } else if cache_as_script {
            ("no-cors", "include")
        } else {
            ("no-cors", "same-origin")
        }
    } else if co_val == "use-credentials" {
        ("cors", "include")
    } else {
        ("cors", "same-origin")
    };

    let preload_key = if cache_as_script {
        format!("{abs}\0{mode_str}\0{cred_str}")
    } else if cache_as_sheet {
        format!("sheet:{abs}\0{mode_str}\0{cred_str}")
    } else {
        String::new()
    };

    // Only bracket stylesheets and style/script preloads in `dynamic_script_fetches`;
    // speculative `modulepreload` / font / image preload hints must not delay settle
    // or the `load` event (HTML §4.6.6.11 / W3C Preload §3.1).
    let track_settle = is_sheet || cache_as_sheet || cache_as_script;
    let is_rb = crate::webidl::perf::perf_api::elem_is_blocking_render(scope, link)
        || (cache_as_script
            && crate::webidl::perf::perf_api::script_preload_has_blocking_consumer(
                scope, global, &abs,
            ));
    if track_settle {
        let _ = call_method(scope, ops, "op_dyn_script_fetch_begin", &[]);
    }
    if is_rb {
        crate::webidl::perf::perf_api::bump_render_blockers(scope, global, 1);
    }
    let abs_v = v8_str(scope, &abs);

    // W3C Preload §3: if an identical `<link rel="preload" as="script">` fetch
    // is already cached/in-flight for this document, attach to its Promise
    // instead of issuing a duplicate network request.
    let reused_prom = if cache_as_script || cache_as_sheet {
        let map = ensure_script_preload_map(scope, global);
        let kv = v8_str(scope, &preload_key);
        map.get(scope, kv.into()).filter(|v| v.is_object())
    } else {
        None
    };
    let is_reused_sheet = cache_as_sheet && reused_prom.is_some();

    let link_dest: &str = if is_sheet {
        "style"
    } else if is_modulepreload {
        "script"
    } else if is_preload {
        match as_dest.as_str() {
            "fetch" | "" => "",
            other => other,
        }
    } else if is_manifest {
        "manifest"
    } else {
        ""
    };
    let sw_prom = if reused_prom.is_none() {
        crate::webidl::worker::service_worker_fetch::sw_entry_for_element_or_incumbent(
            scope,
            global,
            Some(link),
        )
        .and_then(|(sw_entry, cid)| {
            crate::webidl::worker::service_worker_fetch::try_dispatch_sw_for_op_fetch(
                scope, global, sw_entry, &abs, "GET", mode_str, link_dest, false, false, &cid,
            )
        })
    } else {
        None
    };

    let fetch_res = if let Some(p) = reused_prom.or(sw_prom) {
        Ok(Some(p))
    } else {
        let get_v = v8_str(scope, "GET");
        let hdr_v = v8_str(
            scope,
            if cache_as_script {
                r#"{"__diting_preload_dest":"script"}"#
            } else if link_dest == "style" {
                r#"{"__diting_resource_type":"Stylesheet"}"#
            } else if link_dest == "script" {
                r#"{"__diting_resource_type":"Script"}"#
            } else if link_dest == "image" {
                r#"{"__diting_resource_type":"Image"}"#
            } else if link_dest == "font" {
                r#"{"__diting_resource_type":"Font"}"#
            } else {
                "{}"
            },
        );
        let emp_v = v8_str(scope, "");
        let po_v = v8_str(scope, &page_origin);
        let nc_v = v8_str(scope, mode_str);
        let so_v = v8_str(scope, cred_str);
        let rp_tok = get_prop(scope, link, "referrerPolicy")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope).trim().to_ascii_lowercase())
            .unwrap_or_default();
        let rf_s = format!("{rp_tok}\u{0000}about:client");
        let rf_v = v8_str(scope, &rf_s);

        v8::tc_scope!(let tc, scope);
        let r = call_method(
            tc,
            ops,
            "op_fetch_url",
            &[
                abs_v.into(),
                get_v.into(),
                hdr_v.into(),
                emp_v.into(),
                po_v.into(),
                nc_v.into(),
                so_v.into(),
                rf_v.into(),
            ],
        );
        if tc.has_caught() {
            let msg = tc
                .exception()
                .and_then(as_obj)
                .and_then(|o| get_prop(tc, o, "message"))
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_default();
            diting_runtime::tc_reset_safe!(tc);
            Err(msg)
        } else {
            Ok(r)
        }
    };

    match fetch_res {
        Err(msg) => {
            if track_settle {
                let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
            }
            if is_rb {
                crate::webidl::perf::perf_api::bump_render_blockers(scope, global, -1);
            }
            report_sheet_error(scope, global, link, &abs, &msg);
        }
        Ok(Some(prom_val)) => {
            let prom_obj = if let Some(po) = as_obj(prom_val) {
                if get_prop(scope, po, "then").is_some_and(|v| v.is_function()) {
                    Some(po)
                } else {
                    prop_obj(scope, global, "Promise")
                        .and_then(|pctor| call_method(scope, pctor, "resolve", &[prom_val]))
                        .and_then(as_obj)
                }
            } else {
                prop_obj(scope, global, "Promise")
                    .and_then(|pctor| call_method(scope, pctor, "resolve", &[prom_val]))
                    .and_then(as_obj)
            };
            if let Some(po) = prom_obj {
                if (cache_as_script || cache_as_sheet) && reused_prom.is_none() {
                    let map = ensure_script_preload_map(scope, global);
                    if map.size() < 128 {
                        let kv = v8_str(scope, &preload_key);
                        let _ = map.set(scope, kv.into(), po.into());
                    }
                }
                set_prop_bool(scope, link, "_ditingLinkPending", true);
                let ctx = v8::Array::new(scope, 13);
                ctx.set_index(scope, 0, link.into());
                ctx.set_index(scope, 1, abs_v.into());
                ctx.set_index(scope, 2, t0);
                let bv = v8::Boolean::new(scope, is_sheet);
                ctx.set_index(scope, 3, bv.into());
                let cs = v8::Boolean::new(scope, cache_as_sheet);
                ctx.set_index(scope, 4, cs.into());
                let iv = v8_str(scope, &integrity_s);
                ctx.set_index(scope, 5, iv.into());
                let cov = v8::Boolean::new(scope, has_co);
                ctx.set_index(scope, 6, cov.into());
                let pkv = v8_str(scope, &preload_key);
                ctx.set_index(scope, 7, pkv.into());
                let ts = v8::Boolean::new(scope, track_settle);
                ctx.set_index(scope, 8, ts.into());
                let lgv = v8::Integer::new(scope, load_gen);
                ctx.set_index(scope, 9, lgv.into());
                let rbv = v8::Boolean::new(scope, is_rb);
                ctx.set_index(scope, 10, rbv.into());
                let mpv = v8::Boolean::new(scope, is_modulepreload);
                ctx.set_index(scope, 11, mpv.into());
                let rsv = v8::Boolean::new(scope, is_reused_sheet);
                ctx.set_index(scope, 12, rsv.into());
                let on_ok = mk_fn(scope, cb_sheet_fetch_settled, "", 1, ctx.into());
                let on_err = mk_fn(scope, cb_sheet_fetch_rejected, "", 1, ctx.into());
                let _ = call_method(scope, po, "then", &[on_ok.into(), on_err.into()]);
                return;
            }
            if track_settle {
                let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
            }
            if is_rb {
                crate::webidl::perf::perf_api::bump_render_blockers(scope, global, -1);
            }
            report_sheet_error(scope, global, link, &abs, "Preload promise unavailable");
        }
        Ok(None) => {
            if track_settle {
                let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
            }
            if is_rb {
                crate::webidl::perf::perf_api::bump_render_blockers(scope, global, -1);
            }
        }
    }
}

fn prepare_stylesheet_links_in(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Value>,
    conn_known: bool,
    scan_list: Local<'_, v8::Value>,
    initial_parse: bool,
) {
    if !root.boolean_value(scope) || !conn_known {
        return;
    }
    let Some(list) = as_arr(scan_list) else {
        return;
    };
    let mut seen: HashSet<i64> = HashSet::new();
    let mut links: Vec<Local<v8::Object>> = Vec::new();
    let mut nids_csv = String::new();
    let len = list.length();
    for i in 0..len {
        let Some(v) = list.get_index(scope, i) else {
            continue;
        };
        let nid = v.number_value(scope).unwrap_or(0.0) as i64;
        if i > 0 {
            nids_csv.push(',');
        }
        nids_csv.push_str(&nid.to_string());
        if seen.contains(&nid) {
            continue;
        }
        let nv = v8::Number::new(scope, nid as f64);
        if let Some(el) =
            crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, nv.into())
        {
            links.push(el);
            seen.insert(nid);
        }
    }
    if let Some(ops) = prop_obj(scope, global, "_OPS") {
        let csv = v8_str(scope, &nids_csv);
        let _ = call_method(scope, ops, "op_sheet_link_reset", &[csv.into()]);
    }
    let sk = v8_str(scope, "_sheetObj");
    let fl = v8::Boolean::new(scope, false);
    for link in links {
        link.delete(scope, sk.into());
        if initial_parse {
            set_prop(scope, link, "_ditingLinkPending", fl.into());
        }
        prepare_stylesheet_link(scope, global, link.into(), initial_parse, false);
    }
}

pub(crate) fn run_shadow_scripts_in_subtree(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Value>,
) {
    let Some(root_o) = as_obj(root) else {
        return;
    };
    let Some(root_nid) = crate::dom_wrapper::dom_node_nid(scope, root_o).filter(|&n| n >= 0) else {
        return;
    };
    let shadow_script_nids: Vec<i32> = crate::dom_direct::with_dom_tree_ref(scope, |h| {
        let dom = &h.0;
        if !dom.has_shadow_roots() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut stack: Vec<(diting_dom::NodeId, bool)> =
            vec![(diting_dom::NodeId(root_nid as u32), false)];
        let mut visited = 0usize;
        while let Some((nid, in_shadow)) = stack.pop() {
            visited += 1;
            if visited > 50_000 {
                break;
            }
            if in_shadow {
                let is_script = dom
                    .with_node(nid, |n| {
                        n.as_element().is_some_and(|name| {
                            str::eq_ignore_ascii_case(&name.local, "script")
                                && (name.ns == diting_dom::diting_html5ever::ns!(html)
                                    || name.ns == diting_dom::diting_html5ever::ns!(svg))
                        })
                    })
                    .unwrap_or(false);
                if is_script {
                    out.push(nid.0 as i32);
                }
            }
            let kids = dom.children(nid);
            for &k in kids.iter().rev() {
                stack.push((k, in_shadow));
            }
            if let Some(sr) = dom.shadow_root(nid) {
                stack.push((sr, true));
            }
        }
        out
    })
    .unwrap_or_default();
    if shadow_script_nids.is_empty() {
        return;
    }
    let no_csp_v: Local<v8::Value> = v8::Boolean::new(scope, false).into();
    for snid in shadow_script_nids {
        let num_v = v8::Number::new(scope, snid as f64);
        if let Some(script) =
            crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, num_v.into())
            && prop_bool(scope, script, "isConnected")
        {
            maybe_hide_inserted_nonce(scope, script);
            let _ = call_global(
                scope,
                global,
                "__prepareInsertedScript",
                &[script.into(), no_csp_v],
            );
        }
    }
}

pub(crate) fn prepare_inserted_subtree_direct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    root: Local<'_, v8::Value>,
    scan: Local<'_, v8::Object>,
    bits: i32,
    anim_state: Option<Local<'_, v8::Array>>,
    is_elem_known: bool,
) {
    if (bits & 0x001) == 0 || !root.boolean_value(scope) {
        return;
    }
    if (bits & 0x080) != 0 {
        let tv = v8::Boolean::new(scope, true);
        let _ = call_global(
            scope,
            global,
            "__upgradeCustomElementsIn",
            &[root, tv.into(), scan.into()],
        );
    }
    let mut pending_links: Vec<Local<v8::Object>> = Vec::new();
    if (bits & 0x010) != 0 && (bits & 0x008) != 0 {
        let lk =
            v8::String::new_from_one_byte(scope, b"l", v8::NewStringType::Internalized).unwrap();
        if let Some(l_arr) = scan.get(scope, lk.into()).and_then(as_arr) {
            let tr = v8::Boolean::new(scope, true);
            for i in 0..l_arr.length() {
                if let Some(nv) = l_arr.get_index(scope, i) {
                    let num_v = v8::Number::new(scope, nv.number_value(scope).unwrap_or(0.0));
                    if let Some(link) = crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(
                        scope,
                        global,
                        num_v.into(),
                    ) {
                        set_prop(scope, link, "_ditingLinkPending", tr.into());
                        pending_links.push(link);
                    }
                }
            }
        }
    }
    if (bits & 0x008) != 0 {
        let sk =
            v8::String::new_from_one_byte(scope, b"s", v8::NewStringType::Internalized).unwrap();
        if let Some(s_arr) = scan.get(scope, sk.into()).and_then(as_arr) {
            let mut scripts: Vec<Local<v8::Object>> = Vec::new();
            let mut seen: HashSet<i64> = HashSet::new();
            let slen = s_arr.length();
            for i in 0..slen {
                let Some(nv) = s_arr.get_index(scope, i) else {
                    continue;
                };
                let n = nv.number_value(scope).unwrap_or(0.0);
                let num_v = v8::Number::new(scope, n);
                if let Some(script) =
                    crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, num_v.into())
                {
                    let snid = crate::dom_wrapper::dom_node_nid_opt(scope, script)
                        .and_then(|v| v.integer_value(scope))
                        .unwrap_or(0);
                    if seen.insert(snid) {
                        scripts.push(script);
                    }
                }
            }
            let fk = v8::String::new_from_one_byte(scope, b"f", v8::NewStringType::Internalized)
                .unwrap();
            let mut frames: Vec<Local<v8::Object>> = Vec::new();
            if let Some(f_arr) = scan
                .get(scope, fk.into())
                .and_then(as_arr)
                .filter(|a| a.length() > 0)
            {
                let tr = v8::Boolean::new(scope, true);
                for i in 0..f_arr.length() {
                    if let Some(nv) = f_arr.get_index(scope, i) {
                        let num_v = v8::Number::new(scope, nv.number_value(scope).unwrap_or(0.0));
                        if let Some(fr) = crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(
                            scope,
                            global,
                            num_v.into(),
                        ) {
                            set_prop(scope, fr, "_ditingIframePending", tr.into());
                            frames.push(fr);
                        }
                    }
                }
            }
            let fl = v8::Boolean::new(scope, false);
            let no_csp_fast = scripts.len() == 1 && (bits & 0x10000) == 0;
            let no_csp_v: Local<v8::Value> = v8::Boolean::new(scope, no_csp_fast).into();
            let interleaved_sc = as_obj(root)
                .and_then(|ro| crate::dom_wrapper::dom_node_nid(scope, ro).filter(|&n| n >= 0))
                .is_some_and(|rnid| {
                    crate::webidl::html::html_selectedcontent::run_interleaved_post_connect(
                        scope, global, rnid, &scripts, &frames, no_csp_v,
                    )
                });
            if !interleaved_sc {
                for script in scripts {
                    if !frames.is_empty() {
                        for &fr in &frames {
                            let precedes =
                                call_method(scope, fr, "compareDocumentPosition", &[script.into()])
                                    .and_then(|v| v.int32_value(scope))
                                    .is_some_and(|p| (p & 4) != 0);
                            if precedes {
                                set_prop(scope, fr, "_ditingIframePending", fl.into());
                            }
                        }
                    }
                    if prop_bool(scope, script, "isConnected") {
                        maybe_hide_inserted_nonce(scope, script);
                        let _ = call_global(
                            scope,
                            global,
                            "__prepareInsertedScript",
                            &[script.into(), no_csp_v],
                        );
                    }
                }
            }
            for fr in frames {
                set_prop(scope, fr, "_ditingIframePending", fl.into());
            }
        }
    } else if (bits & 0x20000) != 0
        && let Some(ro) = as_obj(root)
    {
        crate::webidl::html::html_selectedcontent::run_post_connect_subtree_sc(scope, global, ro);
    }
    // DOM §4.2.4: post-connection steps also run for descendants inside
    // shadow trees attached to newly-connected elements (shadow-including tree).
    run_shadow_scripts_in_subtree(scope, global, root);
    if !pending_links.is_empty() {
        let fl = v8::Boolean::new(scope, false);
        for link in pending_links {
            set_prop(scope, link, "_ditingLinkPending", fl.into());
        }
    }
    if (bits & 0x010) != 0 {
        let lk =
            v8::String::new_from_one_byte(scope, b"l", v8::NewStringType::Internalized).unwrap();
        if let Some(l_arr) = scan
            .get(scope, lk.into())
            .and_then(as_arr)
            .filter(|a| a.length() > 0)
        {
            prepare_stylesheet_links_in(scope, global, root, true, l_arr.into(), false);
        }
    }
    if (bits & 0x020) != 0 {
        let yk =
            v8::String::new_from_one_byte(scope, b"y", v8::NewStringType::Internalized).unwrap();
        if let Some(y_arr) = scan
            .get(scope, yk.into())
            .and_then(as_arr)
            .filter(|a| a.length() > 0)
        {
            prepare_styles_in(scope, global, root, true, y_arr.into());
        }
    }
    maybe_prepare_object_or_embed(scope, global, root);
    if let Some(root_o) = as_obj(root) {
        maybe_hide_inserted_nonce(scope, root_o);
    }
    crate::webidl::anim::anim_lifecycle::schedule_anim_insert_direct(
        scope,
        global,
        anim_state,
        root,
        is_elem_known,
    );
}

webidl_cb!(fn cb_prepare_inserted_subtree(scope, args) -> Option<()> {
    let root = args.get(0);
    if !root.boolean_value(scope) {
        return None;
    }
    let scan = as_obj(args.get(1))?;
    let s_arr = prop_arr(scope, scan, "s")?;
    let conn = prop_bool(scope, scan, "c");
    if !conn {
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let tv = v8::Boolean::new(scope, true);
    let _ = call_global(
        scope,
        global,
        "__upgradeCustomElementsIn",
        &[root, tv.into(), scan.into()],
    );

    let mut scripts: Vec<Local<v8::Object>> = Vec::new();
    let mut seen: HashSet<i64> = HashSet::new();
    let slen = s_arr.length();
    for i in 0..slen {
        let Some(nv) = s_arr.get_index(scope, i) else {
            continue;
        };
        let n = nv.number_value(scope).unwrap_or(0.0);
        let num_v = v8::Number::new(scope, n);
        if let Some(script) =
            crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, num_v.into())
        {
            let snid = crate::dom_wrapper::dom_node_nid_opt(scope, script)
                .and_then(|v| v.integer_value(scope))
                .unwrap_or(0);
            if seen.insert(snid) {
                scripts.push(script);
            }
        }
    }
    for script in scripts {
        if prop_bool(scope, script, "isConnected") {
            let _ = call_global(scope, global, "__prepareInsertedScript", &[script.into()]);
        }
    }
    if let Some(l_arr) = prop_arr(scope, scan, "l")
        && l_arr.length() > 0 {
            prepare_stylesheet_links_in(scope, global, root, conn, l_arr.into(), false);
        }
    if let Some(y_arr) = prop_arr(scope, scan, "y")
        && y_arr.length() > 0 {
            prepare_styles_in(scope, global, root, conn, y_arr.into());
        }
    let _ = call_global(scope, global, "_scheduleAnimationCheck", &[root, tv.into()]);
});

webidl_cb!(fn cb_prepare_inserted_styles_in(scope, global, args) {
    let conn = args.get(1).boolean_value(scope);
    prepare_styles_in(scope, global, args.get(0), conn, args.get(2));
});

webidl_cb!(fn cb_prepare_inserted_stylesheet_links_in(scope, global, args) {
    let conn = args.get(1).boolean_value(scope);
    prepare_stylesheet_links_in(scope, global, args.get(0), conn, args.get(2), false);
});

webidl_cb!(fn cb_prepare_inserted_stylesheet_link(scope, global, args) {
    prepare_stylesheet_link(scope, global, args.get(0), false, true);
});

webidl_cb!(fn cb_prepare_initial_stylesheets(scope, global, _) -> Option<()> {
    let root = prop_obj(scope, global, "document")
        .and_then(|d| get_prop(scope, d, "documentElement"))
        .and_then(as_obj)?;
    let nid = crate::dom_wrapper::dom_node_nid_val(scope, root);
    let scan = call_global(scope, global, "_scanSubtree", &[nid])
        .and_then(as_obj)
        .filter(|o| get_prop(scope, *o, "s").is_some_and(|v| v.is_array()));
    let empty_y: Local<v8::Value> = v8::Array::new(scope, 0).into();
    let empty_l: Local<v8::Value> = v8::Array::new(scope, 0).into();
    let y_list = scan
        .and_then(|s| get_prop(scope, s, "y"))
        .unwrap_or(empty_y);
    let l_list = scan
        .and_then(|s| get_prop(scope, s, "l"))
        .unwrap_or(empty_l);
    prepare_styles_in(scope, global, root.into(), true, y_list);
    prepare_stylesheet_links_in(scope, global, root.into(), true, l_list, true);
});

webidl_cb!(fn cb_fire_parser_script_event(scope, global, args) -> Option<()> {
    let nid = args.get(0).number_value(scope).unwrap_or(0.0);
    let nv = v8::Number::new(scope, nid);
    let el = crate::webidl::dom::dom_wrap_sel::wrap_el_val_fast(scope, global, nv.into())?;
    let ev_type = args.get(1).to_rust_string_lossy(scope);
    let with_anchor = args.length() >= 3 && args.get(2).boolean_value(scope);
    let prev_anchor = if with_anchor {
        let prev = crate::webidl::core::v8_util::priv_get(scope, global, b"diting#g:parserWriteAnchor");
        let iv = v8::Integer::new(scope, nid as i32);
        crate::webidl::core::v8_util::priv_set(scope, global, b"diting#g:parserWriteAnchor", iv.into());
        Some(prev)
    } else {
        None
    };
    fire_link_event(scope, global, el, &ev_type);
    if let Some(prev) = prev_anchor {
        match prev {
            Some(v) => crate::webidl::core::v8_util::priv_set(
                scope,
                global,
                b"diting#g:parserWriteAnchor",
                v,
            ),
            None => crate::webidl::core::v8_util::priv_delete(
                scope,
                global,
                b"diting#g:parserWriteAnchor",
            ),
        }
    }
});

pub fn install_insertion_prep(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let f_sub = make_native_fn(
        scope,
        cb_prepare_inserted_subtree,
        "__prepareInsertedSubtree",
        2,
        None,
    )
    .unwrap();
    let f_st = make_native_fn(
        scope,
        cb_prepare_inserted_styles_in,
        "__prepareInsertedStylesIn",
        3,
        None,
    )
    .unwrap();
    let f_lks = make_native_fn(
        scope,
        cb_prepare_inserted_stylesheet_links_in,
        "__prepareInsertedStylesheetLinksIn",
        3,
        None,
    )
    .unwrap();
    let f_lk = make_native_fn(
        scope,
        cb_prepare_inserted_stylesheet_link,
        "__prepareInsertedStylesheetLink",
        1,
        None,
    )
    .unwrap();
    let f_init = make_native_fn(
        scope,
        cb_prepare_initial_stylesheets,
        "__prepareInitialStylesheets",
        0,
        None,
    )
    .unwrap();
    let f_ps = make_native_fn(scope, cb_fire_parser_script_event, "", 2, None).unwrap();

    set_prop(scope, global, "__fireParserScriptEvent", f_ps.into());
    install_hidden_val(scope, global, "__prepareInitialStylesheets", f_init.into());
    install_hidden_val(scope, global, "__prepareInsertedStylesIn", f_st.into());
    install_hidden_val(
        scope,
        global,
        "__prepareInsertedStylesheetLink",
        f_lk.into(),
    );
    install_hidden_val(
        scope,
        global,
        "__prepareInsertedStylesheetLinksIn",
        f_lks.into(),
    );
    install_hidden_val(scope, global, "__prepareInsertedSubtree", f_sub.into());

    // Override `Document` and `ShadowRoot` hit-testing with strict half-open
    // viewport bounds, root-last `documentElement`, and DOM shadow retargeting.
    if let Some((_, dp)) = svg_proto(scope, global, "Document") {
        let m0 = v8::Integer::new(scope, 0);
        let m1 = v8::Integer::new(scope, 1);
        svg_dmth(
            scope,
            dp,
            "elementFromPoint",
            2,
            cb_doc_or_sr_from_point,
            Some(m0.into()),
        );
        svg_dmth(
            scope,
            dp,
            "elementsFromPoint",
            2,
            cb_doc_or_sr_from_point,
            Some(m1.into()),
        );
    }
    if let Some((_, sp)) = svg_proto(scope, global, "ShadowRoot") {
        let m2 = v8::Integer::new(scope, 2);
        let m3 = v8::Integer::new(scope, 3);
        svg_dmth(
            scope,
            sp,
            "elementFromPoint",
            2,
            cb_doc_or_sr_from_point,
            Some(m2.into()),
        );
        svg_dmth(
            scope,
            sp,
            "elementsFromPoint",
            2,
            cb_doc_or_sr_from_point,
            Some(m3.into()),
        );
    }
}
