//! Stylesheet `<link>` fetch settlement/rejection callbacks split out of
//! [`super::domhit_prep`].

use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_bool, idx_obj, idx_str, idx_str_lossy, prop_bool, prop_f64, prop_obj,
    prop_str, set_prop_bool, webidl_cb,
};

use super::domhit_prep::{
    evict_script_preload, fire_link_event, is_stale_link_load, report_sheet_error,
};
use super::domhit_subres::{boot_doc_css_resources_for_link, start_dynamic_link_imports};
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, v8_str};

webidl_cb!(pub(super) fn cb_sheet_fetch_settled(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let link = idx_obj(scope, ctx, 0)?;
    let abs = idx_str_lossy(scope, ctx, 1).unwrap_or_default();
    let preload_key = idx_str(scope, ctx, 7).unwrap_or_default();
    evict_script_preload(scope, global, &preload_key);
    let t0 = ctx
        .get_index(scope, 2)
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let _is_sheet = idx_bool(scope, ctx, 3);
    let cache_as_sheet = idx_bool(scope, ctx, 4);
    let integrity = idx_str_lossy(scope, ctx, 5).unwrap_or_default();
    let has_co = idx_bool(scope, ctx, 6);
    let preload_key = idx_str(scope, ctx, 7).unwrap_or_default();

    let track_settle = ctx
        .get_index(scope, 8)
        .is_none_or(|v| v.boolean_value(scope));
    if track_settle {
        if let Some(ops) = prop_obj(scope, global, "_OPS") {
            let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
        }
    }
    let is_rb = idx_bool(scope, ctx, 10);
    if is_rb {
        crate::webidl::perf::perf_api::bump_render_blockers(scope, global, -1);
    }
    let expected_gen = ctx
        .get_index(scope, 9)
        .filter(|v| v.is_int32())
        .and_then(|v| v.int32_value(scope));
    let is_reused_sheet = idx_bool(scope, ctx, 12);
    let stale = is_stale_link_load(scope, link, expected_gen);

    let Some(parsed) = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0)) else {
        evict_script_preload(scope, global, &preload_key);
        if !stale {
            report_sheet_error(scope, global, link, &abs, "Invalid JSON response");
        }
        return None;
    };

    let abs_v = v8_str(scope, &abs);
    let (tp, po, ph) = crate::webidl::perf::perf_rt::owner_rt_context(scope, global, link);
    if !is_reused_sheet {
        let is_mp = idx_bool(scope, ctx, 11);
        let init_v = v8_str(scope, if is_mp { "other" } else { "link" });
        let opts = v8::Object::new(scope);
        set_prop_bool(scope, opts, "renderBlocking", is_rb);
        crate::webidl::perf::perf_rt::apply_owner_rt_opts(scope, opts, tp, &po, &ph);
        {
            v8::tc_scope!(let tc, scope);
            let _ = call_global(
                tc,
                global,
                "__recordFetchTiming",
                &[t0, abs_v.into(), init_v.into(), parsed.into(), opts.into()],
            );
        }
    }
    if stale {
        let st_ok = (200.0..=299.0).contains(&prop_f64(scope, parsed, "status").unwrap_or(0.0));
        if cache_as_sheet && st_ok {
            if let Some(body) = get_prop(scope, parsed, "body").filter(|v| !v.is_null_or_undefined())
            {
                let body_s = body.to_rust_string_lossy(scope);
                crate::document::ext_sheet_put(scope, &abs, &body_s);
                if let Some(map) = prop_obj(scope, global, "_extSheetsMap") {
                    map.set(scope, abs_v.into(), body);
                }
            }
        }
        return None;
    }

    let status = prop_f64(scope, parsed, "status").unwrap_or(0.0);
    if !(200.0..=299.0).contains(&status) {
        evict_script_preload(scope, global, &preload_key);
        if cache_as_sheet {
            let rk = format!("\u{0}rejected_sheet:{abs}");
            crate::document::ext_sheet_put(scope, &rk, "1");
            if let Some(map) = prop_obj(scope, global, "_extSheetsMap") {
                let rkv = v8_str(scope, &rk);
                let one = v8_str(scope, "1");
                let _ = map.set(scope, rkv.into(), one.into());
            }
        }
        set_prop_bool(scope, link, "_ditingLinkPending", false);
        let why = get_prop(scope, parsed, "error")
            .filter(|v| v.boolean_value(scope))
            .or_else(|| get_prop(scope, parsed, "corsError").filter(|v| v.boolean_value(scope)))
            .map(|v| v.to_rust_string_lossy(scope));
        let msg = match why {
            Some(w) if !w.is_empty() => format!("HTTP {}: {w}", status as i64),
            _ => format!("HTTP {}", status as i64),
        };
        report_sheet_error(scope, global, link, &abs, &msg);
        return None;
    }

    let mut sheet_origin_clean = true;
    if cache_as_sheet {
        if let Some(hdrs) = prop_obj(scope, parsed, "headers") {
            let ct_raw = get_prop(scope, hdrs, "content-type")
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(scope))
                .unwrap_or_default();
            let essence = ct_raw
                .split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            let nosniff = get_prop(scope, hdrs, "x-content-type-options")
                .filter(|v| !v.is_null_or_undefined())
                .is_some_and(|v| {
                    v.to_rust_string_lossy(scope)
                        .trim()
                        .eq_ignore_ascii_case("nosniff")
                });
            let is_quirks = prop_obj(scope, global, "document").is_some_and(|d| {
                get_prop(scope, d, "doctype").is_none_or(|dt| dt.is_null_or_undefined())
                    || get_prop(scope, d, "compatMode")
                        .is_some_and(|v| v.to_rust_string_lossy(scope) == "BackCompat")
            });
            let cors_tainted = prop_bool(scope, parsed, "corsTainted");
            let same_origin = if abs
                .as_bytes()
                .get(..5)
                .is_some_and(|p| p.eq_ignore_ascii_case(b"data:"))
            {
                true
            } else if cors_tainted {
                false
            } else {
                let final_u = prop_str(scope, parsed, "final_url").unwrap_or_else(|| abs.clone());
                let doc_orig = if !po.is_empty() {
                    po.clone()
                } else {
                    prop_obj(scope, global, "location")
                        .and_then(|l| get_prop(scope, l, "origin"))
                        .filter(|v| v.is_string())
                        .map(|v| v.to_rust_string_lossy(scope))
                        .unwrap_or_default()
                };
                match (url::Url::parse(&abs), url::Url::parse(&final_u)) {
                    (Ok(req), Ok(fin)) => {
                        !doc_orig.is_empty()
                            && req.origin().ascii_serialization() == doc_orig
                            && fin.origin().ascii_serialization() == doc_orig
                    }
                    _ => false,
                }
            };
            sheet_origin_clean = same_origin || has_co;
            let mime_ok = if nosniff {
                essence == "text/css"
            } else if essence.is_empty()
                || essence == "text/css"
                || essence == "application/unknown"
                || essence == "unknown/unknown"
            {
                true
            } else {
                is_quirks && same_origin
            };
            if !mime_ok {
                set_prop_bool(scope, link, "_ditingLinkPending", false);
                report_sheet_error(
                    scope,
                    global,
                    link,
                    &abs,
                    &format!("Refused to apply stylesheet from {abs}: MIME type ({ct_raw}) is not text/css"),
                );
                return None;
            }
            if !sheet_origin_clean {
                let dk = format!("\u{0}dirty_sheet:{abs}");
                crate::document::ext_sheet_put(scope, &dk, "1");
                if let Some(map) = prop_obj(scope, global, "_extSheetsMap") {
                    let dkv = v8_str(scope, &dk);
                    let one = v8_str(scope, "1");
                    let _ = map.set(scope, dkv.into(), one.into());
                }
            }
        }
        if !integrity.trim().is_empty() {
            let cors_tainted = prop_bool(scope, parsed, "corsTainted");
            if cors_tainted && !has_co {
                report_sheet_error(
                    scope,
                    global,
                    link,
                    &abs,
                    "Subresource Integrity requires CORS ('crossorigin' attribute) for cross-origin stylesheets",
                );
                return None;
            }
            let (payload_v, is_b64) = if let Some(b64) =
                get_prop(scope, parsed, "bodyBase64").filter(|v| v.is_string())
            {
                (b64, true)
            } else {
                (
                    get_prop(scope, parsed, "body").unwrap_or_else(|| v8_str(scope, "").into()),
                    false,
                )
            };
            let sri_ok = prop_obj(scope, global, "_OPS")
                .and_then(|ops| {
                    let bv = v8::Boolean::new(scope, is_b64);
                    let iv = v8_str(scope, &integrity);
                    call_method(
                        scope,
                        ops,
                        "op_sri_verify",
                        &[payload_v, bv.into(), iv.into()],
                    )
                })
                .is_none_or(|v| v.boolean_value(scope));
            if !sri_ok {
                report_sheet_error(
                    scope,
                    global,
                    link,
                    &abs,
                    "Subresource Integrity check failed",
                );
                return None;
            }
        }
        if let Some(body) = get_prop(scope, parsed, "body").filter(|v| !v.is_null_or_undefined()) {
            let body_s = body
                .to_string(scope)
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_default();
            crate::document::ext_sheet_put(scope, &abs, &body_s);
            if let Some(map) = prop_obj(scope, global, "_extSheetsMap") {
                map.set(scope, abs_v.into(), body);
            }
            let has_font_face = {
                let b = body_s.as_bytes();
                let mut i = 0usize;
                let mut found = false;
                while i + 10 <= b.len() {
                    let Some(rel) = b[i..].iter().position(|&c| c == b'@') else {
                        break;
                    };
                    let pos = i + rel;
                    if pos + 10 <= b.len() && b[pos..pos + 10].eq_ignore_ascii_case(b"@font-face") {
                        found = true;
                        break;
                    }
                    i = pos + 1;
                }
                found
            };
            if has_font_face {
                if let Some(owner_doc) = prop_obj(scope, link, "ownerDocument")
                    .or_else(|| prop_obj(scope, global, "document"))
                {
                    crate::webidl::cssom::fontfaceset_api::trigger_demand_font_loads_for_doc(
                        scope, global, owner_doc,
                    );
                }
            }
            if start_dynamic_link_imports(
                scope,
                global,
                link,
                &abs,
                &body_s,
                sheet_origin_clean,
                is_rb,
            ) || boot_doc_css_resources_for_link(scope, global, link)
            {
                return None;
            }
        }
    }
    set_prop_bool(scope, link, "_ditingLinkPending", false);
    fire_link_event(scope, global, link, "load");
});

webidl_cb!(pub(super) fn cb_sheet_fetch_rejected(scope, global, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let link = idx_obj(scope, ctx, 0)?;
    let abs = idx_str_lossy(scope, ctx, 1).unwrap_or_default();
    let preload_key = idx_str(scope, ctx, 7).unwrap_or_default();
    evict_script_preload(scope, global, &preload_key);
    let track_settle = ctx
        .get_index(scope, 8)
        .is_none_or(|v| v.boolean_value(scope));
    if track_settle {
        if let Some(ops) = prop_obj(scope, global, "_OPS") {
            let _ = call_method(scope, ops, "op_dyn_script_fetch_end", &[]);
        }
    }
    if idx_bool(scope, ctx, 10) {
        crate::webidl::perf::perf_api::bump_render_blockers(scope, global, -1);
    }
    let expected_gen = ctx
        .get_index(scope, 9)
        .filter(|v| v.is_int32())
        .and_then(|v| v.int32_value(scope));
    if is_stale_link_load(scope, link, expected_gen) {
        return None;
    }
    let err = args.get(0);
    let msg = as_obj(err)
        .and_then(|o| get_prop(scope, o, "message"))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_else(|| err.to_rust_string_lossy(scope));
    set_prop_bool(scope, link, "_ditingLinkPending", false);
    report_sheet_error(scope, global, link, &abs, &msg);
});
