//! Native Rust `<audio>`, `<video>`, `<track>` network loading and `MediaError`
//! backing over the engine's unified `fetch` / `_OPS.op_fetch_url` pipeline.
//!
//! Replaces the former CDP-only `media_hook.js` + `media_load.rs` dynamic media
//! loading path so every entry point (REST, Session, WebDriver, Firecrawl, CDP)
//! shares Service Worker interception, `Fetch.enable`, cookies, proxy, stealth
//! TLS, and `Network.*` observability.

use v8::{self, Local, Name};

use crate::webidl::core::convert::throw_type_error;
use crate::webidl::core::v8_helpers::rv_opt;
use crate::webidl::core::v8_util::{
    as_arr, as_fn, as_obj, bytes_from_buffer_source, idx_arr, idx_f64, idx_i32, idx_obj,
    idx_str_lossy, istr, mark_native_val as mark_native, priv_get, priv_set, prop_bool, prop_f64,
    prop_fn, prop_obj, prop_str, webidl_cb,
};
use crate::webidl::fetch::blob_form::{call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_core::obj_helpers;
use crate::webidl::finalize::finalize_window::make_native_fn;
use crate::webidl::html::htmlelem_core::def_own_hidden;
use crate::webidl::html::htmlelem_media_img::{
    dispatch_simple_ev, find_media_source_child_src, media_meta_load_for_el, sync_media_dom_state,
};
use crate::webidl::html::htmlelement_api::get_own_desc;
use crate::webidl::svg::svg_values::{el_get_attr, get_num};
use crate::webidl::window::tail_dom_canvas::{
    alloc_patch_slot, define_accessor, proto_of, read_patch_slot,
};

crate::webidl::core::v8_util::ext_refs!(=>
    cb_media_error_code_get,
    cb_media_error_msg_get,
    cb_media_err_prop_get,
    cb_media_format_fail,
    cb_media_stall_timer,
    cb_media_hdr_collect,
    cb_media_async_step,
    cb_track_mode_get,
    cb_track_mode_set,
    cb_track_cues_get,
    cb_track_kind_get,
    cb_track_src_set,
);

const PRIV_MEDIA_ERR: &[u8] = b"diting#media_err";
const PRIV_TEXT_TRACK: &[u8] = b"diting#text_track";

// Async load state array slots.
const ML_EL: u32 = 0;
const ML_GEN: u32 = 1;
const ML_TAG: u32 = 2; // "video" | "audio" | "track"
const ML_URL: u32 = 3;
const ML_SW_RESP: u32 = 4;
const ML_SW_B64: u32 = 5;

fn base_href(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> String {
    prop_obj(scope, global, "location")
        .and_then(|l| prop_str(scope, l, "href"))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            prop_obj(scope, global, "document")
                .and_then(|d| prop_str(scope, d, "baseURI"))
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "about:blank".to_string())
}

fn page_origin(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) -> String {
    prop_obj(scope, global, "location")
        .and_then(|l| prop_str(scope, l, "origin"))
        .filter(|s| !s.is_empty() && s != "null")
        .unwrap_or_default()
}

fn resolve_media_url(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw: &str,
) -> Option<String> {
    let base = base_href(scope, global);
    if let Ok(b) = url::Url::parse(&base) {
        if let Ok(u) = b.join(raw) {
            return Some(u.into());
        }
    }
    url::Url::parse(raw).ok().map(String::from)
}

fn is_local_media_scheme(raw: &str) -> bool {
    raw.get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("blob:") || p.eq_ignore_ascii_case("data:"))
}

/// Construct a native `MediaError` instance carrying `(code, message)` in its
/// private brand slot so `instanceof MediaError` and `Illegal invocation` checks
/// match Chrome.
pub(crate) fn make_media_error<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    code: i32,
    message: &str,
) -> Local<'s, v8::Value> {
    let err = if let Some(proto) = proto_of(scope, global, "MediaError") {
        v8::Object::with_prototype_and_properties(scope, proto.into(), &[], &[])
    } else {
        v8::Object::new(scope)
    };
    let pair = v8::Array::new(scope, 2);
    let code_v = v8::Integer::new(scope, code);
    let msg_v = v8_str(scope, message);
    pair.set_index(scope, 0, code_v.into());
    pair.set_index(scope, 1, msg_v.into());
    priv_set(scope, err, PRIV_MEDIA_ERR, pair.into());
    err.into()
}

webidl_cb!(fn cb_media_error_code_get(scope, args, mut rv) {
    let Some(pair) = priv_get(scope, args.this(), PRIV_MEDIA_ERR).and_then(as_arr) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    rv.set_int32(idx_i32(scope, pair, 0).unwrap_or(0));
});

webidl_cb!(fn cb_media_error_msg_get(scope, args, mut rv) {
    let Some(pair) = priv_get(scope, args.this(), PRIV_MEDIA_ERR).and_then(as_arr) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let msg = idx_str_lossy(scope, pair, 1).unwrap_or_default();
    rv.set(v8_str(scope, &msg).into());
});

webidl_cb!(fn cb_media_err_prop_get(scope, args, mut rv) {
    let this = args.this();
    let is_media = crate::dom_wrapper::dom_node_nid(scope, this)
        .and_then(|nid| {
            crate::dom_direct::with_dom_tree_ref(scope, |h| {
                h.0.with_node(diting_dom::NodeId::new(nid as u32), |n| {
                    n.as_element().is_some_and(|q| {
                        str::eq_ignore_ascii_case(&q.local, "audio")
                            || str::eq_ignore_ascii_case(&q.local, "video")
                    })
                })
                .unwrap_or(false)
            })
        })
        .unwrap_or(false);
    if !is_media {
        throw_type_error(scope, "Illegal invocation");
        return;
    }
    if let Some(v) = get_prop(scope, this, "_mediaError") {
        if !v.is_undefined() {
            rv.set(v);
            return;
        }
    }
    rv.set_null();
});

fn parse_vtt_cues<'s>(scope: &mut v8::PinScope<'s, '_>, text: &str) -> Local<'s, v8::Array> {
    let norm = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut cue_texts: Vec<String> = Vec::new();
    let mut block_lines: Vec<&str> = Vec::new();
    let flush_block = |lines: &mut Vec<&str>, out: &mut Vec<String>| {
        if let Some(ts_idx) = lines.iter().position(|l| l.contains("-->")) {
            let body = lines[ts_idx + 1..].join("\n");
            if !body.is_empty() {
                out.push(body);
            }
        }
        lines.clear();
    };
    for raw_line in norm.split('\n') {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            flush_block(&mut block_lines, &mut cue_texts);
        } else {
            block_lines.push(trimmed);
        }
    }
    flush_block(&mut block_lines, &mut cue_texts);

    let arr = v8::Array::new(scope, cue_texts.len() as i32);
    for (i, ct) in cue_texts.into_iter().enumerate() {
        let obj = v8::Object::new(scope);
        let tv = v8_str(scope, &ct);
        set_prop(scope, obj, "text", tv.into());
        arr.set_index(scope, i as u32, obj.into());
    }
    arr
}

pub(crate) fn next_media_gen(scope: &mut v8::PinScope<'_, '_>, el: Local<'_, v8::Object>) -> f64 {
    let gen = get_num(scope, el, "_mediaMetaToken").unwrap_or(0.0) + 1.0;
    let gv = v8::Number::new(scope, gen);
    def_own_hidden(scope, el, "_mediaMetaToken", gv.into());
    gen
}

#[allow(clippy::too_many_arguments)] // internal media load completion state across V8 scope
fn finish_media_load(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    gen: f64,
    tag: &str,
    url: &str,
    ok: bool,
    body_text: Option<&str>,
    body_b64: Option<&str>,
) {
    if get_num(scope, el, "_mediaMetaToken") != Some(gen) {
        return;
    }
    if tag == "track" {
        if ok {
            let i2 = v8::Integer::new(scope, 2);
            def_own_hidden(scope, el, "_trackReadyState", i2.into());
            let decoded;
            let vtt = match body_text {
                Some(t) if !t.is_empty() => t,
                _ => {
                    decoded = body_b64
                        .and_then(crate::webidl::core::b64::decode_std_lenient_pad)
                        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                        .unwrap_or_default();
                    &decoded
                }
            };
            let cues = parse_vtt_cues(scope, vtt);
            let el_raw =
                crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
            let tt_obj = get_prop(scope, el_raw, "_trackObj")
                .and_then(as_obj)
                .or_else(|| ensure_track_element_track(scope, global, el).and_then(as_obj));
            if let Some(tt_obj) = tt_obj {
                if let Some(st) = priv_get(scope, tt_obj, PRIV_TEXT_TRACK).and_then(as_arr) {
                    st.set_index(scope, 2, cues.into());
                }
            }
            dispatch_simple_ev(scope, global, el, "load");
        } else {
            let i3 = v8::Integer::new(scope, 3);
            def_own_hidden(scope, el, "_trackReadyState", i3.into());
            dispatch_simple_ev(scope, global, el, "error");
        }
        return;
    }
    if ok {
        let nul: Local<v8::Value> = v8::null(scope).into();
        let i1 = v8::Integer::new(scope, 1);
        let i4 = v8::Integer::new(scope, 4);
        let uv = v8_str(scope, url);
        def_own_hidden(scope, el, "_mediaError", nul);
        def_own_hidden(scope, el, "_mediaCurrentSrc", uv.into());
        if let Some(b64) = body_b64.filter(|s| !s.is_empty()) {
            if let Some(bytes) = crate::webidl::core::b64::decode_std_lenient_pad(b64) {
                if let Some(meta) = crate::media_probe::probe_media_header(&bytes) {
                    let wv = v8::Integer::new_from_unsigned(scope, meta.width);
                    let hv = v8::Integer::new_from_unsigned(scope, meta.height);
                    let dv = v8::Number::new(scope, meta.duration_secs.unwrap_or(f64::INFINITY));
                    def_own_hidden(scope, el, "_videoW", wv.into());
                    def_own_hidden(scope, el, "_videoH", hv.into());
                    def_own_hidden(scope, el, "_mediaDuration", dv.into());
                }
            }
        }
        let bf = v8::Boolean::new(scope, false);
        def_own_hidden(scope, el, "_mediaStalled", bf.into());
        def_own_hidden(scope, el, "_mediaNetworkState", i1.into());
        def_own_hidden(scope, el, "_mediaReadyState", i4.into());
        sync_media_dom_state(scope, el);
        for ev in ["loadedmetadata", "loadeddata", "canplay", "canplaythrough"] {
            dispatch_simple_ev(scope, global, el, ev);
        }
        let is_playing = get_prop(scope, el, "_playing")
            .is_some_and(|v| v.is_boolean() && v.boolean_value(scope));
        if is_playing {
            dispatch_simple_ev(scope, global, el, "playing");
            dispatch_simple_ev(scope, global, el, "timeupdate");
        }
    } else {
        let err = make_media_error(
            scope,
            global,
            4,
            "MEDIA_ELEMENT_ERROR: Failed to load resource",
        );
        let i3 = v8::Integer::new(scope, 3);
        let z0 = v8::Integer::new(scope, 0);
        let bf = v8::Boolean::new(scope, false);
        def_own_hidden(scope, el, "_mediaStalled", bf.into());
        def_own_hidden(scope, el, "_mediaError", err);
        def_own_hidden(scope, el, "_mediaNetworkState", i3.into());
        def_own_hidden(scope, el, "_mediaReadyState", z0.into());
        sync_media_dom_state(scope, el);
        dispatch_simple_ev(scope, global, el, "error");
    }
}

webidl_cb!(fn cb_media_stall_timer(scope, global, args) -> Option<()> {
    let data = as_arr(args.data())?;
    let el = idx_obj(scope, data, 0)?;
    let gen = idx_f64(scope, data, 1).unwrap_or(-1.0);
    if get_num(scope, el, "_mediaMetaToken") != Some(gen) {
        return None;
    }
    let ns = get_num(scope, el, "_mediaNetworkState").map(|n| n as i32).unwrap_or(0);
    let rs = get_num(scope, el, "_mediaReadyState").map(|n| n as i32).unwrap_or(0);
    if ns != 2 || rs > 2 {
        return None;
    }
    let bt = v8::Boolean::new(scope, true);
    def_own_hidden(scope, el, "_mediaStalled", bt.into());
    sync_media_dom_state(scope, el);
    dispatch_simple_ev(scope, global, el, "stalled");
});

webidl_cb!(fn cb_media_format_fail(scope, global, args) -> Option<()> {
    let data = as_arr(args.data())?;
    let el = idx_obj(scope, data, 0)?;
    let gen = idx_f64(scope, data, 1).unwrap_or(-1.0);
    if get_num(scope, el, "_mediaMetaToken") != Some(gen) {
        return None;
    }
    let err = make_media_error(scope, global, 4, "MEDIA_ELEMENT_ERROR: Format error");
    let i3 = v8::Integer::new(scope, 3);
    let z0 = v8::Integer::new(scope, 0);
    def_own_hidden(scope, el, "_mediaError", err);
    def_own_hidden(scope, el, "_mediaNetworkState", i3.into());
    def_own_hidden(scope, el, "_mediaReadyState", z0.into());
    dispatch_simple_ev(scope, global, el, "error");
});

fn fail_media_async(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    gen: f64,
) {
    let i3 = v8::Integer::new(scope, 3);
    let z0 = v8::Integer::new(scope, 0);
    def_own_hidden(scope, el, "_mediaNetworkState", i3.into());
    def_own_hidden(scope, el, "_mediaReadyState", z0.into());
    let data = v8::Array::new(scope, 2);
    data.set_index(scope, 0, el.into());
    data.set_index(scope, 1, v8::Number::new(scope, gen).into());
    let Some(cb) = make_native_fn(scope, cb_media_format_fail, "", 0, Some(data.into())) else {
        return;
    };
    let Some(promise_ctor) = prop_obj(scope, global, "Promise") else {
        return;
    };
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    if let Some(p) = call_method(scope, promise_ctor, "resolve", &[undef])
        .and_then(|v| Local::<v8::Promise>::try_from(v).ok())
    {
        let _ = p.then(scope, cb);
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
    make_native_fn(scope, cb_media_async_step, "", 1, Some(cfg.into()))
}

fn media_rt_and_dest(tag: &str) -> (&'static str, &'static str) {
    match tag {
        "audio" => ("Media", "audio"),
        "track" => ("TextTrack", "track"),
        _ => ("Media", "video"),
    }
}

fn call_op_fetch_media<'s>(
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
    let mode = istr(scope, b"no-cors");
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

fn start_direct_media_fetch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ast: Local<'_, v8::Array>,
    tag: &str,
    resolved: &str,
) {
    let (rt, dest) = media_rt_and_dest(tag);
    let el_opt = idx_obj(scope, ast, 0);
    let sw_prom = crate::webidl::worker::service_worker_fetch::sw_entry_for_element_or_incumbent(
        scope, global, el_opt,
    )
    .and_then(|(sw_entry, cid)| {
        crate::webidl::worker::service_worker_fetch::try_dispatch_sw_for_op_fetch(
            scope, global, sw_entry, resolved, "GET", "no-cors", dest, false, false, &cid,
        )
    })
    .and_then(|v| Local::<v8::Promise>::try_from(v).ok());
    let origin = page_origin(scope, global);
    let hdr_json = format!(r#"{{"__diting_resource_type":"{rt}","Sec-Fetch-Dest":"{dest}"}}"#);
    if let (Some(pr), Some(ok_cb), Some(err_cb)) = (
        sw_prom.or_else(|| {
            call_op_fetch_media(scope, global, resolved, "GET", &hdr_json, "", &origin)
        }),
        mk_step_cb(scope, ast, 4),
        mk_step_cb(scope, ast, 5),
    ) {
        let _ = pr.then2(scope, ok_cb, err_cb);
    }
}

fn launch_media_fetch(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    gen: f64,
    tag: &str,
    resolved: &str,
) {
    let ast = v8::Array::new(scope, 6);
    let gen_v = v8::Number::new(scope, gen);
    let tag_v = v8_str(scope, tag);
    let url_v = v8_str(scope, resolved);
    ast.set_index(scope, ML_EL, el.into());
    ast.set_index(scope, ML_GEN, gen_v.into());
    ast.set_index(scope, ML_TAG, tag_v.into());
    ast.set_index(scope, ML_URL, url_v.into());
    let undef: Local<v8::Value> = v8::undefined(scope).into();
    ast.set_index(scope, ML_SW_RESP, undef);
    ast.set_index(scope, ML_SW_B64, undef);

    let has_sw_ctrl = prop_obj(scope, global, "navigator")
        .and_then(|n| prop_obj(scope, n, "serviceWorker"))
        .and_then(|sw| get_prop(scope, sw, "controller"))
        .is_some_and(|c| !c.is_null_or_undefined());
    if has_sw_ctrl {
        if let Some(fetch_fn) = prop_fn(scope, global, "fetch") {
            let init = v8::Object::new(scope);
            let tv = v8::Boolean::new(scope, true);
            let mode = istr(scope, b"no-cors");
            let creds = istr(scope, b"same-origin");
            set_prop(scope, init, "__diting_sw_only", tv.into());
            set_prop(scope, init, "mode", mode.into());
            set_prop(scope, init, "credentials", creds.into());
            let uv = v8_str(scope, resolved);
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
    }
    start_direct_media_fetch(scope, global, ast, tag, resolved);
}

webidl_cb!(fn cb_media_hdr_collect(scope, args) -> Option<()> {
    let hdrs = as_obj(args.data())?;
    let val = args.get(0);
    let key = args.get(1);
    let _ = hdrs.set(scope, key, val);
});

// Phases:
// 0: SW fetch fulfilled(swResp)
// 1: swResp.arrayBuffer() fulfilled(ab)
// 2: SW fetch rejected -> __DITING_SW_FAIL -> phase 5
// 3: __DITING_SW_RECORD settled -> settle media/track
// 4: _OPS.op_fetch_url GET fulfilled(rawRes)
// 5: network failure -> settle ok=false
webidl_cb!(fn cb_media_async_step(scope, global, args) -> Option<()> {
    let cfg = as_arr(args.data())?;
    let ast = idx_arr(scope, cfg, 0)?;
    let phase = idx_i32(scope, cfg, 1).unwrap_or(-1);
    let el = idx_obj(scope, ast, ML_EL)?;
    let gen = idx_f64(scope, ast, ML_GEN).unwrap_or(-1.0);
    let tag = idx_str_lossy(scope, ast, ML_TAG).unwrap_or_else(|| "video".to_string());
    let resolved = idx_str_lossy(scope, ast, ML_URL).unwrap_or_default();
    let (rt, dest) = media_rt_and_dest(&tag);

    match phase {
        0 => {
            let resp_v = args.get(0);
            if resp_v.is_null_or_undefined() {
                start_direct_media_fetch(scope, global, ast, &tag, &resolved);
                return None;
            }
            let Some(resp_obj) = as_obj(resp_v) else {
                finish_media_load(scope, global, el, gen, &tag, &resolved, false, None, None);
                return None;
            };
            ast.set_index(scope, ML_SW_RESP, resp_obj.into());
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
                finish_media_load(scope, global, el, gen, &tag, &resolved, false, None, None);
            }
        }
        1 => {
            let sw_b64 = bytes_from_buffer_source(args.get(0))
                .map(|b| crate::webidl::core::b64::encode_std(&b))
                .unwrap_or_default();
            let sw_b64_v = v8_str(scope, &sw_b64);
            ast.set_index(scope, ML_SW_B64, sw_b64_v.into());
            let sw_resp = idx_obj(scope, ast, ML_SW_RESP);
            let status = sw_resp
                .and_then(|r| prop_f64(scope, r, "status"))
                .filter(|&s| s > 0.0)
                .unwrap_or(200.0);
            let sw_hdrs = v8::Object::new(scope);
            if let Some(hdrs_obj) = sw_resp.and_then(|r| prop_obj(scope, r, "headers")) {
                if let Some(collector) =
                    make_native_fn(scope, cb_media_hdr_collect, "", 2, Some(sw_hdrs.into()))
                {
                    v8::tc_scope!(let tc, scope);
                    let _ = call_method(tc, hdrs_obj, "forEach", &[collector.into()]);
                    if tc.has_caught() {
                        tc.reset();
                    }
                }
            }
            let meta = v8::Object::new(scope);
            let rt_v = v8_str(scope, rt);
            let dest_v = v8_str(scope, dest);
            let status_v = v8::Number::new(scope, status);
            set_prop(scope, meta, "__diting_resource_type", rt_v.into());
            set_prop(scope, meta, "Sec-Fetch-Dest", dest_v.into());
            set_prop(scope, meta, "__diting_sw_status", status_v.into());
            set_prop(scope, meta, "__diting_sw_headers", sw_hdrs.into());
            let meta_json = v8::json::stringify(scope, meta.into())
                .map(|s| s.to_rust_string_lossy(scope))
                .unwrap_or_else(|| {
                    format!(r#"{{"__diting_resource_type":"{rt}","Sec-Fetch-Dest":"{dest}"}}"#)
                });
            if let (Some(pr), Some(next_cb)) = (
                call_op_fetch_media(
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
                let ok = (200.0..400.0).contains(&status);
                finish_media_load(
                    scope,
                    global,
                    el,
                    gen,
                    &tag,
                    &resolved,
                    ok,
                    None,
                    Some(&sw_b64),
                );
            }
        }
        2 => {
            let hdr_json =
                format!(r#"{{"__diting_resource_type":"{rt}","Sec-Fetch-Dest":"{dest}"}}"#);
            if let (Some(pr), Some(next_cb)) = (
                call_op_fetch_media(
                    scope,
                    global,
                    &resolved,
                    "__DITING_SW_FAIL",
                    &hdr_json,
                    "",
                    "",
                ),
                mk_step_cb(scope, ast, 5),
            ) {
                let _ = pr.then2(scope, next_cb, next_cb);
            } else {
                finish_media_load(scope, global, el, gen, &tag, &resolved, false, None, None);
            }
        }
        3 => {
            let status = idx_obj(scope, ast, ML_SW_RESP)
                .and_then(|r| prop_f64(scope, r, "status"))
                .filter(|&s| s > 0.0)
                .unwrap_or(200.0);
            let ok = (200.0..400.0).contains(&status);
            let sw_b64 = idx_str_lossy(scope, ast, ML_SW_B64).unwrap_or_default();
            finish_media_load(
                scope,
                global,
                el,
                gen,
                &tag,
                &resolved,
                ok,
                None,
                Some(&sw_b64),
            );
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
                let ok = (200.0..400.0).contains(&status);
                let body_text = prop_str(scope, parsed, "body");
                let body_b64 = prop_str(scope, parsed, "bodyBase64");
                finish_media_load(
                    scope,
                    global,
                    el,
                    gen,
                    &tag,
                    &resolved,
                    ok,
                    body_text.as_deref(),
                    body_b64.as_deref(),
                );
            } else {
                finish_media_load(scope, global, el, gen, &tag, &resolved, false, None, None);
            }
        }
        _ => {
            finish_media_load(scope, global, el, gen, &tag, &resolved, false, None, None);
        }
    }
});

/// Trigger network or format-error loading for an `HTMLMediaElement` whose `src`
/// was assigned or whose `.load()` method was invoked. Local `blob:` / `data:`
/// URLs continue through [`media_meta_load_for_el`].
pub(crate) fn start_media_load(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    run_local_probe: bool,
) {
    // HTML §4.8.11.5 media element load algorithm synchronously resets
    // playback, seeking, and stall state before selecting a resource.
    let bf = v8::Boolean::new(scope, false);
    def_own_hidden(scope, el, "_playing", bf.into());
    def_own_hidden(scope, el, "_mediaSeeking", bf.into());
    def_own_hidden(scope, el, "_mediaStalled", bf.into());
    let next_seek_tok = get_num(scope, el, "_mediaSeekToken").unwrap_or(0.0) + 1.0;
    let seek_tok_v = v8::Number::new(scope, next_seek_tok);
    def_own_hidden(scope, el, "_mediaSeekToken", seek_tok_v.into());
    let raw = el_get_attr(scope, el, "src")
        .filter(|s| !s.is_empty())
        .or_else(|| {
            if run_local_probe {
                find_media_source_child_src(scope, el)
            } else {
                None
            }
        })
        .unwrap_or_default();
    if raw.is_empty() {
        let _ = next_media_gen(scope, el);
        let z0 = v8::Integer::new(scope, 0);
        let nul: Local<v8::Value> = v8::null(scope).into();
        def_own_hidden(scope, el, "_mediaNetworkState", z0.into());
        def_own_hidden(scope, el, "_mediaReadyState", z0.into());
        def_own_hidden(scope, el, "_mediaError", nul);
        sync_media_dom_state(scope, el);
        return;
    }
    if is_local_media_scheme(&raw) {
        sync_media_dom_state(scope, el);
        if run_local_probe {
            let _ = next_media_gen(scope, el);
            media_meta_load_for_el(scope, global, el, None);
        }
        return;
    }
    let nul: Local<v8::Value> = v8::null(scope).into();
    def_own_hidden(scope, el, "_mediaError", nul);
    let gen = next_media_gen(scope, el);
    let Some(resolved) = resolve_media_url(scope, global, &raw) else {
        sync_media_dom_state(scope, el);
        fail_media_async(scope, global, el, gen);
        return;
    };
    let is_http = resolved
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("http:"))
        || resolved
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("https:"));
    if !is_http {
        sync_media_dom_state(scope, el);
        fail_media_async(scope, global, el, gen);
        return;
    }
    let i2 = v8::Integer::new(scope, 2);
    let z0 = v8::Integer::new(scope, 0);
    def_own_hidden(scope, el, "_mediaNetworkState", i2.into());
    def_own_hidden(scope, el, "_mediaReadyState", z0.into());
    sync_media_dom_state(scope, el);
    let tag = prop_str(scope, el, "tagName")
        .unwrap_or_else(|| "video".to_string())
        .to_ascii_lowercase();
    let tag_norm = if tag == "audio" { "audio" } else { "video" };
    // Schedule a stall notification if the network media transfer remains
    // pending without progressing (HTML §4.8.11.5).
    let sdata = v8::Array::new(scope, 2);
    sdata.set_index(scope, 0, el.into());
    sdata.set_index(scope, 1, v8::Number::new(scope, gen).into());
    if let Some(scb) = make_native_fn(scope, cb_media_stall_timer, "", 0, Some(sdata.into())) {
        let ms = v8::Integer::new(scope, 750);
        let _ = crate::webidl::fetch::blob_form::call_global(
            scope,
            global,
            "setTimeout",
            &[scb.into(), ms.into()],
        );
    }
    launch_media_fetch(scope, global, el, gen, tag_norm, &resolved);
}

/// Start loading a `<track src="...">` WebVTT file if the track is `default` or
/// its `TextTrack.mode` is `"hidden"` / `"showing"`.
pub(crate) fn maybe_start_track_load(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) {
    let raw = el_get_attr(scope, el, "src").unwrap_or_default();
    if raw.is_empty() {
        return;
    }
    let el_raw = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
    let mode = get_prop(scope, el_raw, "_trackObj")
        .and_then(as_obj)
        .and_then(|tt| priv_get(scope, tt, PRIV_TEXT_TRACK))
        .and_then(as_arr)
        .and_then(|st| idx_str_lossy(scope, st, 1))
        .unwrap_or_else(|| "disabled".to_string());
    let has_default = {
        let dk = v8_str(scope, "default");
        call_method(scope, el, "hasAttribute", &[dk.into()]).is_some_and(|v| v.boolean_value(scope))
    };
    if mode != "hidden" && mode != "showing" && !has_default {
        return;
    }
    let Some(resolved) = resolve_media_url(scope, global, &raw) else {
        return;
    };
    let is_http = resolved
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("http:"))
        || resolved
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("https:"));
    if !is_http {
        return;
    }
    if prop_str(scope, el_raw, "_trackLoadedUrl").as_deref() == Some(resolved.as_str()) {
        return;
    }
    let rv = v8_str(scope, &resolved);
    def_own_hidden(scope, el_raw, "_trackLoadedUrl", rv.into());
    let gen = next_media_gen(scope, el);
    let i1 = v8::Integer::new(scope, 1);
    def_own_hidden(scope, el, "_trackReadyState", i1.into());
    launch_media_fetch(scope, global, el, gen, "track", &resolved);
}

/// Mint or return the `TextTrack` associated with an `HTMLTrackElement`.
pub(crate) fn ensure_track_element_track<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Value>> {
    let el_raw = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, el).unwrap_or(el);
    if let Some(existing) = get_prop(scope, el_raw, "_trackObj") {
        if !existing.is_null_or_undefined() {
            return Some(existing);
        }
    }
    let tp = proto_of(scope, global, "TextTrack")?;
    let tt = v8::Object::with_prototype_and_properties(scope, tp.into(), &[], &[]);
    let has_default = {
        let dk = v8_str(scope, "default");
        call_method(scope, el, "hasAttribute", &[dk.into()]).is_some_and(|v| v.boolean_value(scope))
    };
    let init_mode = if has_default { "showing" } else { "disabled" };
    let st = v8::Array::new(scope, 3);
    let mode_v = v8_str(scope, init_mode);
    let empty_cues = v8::Array::new(scope, 0);
    st.set_index(scope, 0, el.into());
    st.set_index(scope, 1, mode_v.into());
    st.set_index(scope, 2, empty_cues.into());
    priv_set(scope, tt, PRIV_TEXT_TRACK, st.into());
    def_own_hidden(scope, el_raw, "_trackObj", tt.into());
    Some(tt.into())
}

webidl_cb!(fn cb_track_mode_get(scope, args, mut rv) {
    let Some(st) = priv_get(scope, args.this(), PRIV_TEXT_TRACK).and_then(as_arr) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let m = idx_str_lossy(scope, st, 1).unwrap_or_else(|| "disabled".to_string());
    rv.set(v8_str(scope, &m).into());
});

webidl_cb!(fn cb_track_mode_set(scope, global, args) {
    let Some(st) = priv_get(scope, args.this(), PRIV_TEXT_TRACK).and_then(as_arr) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let new_mode = args
        .get(0)
        .to_string(scope)
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_default();
    if !matches!(new_mode.as_str(), "disabled" | "hidden" | "showing") {
        return;
    }
    let mode_v = v8_str(scope, &new_mode);
    st.set_index(scope, 1, mode_v.into());
    if new_mode == "hidden" || new_mode == "showing" {
        if let Some(el) = idx_obj(scope, st, 0) {
            maybe_start_track_load(scope, global, el);
        }
    }
});

webidl_cb!(fn cb_track_cues_get(scope, args, mut rv) {
    let Some(st) = priv_get(scope, args.this(), PRIV_TEXT_TRACK).and_then(as_arr) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    let mode = idx_str_lossy(scope, st, 1).unwrap_or_else(|| "disabled".to_string());
    if mode == "disabled" {
        rv.set_null();
        return;
    }
    rv_opt(&mut rv, st.get_index(scope, 2));
});

webidl_cb!(fn cb_track_kind_get(scope, args, mut rv) {
    let Some(st) = priv_get(scope, args.this(), PRIV_TEXT_TRACK).and_then(as_arr) else {
        throw_type_error(scope, "Illegal invocation");
        return;
    };
    if let Some(el) = idx_obj(scope, st, 0) {
        let kind = el_get_attr(scope, el, "kind")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "subtitles".to_string());
        rv.set(v8_str(scope, &kind).into());
        return;
    }
    rv.set(v8_str(scope, "subtitles").into());
});

webidl_cb!(fn cb_track_src_set(scope, global, args) {
    let this = args.this();
    let v = args.get(0);
    let orig_slot = args.data().int32_value(scope).unwrap_or(-1);
    if let Some(orig_set) = read_patch_slot(scope, global, orig_slot).and_then(as_fn) {
        let _ = orig_set.call(scope, this.into(), &[v]);
    }
    let el_raw = crate::webidl::core::dispatch::unwrap_platform_proxy(scope, this).unwrap_or(this);
    let nul: Local<v8::Value> = v8::null(scope).into();
    def_own_hidden(scope, el_raw, "_trackLoadedUrl", nul);
    maybe_start_track_load(scope, global, this);
});

/// Install native `MediaError.prototype.{code, message}`, `HTMLMediaElement.prototype.error`,
/// `TextTrack.prototype.{mode, cues, kind}`, and `HTMLTrackElement.prototype.src`
/// loading hooks on the realm prototypes (preserving Chrome property order).
pub(crate) fn install_media_load(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    if let Some(me_proto) = proto_of(scope, global, "MediaError") {
        for (name, cb) in [
            (
                "code",
                cb_media_error_code_get as crate::webidl::finalize::finalize_window::RawCb,
            ),
            (
                "message",
                cb_media_error_msg_get as crate::webidl::finalize::finalize_window::RawCb,
            ),
        ] {
            if let Some(gf) = make_native_fn(scope, cb, &format!("get {name}"), 0, None) {
                mark_native(scope, global, gf.into());
                let k: Local<Name> = v8_str(scope, name).into();
                define_accessor(scope, me_proto, k, Some(gf), None);
            }
        }
    }

    if let Some(med_proto) = proto_of(scope, global, "HTMLMediaElement") {
        if let Some(gf) = make_native_fn(scope, cb_media_err_prop_get, "get error", 0, None) {
            mark_native(scope, global, gf.into());
            let k: Local<Name> = istr(scope, b"error").into();
            define_accessor(scope, med_proto, k, Some(gf), None);
        }
    }

    if let Some(tt_proto) = proto_of(scope, global, "TextTrack") {
        if let (Some(mg), Some(ms)) = (
            make_native_fn(scope, cb_track_mode_get, "get mode", 0, None),
            make_native_fn(scope, cb_track_mode_set, "set mode", 1, None),
        ) {
            mark_native(scope, global, mg.into());
            mark_native(scope, global, ms.into());
            let k: Local<Name> = istr(scope, b"mode").into();
            define_accessor(scope, tt_proto, k, Some(mg), Some(ms));
        }
        if let Some(cg) = make_native_fn(scope, cb_track_cues_get, "get cues", 0, None) {
            mark_native(scope, global, cg.into());
            let k: Local<Name> = istr(scope, b"cues").into();
            define_accessor(scope, tt_proto, k, Some(cg), None);
        }
        if let Some(kg) = make_native_fn(scope, cb_track_kind_get, "get kind", 0, None) {
            mark_native(scope, global, kg.into());
            let k: Local<Name> = istr(scope, b"kind").into();
            define_accessor(scope, tt_proto, k, Some(kg), None);
        }
    }

    if let Some(tr_proto) = proto_of(scope, global, "HTMLTrackElement") {
        if let Some(h) = obj_helpers(scope, global) {
            if let Some(d_obj) = get_own_desc(scope, &h, tr_proto, "src") {
                if let (Some(og), Some(os)) =
                    (prop_fn(scope, d_obj, "get"), prop_fn(scope, d_obj, "set"))
                {
                    let enum_b = prop_bool(scope, d_obj, "enumerable");
                    let slot = alloc_patch_slot(scope, global, os.into());
                    let smi = v8::Integer::new(scope, slot);
                    if let Some(ws) =
                        make_native_fn(scope, cb_track_src_set, "set src", 1, Some(smi.into()))
                    {
                        mark_native(scope, global, ws.into());
                        let mut desc =
                            v8::PropertyDescriptor::new_from_get_set(og.into(), ws.into());
                        desc.set_enumerable(enum_b);
                        desc.set_configurable(true);
                        let k = istr(scope, b"src");
                        let _ = tr_proto.define_property(scope, k.into(), &desc);
                    }
                }
            }
        }
    }
}
