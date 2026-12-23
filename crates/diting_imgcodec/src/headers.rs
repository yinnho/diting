//! Lightweight header-only image dimension readers (zero RGBA8 pixel
//! decoding) for `GeometryOnly` layout solves.
//!
//! Supports PNG, JPEG, GIF, WebP (`VP8 `, `VP8L`, `VP8X`), BMP, and SVG
//! (`width`/`height`/`viewBox` on the opening `<svg>` tag).

use crate::{dims_within_budget, MAX_JPEG_SIDE};

/// SVG `<svg width/height>` attribute length classification for intrinsic sizing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SvgAttrLen {
    Missing,
    Negative,
    Valid(f32),
}

/// Parse an SVG presentation length attribute (`width`/`height` on `<svg>`).
/// Negative percentages are invalid (`Missing`); negative absolute/relative
/// lengths classify as `Negative`; non-negative lengths resolve to `Valid(px)`.
pub fn parse_svg_attr_len(raw: &str, font_size: f32) -> SvgAttrLen {
    let s = raw.trim();
    if s.is_empty() {
        return SvgAttrLen::Missing;
    }
    let low = s.to_ascii_lowercase();
    if low.ends_with('%') {
        return SvgAttrLen::Missing;
    }
    let (num_str, mult) = if let Some(n) = low.strip_suffix("px") {
        (n.trim(), 1.0f32)
    } else if let Some(n) = low.strip_suffix("rem") {
        (n.trim(), 16.0f32)
    } else if let Some(n) = low.strip_suffix("em") {
        (n.trim(), font_size)
    } else if let Some(n) = low.strip_suffix("pt") {
        (n.trim(), 96.0 / 72.0)
    } else if let Some(n) = low.strip_suffix("pc") {
        (n.trim(), 16.0)
    } else if let Some(n) = low.strip_suffix("in") {
        (n.trim(), 96.0)
    } else if let Some(n) = low.strip_suffix("cm") {
        (n.trim(), 96.0 / 2.54)
    } else if let Some(n) = low.strip_suffix("mm") {
        (n.trim(), 96.0 / 25.4)
    } else {
        (low.as_str(), 1.0f32)
    };
    let Ok(v) = num_str.parse::<f32>() else {
        return SvgAttrLen::Missing;
    };
    if !v.is_finite() {
        return SvgAttrLen::Missing;
    }
    let px = v * mult;
    if !px.is_finite() {
        return SvgAttrLen::Missing;
    }
    if px < 0.0 {
        SvgAttrLen::Negative
    } else {
        SvgAttrLen::Valid(if px == 0.0 { 0.0 } else { px })
    }
}

/// Parse an SVG `viewBox` attribute (`min-x min-y width height`).
pub fn parse_view_box(v: &str) -> Option<(f32, f32, f32, f32)> {
    let nums: Vec<f32> = v
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|t| !t.is_empty())
        .filter_map(|t| t.parse::<f32>().ok().filter(|n| n.is_finite()))
        .collect();
    match nums.as_slice() {
        [x, y, w, h] if *w > 0.0 && *h > 0.0 => Some((*x, *y, *w, *h)),
        _ => None,
    }
}

/// Read `(width, height)` from image header bytes without decoding pixel data.
///
/// Covers PNG, JPEG, GIF, WebP (`VP8 `, `VP8L`, `VP8X`), BMP, and SVG.
/// Rejects zero-dimension headers and headers exceeding `MAX_DECODED_PIXELS`.
pub fn decode_image_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() >= 24 && bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        return decode_png_dimensions(bytes);
    }
    if bytes.len() >= 4 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return decode_jpeg_dimensions(bytes);
    }
    if bytes.len() >= 14 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return decode_gif_dimensions(bytes);
    }
    if bytes.len() >= 16 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return decode_webp_dimensions(bytes);
    }
    if bytes.len() >= 26 && &bytes[0..2] == b"BM" {
        return decode_bmp_dimensions(bytes);
    }
    decode_svg_dimensions(bytes)
}

/// Fast header-only dimension read for `data:image/*` URLs.
///
/// Decodes only the leading header prefix via
/// `diting_dom::data_url::decode_data_url_prefix` instead of decoding the full
/// image body: 24 bytes for PNG, 32 bytes for GIF/WebP/BMP, and up to 8 KiB
/// for JPEG/SVG.
pub fn decode_data_url_dimensions(src: &str) -> Option<(u32, u32)> {
    let (meta, header) = diting_dom::data_url::decode_data_url_prefix(src, 24)?;
    let mime = meta.mime.split(';').next().unwrap_or("").trim();
    if mime.eq_ignore_ascii_case("image/png") {
        return decode_png_dimensions(&header);
    }
    if mime.eq_ignore_ascii_case("image/gif") {
        // GIF87a/89a logical screen descriptor (13B) may be followed by a
        // 256-color Global Color Table (768B) before the first image descriptor.
        let (_, head) = diting_dom::data_url::decode_data_url_prefix(src, 1024)?;
        return decode_image_dimensions(&head);
    }
    if mime.eq_ignore_ascii_case("image/webp")
        || mime.eq_ignore_ascii_case("image/bmp")
        || mime.eq_ignore_ascii_case("image/x-ms-bmp")
    {
        let (_, head) = diting_dom::data_url::decode_data_url_prefix(src, 32)?;
        return decode_image_dimensions(&head);
    }
    if mime.eq_ignore_ascii_case("image/jpeg")
        || mime.eq_ignore_ascii_case("image/jpg")
        || mime.eq_ignore_ascii_case("image/svg+xml")
    {
        let (_, head) = diting_dom::data_url::decode_data_url_prefix(src, 8192)?;
        return decode_image_dimensions(&head);
    }
    None
}

fn decode_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24
        || !bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A])
        || &bytes[12..16] != b"IHDR"
    {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    dims_within_budget(u64::from(w), u64::from(h)).then_some((w, h))
}

fn decode_jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    let len = bytes.len();
    let mut i = 2usize;
    while i < len {
        // Seek marker prefix 0xFF.
        if bytes[i] != 0xFF {
            return None;
        }
        while i < len && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= len {
            return None;
        }
        let marker = bytes[i];
        i += 1;
        // Standalone markers without a length word.
        if marker == 0x00 || marker == 0x01 || marker == 0xD8 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        // EOI or Start of Scan reached before any SOF frame header.
        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        if i + 2 > len {
            return None;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 || i + seg_len > len {
            return None;
        }
        // SOF markers: baseline/extended/progressive/lossless (skip DHT=0xC4, JPG=0xC8, DAC=0xCC).
        if matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        ) {
            if seg_len < 7 {
                return None;
            }
            let h = u32::from(u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]));
            let w = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
            if w as usize > MAX_JPEG_SIDE || h as usize > MAX_JPEG_SIDE {
                return None;
            }
            return dims_within_budget(u64::from(w), u64::from(h)).then_some((w, h));
        }
        i += seg_len;
    }
    None
}

fn decode_gif_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 14 || !(bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return None;
    }
    let w = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
    let h = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
    if !dims_within_budget(u64::from(w), u64::from(h)) {
        return None;
    }
    let packed = bytes[10];
    let gct_bytes = if (packed & 0x80) != 0 {
        3usize * (1usize << ((packed & 0x07) as usize + 1))
    } else {
        0
    };
    let next_off = 13usize.checked_add(gct_bytes)?;
    let introducer = *bytes.get(next_off)?;
    // Must be followed by a valid GIF block introducer (Image, Extension, or Trailer).
    if matches!(introducer, 0x2C | 0x21 | 0x3B) {
        Some((w, h))
    } else {
        None
    }
}

fn decode_webp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 16 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return None;
    }
    let (w, h) = match &bytes[12..16] {
        b"VP8 " => {
            if bytes.len() < 30 {
                return None;
            }
            // Lossy keyframe bit must be 0 and VP8 start code 0x9D 0x01 0x2A.
            if (bytes[20] & 1) != 0 || bytes[23..26] != [0x9D, 0x01, 0x2A] {
                return None;
            }
            let w = u32::from(u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF);
            let h = u32::from(u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF);
            (w, h)
        }
        b"VP8L" => {
            if bytes.len() < 25 || bytes[20] != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            let w = (bits & 0x3FFF) + 1;
            let h = ((bits >> 14) & 0x3FFF) + 1;
            (w, h)
        }
        b"VP8X" => {
            if bytes.len() < 30 {
                return None;
            }
            let w =
                (u32::from(bytes[24]) | (u32::from(bytes[25]) << 8) | (u32::from(bytes[26]) << 16))
                    + 1;
            let h =
                (u32::from(bytes[27]) | (u32::from(bytes[28]) << 8) | (u32::from(bytes[29]) << 16))
                    + 1;
            (w, h)
        }
        _ => return None,
    };
    dims_within_budget(u64::from(w), u64::from(h)).then_some((w, h))
}

fn decode_bmp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 26 || &bytes[0..2] != b"BM" {
        return None;
    }
    let dib_size = u32::from_le_bytes([bytes[14], bytes[15], bytes[16], bytes[17]]);
    let (w, h) = if dib_size == 12 {
        // BITMAPCOREHEADER (OS/2 1.x): 16-bit unsigned width & height.
        let w = u32::from(u16::from_le_bytes([bytes[18], bytes[19]]));
        let h = u32::from(u16::from_le_bytes([bytes[20], bytes[21]]));
        (w, h)
    } else if dib_size >= 40 {
        // BITMAPINFOHEADER and v2/v3/v4/v5: signed 32-bit width & height
        // (negative height means top-down pixel order).
        let w_i = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
        let h_i = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]);
        if w_i <= 0 || h_i == 0 {
            return None;
        }
        (w_i as u32, h_i.unsigned_abs())
    } else {
        return None;
    };
    dims_within_budget(u64::from(w), u64::from(h)).then_some((w, h))
}

/// Extract intrinsic `(width, height)` from the opening `<svg ...>` tag in the
/// leading 8 KiB prefix without parsing the full document.
fn decode_svg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    // Strip optional UTF-8 BOM.
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    // Cheap leading-byte gate: skip ASCII whitespace, require `<`.
    let trimmed = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .map(|i| &bytes[i..])?;
    if trimmed.first() != Some(&b'<') {
        return None;
    }
    let cap = trimmed.len().min(8192);
    // Walk back to a valid UTF-8 boundary within the 8 KiB prefix.
    let mut end = cap;
    while end > 0 && std::str::from_utf8(&trimmed[..end]).is_err() {
        end -= 1;
        if cap - end > 4 {
            return None;
        }
    }
    let head = std::str::from_utf8(&trimmed[..end]).ok()?;
    let attrs_slice = find_svg_open_tag_attrs(head)?;
    let mut width_attr: Option<&str> = None;
    let mut height_attr: Option<&str> = None;
    let mut viewbox_attr: Option<&str> = None;
    parse_xml_attrs(attrs_slice, |name, val| {
        if name.eq_ignore_ascii_case("width") {
            width_attr = Some(val);
        } else if name.eq_ignore_ascii_case("height") {
            height_attr = Some(val);
        } else if name.eq_ignore_ascii_case("viewbox") {
            viewbox_attr = Some(val);
        }
    });

    let sw = width_attr
        .map(|v| parse_svg_attr_len(v, 16.0))
        .unwrap_or(SvgAttrLen::Missing);
    let sh = height_attr
        .map(|v| parse_svg_attr_len(v, 16.0))
        .unwrap_or(SvgAttrLen::Missing);
    let vb = viewbox_attr.and_then(parse_view_box);

    let (wf, hf) = match vb {
        Some((_, _, vw, vh)) => {
            let ratio = vw / vh;
            match (sw, sh) {
                (SvgAttrLen::Valid(w), SvgAttrLen::Valid(h)) => (w, h),
                (SvgAttrLen::Valid(w), _) => (w, w / ratio),
                (_, SvgAttrLen::Valid(h)) => (h * ratio, h),
                (SvgAttrLen::Missing, SvgAttrLen::Missing) => (vw, vh),
                _ => return None,
            }
        }
        None => match (sw, sh) {
            (SvgAttrLen::Valid(w), SvgAttrLen::Valid(h)) => (w, h),
            _ => return None,
        },
    };
    if !wf.is_finite() || !hf.is_finite() || wf <= 0.0 || hf <= 0.0 {
        return None;
    }
    let w = wf.round().max(1.0) as u32;
    let h = hf.round().max(1.0) as u32;
    dims_within_budget(u64::from(w), u64::from(h)).then_some((w, h))
}

fn find_svg_open_tag_attrs(head: &str) -> Option<&str> {
    let b = head.as_bytes();
    let mut i = 0usize;
    while i < b.len() {
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= b.len() || b[i] != b'<' {
            return None;
        }
        if head[i..].starts_with("<!--") {
            let close = head[i + 4..].find("-->")?;
            i += 4 + close + 3;
            continue;
        }
        if head[i..].starts_with("<?") {
            let close = head[i + 2..].find("?>")?;
            i += 2 + close + 2;
            continue;
        }
        if head[i..].len() >= 9 && head.as_bytes()[i..i + 9].eq_ignore_ascii_case(b"<!doctype") {
            let close = head[i + 9..].find('>')?;
            i += 9 + close + 1;
            continue;
        }
        // Check for `<svg` (or `<svg:svg`? standard SVG root is `<svg`).
        if i + 4 <= b.len() && b[i + 1..i + 4].eq_ignore_ascii_case(b"svg") {
            let after = b.get(i + 4).copied();
            if matches!(after, Some(b' ' | b'\t' | b'\n' | b'\r' | b'>' | b'/')) {
                let start = i + 4;
                let mut j = start;
                let mut quote: Option<u8> = None;
                while j < b.len() {
                    let ch = b[j];
                    if let Some(q) = quote {
                        if ch == q {
                            quote = None;
                        }
                    } else if ch == b'"' || ch == b'\'' {
                        quote = Some(ch);
                    } else if ch == b'>' {
                        let end = if j > start && b[j - 1] == b'/' {
                            j - 1
                        } else {
                            j
                        };
                        return Some(&head[start..end]);
                    }
                    j += 1;
                }
                return None;
            }
        }
        return None;
    }
    None
}

fn parse_xml_attrs<'a>(mut s: &'a str, mut on_attr: impl FnMut(&'a str, &'a str)) {
    while !s.is_empty() {
        s = s.trim_start();
        if s.is_empty() {
            break;
        }
        let name_end = s
            .find(|c: char| c.is_ascii_whitespace() || c == '=' || c == '/')
            .unwrap_or(s.len());
        if name_end == 0 {
            s = &s[1..];
            continue;
        }
        let name = &s[..name_end];
        s = s[name_end..].trim_start();
        let Some(after_eq) = s.strip_prefix('=') else {
            continue;
        };
        s = after_eq.trim_start();
        let Some(q) = s.as_bytes().first().copied() else {
            break;
        };
        if q == b'"' || q == b'\'' {
            s = &s[1..];
            let Some(end) = s.find(q as char) else {
                break;
            };
            on_attr(name, &s[..end]);
            s = &s[end + 1..];
        } else {
            let end = s.find(|c: char| c.is_ascii_whitespace()).unwrap_or(s.len());
            on_attr(name, &s[..end]);
            s = &s[end..];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_s_p1_16_decode_data_url_dimensions_handles_large_gct_gif() {
        fn b64(bytes: &[u8]) -> String {
            const T: &[u8; 64] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
            for ch in bytes.chunks(3) {
                let b0 = ch[0] as u32;
                let b1 = ch.get(1).copied().unwrap_or(0) as u32;
                let b2 = ch.get(2).copied().unwrap_or(0) as u32;
                let n = (b0 << 16) | (b1 << 8) | b2;
                out.push(T[((n >> 18) & 63) as usize] as char);
                out.push(T[((n >> 12) & 63) as usize] as char);
                out.push(if ch.len() > 1 {
                    T[((n >> 6) & 63) as usize] as char
                } else {
                    '='
                });
                out.push(if ch.len() > 2 {
                    T[(n & 63) as usize] as char
                } else {
                    '='
                });
            }
            out
        }
        // Minimal valid GIF89a with a 256-color Global Color Table (768 bytes)
        // + image descriptor (10 bytes), dimensions 42 x 19.
        let mut gif = Vec::with_capacity(800);
        gif.extend_from_slice(b"GIF89a");
        gif.extend_from_slice(&42u16.to_le_bytes());
        gif.extend_from_slice(&19u16.to_le_bytes());
        gif.push(0xF7); // GCT flag=1, size=7 => 2^(7+1)=256 entries (768 bytes)
        gif.push(0); // bg color
        gif.push(0); // aspect
        gif.resize(13 + 768, 0);
        gif.push(0x2C); // Image Separator
        gif.extend_from_slice(&0u16.to_le_bytes());
        gif.extend_from_slice(&0u16.to_le_bytes());
        gif.extend_from_slice(&42u16.to_le_bytes());
        gif.extend_from_slice(&19u16.to_le_bytes());
        gif.push(0);
        gif.push(0x3B);
        let url = format!("data:image/gif;base64,{}", b64(&gif));
        assert_eq!(decode_data_url_dimensions(&url), Some((42, 19)));
    }
}
