//! Split partner: `Image` & `Audio` constructors/state loaders
//! (`__diting_imgState`, `__diting_attachImgState`) and body-window reflecting
//! `on*` event handlers (`_BODY_WINDOW_EVENT_SET`, `_bodyWindowInline`,
//! `__diting_installWindowOnHandlers`).

use crate::webidl::core::v8_helpers::{priv_set_fn, rv_opt};
use crate::webidl::core::v8_util::{
    as_arr, as_obj, idx_bool, idx_f64, idx_obj, idx_str_lossy, priv_call, priv_get, priv_set,
    prop_arr, prop_bool, prop_fn, prop_i32, prop_obj, prop_set, prop_to_str, prop_u32,
    set_prop_i32, set_prop_str, webidl_cb,
};
use v8::{Local, Name, PropertyDescriptor};

use super::htmlelem_core::push_hide_list;
use super::htmlelem_media_img::{base64_encode_u8, dispatch_simple_ev};
use crate::webidl::crypto::crypto_keys::set_bool;
use crate::webidl::dom::dom_shims_core::install_hidden_val;
use crate::webidl::fetch::blob_form::{call_global, call_method, get_prop, set_prop, v8_str};
use crate::webidl::finalize::finalize_window::{RawCb, make_native_fn, mark_native};
use crate::webidl::svg::svg_values::{
    el_get_attr, el_set_attr, get_num, set_num, svg_dacc, svg_proto, svg_throw_type,
};

pub(crate) const PRIV_IMG_STATE: &[u8] = b"diting#img_state";
pub const PRIV_IMG_IN_ERR: &[u8] = b"diting#img_in_err";
pub(crate) const PRIV_IMG_SUPPRESS_ATTR_LOAD: &[u8] = b"diting#img_suppress_attr_load";
pub const PRIV_IMG_LAST_FAILED_URL: &[u8] = b"diting#img_last_failed_url";
pub(crate) const PRIV_IMG_ERR_CHAIN: &[u8] = b"diting#img_err_chain";
pub(crate) const MAX_IMG_ERROR_CHAIN: i32 = 4;
const PRIV_DOC_AVAIL_IMAGES: &[u8] = b"diting#doc_avail_imgs";
const PRIV_IMG_BARRIER_CB: &[u8] = b"diting#img_barrier_cb";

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

fn doc_avail_images_map<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
) -> Local<'s, v8::Map> {
    if let Some(m) =
        priv_get(scope, doc, PRIV_DOC_AVAIL_IMAGES).and_then(|v| Local::<v8::Map>::try_from(v).ok())
    {
        return m;
    }
    let m = v8::Map::new(scope);
    priv_set(scope, doc, PRIV_DOC_AVAIL_IMAGES, m.into());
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
    let map = doc_avail_images_map(scope, doc);
    let key = v8_str(scope, &format!("{cors_key}\0{resolved_url}"));
    let arr = v8::Array::new(scope, 3);
    if let Some((w, h)) = dims {
        arr.set_index(scope, 0, v8::Number::new(scope, w).into());
        arr.set_index(scope, 1, v8::Number::new(scope, h).into());
    } else {
        arr.set_index(scope, 0, v8::null(scope).into());
        arr.set_index(scope, 1, v8::null(scope).into());
    }
    arr.set_index(scope, 2, v8::Boolean::new(scope, tainted).into());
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
    let key = v8_str(scope, &format!("{cors_key}\0{resolved_url}"));
    let val = map.get(scope, key.into())?;
    if val.is_undefined() {
        return None;
    }
    if let Some(arr) = as_arr(val) {
        let dims = if arr.get_index(scope, 0).is_some_and(|v| v.is_number()) {
            let w = idx_f64(scope, arr, 0).unwrap_or(0.0);
            let h = idx_f64(scope, arr, 1).unwrap_or(0.0);
            Some((w, h))
        } else {
            None
        };
        let tainted = arr
            .get_index(scope, 2)
            .is_some_and(|v| v.boolean_value(scope));
        return Some((dims, tainted));
    }
    Some((None, false))
}

fn response_has_no_store(scope: &mut v8::PinScope<'_, '_>, parsed: Local<'_, v8::Object>) -> bool {
    let Some(hdrs) = prop_obj(scope, parsed, "headers") else {
        return false;
    };
    let Some(names) = hdrs.get_own_property_names(scope, Default::default()) else {
        return false;
    };
    for i in 0..names.length() {
        let Some(k) = names.get_index(scope, i) else {
            continue;
        };
        if k.to_rust_string_lossy(scope)
            .eq_ignore_ascii_case("cache-control")
            && let Some(v) = hdrs.get(scope, k).filter(|v| v.is_string())
            && v.to_rust_string_lossy(scope)
                .to_ascii_lowercase()
                .contains("no-store")
        {
            return true;
        }
    }
    false
}

fn notify_img_barrier(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
) {
    if let Some(cb_v) = priv_get(scope, img, PRIV_IMG_BARRIER_CB)
        && let Ok(cb) = Local::<v8::Function>::try_from(cb_v)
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
    if prop_obj(scope, doc, "_iframeEl").is_none() {
        return;
    }
    let cur = prop_i32(scope, doc, "_ditingInflightImgs").unwrap_or(0);
    set_prop_i32(scope, doc, "_ditingInflightImgs", cur + 1);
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

type B64DimsSlot = (usize, u64, u64, [u8; 32], [u8; 32], Option<(f64, f64)>);

thread_local! {
    static B64_DIMS_TLS_CACHE: std::cell::RefCell<Box<[B64DimsSlot; 64]>> =
        std::cell::RefCell::new(Box::new([(0, 0, 0, [0; 32], [0; 32], None); 64]));
}

#[inline]
fn b64_dims_cache_key(b: &[u8]) -> (usize, u64, u64, [u8; 32], [u8; 32]) {
    let mut h1 = (b.len() as u64) ^ 0xcbf2_9ce4_8422_2325;
    let mut h2 = 0x9e37_79b9_7f4a_7c15u64;
    for c in b.chunks(8) {
        let mut buf = [0u8; 8];
        buf[..c.len()].copy_from_slice(c);
        let w = u64::from_le_bytes(buf);
        h1 = (h1.rotate_left(5) ^ w).wrapping_mul(0x517c_c1b7_2722_0a95);
        h2 = (h2.rotate_left(7) ^ w.swap_bytes()).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    let (mut hd, mut tl, n) = ([0u8; 32], [0u8; 32], b.len().min(32));
    hd[..n].copy_from_slice(&b[..n]);
    tl[..n].copy_from_slice(&b[b.len() - n..]);
    (b.len(), h1 ^ (h2 >> 33), h2 ^ (h1 >> 31), hd, tl)
}

fn dims_from_b64(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    b64: &str,
) -> Option<(f64, f64)> {
    if b64.is_empty() {
        return None;
    }
    let (len, h1, h2, hd, tl) = b64_dims_cache_key(b64.as_bytes());
    let slot = (h1 as usize) & 63;
    if let Some(hit) = B64_DIMS_TLS_CACHE.with(|c| {
        let e = &c.borrow()[slot];
        (e.0 == len && e.1 == h1 && e.2 == h2 && e.3 == hd && e.4 == tl).then_some(e.5)
    }) {
        return hit;
    }
    v8::tc_scope!(let tc, scope);
    let ops = prop_obj(tc, global, "_OPS")?;
    let bv = v8_str(tc, b64);
    let raw = call_method(tc, ops, "op_image_info", &[bv.into()])?;
    let d_obj = crate::webidl::core::v8_util::as_obj_or_parse_json(tc, raw)?;
    let res = get_num(tc, d_obj, "width")
        .filter(|&w| w > 0.0)
        .map(|dw| (dw, get_num(tc, d_obj, "height").unwrap_or(0.0)));
    B64_DIMS_TLS_CACHE.with(|c| c.borrow_mut()[slot] = (len, h1, h2, hd, tl, res));
    res
}

pub(super) fn img_owner_iframe_doc<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    img: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let od = crate::webidl::core::v8_util::owner_doc_get(scope, img.into())
        .and_then(as_obj)
        .or_else(|| prop_obj(scope, img, "ownerDocument"))?;
    prop_obj(scope, od, "_iframeEl").map(|_| od)
}

fn dispatch_img_ev_in_realm(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    ev_name: &str,
) {
    let iframe_win = img_owner_iframe_doc(scope, img)
        .and_then(|od| prop_obj(scope, od, "_iframeEl"))
        .and_then(|el| prop_obj(scope, el, "_iframeWin"));
    if let Some(w) = iframe_win {
        let saved =
            crate::webidl::iframe::iframe_nav::swap_incumbent_window(scope, global, w.into());
        {
            v8::tc_scope!(let tc, scope);
            dispatch_simple_ev(tc, global, img, ev_name);
        }
        crate::webidl::iframe::iframe_nav::restore_incumbent_window(scope, global, saved);
    } else {
        v8::tc_scope!(let tc, scope);
        dispatch_simple_ev(tc, global, img, ev_name);
    }
}

fn parse_svg_len_px(raw: &str) -> Option<f64> {
    let s = raw.trim();
    if s.is_empty() || s.ends_with('%') {
        return None;
    }
    let (num_s, unit) = if let Some(p) = s.strip_suffix("px") {
        (p, 1.0)
    } else if let Some(p) = s.strip_suffix("pt") {
        (p, 96.0 / 72.0)
    } else if let Some(p) = s.strip_suffix("pc") {
        (p, 16.0)
    } else if let Some(p) = s.strip_suffix("in") {
        (p, 96.0)
    } else if let Some(p) = s.strip_suffix("cm") {
        (p, 96.0 / 2.54)
    } else if let Some(p) = s.strip_suffix("mm") {
        (p, 96.0 / 25.4)
    } else if let Some(p) = s.strip_suffix("em") {
        (p, 16.0)
    } else {
        (s, 1.0)
    };
    let v = num_s.trim().parse::<f64>().ok()?;
    (v.is_finite() && v > 0.0).then_some(v * unit)
}

/// Extract intrinsic `(natural_width, natural_height, optional_aspect_ratio)`
/// from an SVG payload using the CSS Images §5.3 default sizing algorithm
/// against the 300×150 default object size.
fn parse_svg_intrinsic_info(bytes: &[u8]) -> Option<(f64, f64, Option<f64>)> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let head = std::str::from_utf8(&bytes[..bytes.len().min(8192)]).ok()?;
    let lower = head.to_ascii_lowercase();
    let svg_pos = lower.find("<svg")?;
    let after_name = lower.as_bytes().get(svg_pos + 4).copied()?;
    if !matches!(after_name, b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'/') {
        return None;
    }
    let rest = &head[svg_pos + 4..];
    let mut quote: Option<u8> = None;
    let mut close_idx = None;
    for (idx, b) in rest.bytes().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else if b == b'"' || b == b'\'' {
            quote = Some(b);
        } else if b == b'>' {
            close_idx = Some(idx);
            break;
        }
    }
    let attrs_s = &rest[..close_idx?];
    let mut width_v: Option<f64> = None;
    let mut height_v: Option<f64> = None;
    let mut vb_ratio: Option<f64> = None;
    let ab = attrs_s.as_bytes();
    let mut i = 0;
    while i < ab.len() {
        while i < ab.len() && (ab[i].is_ascii_whitespace() || ab[i] == b'/') {
            i += 1;
        }
        let ns = i;
        while i < ab.len() && !ab[i].is_ascii_whitespace() && ab[i] != b'=' && ab[i] != b'/' {
            i += 1;
        }
        let name = &attrs_s[ns..i];
        while i < ab.len() && ab[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= ab.len() || ab[i] != b'=' {
            continue;
        }
        i += 1;
        while i < ab.len() && ab[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= ab.len() {
            break;
        }
        let val = if ab[i] == b'"' || ab[i] == b'\'' {
            let q = ab[i];
            i += 1;
            let vs = i;
            while i < ab.len() && ab[i] != q {
                i += 1;
            }
            let v = &attrs_s[vs..i];
            if i < ab.len() {
                i += 1;
            }
            v
        } else {
            let vs = i;
            while i < ab.len() && !ab[i].is_ascii_whitespace() {
                i += 1;
            }
            &attrs_s[vs..i]
        };
        if name.eq_ignore_ascii_case("width") {
            width_v = parse_svg_len_px(val);
        } else if name.eq_ignore_ascii_case("height") {
            height_v = parse_svg_len_px(val);
        } else if name.eq_ignore_ascii_case("viewbox") {
            let nums: Vec<f64> = val
                .split(|c: char| c.is_ascii_whitespace() || c == ',')
                .filter(|s| !s.is_empty())
                .filter_map(|s| s.parse::<f64>().ok())
                .collect();
            if nums.len() == 4 && nums[2] > 0.0 && nums[3] > 0.0 {
                vb_ratio = Some(nums[2] / nums[3]);
            }
        }
    }
    match (width_v, height_v, vb_ratio) {
        (Some(w), Some(h), _) => Some((w, h, Some(w / h))),
        (Some(w), None, Some(r)) => Some((w, (w / r).round().max(1.0), Some(r))),
        (None, Some(h), Some(r)) => Some(((h * r).round().max(1.0), h, Some(r))),
        (None, None, Some(r)) => {
            // Contain constraint inside 300x150 default object size.
            if 300.0 / r <= 150.0 {
                Some((300.0, (300.0 / r).round().max(1.0), Some(r)))
            } else {
                Some(((150.0 * r).round().max(1.0), 150.0, Some(r)))
            }
        }
        (Some(w), None, None) => Some((w, 150.0, None)),
        (None, Some(h), None) => Some((300.0, h, None)),
        (None, None, None) => Some((300.0, 150.0, None)),
    }
}

fn set_img_natural_ratio(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Object>,
    ratio: Option<f64>,
) {
    match ratio {
        Some(r) if r.is_finite() && r > 0.0 => set_num(scope, st, "naturalRatio", r),
        _ => {
            let nl = v8::null(scope);
            set_prop(scope, st, "naturalRatio", nl.into());
        }
    }
}

fn img_succeed(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
    dims: Option<(f64, f64)>,
) {
    set_bool(scope, st, "complete", true);
    if let Some((dw, dh)) = dims {
        set_num(scope, st, "naturalWidth", dw);
        set_num(scope, st, "naturalHeight", dh);
        if get_prop(scope, st, "naturalRatio").is_none_or(|v| v.is_undefined()) {
            let r = (dw > 0.0 && dh > 0.0).then_some(dw / dh);
            set_img_natural_ratio(scope, st, r);
        }
    } else {
        let nw = get_num(scope, img, "naturalWidth")
            .filter(|&v| v != 0.0 && !v.is_nan())
            .or_else(|| get_num(scope, img, "width").filter(|&v| v != 0.0 && !v.is_nan()))
            .unwrap_or(0.0);
        let nh = get_num(scope, img, "naturalHeight")
            .filter(|&v| v != 0.0 && !v.is_nan())
            .or_else(|| get_num(scope, img, "height").filter(|&v| v != 0.0 && !v.is_nan()))
            .unwrap_or(0.0);
        set_num(scope, st, "naturalWidth", nw);
        set_num(scope, st, "naturalHeight", nh);
    }
    dispatch_img_ev_in_realm(scope, global, img, "load");
    notify_img_barrier(scope, global, img);
}

fn img_fail(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    st: Local<'_, v8::Object>,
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
    dispatch_img_ev_in_realm(scope, global, img, "error");
    priv_set(scope, img, PRIV_IMG_IN_ERR, restore_v);
    notify_img_barrier(scope, global, img);
}

fn check_img_load_csp(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    full_url: &str,
    connected_at_req: bool,
) -> bool {
    if crate::webidl::security::csp_report::consume_prechecked_img_csp(scope, global, full_url) {
        return true;
    }
    if let Some(od) = img_owner_iframe_doc(scope, img) {
        let tgt = (connected_at_req || prop_bool(scope, img, "isConnected")).then_some(img);
        return crate::webidl::security::csp_report::check_iframe_subresource_csp(
            scope, global, od, tgt, "img", full_url,
        );
    }
    if let Some(check) =
        crate::webidl::core::v8_util::priv_get_fn(scope, global, b"diting#g:checkElementCsp")
    {
        let kind_v = v8_str(scope, "img");
        let url_v = v8_str(scope, full_url);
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
    let img = idx_obj(scope, ctx, 0)?;
    let st = idx_obj(scope, ctx, 1)?;
    let full_url = idx_str_lossy(scope, ctx, 2).unwrap_or_default();
    let is_blob = idx_bool(scope, ctx, 3);
    let global = scope.get_current_context().global(scope);
    if !check_img_load_csp(scope, global, img, &full_url, true) {
        img_fail(scope, global, img, st);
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
            let b64 = full_url.split_once(',').map(|(_, p)| p).unwrap_or("");
            dims_from_b64(scope, global, b64)
        };
        img_succeed(scope, global, img, st, dims);
        return None;
    }
    let Some(u8a) = prop_obj(scope, global, "__blobObjs")
        .and_then(|bo| get_prop(scope, bo, &full_url))
        .and_then(as_obj)
        .and_then(|b| get_prop(scope, b, "_bytes"))
        .and_then(|v| Local::<v8::Uint8Array>::try_from(v).ok())
    else {
        img_fail(scope, global, img, st);
        return None;
    };
    let mut bytes = vec![0u8; u8a.byte_length()];
    u8a.copy_contents(&mut bytes);
    let dims = dims_from_b64(scope, global, &base64_encode_u8(&bytes));
    img_succeed(scope, global, img, st, dims);
});

// ctx = [0: img, 1: st, 2: rawSrcOrFullUrl, 3: pageOrigin, 4: start_t, 5: isCors,
//        6: seq, 7: connectedAtReq, 8: targetPerf, 9: pageHref, 10: ownerDoc, 11: corsKey]
webidl_cb!(pub(crate) fn cb_img_fetch_start(scope, args, mut rv) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let img = idx_obj(scope, ctx, 0)?;
    let st = idx_obj(scope, ctx, 1)?;
    let req_seq = idx_f64(scope, ctx, 6).unwrap_or(0.0);
    let cur_seq = get_num(scope, st, "_seq").unwrap_or(0.0);
    if req_seq != 0.0 && cur_seq != req_seq {
        rv.set(v8_str(scope, "__diting_csp_blocked").into());
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let raw_src = super::htmlelem_img_srcset::pick_img_source_url_dom(scope, global, img)
        .filter(|s| !s.is_empty())
        .or_else(|| idx_str_lossy(scope, ctx, 2).filter(|s| !s.is_empty()))?;
    // HTML §4.8.4.3.5: resolve `src` and snapshot the initiating document AFTER
    // awaiting a stable state (this microtask), so synchronous reparenting
    // before the microtask adopts the fetch into the destination document while
    // reparenting after the fetch starts preserves the initiating document.
    let owner_doc = img_owner_doc(scope, global, img);
    let full_url_s = if let Some(od) = img_owner_iframe_doc(scope, img) {
        let base = crate::webidl::iframe::iframe_scripts::iframe_doc_base_url(scope, global, od);
        let trimmed = raw_src.trim();
        url::Url::parse(trimmed)
            .ok()
            .or_else(|| {
                url::Url::parse(&base)
                    .ok()
                    .and_then(|b| b.join(trimmed).ok())
            })
            .map(|u| u.to_string())
            .unwrap_or(raw_src)
    } else {
        let src_v = v8_str(scope, &raw_src);
        call_global(scope, global, "_resolveUrl", &[src_v.into()])
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or(raw_src)
    };
    let full_url: Local<v8::Value> = v8_str(scope, &full_url_s).into();
    ctx.set_index(scope, 2, full_url);

    let (target_perf, mut page_origin_s, page_href_s) =
        crate::webidl::perf::perf_rt::owner_rt_context(scope, global, img);
    if page_origin_s.is_empty() {
        page_origin_s = idx_str_lossy(scope, ctx, 3).unwrap_or_default();
    }
    let page_origin: Local<v8::Value> = v8_str(scope, &page_origin_s).into();
    ctx.set_index(scope, 3, page_origin);
    if let Some(tp) = target_perf {
        let start_t = call_method(scope, tp, "now", &[])
            .and_then(|v| v.number_value(scope))
            .unwrap_or(0.0);
        ctx.set_index(scope, 4, v8::Number::new(scope, start_t).into());
        ctx.set_index(scope, 8, tp.into());
    }
    let ph_v = v8_str(scope, &page_href_s);
    ctx.set_index(scope, 9, ph_v.into());
    if let Some(od) = owner_doc {
        ctx.set_index(scope, 10, od.into());
    }
    set_prop_str(scope, st, "currentSrc", &full_url_s);

    let co_attr = el_get_attr(scope, img, "crossorigin");
    let (mode_str, cred_str, cors_key) = match co_attr.as_deref() {
        Some(v) if v.trim().eq_ignore_ascii_case("use-credentials") => {
            ("cors", "include", "use-credentials")
        }
        Some(_) => ("cors", "same-origin", "anonymous"),
        None => ("no-cors", "include", "no-cors"),
    };
    ctx.set_index(scope, 5, v8::Boolean::new(scope, co_attr.is_some()).into());
    let ck_v = v8_str(scope, cors_key);
    ctx.set_index(scope, 11, ck_v.into());

    let connected_at_req = idx_bool(scope, ctx, 7) || prop_bool(scope, img, "isConnected");
    let is_iframe_img = img_owner_iframe_doc(scope, img).is_some();
    if !check_img_load_csp(scope, global, img, &full_url_s, connected_at_req) {
        img_fail(scope, global, img, st);
        rv.set(v8_str(scope, "__diting_csp_blocked").into());
        return None;
    }

    // HTML §4.8.4.3.5 step 8: consult the initiating Document's list of
    // available images before starting a new fetch (reusing an available image
    // resolves immediately without creating a duplicate Resource Timing entry).
    if let Some(od) = owner_doc
        && let Some((cached_dims, cached_tainted)) =
            lookup_doc_avail_image(scope, od, &full_url_s, cors_key)
        {
            set_bool(scope, st, "tainted", cached_tainted);
            img_succeed(scope, global, img, st, cached_dims);
            rv.set(v8_str(scope, "__diting_csp_blocked").into());
            return None;
        }

    if let Some(od) = owner_doc
        && prop_obj(scope, od, "_iframeEl").is_some() {
            ctx.set_index(scope, 12, v8::Boolean::new(scope, true).into());
            inc_doc_inflight_img(scope, od);
        }

    if let Some((sw_entry, cid)) =
        crate::webidl::worker::service_worker_fetch::sw_entry_for_element_or_incumbent(
            scope,
            global,
            Some(img),
        )
        && let Some(sw_p) =
            crate::webidl::worker::service_worker_fetch::try_dispatch_sw_for_op_fetch(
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
            )
        {
            rv.set(sw_p);
            return None;
        }
    let ops = prop_obj(scope, global, "_OPS")?;
    let get_s = v8_str(scope, "GET");
    let hdr_s = v8_str(
        scope,
        if is_iframe_img {
            "{\"__diting_resource_type\":\"Image\",\"Sec-Fetch-Dest\":\"image\",\"__diting_skip_doc_csp\":\"1\"}"
        } else {
            "{\"__diting_resource_type\":\"Image\",\"Sec-Fetch-Dest\":\"image\"}"
        },
    );
    let empty_s = v8_str(scope, "");
    let mode_s = v8_str(scope, mode_str);
    let cred_s = v8_str(scope, cred_str);
    let ref_s = v8_str(scope, "\0about:client");
    if let Some(p) = call_method(
        scope,
        ops,
        "op_fetch_url",
        &[
            full_url,
            get_s.into(),
            hdr_s.into(),
            empty_s.into(),
            page_origin,
            mode_s.into(),
            cred_s.into(),
            ref_s.into(),
        ],
    ) {
        rv.set(p);
    }
});

webidl_cb!(pub(crate) fn cb_img_fetch_ok(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let img = idx_obj(scope, ctx, 0)?;
    let st = idx_obj(scope, ctx, 1)?;
    if let Some(raw_str) = args.get(0).to_string(scope)
        && raw_str.to_rust_string_lossy(scope) == "__diting_csp_blocked" {
            return None;
        }
    let req_seq = idx_f64(scope, ctx, 6).unwrap_or(0.0);
    let cur_seq = get_num(scope, st, "_seq").unwrap_or(0.0);
    let global = scope.get_current_context().global(scope);
    let tracked_doc = idx_bool(scope, ctx, 12)
        .then(|| idx_obj(scope, ctx, 10))
        .flatten();
    if req_seq != 0.0 && cur_seq != req_seq {
        if let Some(od) = tracked_doc {
            dec_doc_inflight_img(scope, global, od);
        }
        return None;
    }
    let mut ok = false;
    let mut tainted = false;
    let mut body_b64 = String::new();
    let parsed_obj = crate::webidl::core::v8_util::as_obj_or_parse_json(scope, args.get(0));
    if let Some(parsed) = parsed_obj {
        let status_code = prop_i32(scope, parsed, "status").unwrap_or(0);
        ok = (200..=299).contains(&status_code);
        body_b64 = prop_to_str(scope, parsed, "bodyBase64").unwrap_or_default();
        let is_cors = idx_bool(scope, ctx, 5);
        if !is_cors {
            let page_origin = idx_str_lossy(scope, ctx, 3).unwrap_or_default();
            let full_url_s = idx_str_lossy(scope, ctx, 2).unwrap_or_default();
            let is_cross = {
                v8::tc_scope!(let tc, scope);
                prop_fn(tc, global, "URL")
                    .and_then(|uc| {
                        let uv = v8_str(tc, &full_url_s);
                        uc.new_instance(tc, &[uv.into()])
                    })
                    .and_then(|uo| get_prop(tc, uo, "origin"))
                    .map(|v| v.to_rust_string_lossy(tc))
                    .is_some_and(|o| !o.is_empty() && o != page_origin)
            };
            if is_cross {
                set_bool(scope, parsed, "isOpaqueNoCors", true);
            }
            tainted = is_cross
                || prop_bool(scope, parsed, "isOpaqueNoCors")
                || prop_bool(scope, parsed, "corsTainted");
        }
    }
    if let Some(full_url_v) = ctx.get_index(scope, 2).filter(|v| v.is_string()) {
        let start_t = idx_f64(scope, ctx, 4).unwrap_or(0.0);
        let stv = v8::Number::new(scope, start_t);
        let init_v = v8_str(scope, "img");
        let parsed_v: Local<v8::Value> = parsed_obj
            .map(|p| p.into())
            .unwrap_or_else(|| v8::null(scope).into());
        let opts = v8::Object::new(scope);
        let target_perf = idx_obj(scope, ctx, 8);
        let page_origin = idx_str_lossy(scope, ctx, 3).unwrap_or_default();
        let page_href = idx_str_lossy(scope, ctx, 9).unwrap_or_default();
        crate::webidl::perf::perf_rt::apply_owner_rt_opts(
            scope,
            opts,
            target_perf,
            &page_origin,
            &page_href,
        );
        v8::tc_scope!(let tc, scope);
        let _ = call_global(
            tc,
            global,
            "__recordFetchTiming",
            &[stv.into(), full_url_v, init_v.into(), parsed_v, opts.into()],
        );
    }
    if ok {
        let mut dims = dims_from_b64(scope, global, &body_b64);
        if let Some((w, h)) = dims {
            set_img_natural_ratio(scope, st, (w > 0.0 && h > 0.0).then_some(w / h));
        } else if !body_b64.is_empty()
            && let Ok(raw) = base64::Engine::decode(
                &base64::engine::general_purpose::STANDARD,
                body_b64.as_bytes(),
            )
                && let Some((w, h, ratio)) = parse_svg_intrinsic_info(&raw) {
                    set_img_natural_ratio(scope, st, ratio);
                    dims = Some((w, h));
                }
        set_bool(scope, st, "tainted", tainted);
        if let (Some(od), Some(full_url_s), Some(parsed)) = (
            idx_obj(scope, ctx, 10),
            idx_str_lossy(scope, ctx, 2),
            parsed_obj,
        )
            && !response_has_no_store(scope, parsed) {
                let cors_key = idx_str_lossy(scope, ctx, 11).unwrap_or_else(|| "no-cors".to_string());
                record_doc_avail_image_ex(scope, od, &full_url_s, &cors_key, dims, tainted);
            }
        img_succeed(scope, global, img, st, dims);
    } else {
        img_fail(scope, global, img, st);
    }
    if let Some(od) = tracked_doc {
        dec_doc_inflight_img(scope, global, od);
    }
});

webidl_cb!(pub(crate) fn cb_img_fetch_err(scope, args) -> Option<()> {
    let ctx = as_arr(args.data())?;
    let img = idx_obj(scope, ctx, 0)?;
    let st = idx_obj(scope, ctx, 1)?;
    let global = scope.get_current_context().global(scope);
    img_fail(scope, global, img, st);
    if idx_bool(scope, ctx, 12)
        && let Some(od) = idx_obj(scope, ctx, 10) {
            dec_doc_inflight_img(scope, global, od);
        }
});

// data = [img, st]
webidl_cb!(pub(crate) fn cb_img_st_load(scope, args) {
    let Some(pair) = as_arr(args.data()) else {
        return;
    };
    let Some(img) = idx_obj(scope, pair, 0) else {
        return;
    };
    let Some(st) = idx_obj(scope, pair, 1) else {
        return;
    };
    let global = scope.get_current_context().global(scope);
    let Some(src) =
        super::htmlelem_img_srcset::pick_img_source_url_dom(scope, global, img)
            .filter(|s| !s.is_empty())
    else {
        return;
    };
    set_bool(scope, st, "complete", false);
    let full_url = if let Some(od) = img_owner_iframe_doc(scope, img) {
        let base = crate::webidl::iframe::iframe_scripts::iframe_doc_base_url(scope, global, od);
        let trimmed = src.trim();
        url::Url::parse(trimmed)
            .ok()
            .or_else(|| {
                url::Url::parse(&base)
                    .ok()
                    .and_then(|b| b.join(trimmed).ok())
            })
            .map(|u| u.to_string())
            .unwrap_or(src)
    } else {
        let src_v = v8_str(scope, &src);
        call_global(scope, global, "_resolveUrl", &[src_v.into()])
            .and_then(|v| v.to_string(scope))
            .map(|s| s.to_rust_string_lossy(scope))
            .unwrap_or(src)
    };

    // Guard synchronously against `<img onerror="this.setAttribute('src', ...)">`
    // infinite reload loops before scheduling any async fetch microtask/timer.
    let in_err = priv_get(scope, img, PRIV_IMG_IN_ERR).is_some_and(|v| v.boolean_value(scope));
    let prev_failed = priv_get(scope, img, PRIV_IMG_LAST_FAILED_URL)
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope));
    let err_chain = if in_err {
        priv_get(scope, img, PRIV_IMG_ERR_CHAIN)
            .and_then(|v| v.int32_value(scope))
            .unwrap_or(0)
    } else {
        let zero_v: Local<v8::Value> = v8::Integer::new(scope, 0).into();
        priv_set(scope, img, PRIV_IMG_ERR_CHAIN, zero_v);
        0
    };
    if in_err
        && (prev_failed.as_deref() == Some(full_url.as_str()) || err_chain >= MAX_IMG_ERROR_CHAIN)
    {
        return;
    }
    if in_err {
        let next_v: Local<v8::Value> = v8::Integer::new(scope, err_chain.saturating_add(1)).into();
        priv_set(scope, img, PRIV_IMG_ERR_CHAIN, next_v);
    }

    if full_url.starts_with("data:") || full_url.starts_with("blob:") {
        let is_blob = full_url.starts_with("blob:");
        let ctx = v8::Array::new(scope, 4);
        ctx.set_index(scope, 0, img.into());
        ctx.set_index(scope, 1, st.into());
        let fuv = v8_str(scope, &full_url);
        let ibv = v8::Boolean::new(scope, is_blob);
        ctx.set_index(scope, 2, fuv.into());
        ctx.set_index(scope, 3, ibv.into());
        if let Some(cb) = v8::Function::builder_raw(cb_img_timer_data_blob)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope)
        {
            let z = v8::Integer::new(scope, 0);
            let _ = call_global(scope, global, "setTimeout", &[cb.into(), z.into()]);
        }
        return;
    }

    let page_origin = {
        v8::tc_scope!(let tc, scope);
        let raw = crate::document::document_url(tc)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "about:blank".to_string());
        prop_fn(tc, global, "URL")
            .and_then(|uc| {
                let uv = v8_str(tc, &raw);
                uc.new_instance(tc, &[uv.into()])
            })
            .and_then(|uo| get_prop(tc, uo, "origin"))
            .and_then(|v| v.to_string(tc))
            .map(|s| s.to_rust_string_lossy(tc))
            .unwrap_or_default()
    };

    let next_seq = get_num(scope, st, "_seq").unwrap_or(0.0) + 1.0;
    set_num(scope, st, "_seq", next_seq);
    let is_cors = el_get_attr(scope, img, "crossorigin").is_some();

    let ctx = v8::Array::new(scope, 13);
    ctx.set_index(scope, 0, img.into());
    ctx.set_index(scope, 1, st.into());
    let fuv = v8_str(scope, &full_url);
    let pov = v8_str(scope, &page_origin);
    ctx.set_index(scope, 2, fuv.into());
    ctx.set_index(scope, 3, pov.into());
    let start_t = prop_obj(scope, global, "performance")
        .and_then(|p| call_method(scope, p, "now", &[]))
        .and_then(|v| v.number_value(scope))
        .unwrap_or(0.0);
    ctx.set_index(scope, 4, v8::Number::new(scope, start_t).into());
    ctx.set_index(scope, 5, v8::Boolean::new(scope, is_cors).into());
    ctx.set_index(scope, 6, v8::Number::new(scope, next_seq).into());
    let conn_now = prop_bool(scope, img, "isConnected");
    ctx.set_index(scope, 7, v8::Boolean::new(scope, conn_now).into());

    let Some(res0) = v8::PromiseResolver::new(scope) else {
        return;
    };
    let p0 = res0.get_promise(scope);
    let u = v8::undefined(scope);
    let _ = res0.resolve(scope, u.into());
    let (Some(f_start), Some(f_ok), Some(f_err)) = (
        v8::Function::builder_raw(cb_img_fetch_start)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
        v8::Function::builder_raw(cb_img_fetch_ok)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
        v8::Function::builder_raw(cb_img_fetch_err)
            .data(ctx.into())
            .constructor_behavior(v8::ConstructorBehavior::Throw)
            .build(scope),
    ) else {
        return;
    };
    if let Some(p1) = p0.then(scope, f_start) {
        let _ = p1.then2(scope, f_ok, f_err);
    }
});

pub(super) fn attach_img_state_impl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    _global: Local<'_, v8::Object>,
    img: Local<'_, v8::Object>,
    w_arg: Local<'_, v8::Value>,
    h_arg: Local<'_, v8::Value>,
) -> Option<Local<'s, v8::Object>> {
    let st = v8::Object::new(scope);
    set_bool(scope, st, "complete", true);
    set_num(scope, st, "naturalWidth", 0.0);
    set_num(scope, st, "naturalHeight", 0.0);
    let w_v: Local<v8::Value> = if w_arg.is_undefined() {
        v8::null(scope).into()
    } else {
        let u = w_arg.uint32_value(scope)?;
        v8::Integer::new_from_unsigned(scope, u).into()
    };
    let h_v: Local<v8::Value> = if h_arg.is_undefined() {
        v8::null(scope).into()
    } else {
        let u = h_arg.uint32_value(scope)?;
        v8::Integer::new_from_unsigned(scope, u).into()
    };
    set_prop(scope, st, "w", w_v);
    set_prop(scope, st, "h", h_v);
    let pair = v8::Array::new(scope, 2);
    pair.set_index(scope, 0, img.into());
    pair.set_index(scope, 1, st.into());
    if let Some(load_fn) = v8::Function::builder_raw(cb_img_st_load)
        .data(pair.into())
        .constructor_behavior(v8::ConstructorBehavior::Throw)
        .build(scope)
    {
        set_prop(scope, st, "load", load_fn.into());
    }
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
        let _ = call_method(scope, st_obj, "load", &[]);
    }
}

webidl_cb!(pub(crate) fn cb_image_ctor(scope, args, mut rv) -> Option<()> {
    if args.new_target().is_undefined() {
        svg_throw_type(
            scope,
            "Failed to construct 'Image': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let bound_doc = as_obj(args.data()).and_then(|w| prop_obj(scope, w, "document"));
    let doc = bound_doc
        .or_else(|| {
            crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global)
                .and_then(|w| prop_obj(scope, w, "document"))
        })
        .or_else(|| prop_obj(scope, global, "document"))?;
    let tag = v8_str(scope, "img");
    let img = call_method(scope, doc, "createElement", &[tag.into()]).and_then(as_obj)?;
    let w_arg = args.get(0);
    let h_arg = args.get(1);
    let st = attach_img_state_impl(scope, global, img, w_arg, h_arg)?;
    if !w_arg.is_undefined()
        && let Some(u) = prop_u32(scope, st, "w") {
            el_set_attr(scope, img, "width", &u.to_string());
        }
    if !h_arg.is_undefined()
        && let Some(u) = prop_u32(scope, st, "h") {
            el_set_attr(scope, img, "height", &u.to_string());
        }
    rv.set(img.into());
});

webidl_cb!(pub(crate) fn cb_audio_ctor(scope, args, mut rv) -> Option<()> {
    if args.new_target().is_undefined() {
        svg_throw_type(
            scope,
            "Failed to construct 'Audio': Please use the 'new' operator, this DOM object constructor cannot be called as a function.",
        );
        return None;
    }
    let global = scope.get_current_context().global(scope);
    let bound_doc = as_obj(args.data()).and_then(|w| prop_obj(scope, w, "document"));
    let doc = bound_doc
        .or_else(|| {
            crate::webidl::iframe::iframe_nav::active_incumbent_window(scope, global)
                .and_then(|w| prop_obj(scope, w, "document"))
        })
        .or_else(|| prop_obj(scope, global, "document"))?;
    let tag = v8_str(scope, "audio");
    let aud = call_method(scope, doc, "createElement", &[tag.into()]).and_then(as_obj)?;
    el_set_attr(scope, aud, "preload", "auto");
    let src = args.get(0);
    if !src.is_undefined() {
        let s_js = src.to_string(scope)?;
        let s = s_js.to_rust_string_lossy(scope);
        el_set_attr(scope, aud, "src", &s);
    }
    rv.set(aud.into());
});

// ---------- Body-Window reflecting on* cluster ------------------------------

#[rustfmt::skip]
const BODY_WIN_EVENTS: [&str; 24] = [
    "afterprint", "beforeprint", "beforeunload", "blur", "error", "focus", "gamepadconnected",
    "gamepaddisconnected", "hashchange", "languagechange", "load", "message", "messageerror",
    "offline", "online", "pagehide", "pageshow", "popstate", "rejectionhandled", "resize",
    "scroll", "storage", "unhandledrejection", "unload",
];

fn body_window_inline<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
    key: Local<'_, v8::Value>,
) -> Local<'s, v8::Value> {
    if let Ok(ks) = Local::<v8::String>::try_from(key) {
        let mut buf = [0u8; 64];
        if let Some(key_s) = crate::dom_wrapper::v8_str_ascii_fast(scope, ks, &mut buf)
            && crate::native::event_target::main_body_has_inline_attr(scope, key_s) == Some(false)
        {
            return v8::null(scope).into();
        }
    }
    if let Some(body) = prop_obj(scope, global, "document")
        .and_then(|d| get_prop(scope, d, "body"))
        .and_then(as_obj)
    {
        let is_body = get_prop(scope, body, "localName")
            .and_then(|v| v.to_string(scope))
            .is_some_and(|s| matches!(s.to_rust_string_lossy(scope).as_str(), "body" | "frameset"));
        if is_body
            && let Some(res) = priv_call(
                scope,
                global,
                b"diting#g:resolveInlineHandler",
                &[body.into(), key],
            )
        {
            return res;
        }
    }
    v8::null(scope).into()
}

pub(crate) fn sync_body_frameset_inline_handler(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
    attr_name: &str,
    ks: Local<'_, v8::Value>,
    was_present: bool,
) {
    let is_body_or_fs = get_prop(scope, el, "localName")
        .and_then(|v| v.to_string(scope))
        .is_some_and(|s| matches!(s.to_rust_string_lossy(scope).as_str(), "body" | "frameset"));
    if !is_body_or_fs {
        return;
    }
    let is_main_doc = get_prop(scope, global, "document").is_some_and(|md| {
        get_prop(scope, el, "ownerDocument").is_some_and(|od| od.strict_equals(md))
    });
    if !is_main_doc {
        return;
    }
    let ev_name_str = &attr_name[2..];
    let ev_name = v8_str(scope, ev_name_str);
    let in_body_set = prop_set(scope, global, "_BODY_WINDOW_EVENT_SET")
        .is_some_and(|set| set.has(scope, ev_name.into()).unwrap_or(false));
    if !in_body_set {
        return;
    }
    let store = get_prop(scope, global, "__windowOnHandlers")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj)
        .unwrap_or_else(|| {
            let s = v8::Object::new(scope);
            set_prop(scope, global, "__windowOnHandlers", s.into());
            s
        });
    let g = scope.get_current_context().global(scope);
    if was_present {
        let compiled = priv_call(
            scope,
            global,
            b"diting#g:resolveInlineHandler",
            &[el.into(), ks],
        )
        .filter(|v| v.is_function())
        .unwrap_or_else(|| v8::null(scope).into());
        let _ = store.set(scope, ks, compiled);
        crate::native::event_target::sync_on_handler_listener(scope, g, ev_name_str, compiled);
    } else {
        let nl: Local<v8::Value> = v8::null(scope).into();
        let _ = store.delete(scope, ks);
        crate::native::event_target::sync_on_handler_listener(scope, g, ev_name_str, nl);
    }
}

webidl_cb!(pub(crate) fn cb_body_win_inline_fn(scope, global, args, mut rv) {
    rv.set(body_window_inline(scope, global, args.get(0)));
});

#[inline]
fn win_on_handlers_store<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let k = crate::webidl::core::v8_util::istr(scope, b"__windowOnHandlers");
    if global.has_own_property(scope, k.into()) != Some(true) {
        return None;
    }
    global.get(scope, k.into()).and_then(as_obj)
}

webidl_cb!(pub(crate) fn cb_body_win_on_get(scope, global, args, mut rv) {
    let key_v = args.data();
    if !key_v.is_string() {
        rv.set_null();
        return;
    }
    if let Ok(key_nm) = Local::<Name>::try_from(key_v)
        && let Some(store) = win_on_handlers_store(scope, global)
        && store.has_own_property(scope, key_nm).unwrap_or(false)
        && let Some(hit) = store.get(scope, key_v)
    {
        rv.set(hit);
        return;
    }
    rv.set(body_window_inline(scope, global, key_v));
});

webidl_cb!(pub(crate) fn cb_plain_win_on_get(scope, global, args, mut rv) {
    let key_v = args.data();
    if !key_v.is_string() {
        rv.set_null();
        return;
    }
    if let Ok(key_nm) = Local::<Name>::try_from(key_v)
        && let Some(store) = win_on_handlers_store(scope, global)
        && store.has_own_property(scope, key_nm).unwrap_or(false)
        && let Some(hit) = store.get(scope, key_v)
    {
        rv.set(hit);
        return;
    }
    rv.set_null();
});

webidl_cb!(pub(crate) fn cb_body_win_on_set(scope, global, args) {
    let key_v = args.data();
    if !key_v.is_string() {
        return;
    }
    let fn_v: Local<v8::Value> = if args.get(0).is_function() {
        crate::native::event_target::stamp_incumbent_on_handler(scope, args.get(0));
        args.get(0)
    } else {
        v8::null(scope).into()
    };
    let store = get_prop(scope, global, "__windowOnHandlers")
        .filter(|v| !v.is_null_or_undefined())
        .and_then(as_obj)
        .unwrap_or_else(|| {
            let s = v8::Object::new(scope);
            set_prop(scope, global, "__windowOnHandlers", s.into());
            s
        });
    let _ = store.set(scope, key_v, fn_v);
    let prop = key_v.to_rust_string_lossy(scope);
    if let Some(ev_name) = prop.strip_prefix("on") {
        crate::native::event_target::sync_on_handler_listener(scope, global, ev_name, fn_v);
    }
});

webidl_cb!(pub(crate) fn cb_install_win_on_handlers(scope, global, _) -> Option<()> {
    let names_arr = prop_arr(scope, global, "_WINDOW_EVENT_NAMES")?;
    let body_set = prop_set(scope, global, "_BODY_WINDOW_EVENT_SET");
    let get_k = v8_str(scope, "get");

    for i in 0..names_arr.length() {
        let Some(nv) = names_arr.get_index(scope, i) else {
            continue;
        };
        let Some(ns) = nv.to_string(scope) else {
            continue;
        };
        let n_str = ns.to_rust_string_lossy(scope);
        let key_str = format!("on{n_str}");
        let key_v = v8_str(scope, &key_str);
        let key_nm: Local<Name> = key_v.into();

        if let Some(cur_d) = global
            .get_own_property_descriptor(scope, key_nm)
            .and_then(as_obj)
        {
            let has_get = cur_d.has(scope, get_k.into()).unwrap_or(false);
            let val_is_fn = get_prop(scope, cur_d, "value").is_some_and(|v| v.is_function());
            if !has_get && val_is_fn {
                continue;
            }
        }

        let is_body_refl = body_set.and_then(|s| s.has(scope, nv)).unwrap_or(false);
        let slot: Local<v8::Value> = key_v.into();
        let g_cb: RawCb = if is_body_refl {
            cb_body_win_on_get
        } else {
            cb_plain_win_on_get
        };
        let (Some(gfn), Some(sfn)) = (
            make_native_fn(scope, g_cb, "get", 0, Some(slot)),
            make_native_fn(scope, cb_body_win_on_set, "set", 1, Some(slot)),
        ) else {
            continue;
        };
        let mut d = PropertyDescriptor::new_from_get_set(gfn.into(), sfn.into());
        if is_body_refl {
            d.set_enumerable(true);
        }
        d.set_configurable(true);
        let _ = global.define_property(scope, key_nm, &d);
    }
});

pub(crate) fn install_image_audio_and_body_win(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
) {
    // Image & Audio
    if get_prop(scope, global, "Image").is_none_or(|v| v.is_undefined()) {
        // Bridge object exposing `.get(el)` over PRIV_IMG_STATE for page/load.rs (retired in Track F1).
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
        if let Some(img_c) = v8::Function::builder_raw(cb_image_ctor)
            .length(0)
            .build(scope)
        {
            let nm = v8_str(scope, "Image");
            img_c.set_name(nm);
            mark_native(scope, global, img_c);
            if let Some((_, img_p)) = svg_proto(scope, global, "HTMLImageElement") {
                let co: Local<v8::Object> = img_c.into();
                set_prop(scope, co, "prototype", img_p.into());
            }
            set_prop(scope, global, "Image", img_c.into());
        }
    }

    if get_prop(scope, global, "Audio").is_none_or(|v| v.is_undefined())
        && let Some(aud_c) = v8::Function::builder_raw(cb_audio_ctor)
            .length(0)
            .build(scope)
    {
        let nm = v8_str(scope, "Audio");
        aud_c.set_name(nm);
        mark_native(scope, global, aud_c);
        if let Some((_, aud_p)) = svg_proto(scope, global, "HTMLAudioElement") {
            let co: Local<v8::Object> = aud_c.into();
            set_prop(scope, co, "prototype", aud_p.into());
        }
        set_prop(scope, global, "Audio", aud_c.into());
    }

    // Body-Window reflecting on* cluster
    let bw_set = v8::Set::new(scope);
    for ev in BODY_WIN_EVENTS {
        let es = v8_str(scope, ev);
        let _ = bw_set.add(scope, es.into());
    }
    install_hidden_val(scope, global, "_BODY_WINDOW_EVENT_SET", bw_set.into());
    push_hide_list(scope, global, "_BODY_WINDOW_EVENT_SET");

    if let Some(bi_fn) = make_native_fn(scope, cb_body_win_inline_fn, "_bodyWindowInline", 1, None)
    {
        install_hidden_val(scope, global, "_bodyWindowInline", bi_fn.into());
        push_hide_list(scope, global, "_bodyWindowInline");
    }
    if let Some(iw_fn) = make_native_fn(scope, cb_install_win_on_handlers, "", 0, None) {
        priv_set(
            scope,
            global,
            b"diting#g:installWindowOnHandlers",
            iw_fn.into(),
        );
    }

    for iface in ["HTMLBodyElement", "HTMLFrameSetElement"] {
        if let Some((_, body_p)) = svg_proto(scope, global, iface) {
            for ev in BODY_WIN_EVENTS {
                let on_k = format!("on{ev}");
                let kv = v8_str(scope, &on_k);
                let slot: Local<v8::Value> = kv.into();
                svg_dacc(
                    scope,
                    body_p,
                    &on_k,
                    cb_body_win_on_get,
                    Some(cb_body_win_on_set),
                    Some(slot),
                );
            }
        }
    }
}

pub(crate) fn eval_valid_invalid_pseudo(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    want_valid: bool,
) -> Option<bool> {
    let ln = prop_to_str(scope, el, "localName").unwrap_or_default();
    if matches!(ln.as_str(), "input" | "select" | "textarea" | "button") {
        let wv = prop_bool(scope, el, "willValidate");
        if !wv {
            return Some(false);
        }
        let valid = prop_obj(scope, el, "validity")
            .and_then(|vs| get_prop(scope, vs, "valid"))
            .is_some_and(|v| v.boolean_value(scope));
        return Some(if want_valid { valid } else { !valid });
    }
    if matches!(ln.as_str(), "form" | "fieldset") {
        let sel = v8_str(scope, "input, select, textarea, button");
        let list = call_method(scope, el, "querySelectorAll", &[sel.into()]).and_then(as_obj);
        let mut all_valid = true;
        if let Some(lo) = list {
            let len = prop_u32(scope, lo, "length").unwrap_or(0);
            for i in 0..len {
                if let Some(ctrl) = idx_obj(scope, lo, i)
                    && prop_bool(scope, ctrl, "willValidate")
                {
                    let ok = prop_obj(scope, ctrl, "validity")
                        .and_then(|vs| get_prop(scope, vs, "valid"))
                        .is_some_and(|v| v.boolean_value(scope));
                    if !ok {
                        all_valid = false;
                        break;
                    }
                }
            }
        }
        return Some(if want_valid { all_valid } else { !all_valid });
    }
    Some(false)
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
}
