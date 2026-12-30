//! Image intrinsic sizing (base64 dimension TLS cache, SVG default sizing
//! algorithm per CSS Images §5.3) and pure-Rust image URL / origin helpers.
//!
//! Split out of `htmlelem_img_win.rs` to keep both modules comfortably below
//! the 1,500-line production ceiling.

use crate::webidl::core::v8_util::prop_obj;
use crate::webidl::fetch::blob_form::{call_global, call_method, set_prop, v8_str};
use crate::webidl::svg::svg_values::{get_num, set_num};
use v8::Local;

type B64DimsSlot = (usize, u64, u64, [u8; 32], [u8; 32], Option<(f64, f64)>);

thread_local! {
    static B64_DIMS_TLS_CACHE: std::cell::RefCell<Box<[B64DimsSlot; 64]>> =
        std::cell::RefCell::new(Box::new([(0, 0, 0, [0; 32], [0; 32], None); 64]));
}

#[inline]
pub(super) fn b64_dims_cache_key(b: &[u8]) -> (usize, u64, u64, [u8; 32], [u8; 32]) {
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

pub(super) fn dims_from_b64(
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

#[inline]
pub(super) fn origin_from_url_str(raw: &str) -> String {
    url::Url::parse(raw)
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default()
}

pub(crate) fn resolve_main_img_url_fast(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw: &str,
    raw_v8: Option<Local<'_, v8::String>>,
) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("about:")
    {
        return trimmed.to_string();
    }
    if trimmed.starts_with("data:") || trimmed.starts_with("blob:") {
        return url::Url::parse(trimmed)
            .map(|u| u.to_string())
            .unwrap_or_else(|_| trimmed.to_string());
    }
    if crate::dom_wrapper::with_fast_dom_tree(scope, |h| !h.0.may_have_base()) == Some(true) {
        let vk = crate::webidl::core::v8_util::istr(scope, b"__virtualUrl");
        let base_opt = global
            .get(scope, vk.into())
            .filter(|v| v.is_string() && v.boolean_value(scope))
            .map(|v| v.to_rust_string_lossy(scope))
            .or_else(|| crate::document::document_url(scope));
        if let Some(base_s) = base_opt
            && let Ok(base_u) = url::Url::parse(&base_s)
            && let Ok(joined) = base_u.join(trimmed)
        {
            return joined.to_string();
        }
    }
    let src_v = raw_v8.unwrap_or_else(|| v8_str(scope, trimmed));
    call_global(scope, global, "_resolveUrl", &[src_v.into()])
        .and_then(|v| v.to_string(scope))
        .map(|s| s.to_rust_string_lossy(scope))
        .unwrap_or_else(|| trimmed.to_string())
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
pub(super) fn parse_svg_intrinsic_info(bytes: &[u8]) -> Option<(f64, f64, Option<f64>)> {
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

pub(super) fn set_img_natural_ratio(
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
