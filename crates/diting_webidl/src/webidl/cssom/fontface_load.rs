//! Native `FontFace` async loader and `FontFaceSet` sync helpers (replaces
//! `FONT_HELPERS_JS` `v8::Script::compile` in `fontface_api.rs`).

use super::fontface_api::{PRIV_FF_ST, call_font_validate};
use crate::webidl::core::convert::new_dom_exception;
use crate::webidl::core::v8_util::{
    as_arr, as_obj, as_set, idx_arr, idx_i32, idx_obj, idx_str_lossy, idx_u32, istr,
    priv_get_val_obj, prop_f64, prop_fn, prop_obj, webidl_cb,
};
use crate::webidl::core::value_families::call_method;
use crate::webidl::fetch::blob_form::{get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::make_native_fn;
use std::sync::atomic::{AtomicU64, Ordering};
use v8::Local;

// Async loader state array `ast`:
// [0] face (FontFace Object)
// [1] st (FontFace state Object)
// [2] sources (Array of [kind, raw])
// [3] idx (u32 current index)
// [4] resolved_url (String)
// [5] sw_resp (Response Object | undefined)
// [6] sw_b64 (String | undefined)
const AST_FACE: u32 = 0;
const AST_ST: u32 = 1;
const AST_SOURCES: u32 = 2;
const AST_IDX: u32 = 3;
const AST_URL: u32 = 4;
const AST_SW_RESP: u32 = 5;
const AST_SW_B64: u32 = 6;
const AST_T0: u32 = 7;

static FALLBACK_FACE_SEQ: AtomicU64 = AtomicU64::new(1);

crate::webidl::core::v8_util::ext_refs!(pub(crate) EXTERNAL_REFS =>
    cb_ff_async_step, cb_ff_hdr_collect,
);

pub(crate) fn next_face_id(scope: &v8::PinScope<'_, '_>) -> u64 {
    if let Some(realm) = crate::realm_state::realm_from_scope(scope) {
        let cur = realm.font_face_seq.get().max(1);
        realm.font_face_seq.set(cur.saturating_add(1));
        return cur;
    }
    FALLBACK_FACE_SEQ.fetch_add(1, Ordering::Relaxed)
}

fn doc_nid_of_doc(scope: &mut v8::PinScope<'_, '_>, doc_val: Local<'_, v8::Value>) -> u32 {
    let Some(doc) = as_obj(doc_val) else {
        return 0;
    };
    let Some(root) = prop_obj(scope, doc, "_root") else {
        return 0;
    };
    crate::dom_wrapper::dom_node_nid_opt(scope, root)
        .and_then(|v| v.int32_value(scope))
        .filter(|&n| n > 0)
        .map(|n| n as u32)
        .unwrap_or(0)
}

pub(crate) fn sync_ffs_native(scope: &mut v8::PinScope<'_, '_>, ffs_st: Local<'_, v8::Object>) {
    v8::tc_scope!(let tc, scope);
    let mut faces: Vec<crate::layout_host::DomSyncedFontFace> = Vec::new();

    let mut push_face =
        |tc: &mut v8::PinScope<'_, '_>, f: Local<'_, v8::Value>, is_manual: bool| {
            let Some(fst) = priv_get_val_obj(tc, f, PRIV_FF_ST) else {
                return;
            };
            let status = get_prop(tc, fst, "status")
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_default();
            if status != "loaded" {
                return;
            }
            let Some(d) = prop_obj(tc, fst, "desc") else {
                return;
            };
            let Some(id) = get_prop(tc, fst, "id")
                .and_then(|v| v.number_value(tc))
                .filter(|n| n.is_finite() && *n >= 0.0)
                .map(|n| n as u64)
            else {
                return;
            };
            let css_key = if is_manual {
                None
            } else {
                get_prop(tc, fst, "cssKey")
                    .filter(|v| v.boolean_value(tc))
                    .map(|v| v.to_rust_string_lossy(tc))
                    .filter(|s| !s.is_empty())
            };
            let family = get_prop(tc, fst, "family")
                .filter(|v| !v.is_null_or_undefined())
                .map(|v| v.to_rust_string_lossy(tc))
                .unwrap_or_default();
            let desc_str = |tc: &mut v8::PinScope<'_, '_>, key: &str, default: &str| -> String {
                get_prop(tc, d, key)
                    .filter(|v| !v.is_null_or_undefined())
                    .map(|v| v.to_rust_string_lossy(tc))
                    .unwrap_or_else(|| default.to_string())
            };
            faces.push(crate::layout_host::DomSyncedFontFace {
                id,
                css_key,
                family,
                weight: desc_str(tc, "weight", "normal"),
                stretch: desc_str(tc, "stretch", "normal"),
                style: desc_str(tc, "style", "normal"),
                unicode_range: desc_str(tc, "unicodeRange", "U+0-10FFFF"),
                is_manual,
            });
        };

    if let Some(css_list) = get_prop(tc, ffs_st, "cssList").and_then(as_arr) {
        for i in 0..css_list.length() {
            if let Some(f) = css_list.get_index(tc, i) {
                push_face(tc, f, false);
            }
        }
    }
    if let Some(faces_v) = get_prop(tc, ffs_st, "faces") {
        if let Some(faces_set) = as_set(faces_v) {
            let arr = faces_set.as_array(tc);
            for i in 0..arr.length() {
                if let Some(f) = arr.get_index(tc, i) {
                    push_face(tc, f, true);
                }
            }
        } else if let Some(arr) = as_arr(faces_v) {
            for i in 0..arr.length() {
                if let Some(f) = arr.get_index(tc, i) {
                    push_face(tc, f, true);
                }
            }
        }
    }

    let doc_nid = get_prop(tc, ffs_st, "doc")
        .map(|d| doc_nid_of_doc(tc, d))
        .unwrap_or(0);
    let _ = crate::layout_host::with_layout_host_ref(tc, |h| h.font_sync(doc_nid, faces));
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

pub(crate) fn sync_owners_native(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) {
    v8::tc_scope!(let tc, scope);
    if let Some(owners_v) = get_prop(tc, st, "owners")
        && let Some(set) = as_set(owners_v)
    {
        let arr = set.as_array(tc);
        for i in 0..arr.length() {
            if let Some(ffs_st) = idx_obj(tc, arr, i) {
                sync_ffs_native(tc, ffs_st);
            }
        }
    }
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

fn owner_doc_rt_context<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) -> (Option<Local<'s, v8::Object>>, String, String) {
    let win = get_prop(scope, st, "owners")
        .and_then(as_set)
        .and_then(|set| {
            let arr = set.as_array(scope);
            (arr.length() > 0).then(|| idx_obj(scope, arr, 0)).flatten()
        })
        .and_then(|ffs_st| prop_obj(scope, ffs_st, "doc"))
        .and_then(|doc| prop_obj(scope, doc, "defaultView"))
        .unwrap_or_else(|| Local::new(scope, global));
    let target_perf = prop_obj(scope, win, "performance");
    let loc = prop_obj(scope, win, "location");
    let page_href = loc
        .and_then(|l| get_prop(scope, l, "href"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default();
    let page_origin = loc
        .and_then(|l| get_prop(scope, l, "origin"))
        .filter(|v| v.boolean_value(scope))
        .map(|v| v.to_rust_string_lossy(scope))
        .filter(|s| !s.is_empty() && s != "undefined")
        .unwrap_or_default();
    (target_perf, page_origin, page_href)
}

fn record_font_rt(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ast: Local<'_, v8::Array>,
    st: Local<'_, v8::Object>,
    resolved: &str,
    parsed_val: Local<'_, v8::Value>,
) {
    if resolved.is_empty() || resolved.starts_with("data:") {
        return;
    }
    if get_prop(scope, st, "originClean").is_some_and(|v| v.is_boolean() && !v.boolean_value(scope))
    {
        return;
    }
    let t0 = ast
        .get_index(scope, AST_T0)
        .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
    let rv_u = v8_str(scope, resolved);
    let init_v = v8_str(scope, "css");
    let (target_perf, page_origin, page_href) = owner_doc_rt_context(scope, global, st);
    let opts = v8::Object::new(scope);
    if let Some(tp) = target_perf {
        set_prop(scope, opts, "targetPerf", tp.into());
    }
    if !page_origin.is_empty() {
        let po = v8_str(scope, &page_origin);
        set_prop(scope, opts, "pageOrigin", po.into());
    }
    if !page_href.is_empty() {
        let ph = v8_str(scope, &page_href);
        set_prop(scope, opts, "pageHref", ph.into());
    }
    if get_prop(scope, st, "cssKey").is_some_and(|v| v.boolean_value(scope))
        && let Some(base_s) = get_prop(scope, st, "baseUrl")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
        && crate::webidl::perf::initiator_url::is_http_url(&base_s)
    {
        let iu = v8_str(scope, &base_s);
        set_prop(scope, opts, "initiatorUrl", iu.into());
    }
    v8::tc_scope!(let tc, scope);
    let _ = crate::webidl::fetch::blob_form::call_global(
        tc,
        global,
        "__recordFetchTiming",
        &[t0, rv_u.into(), init_v.into(), parsed_val, opts.into()],
    );
    if tc.has_caught() {
        diting_runtime::tc_reset_safe!(tc);
    }
}

fn finish_loaded(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    face: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) {
    let lv = istr(scope, b"loaded");
    set_prop(scope, st, "status", lv.into());
    sync_owners_native(scope, st);
    super::fontfaceset_api::sync_owners_ready_state(scope, global, st);
    if let Some(res_fn) = prop_fn(scope, st, "resolve") {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = res_fn.call(scope, undef, &[face.into()]);
    }
}

fn finish_error(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) {
    let ev = istr(scope, b"error");
    set_prop(scope, st, "status", ev.into());
    super::fontfaceset_api::sync_owners_ready_state(scope, global, st);
    let err = new_dom_exception(scope, "A network error occurred.", "NetworkError");
    if let Some(rej_fn) = prop_fn(scope, st, "reject") {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = rej_fn.call(scope, undef, &[err]);
    }
}

fn mk_step_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    ast: Local<'_, v8::Array>,
    phase: i32,
) -> Option<Local<'s, v8::Function>> {
    let cfg = v8::Array::new(scope, 2);
    cfg.set_index(scope, 0, ast.into());
    cfg.set_index(scope, 1, v8::Integer::new(scope, phase).into());
    make_native_fn(scope, cb_ff_async_step, "", 1, Some(cfg.into()))
}

fn array_buffer_to_base64(val: Local<'_, v8::Value>) -> String {
    crate::webidl::core::v8_util::bytes_from_buffer_source(val)
        .map(|b| crate::webidl::core::b64::encode_std(&b))
        .unwrap_or_default()
}

fn call_op_fetch_font<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    url: &str,
    method: &str,
    headers_json: &str,
    body: &str,
    origin: &str,
) -> Option<Local<'s, v8::Promise>> {
    let ops = prop_obj(scope, global, "_OPS")?;
    let u = v8_str(scope, url);
    let m = v8_str(scope, method);
    let h = v8_str(scope, headers_json);
    let b = v8_str(scope, body);
    let o = v8_str(scope, origin);
    let mode = istr(scope, b"cors");
    let creds = istr(scope, b"same-origin");
    let client = v8_str(scope, "\0about:client");
    let pr = call_method(
        scope,
        ops,
        "op_fetch_url",
        &[
            u.into(),
            m.into(),
            h.into(),
            b.into(),
            o.into(),
            mode.into(),
            creds.into(),
            client.into(),
        ],
    )?;
    Local::<v8::Promise>::try_from(pr).ok()
}

fn font_owner_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    get_prop(scope, st, "owners")
        .and_then(as_set)
        .and_then(|set| {
            let arr = set.as_array(scope);
            (arr.length() > 0).then(|| idx_obj(scope, arr, 0)).flatten()
        })
        .and_then(|ffs_st| prop_obj(scope, ffs_st, "doc"))
        .or_else(|| prop_obj(scope, global, "document"))
}

pub(super) fn check_font_face_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    font_url: &str,
) -> bool {
    if let Some(doc) = font_owner_doc(scope, global, st)
        && prop_obj(scope, doc, "_iframeEl").is_some()
    {
        return crate::webidl::security::csp_report::check_iframe_subresource_csp(
            scope, global, doc, None, "font", font_url,
        );
    }
    let Some(ops) = prop_obj(scope, global, "_OPS") else {
        return true;
    };
    let kv = v8_str(scope, "font");
    let uv = v8_str(scope, font_url);
    let ev = v8_str(scope, "");
    let allowed = call_method(
        scope,
        ops,
        "op_csp_allows_url",
        &[kv.into(), uv.into(), ev.into()],
    )
    .is_none_or(|v| v.boolean_value(scope));
    crate::webidl::security::csp_report::flush_csp_violations_with_target(scope, global, None);
    allowed
}

fn start_fallback_fetch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ast: Local<'_, v8::Array>,
    resolved: &str,
) {
    if let Some((sw_entry, cid)) =
        crate::webidl::worker::service_worker_fetch::sw_entry_for_element_or_incumbent(
            scope, global, None,
        )
        && let Some(sw_pr) =
            crate::webidl::worker::service_worker_fetch::try_dispatch_sw_for_op_fetch(
                scope, global, sw_entry, resolved, "GET", "cors", "font", false, false, &cid,
            )
            .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
        && let (Some(ok_cb), Some(err_cb)) = (mk_step_cb(scope, ast, 4), mk_step_cb(scope, ast, 5))
    {
        let _ = sw_pr.then2(scope, ok_cb, err_cb);
        return;
    }
    let has_ops = prop_obj(scope, global, "_OPS")
        .and_then(|o| prop_fn(scope, o, "op_fetch_url"))
        .is_some();
    if has_ops {
        let origin = idx_obj(scope, ast, AST_ST)
            .map(|st| owner_doc_rt_context(scope, global, st).1)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| {
                prop_obj(scope, global, "location")
                    .and_then(|l| get_prop(scope, l, "origin"))
                    .filter(|v| v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default()
            });
        let is_iframe_font = idx_obj(scope, ast, AST_ST)
            .and_then(|st| font_owner_doc(scope, global, st))
            .is_some_and(|d| prop_obj(scope, d, "_iframeEl").is_some());
        let hdr_json = if is_iframe_font {
            r#"{"__diting_resource_type":"Font","__diting_skip_doc_csp":"1"}"#
        } else {
            r#"{"__diting_resource_type":"Font","__diting_csp_kind":"font"}"#
        };
        if let (Some(pr), Some(ok_cb), Some(err_cb)) = (
            call_op_fetch_font(scope, global, resolved, "GET", hdr_json, "", &origin),
            mk_step_cb(scope, ast, 4),
            mk_step_cb(scope, ast, 8),
        ) {
            let _ = pr.then2(scope, ok_cb, err_cb);
            return;
        }
    } else if let Some(fetch_fn) = prop_fn(scope, global, "fetch") {
        let uv = v8_str(scope, resolved);
        if let (Some(pr), Some(ok_cb), Some(err_cb)) = (
            fetch_fn
                .call(scope, global.into(), &[uv.into()])
                .and_then(|v| Local::<v8::Promise>::try_from(v).ok()),
            mk_step_cb(scope, ast, 5),
            mk_step_cb(scope, ast, 7),
        ) {
            let _ = pr.then2(scope, ok_cb, err_cb);
            return;
        }
    }
    let next_idx = idx_u32(scope, ast, AST_IDX).unwrap_or(0) + 1;
    advance_source_loop(scope, global, ast, next_idx);
}

fn advance_source_loop(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ast: Local<'_, v8::Array>,
    start_idx: u32,
) {
    let (Some(face), Some(st), Some(sources)) = (
        idx_obj(scope, ast, AST_FACE),
        idx_obj(scope, ast, AST_ST),
        idx_arr(scope, ast, AST_SOURCES),
    ) else {
        return;
    };
    let face_id = prop_f64(scope, st, "id").unwrap_or(1.0) as u64;
    let total = sources.length();
    for i in start_idx..total {
        let Some(pair) = idx_arr(scope, sources, i) else {
            continue;
        };
        let kind = idx_str_lossy(scope, pair, 0).unwrap_or_default();
        let raw = idx_str_lossy(scope, pair, 1).unwrap_or_default();
        if kind == "local" {
            let payload = format!("local:{raw}");
            if call_font_validate(scope, global, face_id, &payload) {
                finish_loaded(scope, global, face, st);
                return;
            }
            continue;
        }
        if kind != "url" {
            continue;
        }
        if raw.starts_with("data:") {
            if !check_font_face_csp(scope, global, st, &raw) {
                continue;
            }
            if call_font_validate(scope, global, face_id, &raw) {
                finish_loaded(scope, global, face, st);
                return;
            }
            continue;
        }
        let base = get_prop(scope, st, "baseUrl")
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .or_else(|| {
                prop_obj(scope, global, "document")
                    .and_then(|d| get_prop(scope, d, "baseURI"))
                    .filter(|v| v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
            })
            .or_else(|| {
                prop_obj(scope, global, "location")
                    .and_then(|l| get_prop(scope, l, "href"))
                    .filter(|v| v.boolean_value(scope))
                    .map(|v| v.to_rust_string_lossy(scope))
            })
            .unwrap_or_else(|| "about:blank".to_string());

        let resolved = {
            v8::tc_scope!(let tc, scope);
            let url_ctor = prop_fn(tc, global, "URL");
            let r = url_ctor
                .and_then(|c| {
                    let rv = v8_str(tc, &raw);
                    let bv = v8_str(tc, &base);
                    c.new_instance(tc, &[rv.into(), bv.into()])
                })
                .and_then(|u| get_prop(tc, u, "href"))
                .map(|v| v.to_rust_string_lossy(tc));
            if tc.has_caught() {
                diting_runtime::tc_reset_safe!(tc);
                None
            } else {
                r
            }
        };
        let Some(resolved) = resolved else {
            continue;
        };
        if !check_font_face_csp(scope, global, st, &resolved) {
            continue;
        }

        let idx_v = v8::Integer::new_from_unsigned(scope, i);
        let res_v = v8_str(scope, &resolved);
        ast.set_index(scope, AST_IDX, idx_v.into());
        ast.set_index(scope, AST_URL, res_v.into());
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        ast.set_index(scope, AST_SW_RESP, undef);
        ast.set_index(scope, AST_SW_B64, undef);
        let (owner_perf, _, _) = owner_doc_rt_context(scope, global, st);
        let t0 = owner_perf
            .or_else(|| prop_obj(scope, global, "performance"))
            .and_then(|p| call_method(scope, p, "now", &[]))
            .unwrap_or_else(|| v8::Number::new(scope, 0.0).into());
        ast.set_index(scope, AST_T0, t0);

        if let Some(fetch_fn) = prop_fn(scope, global, "fetch") {
            let init = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            let m_cors = istr(scope, b"cors");
            let c_so = istr(scope, b"same-origin");
            set_prop(scope, init, "__diting_sw_only", tv.into());
            set_prop(scope, init, "mode", m_cors.into());
            set_prop(scope, init, "credentials", c_so.into());
            let uv = v8_str(scope, &resolved);
            let pr_opt = {
                v8::tc_scope!(let tc, scope);
                let p = fetch_fn
                    .call(tc, global.into(), &[uv.into(), init.into()])
                    .and_then(|v| Local::<v8::Promise>::try_from(v).ok());
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                    None
                } else {
                    p
                }
            };
            if let (Some(pr), Some(ok_cb), Some(err_cb)) =
                (pr_opt, mk_step_cb(scope, ast, 0), mk_step_cb(scope, ast, 2))
            {
                let _ = pr.then2(scope, ok_cb, err_cb);
                return;
            }
        }
        start_fallback_fetch(scope, global, ast, &resolved);
        return;
    }
    finish_error(scope, global, st);
}

pub(crate) fn start_async_font_load(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    face: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    sources: Local<'_, v8::Array>,
    start_idx: u32,
) {
    let ast = v8::Array::new(scope, 8);
    ast.set_index(scope, AST_FACE, face.into());
    ast.set_index(scope, AST_ST, st.into());
    ast.set_index(scope, AST_SOURCES, sources.into());
    ast.set_index(
        scope,
        AST_IDX,
        v8::Integer::new_from_unsigned(scope, start_idx).into(),
    );
    advance_source_loop(scope, global, ast, start_idx);
}

webidl_cb!(fn cb_ff_hdr_collect(scope, args) -> Option<()> {
    let hdrs = as_obj(args.data())?;
    let val = args.get(0);
    let key = args.get(1);
    let _ = hdrs.set(scope, key, val);
});

// Phases:
// 0: sw fetch fulfilled(swResp)
// 1: swResp.arrayBuffer() fulfilled(ab)
// 2: sw path rejected -> __DITING_SW_FAIL -> phase 7
// 3: __DITING_SW_RECORD settled -> validate swB64 if 2xx else next
// 4: _OPS.op_fetch_url GET fulfilled(rawRes)
// 5: plain fetch(resolved) fulfilled(resp)
// 6: plain resp.arrayBuffer() fulfilled(ab)
// 7: advance to next source index
webidl_cb!(fn cb_ff_async_step(scope, global, args) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let ast = idx_arr(scope, cfg, 0)?;
    let phase = idx_i32(scope, cfg, 1).unwrap_or(-1);
    let (Some(face), Some(st)) = (
        idx_obj(scope, ast, AST_FACE),
        idx_obj(scope, ast, AST_ST),
    ) else {
        return None;
    };
    let cur_idx = idx_u32(scope, ast, AST_IDX).unwrap_or(0);
    let resolved = idx_str_lossy(scope, ast, AST_URL).unwrap_or_default();
    let face_id = prop_f64(scope, st, "id").unwrap_or(1.0) as u64;

    match phase {
        0 => {
            let resp_v = args.get(0);
            if resp_v.is_null_or_undefined() {
                start_fallback_fetch(scope, global, ast, &resolved);
                return None;
            }
            let Some(resp_obj) = as_obj(resp_v) else {
                advance_source_loop(scope, global, ast, cur_idx + 1);
                return None;
            };
            ast.set_index(scope, AST_SW_RESP, resp_obj.into());
            let ab_p = {
                v8::tc_scope!(let tc, scope);
                let p = call_method(tc, resp_obj, "arrayBuffer", &[])
                    .and_then(|v| Local::<v8::Promise>::try_from(v).ok());
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                    None
                } else {
                    p
                }
            };
            if let (Some(pr), Some(ok_cb), Some(err_cb)) = (
                ab_p,
                mk_step_cb(scope, ast, 1),
                mk_step_cb(scope, ast, 2),
            ) {
                let _ = pr.then2(scope, ok_cb, err_cb);
            } else {
                advance_source_loop(scope, global, ast, cur_idx + 1);
            }
        }
        1 => {
            let sw_b64 = array_buffer_to_base64(args.get(0));
            let b64_v = v8_str(scope, &sw_b64);
            ast.set_index(scope, AST_SW_B64, b64_v.into());
            let sw_resp = idx_obj(scope, ast, AST_SW_RESP);
            let status = sw_resp
                .and_then(|r| prop_f64(scope, r, "status"))
                .filter(|&s| s > 0.0)
                .unwrap_or(200.0);
            let sw_hdrs = v8::Object::new(scope);
            if let Some(hdrs_obj) = sw_resp.and_then(|r| prop_obj(scope, r, "headers"))
                && let Some(collector) =
                    make_native_fn(scope, cb_ff_hdr_collect, "", 2, Some(sw_hdrs.into()))
                {
                    v8::tc_scope!(let tc, scope);
                    let _ = call_method(tc, hdrs_obj, "forEach", &[collector.into()]);
                    if tc.has_caught() {
                        diting_runtime::tc_reset_safe!(tc);
                    }
                }
            let meta = v8::Object::new(scope);
            let font_s = istr(scope, b"Font");
            let status_v = v8::Number::new(scope, status);
            set_prop(scope, meta, "__diting_resource_type", font_s.into());
            set_prop(scope, meta, "__diting_sw_status", status_v.into());
            set_prop(scope, meta, "__diting_sw_headers", sw_hdrs.into());
            let meta_json = v8::json::stringify(scope, meta.into())
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_else(|| r#"{"__diting_resource_type":"Font"}"#.to_string());
            if let (Some(pr), Some(next_cb)) = (
                call_op_fetch_font(
                    scope,
                    global,
                    &resolved,
                    "__DITING_SW_RECORD",
                    &meta_json,
                    &sw_b64,
                    "",
                ),
                mk_step_cb(scope, ast, 3),
            ) {
                let _ = pr.then2(scope, next_cb, next_cb);
            } else {
                if (200.0..300.0).contains(&status)
                    && call_font_validate(scope, global, face_id, &sw_b64)
                {
                    finish_loaded(scope, global, face, st);
                    return None;
                }
                advance_source_loop(scope, global, ast, cur_idx + 1);
            }
        }
        2 => {
            if let (Some(pr), Some(next_cb)) = (
                call_op_fetch_font(
                    scope,
                    global,
                    &resolved,
                    "__DITING_SW_FAIL",
                    r#"{"__diting_resource_type":"Font"}"#,
                    "",
                    "",
                ),
                mk_step_cb(scope, ast, 7),
            ) {
                let _ = pr.then2(scope, next_cb, next_cb);
            } else {
                advance_source_loop(scope, global, ast, cur_idx + 1);
            }
        }
        3 => {
            let status = idx_obj(scope, ast, AST_SW_RESP)
                .and_then(|r| prop_f64(scope, r, "status"))
                .unwrap_or(0.0);
            if (200.0..300.0).contains(&status)
                && let Some(b64) = idx_str_lossy(scope, ast, AST_SW_B64)
                    && call_font_validate(scope, global, face_id, &b64) {
                        finish_loaded(scope, global, face, st);
                        return None;
                    }
            advance_source_loop(scope, global, ast, cur_idx + 1);
        }
        4 => {
            let raw_res = args.get(0);
            let parsed_opt = if let Ok(s) = Local::<v8::String>::try_from(raw_res) {
                v8::tc_scope!(let tc, scope);
                let v = v8::json::parse(tc, s).and_then(as_obj);
                if tc.has_caught() {
                    diting_runtime::tc_reset_safe!(tc);
                    None
                } else {
                    v
                }
            } else {
                as_obj(raw_res)
            };
            if let Some(parsed) = parsed_opt {
                record_font_rt(scope, global, ast, st, &resolved, parsed.into());
                let status = prop_f64(scope, parsed, "status").unwrap_or(0.0);
                if (200.0..300.0).contains(&status)
                    && let Some(b64_v) = get_prop(scope, parsed, "bodyBase64")
                        && b64_v.is_string() {
                            let b64 = b64_v.to_rust_string_lossy(scope);
                            if call_font_validate(scope, global, face_id, &b64) {
                                finish_loaded(scope, global, face, st);
                                return None;
                            }
                        }
            } else {
                let fail_o = v8::Object::new(scope);
                let zv = v8::Integer::new(scope, 0);
                set_prop(scope, fail_o, "status", zv.into());
                record_font_rt(scope, global, ast, st, &resolved, fail_o.into());
            }
            advance_source_loop(scope, global, ast, cur_idx + 1);
        }
        5 => {
            if let Some(resp) = as_obj(args.get(0)) {
                let ok = get_prop(scope, resp, "ok").is_some_and(|v| v.boolean_value(scope));
                if ok {
                    let ab_p = {
                        v8::tc_scope!(let tc, scope);
                        let p = call_method(tc, resp, "arrayBuffer", &[])
                            .and_then(|v| Local::<v8::Promise>::try_from(v).ok());
                        if tc.has_caught() {
                            diting_runtime::tc_reset_safe!(tc);
                            None
                        } else {
                            p
                        }
                    };
                    if let (Some(pr), Some(ok_cb), Some(err_cb)) = (
                        ab_p,
                        mk_step_cb(scope, ast, 6),
                        mk_step_cb(scope, ast, 7),
                    ) {
                        let _ = pr.then2(scope, ok_cb, err_cb);
                        return None;
                    }
                }
            }
            advance_source_loop(scope, global, ast, cur_idx + 1);
        }
        6 => {
            let b64 = array_buffer_to_base64(args.get(0));
            if call_font_validate(scope, global, face_id, &b64) {
                finish_loaded(scope, global, face, st);
                return None;
            }
            advance_source_loop(scope, global, ast, cur_idx + 1);
        }
        8 => {
            let fail_o = v8::Object::new(scope);
            let zv = v8::Integer::new(scope, 0);
            set_prop(scope, fail_o, "status", zv.into());
            record_font_rt(scope, global, ast, st, &resolved, fail_o.into());
            advance_source_loop(scope, global, ast, cur_idx + 1);
        }
        _ => {
            advance_source_loop(scope, global, ast, cur_idx + 1);
        }
    }
});
