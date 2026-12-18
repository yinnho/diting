//! Native `FontFace` async loader and `FontFaceSet` sync helpers (replaces
//! `FONT_HELPERS_JS` `v8::Script::compile` in `fontface_api.rs`).

use super::blob_form_d1e::{call_global, get_prop, set_prop, v8_str};
use super::convert::new_dom_exception;
use super::finalize_window::{make_native_fn, wm_get, RawCb};
use super::fontface_api::call_font_validate;
use super::fontface_api::match_css::encode_base64;
use super::v8_util::{
    as_arr, as_obj, as_set, idx_arr, idx_i32, idx_obj, idx_str_lossy, idx_u32, istr, prop_f64,
    prop_fn, prop_obj, webidl_cb,
};
use super::value_families::call_method;
use v8::Local;

// `helpers` array stored in `cfg[1]`:
// [0] seq (i32 counter starting at 1)
// [1] face_wm (WeakMap<FontFace, state>)
const H_SEQ: u32 = 0;
const H_FACE_WM: u32 = 1;

// Async loader state array `ast`:
// [0] helpers (Array)
// [1] face (FontFace Object)
// [2] st (FontFace state Object)
// [3] sources (Array of [kind, raw])
// [4] idx (u32 current index)
// [5] resolved_url (String)
// [6] sw_resp (Response Object | undefined)
// [7] sw_b64 (String | undefined)
const AST_HELPERS: u32 = 0;
const AST_FACE: u32 = 1;
const AST_ST: u32 = 2;
const AST_SOURCES: u32 = 3;
const AST_IDX: u32 = 4;
const AST_URL: u32 = 5;
const AST_SW_RESP: u32 = 6;
const AST_SW_B64: u32 = 7;

pub(super) fn fontface_load_external_refs() -> [RawCb; 2] {
    [cb_ff_async_step, cb_ff_hdr_collect]
}

pub(super) fn new_font_helpers<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    face_wm: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    let arr = v8::Array::new(scope, 2);
    arr.set_index(scope, H_SEQ, v8::Integer::new(scope, 1).into());
    arr.set_index(scope, H_FACE_WM, face_wm.into());
    arr.into()
}

pub(super) fn next_face_id(
    scope: &mut v8::PinScope<'_, '_>,
    helpers: Local<'_, v8::Object>,
) -> u64 {
    let Some(arr) = as_arr(helpers) else {
        return 1;
    };
    let seq = idx_i32(scope, arr, H_SEQ).unwrap_or(1);
    let next_v = v8::Integer::new(scope, seq.saturating_add(1));
    arr.set_index(scope, H_SEQ, next_v.into());
    seq.max(1) as u64
}

fn doc_nid_of_doc(scope: &mut v8::PinScope<'_, '_>, doc_val: Local<'_, v8::Value>) -> u32 {
    let Some(doc) = as_obj(doc_val) else {
        return 0;
    };
    let Some(root) = prop_obj(scope, doc, "_root") else {
        return 0;
    };
    get_prop(scope, root, "_nid")
        .and_then(|v| v.int32_value(scope))
        .filter(|&n| n > 0)
        .map(|n| n as u32)
        .unwrap_or(0)
}

pub(super) fn sync_ffs_native(
    scope: &mut v8::PinScope<'_, '_>,
    helpers: Local<'_, v8::Object>,
    ffs_st: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    let Some(h_arr) = as_arr(helpers) else {
        return;
    };
    let Some(face_wm) = idx_obj(tc, h_arr, H_FACE_WM) else {
        return;
    };
    let out = v8::Array::new(tc, 0);
    let mut out_len = 0u32;

    let mut push_face =
        |tc: &mut v8::PinScope<'_, '_>, f: Local<'_, v8::Value>, is_manual: bool| {
            let Some(fst) = wm_get(tc, face_wm, f).and_then(as_obj) else {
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
            let row = v8::Object::new(tc);
            if let Some(id) = get_prop(tc, fst, "id") {
                set_prop(tc, row, "id", id);
            }
            let css_key: Local<v8::Value> = if is_manual {
                v8_str(tc, "").into()
            } else {
                get_prop(tc, fst, "cssKey")
                    .filter(|v| v.boolean_value(tc))
                    .unwrap_or_else(|| v8_str(tc, "").into())
            };
            set_prop(tc, row, "cssKey", css_key);
            if let Some(fam) = get_prop(tc, fst, "family") {
                set_prop(tc, row, "family", fam);
            }
            for k in ["weight", "stretch", "style", "unicodeRange"] {
                if let Some(v) = get_prop(tc, d, k) {
                    set_prop(tc, row, k, v);
                }
            }
            let mv = v8::Boolean::new(tc, is_manual);
            set_prop(tc, row, "isManual", mv.into());
            let lv = istr(tc, b"loaded");
            set_prop(tc, row, "status", lv.into());
            out.set_index(tc, out_len, row.into());
            out_len += 1;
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
    let global = tc.get_current_context().global(tc);
    if let Some(json_s) = v8::json::stringify(tc, out.into()) {
        let cmd = istr(tc, b"font_sync");
        let nid_s = v8_str(tc, &doc_nid.to_string());
        let _ = call_global(
            tc,
            global,
            "_domRaw",
            &[cmd.into(), nid_s.into(), json_s.into()],
        );
    }
    if tc.has_caught() {
        tc.reset();
    }
}

pub(super) fn sync_owners_native(
    scope: &mut v8::PinScope<'_, '_>,
    helpers: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) {
    v8::tc_scope!(let tc, scope);
    if let Some(owners_v) = get_prop(tc, st, "owners") {
        if let Some(set) = as_set(owners_v) {
            let arr = set.as_array(tc);
            for i in 0..arr.length() {
                if let Some(ffs_st) = idx_obj(tc, arr, i) {
                    sync_ffs_native(tc, helpers, ffs_st);
                }
            }
        }
    }
    if tc.has_caught() {
        tc.reset();
    }
}

fn finish_loaded(
    scope: &mut v8::PinScope<'_, '_>,
    helpers: Local<'_, v8::Object>,
    face: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) {
    let lv = istr(scope, b"loaded");
    set_prop(scope, st, "status", lv.into());
    sync_owners_native(scope, helpers, st);
    if let Some(res_fn) = prop_fn(scope, st, "resolve") {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        let _ = res_fn.call(scope, undef, &[face.into()]);
    }
}

fn finish_error(scope: &mut v8::PinScope<'_, '_>, st: Local<'_, v8::Object>) {
    let ev = istr(scope, b"error");
    set_prop(scope, st, "status", ev.into());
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
    if let Ok(ab) = Local::<v8::ArrayBuffer>::try_from(val) {
        let store = ab.get_backing_store();
        let len = ab.byte_length();
        let mut bytes = Vec::with_capacity(len);
        for i in 0..len {
            bytes.push(store[i].get());
        }
        return encode_base64(&bytes);
    }
    if let Ok(abv) = Local::<v8::ArrayBufferView>::try_from(val) {
        let mut bytes = vec![0u8; abv.byte_length()];
        abv.copy_contents(&mut bytes);
        return encode_base64(&bytes);
    }
    String::new()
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

fn start_fallback_fetch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ast: Local<'_, v8::Array>,
    resolved: &str,
) {
    let has_ops = prop_obj(scope, global, "_OPS")
        .and_then(|o| prop_fn(scope, o, "op_fetch_url"))
        .is_some();
    if has_ops {
        let origin = prop_obj(scope, global, "location")
            .and_then(|l| get_prop(scope, l, "origin"))
            .filter(|v| v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| s != "null")
            .unwrap_or_default();
        if let (Some(pr), Some(ok_cb), Some(err_cb)) = (
            call_op_fetch_font(
                scope,
                global,
                resolved,
                "GET",
                r#"{"__diting_resource_type":"Font"}"#,
                "",
                &origin,
            ),
            mk_step_cb(scope, ast, 4),
            mk_step_cb(scope, ast, 7),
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
    let (Some(helpers), Some(face), Some(st), Some(sources)) = (
        idx_obj(scope, ast, AST_HELPERS),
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
                finish_loaded(scope, helpers, face, st);
                return;
            }
            continue;
        }
        if kind != "url" {
            continue;
        }
        if raw.starts_with("data:") {
            if call_font_validate(scope, global, face_id, &raw) {
                finish_loaded(scope, helpers, face, st);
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
                tc.reset();
                None
            } else {
                r
            }
        };
        let Some(resolved) = resolved else {
            continue;
        };

        let idx_v = v8::Integer::new_from_unsigned(scope, i);
        let res_v = v8_str(scope, &resolved);
        ast.set_index(scope, AST_IDX, idx_v.into());
        ast.set_index(scope, AST_URL, res_v.into());
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        ast.set_index(scope, AST_SW_RESP, undef);
        ast.set_index(scope, AST_SW_B64, undef);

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
                    tc.reset();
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
    finish_error(scope, st);
}

pub(super) fn start_async_font_load(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    helpers: Local<'_, v8::Object>,
    face: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    sources: Local<'_, v8::Array>,
    start_idx: u32,
) {
    let ast = v8::Array::new(scope, 8);
    ast.set_index(scope, AST_HELPERS, helpers.into());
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

webidl_cb!(fn cb_ff_hdr_collect(scope, args) {
    let Some(hdrs) = as_obj(args.data()) else {
        return;
    };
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
webidl_cb!(fn cb_ff_async_step(scope, global, args) {
    let Some(cfg) = as_arr(args.data()) else {
        return;
    };
    let Some(ast) = idx_arr(scope, cfg, 0) else {
        return;
    };
    let phase = idx_i32(scope, cfg, 1).unwrap_or(-1);
    let (Some(helpers), Some(face), Some(st)) = (
        idx_obj(scope, ast, AST_HELPERS),
        idx_obj(scope, ast, AST_FACE),
        idx_obj(scope, ast, AST_ST),
    ) else {
        return;
    };
    let cur_idx = idx_u32(scope, ast, AST_IDX).unwrap_or(0);
    let resolved = idx_str_lossy(scope, ast, AST_URL).unwrap_or_default();
    let face_id = prop_f64(scope, st, "id").unwrap_or(1.0) as u64;

    match phase {
        0 => {
            let resp_v = args.get(0);
            if resp_v.is_null_or_undefined() {
                start_fallback_fetch(scope, global, ast, &resolved);
                return;
            }
            let Some(resp_obj) = as_obj(resp_v) else {
                advance_source_loop(scope, global, ast, cur_idx + 1);
                return;
            };
            ast.set_index(scope, AST_SW_RESP, resp_obj.into());
            let ab_p = {
                v8::tc_scope!(let tc, scope);
                let p = call_method(tc, resp_obj, "arrayBuffer", &[])
                    .and_then(|v| Local::<v8::Promise>::try_from(v).ok());
                if tc.has_caught() {
                    tc.reset();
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
            if let Some(hdrs_obj) = sw_resp.and_then(|r| prop_obj(scope, r, "headers")) {
                if let Some(collector) =
                    make_native_fn(scope, cb_ff_hdr_collect, "", 2, Some(sw_hdrs.into()))
                {
                    v8::tc_scope!(let tc, scope);
                    let _ = call_method(tc, hdrs_obj, "forEach", &[collector.into()]);
                    if tc.has_caught() {
                        tc.reset();
                    }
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
                    finish_loaded(scope, helpers, face, st);
                    return;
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
            if (200.0..300.0).contains(&status) {
                if let Some(b64) = idx_str_lossy(scope, ast, AST_SW_B64) {
                    if call_font_validate(scope, global, face_id, &b64) {
                        finish_loaded(scope, helpers, face, st);
                        return;
                    }
                }
            }
            advance_source_loop(scope, global, ast, cur_idx + 1);
        }
        4 => {
            let raw_res = args.get(0);
            let parsed_opt = if let Ok(s) = Local::<v8::String>::try_from(raw_res) {
                v8::tc_scope!(let tc, scope);
                let v = v8::json::parse(tc, s).and_then(as_obj);
                if tc.has_caught() {
                    tc.reset();
                    None
                } else {
                    v
                }
            } else {
                as_obj(raw_res)
            };
            if let Some(parsed) = parsed_opt {
                let status = prop_f64(scope, parsed, "status").unwrap_or(0.0);
                if (200.0..300.0).contains(&status) {
                    if let Some(b64_v) = get_prop(scope, parsed, "bodyBase64") {
                        if b64_v.is_string() {
                            let b64 = b64_v.to_rust_string_lossy(scope);
                            if call_font_validate(scope, global, face_id, &b64) {
                                finish_loaded(scope, helpers, face, st);
                                return;
                            }
                        }
                    }
                }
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
                            tc.reset();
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
                        return;
                    }
                }
            }
            advance_source_loop(scope, global, ast, cur_idx + 1);
        }
        6 => {
            let b64 = array_buffer_to_base64(args.get(0));
            if call_font_validate(scope, global, face_id, &b64) {
                finish_loaded(scope, helpers, face, st);
                return;
            }
            advance_source_loop(scope, global, ast, cur_idx + 1);
        }
        _ => {
            advance_source_loop(scope, global, ast, cur_idx + 1);
        }
    }
});
