//! Split partner: `Image` & `Audio` constructors/state loaders
//! (`__diting_imgState`, `__diting_attachImgState`) and body-window reflecting
//! `on*` event handlers (`_BODY_WINDOW_EVENT_SET`, `_bodyWindowInline`,
//! `__diting_installWindowOnHandlers`).

#[path = "htmlelem_img_sizing.rs"]
mod sizing;

#[cfg(test)]
use sizing::b64_dims_cache_key;
pub(crate) use sizing::resolve_main_img_url_fast;
use sizing::{
    FastImgAttrs, avail_img_key_v8, dims_from_b64, get_st_num, is_data_or_blob_url,
    origin_from_url_str, parse_svg_intrinsic_info, pick_img_attrs_fast, resolve_img_url_in_doc,
    set_img_natural_ratio, set_st_bool, set_st_num, set_st_str,
};

use crate::webidl::core::v8_helpers::{priv_set_fn, rv_opt};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_bool, idx_f64, idx_obj, idx_str_lossy, istr, priv_get, priv_get_fn,
    priv_get_obj, priv_set, prop_bool, prop_fn, prop_i32, prop_obj, prop_to_str, prop_u32,
    set_prop_i32, set_prop_str, webidl_cb,
};
use v8::{Local, Name};

#[path = "htmlelem_win_on.rs"]
mod win_on;
pub(crate) use win_on::{
    cb_body_win_inline_fn, cb_body_win_on_get, cb_body_win_on_set, cb_install_win_on_handlers,
    cb_plain_win_on_get, eval_valid_invalid_pseudo, sync_body_frameset_inline_handler,
};

use super::htmlelem_media_img::base64_encode_u8;
use crate::native::event_target;
use crate::webidl::crypto::crypto_keys::set_bool;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{RawCb, make_native_fn, mark_native};
use crate::webidl::iframe::{iframe_nav, iframe_win_native};
use crate::webidl::perf::{perf_api, perf_rt};
use crate::webidl::svg::svg_values::{
    el_get_attr, el_set_attr, get_num, svg_proto, svg_throw_type,
};
use crate::webidl::worker::service_worker_fetch as swf;

#[inline]
fn mk_data_cb<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cb: RawCb,
    data: Local<'s, v8::Value>,
) -> Option<Local<'s, v8::Function>> {
    v8::Function::builder_raw(cb)
        .data(data)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
}

#[inline]
fn set_arr_vals(
    scope: &mut v8::PinScope<'_, '_>,
    arr: Local<'_, v8::Array>,
    base: u32,
    vals: &[Local<'_, v8::Value>],
) {
    for (i, &v) in vals.iter().enumerate() {
        arr.set_index(scope, base + i as u32, v);
    }
}

pub(crate) const PRIV_IMG_STATE: &[u8] = b"diting#img_state";
pub const PRIV_IMG_IN_ERR: &[u8] = b"diting#img_in_err";
pub(crate) const PRIV_IMG_SUPPRESS_ATTR_LOAD: &[u8] = b"diting#img_suppress_attr_load";
pub const PRIV_IMG_LAST_FAILED_URL: &[u8] = b"diting#img_last_failed_url";
pub(crate) const PRIV_IMG_ERR_CHAIN: &[u8] = b"diting#img_err_chain";
pub(crate) const MAX_IMG_ERROR_CHAIN: i32 = 4;
const PRIV_DOC_AVAIL_IMAGES: &[u8] = b"diting#doc_avail_imgs";
const PRIV_DOC_INFLIGHT_IMGS: &[u8] = b"diting#doc_inflight_imgs";
const PRIV_IMG_BARRIER_CB: &[u8] = b"diting#img_barrier_cb";
const PRIV_IMG_OWNER: &[u8] = b"diting#img_owner";
const PRIV_IMG_STATE_PROTO: &[u8] = b"diting#img_st_proto";
const PRIV_IMG_MICRO_Q: &[u8] = b"diting#img_micro_q";
const PRIV_IMG_FLUSH_FN: &[u8] = b"diting#img_flush_fn";

fn img_owner_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    crate::webidl::core::v8_util::owner_doc_get(scope, img.into())
        .and_then(as_obj)
        .or_else(|| prop_obj(scope, img, "ownerDocument"))
        .or_else(|| prop_obj(scope, global, "document"))
}

fn doc_priv_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
    key: &[u8],
) -> Local<'s, v8::Map> {
    if let Some(m) = priv_get(scope, doc, key).and_then(|v| Local::<v8::Map>::try_from(v).ok()) {
        return m;
    }
    let m = v8::Map::new(scope);
    priv_set(scope, doc, key, m.into());
    m
}

pub(crate) fn record_doc_avail_image(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    resolved_url: &str,
    cors_key: &str,
    dims: Option<(f64, f64)>,
) {
    record_doc_avail_image_ex(scope, doc, resolved_url, cors_key, dims, false);
}

pub(crate) fn record_doc_avail_image_ex(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    resolved_url: &str,
    cors_key: &str,
    dims: Option<(f64, f64)>,
    tainted: bool,
) {
    if resolved_url.is_empty() {
        return;
    }
    let map = doc_priv_map(scope, doc, PRIV_DOC_AVAIL_IMAGES);
    let key = avail_img_key_v8(scope, cors_key, resolved_url);
    let arr = v8::Array::new(scope, 3);
    let (w_v, h_v): (Local<v8::Value>, Local<v8::Value>) = match dims {
        Some((w, h)) => (
            v8::Number::new(scope, w).into(),
            v8::Number::new(scope, h).into(),
        ),
        None => (v8::null(scope).into(), v8::null(scope).into()),
    };
    let tv: Local<v8::Value> = v8::Boolean::new(scope, tainted).into();
    set_arr_vals(scope, arr, 0, &[w_v, h_v, tv]);
    let _ = map.set(scope, key.into(), arr.into());
}

fn lookup_doc_avail_image(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    resolved_url: &str,
    cors_key: &str,
) -> Option<(Option<(f64, f64)>, bool)> {
    let map = priv_get(scope, doc, PRIV_DOC_AVAIL_IMAGES)
        .and_then(|v| Local::<v8::Map>::try_from(v).ok())?;
    let key = avail_img_key_v8(scope, cors_key, resolved_url);
    let val = map.get(scope, key.into())?;
    if val.is_undefined() {
        return None;
    }
    let Some(arr) = as_arr(val) else {
        return Some((None, false));
    };
    let dims = arr
        .get_index(scope, 0)
        .is_some_and(|v| v.is_number())
        .then(|| {
            (
                idx_f64(scope, arr, 0).unwrap_or(0.0),
                idx_f64(scope, arr, 1).unwrap_or(0.0),
            )
        });
    let tainted = arr
        .get_index(scope, 2)
        .is_some_and(|v| v.boolean_value(scope));
    Some((dims, tainted))
}

fn response_has_no_store(scope: &mut v8::PinScope<'_, '_>, parsed: Local<'_, v8::Object>) -> bool {
    let Some(hdrs) = prop_obj(scope, parsed, "headers") else {
        return false;
    };
    let Some(names) = hdrs.get_own_property_names(scope, Default::default()) else {
        return false;
    };
    (0..names.length()).any(|i| {
        names.get_index(scope, i).is_some_and(|k| {
            k.to_rust_string_lossy(scope)
                .eq_ignore_ascii_case("cache-control")
                && hdrs
                    .get(scope, k)
                    .filter(|v| v.is_string())
                    .is_some_and(|v| {
                        v.to_rust_string_lossy(scope)
                            .to_ascii_lowercase()
                            .contains("no-store")
                    })
        })
    })
}

fn notify_img_barrier(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
) {
    if let Some(cb) = priv_get(scope, img, PRIV_IMG_BARRIER_CB)
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        priv_set(scope, img, PRIV_IMG_BARRIER_CB, undef);
        v8::tc_scope!(let tc, scope);
        let _ = cb.call(tc, global.into(), &[]);
    }
}

pub(crate) fn set_img_barrier_cb(
    scope: &mut v8::PinScope<'_, '_>,
    img: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
) {
    priv_set(scope, img, PRIV_IMG_BARRIER_CB, cb.into());
}

fn inc_doc_inflight_img(scope: &mut v8::PinScope<'_, '_>, doc: Local<'_, v8::Object>) {
    if prop_obj(scope, doc, "_iframeEl").is_some() {
        let cur = prop_i32(scope, doc, "_ditingInflightImgs").unwrap_or(0);
        set_prop_i32(scope, doc, "_ditingInflightImgs", cur + 1);
    }
}

fn dec_doc_inflight_img(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
) {
    if prop_obj(scope, doc, "_iframeEl").is_none() {
        return;
    }
    let next = (prop_i32(scope, doc, "_ditingInflightImgs").unwrap_or(1) - 1).max(0);
    set_prop_i32(scope, doc, "_ditingInflightImgs", next);
    if next == 0
        && let Some(cb) = prop_fn(scope, doc, "_ditingImgDoneCb")
    {
        let undef: Local<v8::Value> = v8::undefined(scope).into();
        set_prop(scope, doc, "_ditingImgDoneCb", undef);
        v8::tc_scope!(let tc, scope);
        let _ = cb.call(tc, global.into(), &[]);
    }
}

pub(crate) fn wait_doc_inflight_imgs(
    scope: &mut v8::PinScope<'_, '_>,
    doc: Local<'_, v8::Object>,
    cb: Local<'_, v8::Function>,
) -> bool {
    if prop_i32(scope, doc, "_ditingInflightImgs").unwrap_or(0) <= 0 {
        return false;
    }
    set_prop(scope, doc, "_ditingImgDoneCb", cb.into());
    true
}

webidl_cb!(pub(crate) fn cb_img_state_lookup(scope, args, mut rv) {
    rv_opt(&mut rv, as_obj(args.get(0)).and_then(|o| priv_get(scope, o, PRIV_IMG_STATE)));
});

// ---------- Image & Audio ---------------------------------------------------

pub(super) fn img_owner_iframe_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    img: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if !crate::dom_wrapper::has_child_iframes(scope) {
        return None;
    }
    let od = crate::webidl::core::v8_util::owner_doc_get(scope, img.into())
        .and_then(as_obj)
        .or_else(|| prop_obj(scope, img, "ownerDocument"))?;
    crate::webidl::core::v8_util::priv_get_obj(scope, od, b"diting#iframeEl").map(|_| od)
}

fn delete_doc_inflight_leader(scope: &mut v8::PinScope<'_, '_>, ctx: Local<'_, v8::Array>) {
    if let Some(od) = idx_obj(scope, ctx, 10)
        && let Some(map) = priv_get(scope, od, PRIV_DOC_INFLIGHT_IMGS)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        && let (Some(url), Some(ck)) = (idx_str_lossy(scope, ctx, 2), idx_str_lossy(scope, ctx, 11))
    {
        let key = avail_img_key_v8(scope, &ck, &url);
        if map
            .get(scope, key.into())
            .is_some_and(|v| v.strict_equals(ctx.into()))
        {
            let _ = map.delete(scope, key.into());
        }
    }
}

fn dispatch_img_ev_in_realm_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    ev_name: &[u8],
    iframe_doc: Option<Local<'_, v8::Object>>,
    ev_ctor_opt: Option<Local<'_, v8::Function>>,
) {
    let fire = |tc: &mut v8::PinScope<'_, '_>| {
        let ctor = ev_ctor_opt.or_else(|| {
            let ek = istr(tc, b"Event");
            global
                .get(tc, ek.into())
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())
        });
        if let Some(ev_ctor) = ctor {
            let tv = istr(tc, ev_name);
            if let Some(ev) = ev_ctor.new_instance(tc, &[tv.into()]) {
                let _ = event_target::dispatch_maybe_direct(tc, global, img, ev);
            }
        }
    };
    let saved = iframe_doc
        .and_then(|od| prop_obj(scope, od, "_iframeEl"))
        .and_then(|el| prop_obj(scope, el, "_iframeWin"))
        .map(|w| iframe_nav::swap_incumbent_window(scope, global, w.into()));
    {
        v8::tc_scope!(let tc, scope);
        fire(tc);
    }
    if let Some(s) = saved {
        iframe_nav::restore_incumbent_window(scope, global, s);
    }
}

fn img_succeed_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    dims: Option<(f64, f64)>,
    iframe_doc: Option<Local<'_, v8::Object>>,
    ev_ctor_opt: Option<Local<'_, v8::Function>>,
) {
    set_st_bool(scope, st, b"complete", true);
    let (nw, nh) = if let Some((dw, dh)) = dims {
        let nr_k = istr(scope, b"naturalRatio");
        if st.get(scope, nr_k.into()).is_none_or(|v| v.is_undefined()) {
            set_img_natural_ratio(scope, st, (dw > 0.0 && dh > 0.0).then_some(dw / dh));
        }
        (dw, dh)
    } else {
        let dim = |scope: &mut v8::PinScope<'_, '_>, a: &str, b: &str| {
            get_num(scope, img, a)
                .filter(|&v| v != 0.0 && !v.is_nan())
                .or_else(|| get_num(scope, img, b).filter(|&v| v != 0.0 && !v.is_nan()))
                .unwrap_or(0.0)
        };
        (
            dim(scope, "naturalWidth", "width"),
            dim(scope, "naturalHeight", "height"),
        )
    };
    set_st_num(scope, st, b"naturalWidth", nw);
    set_st_num(scope, st, b"naturalHeight", nh);
    dispatch_img_ev_in_realm_doc(scope, global, img, b"load", iframe_doc, ev_ctor_opt);
    notify_img_barrier(scope, global, img);
}

fn img_fail_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    iframe_doc: Option<Local<'_, v8::Object>>,
    ev_ctor_opt: Option<Local<'_, v8::Function>>,
) {
    set_bool(scope, st, "complete", false);
    if let Some(cur) = prop_to_str(scope, st, "currentSrc").filter(|s| !s.is_empty()) {
        let uv: Local<v8::Value> = v8_str(scope, &cur).into();
        priv_set(scope, img, PRIV_IMG_LAST_FAILED_URL, uv);
    }
    let prev_in_err = priv_get(scope, img, PRIV_IMG_IN_ERR).is_some_and(|v| v.boolean_value(scope));
    let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
    let restore_v: Local<v8::Value> = v8::Boolean::new(scope, prev_in_err).into();
    priv_set(scope, img, PRIV_IMG_IN_ERR, tv);
    dispatch_img_ev_in_realm_doc(scope, global, img, b"error", iframe_doc, ev_ctor_opt);
    priv_set(scope, img, PRIV_IMG_IN_ERR, restore_v);
    notify_img_barrier(scope, global, img);
}

fn check_img_load_csp_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    iframe_doc: Option<Local<'_, v8::Object>>,
    full_url: &str,
    connected_at_req: bool,
) -> bool {
    use crate::webidl::security::csp_report as csp;
    if let Some(od) = iframe_doc {
        if csp::iframe_doc_has_csp_fast(scope, od) == Some(false)
            || csp::consume_prechecked_img_csp(scope, global, full_url)
        {
            return true;
        }
        let tgt = (connected_at_req || prop_bool(scope, img, "isConnected")).then_some(img);
        return csp::check_iframe_subresource_csp(scope, global, od, tgt, "img", full_url);
    }
    if csp::layout_host_has_doc_csp(scope) == Some(false)
        || csp::consume_prechecked_img_csp(scope, global, full_url)
    {
        return true;
    }
    if let Some(check) =
        crate::webidl::core::v8_util::priv_get_fn(scope, global, b"diting#g:checkElementCsp")
    {
        let (kind_v, url_v) = (v8_str(scope, "img"), v8_str(scope, full_url));
        v8::tc_scope!(let tc, scope);
        return check
            .call(tc, global.into(), &[kind_v.into(), url_v.into()])
            .is_none_or(|v| v.boolean_value(tc));
    }
    true
}

// ctx = [img, st, fullUrl, is_blob_bool]
webidl_cb!(pub(crate) fn cb_img_timer_data_blob(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let (img, st) = (idx_obj(scope, ctx, 0)?, idx_obj(scope, ctx, 1)?);
    let full_url = idx_str_lossy(scope, ctx, 2).unwrap_or_default();
    let is_blob = idx_bool(scope, ctx, 3);
    let global = scope.get_current_context().global(scope);
    let iframe_doc = img_owner_iframe_doc(scope, img);
    if !check_img_load_csp_doc(scope, global, img, iframe_doc, &full_url, true) {
        img_fail_doc(scope, global, img, st, iframe_doc, None);
        return None;
    }
    set_prop_str(scope, st, "currentSrc", &full_url);
    if !is_blob {
        let fast_b64 = full_url.split('#').next().and_then(|s| {
            let (m, p) = s.get(..5)?.eq_ignore_ascii_case("data:").then(|| &s[5..])?.split_once(',')?;
            let meta = diting_dom::data_url::parse_data_url_mime(m);
            let clean = !p.is_empty() && p.len().is_multiple_of(4) && !p.bytes().any(|b| b == b'%' || b.is_ascii_whitespace() || b == 0x0C);
            (meta.is_base64 && !meta.mime.eq_ignore_ascii_case("image/svg+xml") && clean).then_some(p)
        });
        let dims = if let Some(b64) = fast_b64 {
            let d = dims_from_b64(scope, global, b64);
            if let Some((w, h)) = d {
                set_img_natural_ratio(scope, st, (w > 0.0 && h > 0.0).then_some(w / h));
            }
            d
        } else if let Ok(decoded) =
            diting_dom::data_url::decode_data_url_bounded(&full_url, None)
        {
            if decoded.meta.mime.eq_ignore_ascii_case("image/svg+xml") {
                parse_svg_intrinsic_info(&decoded.bytes).map(|(w, h, ratio)| {
                    set_img_natural_ratio(scope, st, ratio);
                    (w, h)
                })
            } else {
                let d = dims_from_b64(scope, global, &base64_encode_u8(&decoded.bytes));
                if let Some((w, h)) = d {
                    set_img_natural_ratio(scope, st, (w > 0.0 && h > 0.0).then_some(w / h));
                }
                d
            }
        } else {
            dims_from_b64(scope, global, full_url.split_once(',').map_or("", |(_, p)| p))
        };
        img_succeed_doc(scope, global, img, st, dims, iframe_doc, None);
        return None;
    }
    let Some(u8a) = prop_obj(scope, global, "__blobObjs")
        .and_then(|bo| get_prop(scope, bo, &full_url))
        .and_then(as_obj)
        .and_then(|b| get_prop(scope, b, "_bytes"))
        .and_then(|v| Local::<v8::Uint8Array>::try_from(v).ok())
    else {
        img_fail_doc(scope, global, img, st, iframe_doc, None);
        return None;
    };
    let mut bytes = vec![0u8; u8a.byte_length()];
    u8a.copy_contents(&mut bytes);
    let dims = dims_from_b64(scope, global, &base64_encode_u8(&bytes));
    img_succeed_doc(scope, global, img, st, dims, iframe_doc, None);
});

struct ImgDocCache<'s> {
    doc: Local<'s, v8::Object>,
    perf: Option<Local<'s, v8::Object>>,
    origin_v: Local<'s, v8::Value>,
    href_v: Local<'s, v8::Value>,
    tracked: bool,
    sw_possible: bool,
}

#[derive(Default)]
struct ImgBatchCache<'s> {
    iframe_base: Option<(Local<'s, v8::Object>, String)>,
    ops_fetch: Option<(Local<'s, v8::Object>, Local<'s, v8::Function>)>,
    ev_ctor: Option<Local<'s, v8::Function>>,
    hdrs: [Option<Local<'s, v8::Value>>; 2],
    doc: Option<ImgDocCache<'s>>,
}

impl<'s> ImgBatchCache<'s> {
    fn ev_ctor(
        &mut self,
        s: &mut v8::PinScope<'s, '_>,
        g: Local<'_, v8::Object>,
    ) -> Option<Local<'s, v8::Function>> {
        if self.ev_ctor.is_none() {
            let k = istr(s, b"Event").into();
            self.ev_ctor = g
                .get(s, k)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok());
        }
        self.ev_ctor
    }
    fn ops_fetch(
        &mut self,
        s: &mut v8::PinScope<'s, '_>,
        g: Local<'_, v8::Object>,
    ) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Function>)> {
        if self.ops_fetch.is_none() {
            let ops = prop_obj(s, g, "_OPS")?;
            let fk = istr(s, b"op_fetch_url").into();
            let f = ops
                .get(s, fk)
                .and_then(|v| Local::<v8::Function>::try_from(v).ok())?;
            self.ops_fetch = Some((ops, f));
        }
        self.ops_fetch
    }
    fn hdr(&mut self, s: &mut v8::PinScope<'s, '_>, ifr: bool) -> Local<'s, v8::Value> {
        const H_MAIN: &str = "{\"__diting_resource_type\":\"Image\",\"Sec-Fetch-Dest\":\"image\"}";
        const H_IFR: &str = "{\"__diting_resource_type\":\"Image\",\"Sec-Fetch-Dest\":\"image\",\"__diting_skip_doc_csp\":\"1\"}";
        *self.hdrs[usize::from(ifr)]
            .get_or_insert_with(|| v8_str(s, if ifr { H_IFR } else { H_MAIN }).into())
    }
}

fn sw_possibly_controls_img(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    iframe_doc: Option<Local<'_, v8::Object>>,
) -> bool {
    if let Some(w) = iframe_doc
        .and_then(|od| prop_obj(scope, od, "_iframeEl"))
        .and_then(|e| prop_obj(scope, e, "_iframeWin"))
    {
        return get_prop(scope, w, "_swControllerEntry").is_some_and(|v| v.is_array());
    }
    if crate::webidl::worker::service_worker::peek_sw_state(scope, global).is_some() {
        return true;
    }
    crate::dom_wrapper::has_child_iframes(scope)
        && iframe_win_native::current_realm_win(scope, global)
            .or_else(|| iframe_nav::active_incumbent_window(scope, global))
            .is_some_and(|w| get_prop(scope, w, "_swControllerEntry").is_some_and(|v| v.is_array()))
}

fn pick_img_src_co(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    fallback_src_v: Option<Local<'_, v8::Value>>,
    need_co: bool,
) -> Option<(String, Option<String>)> {
    let (src_opt, co) = match pick_img_attrs_fast(scope, img) {
        FastImgAttrs::Plain { src, crossorigin } => (src, crossorigin),
        FastImgAttrs::Complex => (
            super::htmlelem_img_srcset::pick_img_source_url_dom(scope, global, img),
            need_co
                .then(|| el_get_attr(scope, img, "crossorigin"))
                .flatten(),
        ),
    };
    let s = src_opt.filter(|s| !s.is_empty()).or_else(|| {
        fallback_src_v
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .filter(|s| !s.is_empty())
    })?;
    Some((s, co))
}

#[allow(clippy::too_many_arguments)]
fn run_one_img_fetch<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    fallback_src_v: Option<Local<'_, v8::Value>>,
    req_seq: f64,
    conn_at_req: bool,
    legacy_ctx: Option<Local<'s, v8::Array>>,
    cache: &mut ImgBatchCache<'s>,
) -> Option<Local<'s, v8::Value>> {
    if req_seq != 0.0 && get_st_num(scope, st, b"_seq").unwrap_or(0.0) != req_seq {
        return legacy_ctx.map(|_| v8_str(scope, "__diting_csp_blocked").into());
    }
    let (raw_src, co_attr) = pick_img_src_co(scope, global, img, fallback_src_v, true)?;
    let iframe_doc = img_owner_iframe_doc(scope, img);
    let owner_doc = iframe_doc.or_else(|| img_owner_doc(scope, global, img));
    let full_url_s =
        resolve_img_url_in_doc(scope, global, &raw_src, iframe_doc, &mut cache.iframe_base);
    set_st_str(scope, st, b"currentSrc", &full_url_s);

    let (mode_str, cred_str, cors_key) = match co_attr.as_deref() {
        Some(v) if v.trim().eq_ignore_ascii_case("use-credentials") => {
            ("cors", "include", "use-credentials")
        }
        Some(_) => ("cors", "same-origin", "anonymous"),
        None => ("no-cors", "include", "no-cors"),
    };
    // fast-path: falls back to `prop_bool(img, "isConnected")` for proxies/non-packed nodes.
    let connected_at_req = conn_at_req
        || crate::dom_wrapper::dom_node_nid_and_brand_fast(img)
            .and_then(|(nid, _)| crate::dom_wrapper::iframe_fast_node_is_connected(scope, nid))
            .unwrap_or_else(|| prop_bool(scope, img, "isConnected"));
    if !check_img_load_csp_doc(
        scope,
        global,
        img,
        iframe_doc,
        &full_url_s,
        connected_at_req,
    ) {
        let evc = cache.ev_ctor(scope, global);
        img_fail_doc(scope, global, img, st, iframe_doc, evc);
        return legacy_ctx.map(|_| v8_str(scope, "__diting_csp_blocked").into());
    }
    if let Some(od) = owner_doc
        && let Some((cached_dims, cached_tainted)) =
            lookup_doc_avail_image(scope, od, &full_url_s, cors_key)
    {
        set_st_bool(scope, st, b"tainted", cached_tainted);
        let evc = cache.ev_ctor(scope, global);
        img_succeed_doc(scope, global, img, st, cached_dims, iframe_doc, evc);
        return legacy_ctx.map(|_| v8_str(scope, "__diting_csp_blocked").into());
    }

    let is_iframe_img = iframe_doc.is_some();
    let (target_perf, page_origin, page_href_v, is_iframe_tracked, sw_possible) = if let Some(od) =
        owner_doc
        && let Some(dc) = &cache.doc
        && dc.doc.strict_equals(od.into())
    {
        (dc.perf, dc.origin_v, dc.href_v, dc.tracked, dc.sw_possible)
    } else {
        let (tp, mut po_s, ph_s) = perf_rt::owner_rt_context(scope, global, img);
        if po_s.is_empty() {
            po_s = legacy_ctx
                .and_then(|c| idx_str_lossy(scope, c, 3))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    let raw = crate::document::document_url(scope)
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "about:blank".to_string());
                    origin_from_url_str(&raw)
                });
        }
        let (po_v, ph_v): (Local<v8::Value>, Local<v8::Value>) =
            (v8_str(scope, &po_s).into(), v8_str(scope, &ph_s).into());
        let tracked =
            owner_doc.is_some_and(|od| is_iframe_img || prop_obj(scope, od, "_iframeEl").is_some());
        let swp = sw_possibly_controls_img(scope, global, iframe_doc);
        if let Some(od) = owner_doc {
            cache.doc = Some(ImgDocCache {
                doc: od,
                perf: tp,
                origin_v: po_v,
                href_v: ph_v,
                tracked,
                sw_possible: swp,
            });
        }
        (tp, po_v, ph_v, tracked, swp)
    };

    // Coalesce concurrent duplicate non-SW image fetches in the same Document.
    let inflight_key_opt = (legacy_ctx.is_none() && !sw_possible)
        .then(|| owner_doc.map(|od| (od, avail_img_key_v8(scope, cors_key, &full_url_s))))
        .flatten();
    if let Some((od, avail_key)) = inflight_key_opt
        && let Some(map) = priv_get(scope, od, PRIV_DOC_INFLIGHT_IMGS)
            .and_then(|v| Local::<v8::Map>::try_from(v).ok())
        && let Some(leader_ctx) = map.get(scope, avail_key.into()).and_then(as_arr)
    {
        let w = leader_ctx
            .get_index(scope, 13)
            .and_then(as_arr)
            .unwrap_or_else(|| {
                let a = v8::Array::new(scope, 0);
                leader_ctx.set_index(scope, 13, a.into());
                a
            });
        let wb = w.length();
        let (sv, cv) = (
            v8::Number::new(scope, req_seq).into(),
            v8::Boolean::new(scope, connected_at_req).into(),
        );
        set_arr_vals(scope, w, wb, &[img.into(), st.into(), sv, cv]);
        if is_iframe_tracked {
            inc_doc_inflight_img(scope, od);
        }
        return None;
    }

    let ctx = legacy_ctx.unwrap_or_else(|| {
        let c = v8::Array::new(scope, 14);
        c.set_index(scope, 0, img.into());
        c.set_index(scope, 1, st.into());
        c.set_index(scope, 6, v8::Number::new(scope, req_seq).into());
        c.set_index(scope, 7, v8::Boolean::new(scope, connected_at_req).into());
        c
    });
    let full_url: Local<v8::Value> = v8_str(scope, &full_url_s).into();
    ctx.set_index(scope, 2, full_url);
    ctx.set_index(scope, 3, page_origin);
    if let Some(tp) = target_perf {
        let t = perf_api::perf_now_for_obj(scope, tp.into())
            .filter(|n| n.is_finite())
            .unwrap_or(0.0);
        ctx.set_index(scope, 4, v8::Number::new(scope, t).into());
        ctx.set_index(scope, 8, tp.into());
    } else if legacy_ctx.is_none() {
        let t = perf_api::fast_event_timestamp_now(scope).unwrap_or(0.0);
        ctx.set_index(scope, 4, v8::Number::new(scope, t).into());
    }
    ctx.set_index(scope, 5, v8::Boolean::new(scope, co_attr.is_some()).into());
    ctx.set_index(scope, 9, page_href_v);
    if let Some(od) = owner_doc {
        ctx.set_index(scope, 10, od.into());
        if is_iframe_tracked {
            ctx.set_index(scope, 12, v8::Boolean::new(scope, true).into());
            inc_doc_inflight_img(scope, od);
        }
    }
    ctx.set_index(scope, 11, istr(scope, cors_key.as_bytes()).into());

    let fetch_val = if sw_possible
        && let Some((sw_entry, cid)) =
            swf::sw_entry_for_element_or_incumbent(scope, global, Some(img))
        && let Some(sw_p) = swf::try_dispatch_sw_for_op_fetch(
            scope,
            global,
            sw_entry,
            &full_url_s,
            "GET",
            mode_str,
            "image",
            false,
            false,
            &cid,
        ) {
        Some(sw_p)
    } else {
        let (ops, op_fetch_fn) = cache.ops_fetch(scope, global)?;
        let args = [
            full_url,
            istr(scope, b"GET").into(),
            cache.hdr(scope, is_iframe_img),
            istr(scope, b"").into(),
            page_origin,
            istr(scope, mode_str.as_bytes()).into(),
            istr(scope, cred_str.as_bytes()).into(),
            istr(scope, b"\0about:client").into(),
        ];
        op_fetch_fn.call(scope, ops.into(), &args)
    };
    if legacy_ctx.is_some() {
        return fetch_val;
    }
    if let Some(p_val) = fetch_val
        && let Ok(p) = Local::<v8::Promise>::try_from(p_val)
        && let (Some(f_ok), Some(f_err)) = (
            mk_data_cb(scope, cb_img_fetch_ok, ctx.into()),
            mk_data_cb(scope, cb_img_fetch_err, ctx.into()),
        )
    {
        if let Some((od, avail_key)) = inflight_key_opt {
            let map = doc_priv_map(scope, od, PRIV_DOC_INFLIGHT_IMGS);
            let _ = map.set(scope, avail_key.into(), ctx.into());
        }
        let _ = p.then2(scope, f_ok, f_err);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn settle_inflight_waiters(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    ctx: Local<'_, v8::Array>,
    w_arr: Local<'_, v8::Array>,
    tracked_doc: Option<Local<'_, v8::Object>>,
    ok: bool,
    no_store: bool,
    tainted: bool,
    dims: Option<(f64, f64)>,
    ratio_opt: Option<f64>,
) {
    let mut cache = ImgBatchCache::default();
    let mut wi = 0u32;
    while wi + 4 <= w_arr.length() {
        let (w_img, w_st) = (idx_obj(scope, w_arr, wi), idx_obj(scope, w_arr, wi + 1));
        let (w_seq, w_conn) = (
            idx_f64(scope, w_arr, wi + 2).unwrap_or(0.0),
            idx_bool(scope, w_arr, wi + 3),
        );
        wi += 4;
        let (Some(w_img), Some(w_st)) = (w_img, w_st) else {
            continue;
        };
        let active = w_seq == 0.0 || get_st_num(scope, w_st, b"_seq").unwrap_or(0.0) == w_seq;
        if active && no_store {
            if let Some(od) = tracked_doc {
                dec_doc_inflight_img(scope, global, od);
            }
            let fb = ctx.get_index(scope, 2);
            let _ = run_one_img_fetch(
                scope, global, w_img, w_st, fb, w_seq, w_conn, None, &mut cache,
            );
            continue;
        }
        if active {
            let evc = cache.ev_ctor(scope, global);
            if ok {
                if ratio_opt.is_some() {
                    set_img_natural_ratio(scope, w_st, ratio_opt);
                }
                set_st_bool(scope, w_st, b"tainted", tainted);
                img_succeed_doc(scope, global, w_img, w_st, dims, tracked_doc, evc);
            } else {
                img_fail_doc(scope, global, w_img, w_st, tracked_doc, evc);
            }
        }
        if let Some(od) = tracked_doc {
            dec_doc_inflight_img(scope, global, od);
        }
    }
}

// Batched flush mode (`args.data()` is `Boolean(true)`) drains `PRIV_IMG_MICRO_Q`
// on `global`; legacy single-ctx mode (`args.data()` is `Array(13)`) runs one item.
webidl_cb!(pub(crate) fn cb_img_fetch_start(scope, args, mut rv) -> Option<()> {
    let global = scope.get_current_context().global(scope);
    let mut cache = ImgBatchCache::default();
    if args.data().is_boolean() {
        let q = priv_get(scope, global, PRIV_IMG_MICRO_Q).and_then(as_arr)?;
        let len = q.length();
        if len == 0 {
            return None;
        }
        // Swap out the queue BEFORE running callbacks so `onload`/`onerror`
        // setting a new `img.src` enqueues into a fresh next microtask.
        priv_set(scope, global, PRIV_IMG_MICRO_Q, v8::Array::new(scope, 0).into());
        let mut i = 0u32;
        while i + 5 <= len {
            let (img, st) = (idx_obj(scope, q, i), idx_obj(scope, q, i + 1));
            let fallback = q.get_index(scope, i + 2);
            let (seq, conn) = (idx_f64(scope, q, i + 3).unwrap_or(0.0), idx_bool(scope, q, i + 4));
            i += 5;
            if let (Some(img), Some(st)) = (img, st) {
                let _ = run_one_img_fetch(scope, global, img, st, fallback, seq, conn, None, &mut cache);
            }
        }
        return None;
    }
    let ctx = as_arr(args.data())?;
    let (img, st) = (idx_obj(scope, ctx, 0)?, idx_obj(scope, ctx, 1)?);
    let (seq, conn) = (idx_f64(scope, ctx, 6).unwrap_or(0.0), idx_bool(scope, ctx, 7));
    if let Some(v) = run_one_img_fetch(scope, global, img, st, ctx.get_index(scope, 2), seq, conn, Some(ctx), &mut cache) {
        rv.set(v);
    }
});

webidl_cb!(pub(crate) fn cb_img_fetch_ok(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let (img, st) = (idx_obj(scope, ctx, 0)?, idx_obj(scope, ctx, 1)?);
    delete_doc_inflight_leader(scope, ctx);
    if args.get(0).to_string(scope).is_some_and(|s| s.to_rust_string_lossy(scope) == "__diting_csp_blocked") {
        return None;
    }
    let waiters = ctx.get_index(scope, 13).and_then(as_arr);
    let req_seq = idx_f64(scope, ctx, 6).unwrap_or(0.0);
    let leader_active = req_seq == 0.0 || get_num(scope, st, "_seq").unwrap_or(0.0) == req_seq;
    let global = scope.get_current_context().global(scope);
    let tracked_doc = idx_bool(scope, ctx, 12).then(|| idx_obj(scope, ctx, 10)).flatten();
    if !leader_active && waiters.is_none() {
        if let Some(od) = tracked_doc {
            dec_doc_inflight_img(scope, global, od);
        }
        return None;
    }
    let (mut ok, mut tainted, mut body_b64) = (false, false, String::new());
    let parsed_obj = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0));
    if let Some(parsed) = parsed_obj {
        ok = (200..=299).contains(&prop_i32(scope, parsed, "status").unwrap_or(0));
        body_b64 = prop_to_str(scope, parsed, "bodyBase64").unwrap_or_default();
        if !idx_bool(scope, ctx, 5) {
            let orig = origin_from_url_str(&idx_str_lossy(scope, ctx, 2).unwrap_or_default());
            let is_cross = !orig.is_empty() && orig != idx_str_lossy(scope, ctx, 3).unwrap_or_default();
            if is_cross {
                set_bool(scope, parsed, "isOpaqueNoCors", true);
            }
            tainted = is_cross || prop_bool(scope, parsed, "isOpaqueNoCors") || prop_bool(scope, parsed, "corsTainted");
        }
    }
    if leader_active && let Some(full_url_v) = ctx.get_index(scope, 2).filter(|v| v.is_string()) {
        let start_t = idx_f64(scope, ctx, 4).unwrap_or(0.0);
        let tp = idx_obj(scope, ctx, 8);
        let po = idx_str_lossy(scope, ctx, 3).unwrap_or_default();
        let ph = idx_str_lossy(scope, ctx, 9).unwrap_or_default();
        let stv = v8::Number::new(scope, start_t);
        let parsed_v: Local<v8::Value> = parsed_obj.map_or_else(|| v8::null(scope).into(), Into::into);
        let opts = v8::Object::new(scope);
        perf_rt::apply_owner_rt_opts(scope, opts, tp, &po, &ph);
        v8::tc_scope!(let tc, scope);
        let init_v = istr(tc, b"img");
        let _ = call_global(tc, global, "__recordFetchTiming", &[stv.into(), full_url_v, init_v.into(), parsed_v, opts.into()]);
    }
    let no_store = parsed_obj.is_some_and(|p| response_has_no_store(scope, p));
    let (mut dims, mut ratio_opt) = (None, None);
    if ok {
        dims = dims_from_b64(scope, global, &body_b64);
        if let Some((w, h)) = dims {
            ratio_opt = (w > 0.0 && h > 0.0).then_some(w / h);
        } else if !body_b64.is_empty()
            && let Ok(raw) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, body_b64.as_bytes())
            && let Some((w, h, ratio)) = parse_svg_intrinsic_info(&raw)
        {
            ratio_opt = ratio;
            dims = Some((w, h));
        }
        if !no_store && let (Some(od), Some(url)) = (idx_obj(scope, ctx, 10), idx_str_lossy(scope, ctx, 2)) {
            let ck = idx_str_lossy(scope, ctx, 11).unwrap_or_else(|| "no-cors".to_string());
            record_doc_avail_image_ex(scope, od, &url, &ck, dims, tainted);
        }
        if leader_active {
            if ratio_opt.is_some() {
                set_img_natural_ratio(scope, st, ratio_opt);
            }
            set_bool(scope, st, "tainted", tainted);
            img_succeed_doc(scope, global, img, st, dims, tracked_doc, None);
        }
    } else if leader_active {
        img_fail_doc(scope, global, img, st, tracked_doc, None);
    }
    if let Some(od) = tracked_doc {
        dec_doc_inflight_img(scope, global, od);
    }
    if let Some(w_arr) = waiters {
        settle_inflight_waiters(scope, global, ctx, w_arr, tracked_doc, ok, no_store, tainted, dims, ratio_opt);
    }
});

webidl_cb!(pub(crate) fn cb_img_fetch_err(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let (img, st) = (idx_obj(scope, ctx, 0)?, idx_obj(scope, ctx, 1)?);
    delete_doc_inflight_leader(scope, ctx);
    let global = scope.get_current_context().global(scope);
    let tracked_doc = idx_bool(scope, ctx, 12).then(|| idx_obj(scope, ctx, 10)).flatten();
    img_fail_doc(scope, global, img, st, tracked_doc, None);
    if let Some(od) = tracked_doc {
        dec_doc_inflight_img(scope, global, od);
    }
    if let Some(w_arr) = ctx.get_index(scope, 13).and_then(as_arr) {
        settle_inflight_waiters(scope, global, ctx, w_arr, tracked_doc, false, false, false, None, None);
    }
});

fn img_st_load_direct(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
) {
    let Some((src, _)) = pick_img_src_co(scope, global, img, None, false) else {
        return;
    };
    set_st_bool(scope, st, b"complete", false);

    // Guard synchronously against `<img onerror="this.setAttribute('src', ...)">`
    // infinite reload loops before scheduling any async fetch microtask/timer.
    if priv_get(scope, img, PRIV_IMG_IN_ERR).is_some_and(|v| v.boolean_value(scope)) {
        let iframe_doc = img_owner_iframe_doc(scope, img);
        let full_url = resolve_img_url_in_doc(scope, global, &src, iframe_doc, &mut None);
        let prev = priv_get(scope, img, PRIV_IMG_LAST_FAILED_URL)
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope));
        let chain = priv_get(scope, img, PRIV_IMG_ERR_CHAIN)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0);
        if prev.as_deref() == Some(full_url.as_str()) || chain >= MAX_IMG_ERROR_CHAIN {
            return;
        }
        priv_set(
            scope,
            img,
            PRIV_IMG_ERR_CHAIN,
            v8::Integer::new(scope, chain.saturating_add(1)).into(),
        );
    } else if priv_get(scope, img, PRIV_IMG_ERR_CHAIN)
        .and_then(|v| v.int32_value(scope))
        .is_some_and(|n| n != 0)
    {
        priv_set(
            scope,
            img,
            PRIV_IMG_ERR_CHAIN,
            v8::Integer::new(scope, 0).into(),
        );
    }

    if let Some(is_blob) = is_data_or_blob_url(&src) {
        let iframe_doc = img_owner_iframe_doc(scope, img);
        let full_url = resolve_img_url_in_doc(scope, global, &src, iframe_doc, &mut None);
        let ctx = v8::Array::new(scope, 4);
        let v = [
            img.into(),
            st.into(),
            v8_str(scope, &full_url).into(),
            v8::Boolean::new(scope, is_blob).into(),
        ];
        set_arr_vals(scope, ctx, 0, &v);
        if let Some(cb) = mk_data_cb(scope, cb_img_timer_data_blob, ctx.into()) {
            let z = v8::Integer::new(scope, 0);
            let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
        }
        return;
    }

    let next_seq = get_st_num(scope, st, b"_seq").unwrap_or(0.0) + 1.0;
    set_st_num(scope, st, b"_seq", next_seq);
    // fast-path: falls back to `prop_bool(img, "isConnected")` for proxies/non-packed nodes.
    let conn_now = crate::dom_wrapper::dom_node_nid_and_brand_fast(img)
        .and_then(|(nid, _)| crate::dom_wrapper::iframe_fast_node_is_connected(scope, nid))
        .unwrap_or_else(|| prop_bool(scope, img, "isConnected"));

    // Enqueue into the per-realm batch array flushed by ONE cached microtask per tick.
    let q = priv_get(scope, global, PRIV_IMG_MICRO_Q)
        .and_then(as_arr)
        .unwrap_or_else(|| {
            let a = v8::Array::new(scope, 0);
            priv_set(scope, global, PRIV_IMG_MICRO_Q, a.into());
            a
        });
    let base = q.length();
    let (src_v, seq_v, conn_v) = (
        v8_str(scope, &src).into(),
        v8::Number::new(scope, next_seq).into(),
        v8::Boolean::new(scope, conn_now).into(),
    );
    set_arr_vals(
        scope,
        q,
        base,
        &[img.into(), st.into(), src_v, seq_v, conn_v],
    );
    if base == 0 {
        let flush_fn = priv_get_fn(scope, global, PRIV_IMG_FLUSH_FN).or_else(|| {
            let tv: Local<v8::Value> = v8::Boolean::new(scope, true).into();
            let f = mk_data_cb(scope, cb_img_fetch_start, tv)?;
            priv_set(scope, global, PRIV_IMG_FLUSH_FN, f.into());
            Some(f)
        });
        if let Some(f) = flush_fn {
            diting_runtime::vm::enqueue_current_microtask(scope, f);
        }
    }
}

// Shared `st.load()` method (reads `st` from `args.this()` and `img` from
// `PRIV_IMG_OWNER`, with fallback to legacy `data = [img, st]`).
webidl_cb!(pub(crate) fn cb_img_st_load(scope, global, args) -> Option<()> {
    let (img, st) = if let Some(pair) = as_arr(args.data()) {
        (idx_obj(scope, pair, 0)?, idx_obj(scope, pair, 1)?)
    } else {
        let st = args.this();
        (priv_get_obj(scope, st, PRIV_IMG_OWNER)?, st)
    };
    img_st_load_direct(scope, global, img, st);
});

fn shared_img_state_proto<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Local<'s, v8::Object> {
    if let Some(p) = priv_get_obj(scope, global, PRIV_IMG_STATE_PROTO) {
        return p;
    }
    let proto = v8::Object::new(scope);
    if let Some(load_fn) = v8::Function::builder_raw(cb_img_st_load)
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        let lk = istr(scope, b"load");
        let _ = proto.set(scope, lk.into(), load_fn.into());
    }
    priv_set(scope, global, PRIV_IMG_STATE_PROTO, proto.into());
    proto
}

pub(super) fn attach_img_state_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    w_arg: Local<'_, v8::Value>,
    h_arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let proto = shared_img_state_proto(scope, global);
    let w_v: Local<v8::Value> = if w_arg.is_undefined() {
        v8::null(scope).into()
    } else {
        v8::Integer::new_from_unsigned(scope, w_arg.uint32_value(scope)?).into()
    };
    let h_v: Local<v8::Value> = if h_arg.is_undefined() {
        v8::null(scope).into()
    } else {
        v8::Integer::new_from_unsigned(scope, h_arg.uint32_value(scope)?).into()
    };
    let keys: [Local<Name>; 5] = [
        istr(scope, b"complete").into(),
        istr(scope, b"naturalWidth").into(),
        istr(scope, b"naturalHeight").into(),
        istr(scope, b"w").into(),
        istr(scope, b"h").into(),
    ];
    let zero: Local<v8::Value> = v8::Integer::new(scope, 0).into();
    let vals = [v8::Boolean::new(scope, true).into(), zero, zero, w_v, h_v];
    let st = v8::Object::with_prototype_and_properties(scope, proto.into(), &keys, &vals);
    priv_set(scope, st, PRIV_IMG_OWNER, img.into());
    priv_set(scope, img, PRIV_IMG_STATE, st.into());
    Some(st)
}

webidl_cb!(pub(crate) fn cb_attach_img_state_fn(scope, args, mut rv) -> Option<()> {
    let img = as_obj(args.get(0))?;
    let global = scope.get_current_context().global(scope);
    rv_opt(&mut rv, attach_img_state_impl(scope, global, img, args.get(1), args.get(2)));
});

/// Single-stack image loader entry point for parser-inserted `<img src>`
/// elements inside iframes, auxiliary popups, and `innerHTML`/`document.write`.
pub(crate) fn trigger_img_load(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
) {
    let st = priv_get(scope, img, PRIV_IMG_STATE)
        .and_then(as_obj)
        .or_else(|| {
            let u: Local<v8::Value> = v8::undefined(scope).into();
            attach_img_state_impl(scope, global, img, u, u)
        });
    if let Some(st_obj) = st {
        img_st_load_direct(scope, global, img, st_obj);
    }
}

fn ctor_create_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    args: &v8::FunctionCallbackArguments<'_>,
    ctor_name: &str,
    tag: &str,
) -> Option<(Local<'s, v8::Object>, Local<'s, v8::Object>)> {
    if args.new_target().is_undefined() {
        svg_throw_type(
            scope,
            &format!(
                "Failed to construct '{ctor_name}': Please use the 'new' operator, this DOM object constructor cannot be called as a function."
            ),
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let doc = as_obj(args.data())
        .and_then(|w| prop_obj(scope, w, "document"))
        .or_else(|| {
            crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global)
                .and_then(|w| prop_obj(scope, w, "document"))
        })
        .or_else(|| prop_obj(scope, global, "document"))?;
    let t = v8_str(scope, tag);
    let el = call_method(scope, doc, "createElement", &[t.into()]).and_then(as_obj)?;
    Some((global, el))
}

webidl_cb!(pub(crate) fn cb_image_ctor(scope, args, mut rv) -> Option<()> {
    let (global, img) = ctor_create_el(scope, &args, "Image", "img")?;
    let (w_arg, h_arg) = (args.get(0), args.get(1));
    let st = attach_img_state_impl(scope, global, img, w_arg, h_arg)?;
    if !w_arg.is_undefined() && let Some(u) = prop_u32(scope, st, "w") {
        el_set_attr(scope, img, "width", &u.to_string());
    }
    if !h_arg.is_undefined() && let Some(u) = prop_u32(scope, st, "h") {
        el_set_attr(scope, img, "height", &u.to_string());
    }
    rv.set(img.into());
});

webidl_cb!(pub(crate) fn cb_audio_ctor(scope, args, mut rv) -> Option<()> {
    let (_, aud) = ctor_create_el(scope, &args, "Audio", "audio")?;
    el_set_attr(scope, aud, "preload", "auto");
    let src = args.get(0);
    if !src.is_undefined() {
        let s = src.to_string(scope)?.to_rust_string_lossy(scope);
        el_set_attr(scope, aud, "src", &s);
    }
    rv.set(aud.into());
});

// ---------- Body-Window reflecting on* cluster (split into htmlelem_win_on.rs)

pub(crate) fn install_image_audio_and_body_win(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    let install_ctor = |scope: &mut v8::PinScope<'_, '_>, name: &str, iface: &str, cb: RawCb| {
        if let Some(c) = v8::Function::builder_raw(cb).length(0).build(scope) {
            c.set_name(v8_str(scope, name));
            mark_native(scope, global, c);
            if let Some((_, p)) = svg_proto(scope, global, iface) {
                let co: Local<v8::Object> = c.into();
                set_prop(scope, co, "prototype", p.into());
            }
            set_prop(scope, global, name, c.into());
        }
    };
    if get_prop(scope, global, "Image").is_none_or(|v| v.is_undefined()) {
        if let Some(gf) = make_native_fn(scope, cb_img_state_lookup, "get", 1, None) {
            let bridge = v8::Object::new(scope);
            set_prop(scope, bridge, "get", gf.into());
            priv_set(scope, global, b"diting#g:imgState", bridge.into());
        }
        priv_set_fn(
            scope,
            global,
            b"diting#g:attachImgState",
            "",
            3,
            cb_attach_img_state_fn,
        );
        install_ctor(scope, "Image", "HTMLImageElement", cb_image_ctor);
    }
    if get_prop(scope, global, "Audio").is_none_or(|v| v.is_undefined()) {
        install_ctor(scope, "Audio", "HTMLAudioElement", cb_audio_ctor);
    }
    win_on::install_body_win_on_handlers(scope, global);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn b64_dims_cache_key_distinguishes_middle_byte_mutations() {
        let mut a = vec![b'A'; 4096];
        let mut b = a.clone();
        b[2048] = b'B';
        let ka = b64_dims_cache_key(&a);
        let kb = b64_dims_cache_key(&b);
        assert_eq!(ka.0, kb.0);
        assert_eq!(ka.3, kb.3);
        assert_eq!(ka.4, kb.4);
        assert_ne!((ka.1, ka.2), (kb.1, kb.2));

        // Tail mutation changes both hash and tail32 guard.
        a[4095] = b'Z';
        let kc = b64_dims_cache_key(&a);
        assert_ne!(kc.4, kb.4);
        assert_ne!((kc.1, kc.2), (kb.1, kb.2));
    }

    #[test]
    fn wave21c_img_inflight_coalescing_and_no_store_parity() {
        use std::rc::Rc;
        crate::init_runtime();
        let mut vm = diting_runtime::Vm::new();
        let dom = diting_dom::DomTree::new();
        let html = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("html"), false);
        let head = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("head"), false);
        let body = dom
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("body"), false);
        dom.append_child(dom.document(), html);
        dom.append_child(html, head);
        dom.append_child(html, body);
        crate::set_dom_tree(&mut vm, Some(dom));
        crate::set_dom_core(&mut vm, Rc::new(crate::DomCore::new()));
        vm.with_scope(|scope| {
            let g = scope.get_current_context().global(scope);
            crate::webidl::install_core_bootstrap(scope, g);
            crate::webidl::install_dom_core(scope, g);
            crate::webidl::install_html_core(scope, g);
            crate::webidl::install_streams_and_async(scope, g);
            crate::webidl::install_cssom_and_elements(scope, g);
            crate::webidl::install_fetch_and_forms_early(scope, g);
            crate::webidl::install_persona_and_timers(scope, g);
            crate::webidl::install_canvas_and_media_early(scope, g);
            crate::webidl::install_workers_iframes_storage(scope, g);
            crate::webidl::install_dom_html_apis(scope, g);
            crate::webidl::install_crypto_net_perf(scope, g);
            crate::webidl::apply_surface_stage(scope, g);
            crate::webidl::apply_interface_sweep_stage(scope, g);
            crate::webidl::install_cssom_svg_gaps(scope, g);
            crate::webidl::install_tail_and_security(scope, g);
            crate::webidl::apply_prototype_ladders_and_mixins(scope, g);
            crate::webidl::apply_final_chrome_shape(scope, g);
            crate::webidl::run_diting_init(scope, g, true);
            // Expose the stealth-hidden private `_OPS` handle for mocking in this test.
            let ops = prop_obj(scope, g, "_OPS").unwrap_or_else(|| {
                let o = v8::Object::new(scope);
                priv_set(scope, g, crate::webidl::core::v8_util::PRIV_OPS, o.into());
                o
            });
            set_prop(scope, g, "__testOps", ops.into());
        });
        let res = vm
            .eval_string(
                r#"
                (() => {
                    let fetchCalls = [];
                    let resolvers = [];
                    let swFlagCalls = 0;
                    const ops = globalThis.__testOps;
                    const origSwFlags = ops.op_sw_state_flags;
                    ops.op_sw_state_flags = function() {
                        swFlagCalls++;
                        return origSwFlags ? origSwFlags.call(this) : 0;
                    };
                    ops.op_fetch_url = function(url) {
                        fetchCalls.push(url);
                        return new Promise((resolve) => {
                            resolvers.push({ url, resolve });
                        });
                    };

                    // Case 1: Two concurrent images with same URL coalesce into ONE fetch.
                    const a = document.createElement('img');
                    const b = document.createElement('img');
                    let loads = [];
                    a.onload = () => loads.push('a:' + a.naturalWidth + 'x' + a.naturalHeight);
                    b.onload = () => loads.push('b:' + b.naturalWidth + 'x' + b.naturalHeight);
                    a.src = 'https://example.test/shared.png';
                    b.src = 'https://example.test/shared.png';

                    // Case 2: Two concurrent images with Cache-Control: no-store re-fetch waiter.
                    const c = document.createElement('img');
                    const d = document.createElement('img');
                    c.onload = () => loads.push('c:' + c.naturalWidth);
                    d.onload = () => loads.push('d:' + d.naturalWidth);
                    c.src = 'https://example.test/nostore.png';
                    d.src = 'https://example.test/nostore.png';

                    globalThis.__w21_check = () => ({ fetchCalls, resolvers, loads, swFlagCalls });
                    return 'queued';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(res, "queued");
        vm.with_scope(|scope| {
            diting_runtime::vm::perform_current_microtask_checkpoint(scope);
        });
        let step1 = vm
            .eval_string(
                r#"
                (() => {
                    const st = globalThis.__w21_check();
                    if (st.swFlagCalls !== 0) throw new Error('expected 0 op_sw_state_flags calls without SW, got ' + st.swFlagCalls);
                    if (st.fetchCalls.length !== 2) throw new Error('expected 2 coalesced fetches, got ' + JSON.stringify(st.fetchCalls));
                    const SVG_24X16 = 'PHN2ZyB3aWR0aD0iMjQiIGhlaWdodD0iMTYiPjwvc3ZnPg==';
                    st.resolvers[0].resolve({ status: 200, headers: {}, bodyBase64: SVG_24X16 });
                    st.resolvers[1].resolve({ status: 200, headers: { 'Cache-Control': 'no-store' }, bodyBase64: SVG_24X16 });
                    return 'resolved1';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(step1, "resolved1");
        vm.with_scope(|scope| {
            diting_runtime::vm::perform_current_microtask_checkpoint(scope);
        });
        let step2 = vm
            .eval_string(
                r#"
                (() => {
                    const st = globalThis.__w21_check();
                    if (st.fetchCalls.length !== 3) throw new Error('expected no-store waiter re-fetch (total 3), got ' + st.fetchCalls.length);
                    const SVG_24X16 = 'PHN2ZyB3aWR0aD0iMjQiIGhlaWdodD0iMTYiPjwvc3ZnPg==';
                    st.resolvers[2].resolve({ status: 200, headers: { 'Cache-Control': 'no-store' }, bodyBase64: SVG_24X16 });
                    return 'resolved2';
                })()
                "#,
            )
            .unwrap();
        assert_eq!(step2, "resolved2");
        vm.with_scope(|scope| {
            diting_runtime::vm::perform_current_microtask_checkpoint(scope);
        });
        let done = vm
            .eval_string(
                r#"
                (() => {
                    const st = globalThis.__w21_check();
                    if (st.loads.join(',') !== 'a:24x16,b:24x16,c:24,d:24') {
                        throw new Error('unexpected loads: ' + st.loads.join(','));
                    }
                    return 'ok:' + st.loads.join(',');
                })()
                "#,
            )
            .unwrap();
        assert_eq!(done, "ok:a:24x16,b:24x16,c:24,d:24");
    }
}
