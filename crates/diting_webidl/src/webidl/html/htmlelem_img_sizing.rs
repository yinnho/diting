//! Image intrinsic sizing (base64 dimension TLS cache, SVG default sizing
//! algorithm per CSS Images §5.3) and pure-Rust image URL / origin helpers.
//!
//! Split out of `htmlelem_img_win.rs` to keep both modules comfortably below
//! the 1,500-line production ceiling.

use crate::webidl::core::v8_util::{istr, prop_obj};
use crate::webidl::fetch::blob_form::{call_global, call_method, set_prop, v8_str};
use crate::webidl::svg::svg_values::{get_num, set_num};
use v8::Local;

/// Outcome of single-borrow `DomTree` attribute inspection for `<img>` elements.
pub(super) enum FastImgAttrs {
    /// Plain `<img>` (not inside `<picture>`, no `srcset` attribute): returns
    /// `(src_attr, crossorigin_attr)` directly from Rust `DomTree` with zero V8 hops.
    Plain {
        src: Option<String>,
        crossorigin: Option<String>,
    },
    /// Element is inside `<picture>`, carries `srcset`, uses surrogate attrs, or
    /// is not a packed `DomTree` node — fall back to full `pick_img_source_url_dom`.
    Complex,
}

/// Single-borrow pure-Rust fast path for plain `<img>` source + `crossorigin`
/// inspection, replacing 8+ V8 FFI hops (`parentNode`, `tagName`, `srcset`,
/// `sizes`, `src`, `style.width`, `devicePixelRatio`, `crossorigin`) with one
/// `DomTree` node lookup.
#[inline]
pub(super) fn pick_img_attrs_fast(
    scope: &mut v8::PinScope<'_, '_>,
    img: Local<'_, v8::Object>,
) -> FastImgAttrs {
    if crate::dom_wrapper::has_surrogate_attrs(scope) {
        return FastImgAttrs::Complex;
    }
    // fast-path: returns `FastImgAttrs::Complex` on proxies so caller falls back to full DOM read.
    let Some((nid, _)) = crate::dom_wrapper::dom_node_nid_and_brand_fast(img) else {
        return FastImgAttrs::Complex;
    };
    if nid < 0 {
        return FastImgAttrs::Complex;
    }
    crate::dom_wrapper::with_fast_dom_tree(scope, |h| {
        let dom = h.0;
        let id = diting_dom::NodeId::new(nid as u32);
        let Some((parent_opt, src, crossorigin, has_srcset)) = dom.with_node(id, |node| {
            let mut src: Option<String> = None;
            let mut crossorigin: Option<String> = None;
            let mut has_srcset = false;
            if let diting_dom::NodeData::Element { attrs, .. } = &node.data {
                for a in attrs {
                    if !a.name.ns.is_empty() {
                        continue;
                    }
                    let l = a.name.local.as_str();
                    if l == "src" && src.is_none() {
                        src = Some(a.value.clone());
                    } else if l == "srcset" {
                        has_srcset = true;
                        break;
                    } else if l == "crossorigin" && crossorigin.is_none() {
                        crossorigin = Some(a.value.clone());
                    }
                }
            } else {
                return (None, None, None, true);
            }
            (node.parent, src, crossorigin, has_srcset)
        }) else {
            return FastImgAttrs::Complex;
        };
        if has_srcset {
            return FastImgAttrs::Complex;
        }
        if let Some(pid) = parent_opt {
            let is_picture = dom
                .with_node(pid, |pn| {
                    pn.as_element()
                        .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("picture"))
                })
                .unwrap_or(false);
            if is_picture {
                return FastImgAttrs::Complex;
            }
        }
        FastImgAttrs::Plain { src, crossorigin }
    })
    .unwrap_or(FastImgAttrs::Complex)
}

/// Format `"{cors_key}\0{resolved_url}"` into a stack `[u8; 512]` buffer to
/// create the V8 map key for `PRIV_DOC_AVAIL_IMAGES` without heap `format!`.
#[inline]
pub(super) fn avail_img_key_v8<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    cors_key: &str,
    resolved_url: &str,
) -> Local<'s, v8::String> {
    let total = cors_key.len() + 1 + resolved_url.len();
    if total <= 512 {
        let mut buf = [0u8; 512];
        let ck = cors_key.as_bytes();
        let ru = resolved_url.as_bytes();
        buf[..ck.len()].copy_from_slice(ck);
        buf[ck.len()] = 0;
        buf[ck.len() + 1..total].copy_from_slice(ru);
        // SAFETY: Both inputs are valid UTF-8 and `\0` is valid 1-byte UTF-8.
        let s = unsafe { std::str::from_utf8_unchecked(&buf[..total]) };
        return v8_str(scope, s);
    }
    v8_str(scope, &format!("{cors_key}\0{resolved_url}"))
}

#[inline]
pub(super) fn is_data_or_blob_url(raw: &str) -> Option<bool> {
    let t = raw.trim_start();
    if t.len() >= 5 && t.as_bytes()[..5].eq_ignore_ascii_case(b"data:") {
        return Some(false);
    }
    if t.len() >= 5 && t.as_bytes()[..5].eq_ignore_ascii_case(b"blob:") {
        return Some(true);
    }
    None
}

/// Resolve an image URL in either a main document or an iframe document,
/// skipping `iframe_doc_base_url` completely when `raw_src` is already an
/// absolute `http(s):` / `about:` / `data:` / `blob:` URL, and reusing a
/// batch-cached iframe base URL for consecutive relative images in the same doc.
#[inline]
pub(super) fn resolve_img_url_in_doc<'a>(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    raw_src: &str,
    iframe_doc: Option<Local<'a, v8::Object>>,
    cached_iframe_base: &mut Option<(Local<'a, v8::Object>, String)>,
) -> String {
    let trimmed = raw_src.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("about:")
    {
        return trimmed.to_string();
    }
    if let Some(od) = iframe_doc {
        if let Ok(u) = url::Url::parse(trimmed) {
            return u.to_string();
        }
        let base_s: &str = if let Some((prev_od, prev_base)) = cached_iframe_base.as_ref()
            && prev_od.strict_equals(od.into())
        {
            prev_base.as_str()
        } else {
            let b = crate::webidl::iframe::iframe_scripts::iframe_doc_base_url(scope, global, od);
            *cached_iframe_base = Some((od, b));
            cached_iframe_base.as_ref().unwrap().1.as_str()
        };
        return url::Url::parse(base_s)
            .ok()
            .and_then(|b| b.join(trimmed).ok())
            .map(|u| u.to_string())
            .unwrap_or_else(|| raw_src.to_string());
    }
    resolve_main_img_url_fast(scope, global, trimmed, None)
}

#[inline(always)]
pub(super) fn set_st_bool(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Object>,
    key: &[u8],
    v: bool,
) {
    let k = istr(scope, key);
    let bv = v8::Boolean::new(scope, v);
    let _ = st.set(scope, k.into(), bv.into());
}

#[inline(always)]
pub(super) fn set_st_num(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Object>,
    key: &[u8],
    v: f64,
) {
    let k = istr(scope, key);
    let nv = v8::Number::new(scope, v);
    let _ = st.set(scope, k.into(), nv.into());
}

#[inline(always)]
pub(super) fn get_st_num(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Object>,
    key: &[u8],
) -> Option<f64> {
    let k = istr(scope, key);
    st.get(scope, k.into())
        .filter(|v| v.is_number())
        .and_then(|v| v.number_value(scope))
}

#[inline(always)]
pub(super) fn set_st_str(
    scope: &mut v8::PinScope<'_, '_>,
    st: Local<'_, v8::Object>,
    key: &[u8],
    v: &str,
) {
    let k = istr(scope, key);
    let sv = v8_str(scope, v);
    let _ = st.set(scope, k.into(), sv.into());
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::webidl::html::htmlelem_img_win::{
        PRIV_IMG_STATE, record_doc_avail_image, trigger_img_load,
    };
    use diting_runtime::vm::Vm;

    #[test]
    fn wave17b_img_cached_batch_microtask_parity_and_bench() {
        let mut vm = Vm::new();
        let _realm = crate::attach_realm_state(&mut vm);
        let url = "https://example.test/assets/article-thumb.webp";
        let mut html = String::from("<!doctype html><html><body id='b'>");
        for _ in 0..50 {
            html.push_str("<img src='");
            html.push_str(url);
            html.push_str("'>");
        }
        html.push_str("</body></html>");
        let dom = diting_dom::parse_html(&html);
        crate::set_dom_tree(&mut vm, Some(dom.clone()));
        vm.with_scope(|scope| {
            let global = scope.get_current_context().global(scope);
            let doc = v8::Object::new(scope);
            let dk = istr(scope, b"document");
            let _ = global.set(scope, dk.into(), doc.into());
            // Seed document available-images cache for a warm Nuxt asset URL.
            record_doc_avail_image(scope, doc, url, "no-cors", Some((320.0, 180.0)));

            // Wrap the 50 parsed `<img>` nodes inside the DomTree.
            let body = dom.get_element_by_id("b").expect("body");
            let img_ids = dom.children(body);
            assert_eq!(img_ids.len(), 50);
            let mut imgs: Vec<Local<v8::Object>> = Vec::with_capacity(50);
            let proto = v8::Object::new(scope);
            let (tmpl, _) = crate::dom_wrapper::build_dom_obj_template(scope, proto).unwrap();
            let tmpl_ptr = &*tmpl as *const v8::ObjectTemplate;
            let brand = crate::dom_wrapper::dom_brand_with_tag(
                crate::dom_wrapper::DOM_BRAND_ELEMENT | crate::dom_wrapper::DOM_BRAND_HTML,
                6,
            );
            for id in img_ids {
                let obj = unsafe {
                    crate::dom_wrapper::alloc_dom_node_from_template_ptr(
                        scope,
                        tmpl_ptr,
                        id.raw() as i32,
                        brand,
                    )
                    .unwrap()
                };
                crate::webidl::core::v8_util::owner_doc_set(scope, global, obj.into(), doc.into());
                imgs.push(obj);
            }

            // Verify single-borrow `pick_img_attrs_fast` sees plain `src` with zero V8 hops.
            match pick_img_attrs_fast(scope, imgs[0]) {
                FastImgAttrs::Plain { src, crossorigin } => {
                    assert_eq!(src.as_deref(), Some(url));
                    assert_eq!(crossorigin, None);
                }
                FastImgAttrs::Complex => panic!("plain <img> must hit FastImgAttrs::Plain"),
            }

            // Trigger 50 cached image loads in one tick -> flushed by ONE batched microtask.
            let t0 = std::time::Instant::now();
            for _ in 0..20 {
                for &img in &imgs {
                    trigger_img_load(scope, global, img);
                }
                diting_runtime::vm::perform_current_microtask_checkpoint(scope);
            }
            let elapsed = t0.elapsed();

            // Verify final state parity: complete == true, naturalWidth == 320, naturalHeight == 180, currentSrc == url.
            let st = crate::webidl::core::v8_util::priv_get(scope, imgs[0], PRIV_IMG_STATE)
                .and_then(crate::webidl::core::v8_util::as_obj)
                .expect("img state");
            assert!(crate::webidl::core::v8_util::prop_bool(
                scope, st, "complete"
            ));
            assert_eq!(get_st_num(scope, st, b"naturalWidth"), Some(320.0));
            assert_eq!(get_st_num(scope, st, b"naturalHeight"), Some(180.0));
            assert_eq!(
                crate::webidl::core::v8_util::prop_to_str(scope, st, "currentSrc").as_deref(),
                Some(url)
            );
            // Verify shared-proto `st.load` is callable without per-img closure allocation.
            let load_fn =
                crate::webidl::core::v8_util::prop_fn(scope, st, "load").expect("st.load");
            let st2 = crate::webidl::core::v8_util::priv_get(scope, imgs[1], PRIV_IMG_STATE)
                .and_then(crate::webidl::core::v8_util::as_obj)
                .unwrap();
            let load_fn2 =
                crate::webidl::core::v8_util::prop_fn(scope, st2, "load").expect("st2.load");
            assert!(
                load_fn.strict_equals(load_fn2.into()),
                "st.load must be shared"
            );
            eprintln!("wave17b_img_cached_1000_loads_batched: elapsed={elapsed:?}");
        });
    }
}
