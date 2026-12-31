//! Image header dimension sniffing (`op_image_info`), backed by the single
//! shared `diting_imgcodec::decode_image_dimensions` parser (PNG, JPEG, GIF,
//! WebP, BMP, SVG + 64 MP pixel-bomb guard).

use std::sync::{Mutex, OnceLock};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use diting_ops::diting_op;
use diting_runtime::op_glue::{EncodeError, ToV8Object, v8_set_u32};
#[cfg(feature = "screenshot")]
use diting_runtime::state::OpState;

const MAX_IMAGE_INFO_B64_BYTES: usize = 64 * 1024 * 1024;
const B64_DIMS_CACHE_SLOTS: usize = 128;

#[derive(Clone, Copy, Default)]
struct B64DimsCacheEntry {
    len: usize,
    h1: u64,
    h2: u64,
    head: [u8; 16],
    tail: [u8; 16],
    width: u32,
    height: u32,
    occupied: bool,
}

static B64_DIMS_CACHE: OnceLock<Mutex<Box<[B64DimsCacheEntry; B64_DIMS_CACHE_SLOTS]>>> =
    OnceLock::new();

#[cfg(test)]
static TEST_B64_CACHE_HITS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

#[inline]
fn b64_hash128(bytes: &[u8]) -> (u64, u64) {
    const K1: u64 = 0x517c_c1b7_2722_0a95;
    const K2: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut h1 = (bytes.len() as u64).wrapping_mul(K1) ^ 0xcbf2_9ce4_8422_2325;
    let mut h2 = (bytes.len() as u64).wrapping_mul(K2) ^ 0x8422_2325_cbf2_9ce4;
    let (chunks, rem) = bytes.as_chunks::<16>();
    for c in chunks {
        let w1 = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        let w2 = u64::from_le_bytes([c[8], c[9], c[10], c[11], c[12], c[13], c[14], c[15]]);
        h1 = (h1.rotate_left(5) ^ w1).wrapping_mul(K1);
        h2 = (h2.rotate_left(7) ^ w2).wrapping_mul(K2);
    }
    let (head_rem, tail_rem) = if rem.len() >= 8 {
        let w = u64::from_le_bytes([
            rem[0], rem[1], rem[2], rem[3], rem[4], rem[5], rem[6], rem[7],
        ]);
        h1 = (h1.rotate_left(5) ^ w).wrapping_mul(K1);
        (&rem[..0], &rem[8..])
    } else {
        (rem, &rem[..0])
    };
    for &b in head_rem.iter().chain(tail_rem.iter()) {
        h1 = (h1.rotate_left(5) ^ u64::from(b)).wrapping_mul(K1);
        h2 = (h2.rotate_left(7) ^ u64::from(b)).wrapping_mul(K2);
    }
    h1 ^= h2 >> 33;
    h1 = h1.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h1 ^= h1 >> 33;
    h2 ^= h1 >> 31;
    h2 = h2.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h2 ^= h2 >> 33;
    (h1, h2)
}

#[inline]
fn head_tail_16(bytes: &[u8]) -> ([u8; 16], [u8; 16]) {
    let mut head = [0u8; 16];
    let mut tail = [0u8; 16];
    let n = bytes.len().min(16);
    head[..n].copy_from_slice(&bytes[..n]);
    tail[..n].copy_from_slice(&bytes[bytes.len() - n..]);
    (head, tail)
}

/// Fast header-only prefix base64 decode for binary formats whose dimensions
/// live near the start of the stream (PNG `iVBOR`, WebP `UklGR`, BMP `Qk`,
/// GIF `R0lGO`, JPEG `/9j/`), avoiding decoding multi-100 KB payloads on cache
/// misses. Returns `None` to fall back to a full base64 decode (e.g. small
/// payloads, JPEG SOF past 8 KiB EXIF, SVG, or whitespace-padded base64).
fn try_prefix_header_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.starts_with(b"iVBOR") || bytes.starts_with(b"UklGR") || bytes.starts_with(b"Qk") {
        if bytes.len() > 64 {
            let mut buf = [0u8; 48];
            if let Ok(n) = BASE64.decode_slice(&bytes[..64], &mut buf)
                && let Some(dims) = image_header_dimensions(&buf[..n])
            {
                return Some(dims);
            }
        }
        return None;
    }
    if bytes.starts_with(b"R0lGO") {
        if bytes.len() > 64 {
            let mut small = [0u8; 48];
            if let Ok(n) = BASE64.decode_slice(&bytes[..64], &mut small)
                && let Some(dims) = image_header_dimensions(&small[..n])
            {
                return Some(dims);
            }
        }
        if bytes.len() > 1088 {
            let mut gct_buf = [0u8; 816];
            if let Ok(n) = BASE64.decode_slice(&bytes[..1088], &mut gct_buf)
                && let Some(dims) = image_header_dimensions(&gct_buf[..n])
            {
                return Some(dims);
            }
        }
        return None;
    }
    if bytes.starts_with(b"/9j/") {
        if bytes.len() > 2048 {
            let mut small = [0u8; 1536];
            if let Ok(n) = BASE64.decode_slice(&bytes[..2048], &mut small)
                && let Some(dims) = image_header_dimensions(&small[..n])
            {
                return Some(dims);
            }
        }
        if bytes.len() > 10924 {
            let mut head = vec![0u8; 8193];
            if let Ok(n) = BASE64.decode_slice(&bytes[..10924], &mut head)
                && let Some(dims) = image_header_dimensions(&head[..n])
            {
                return Some(dims);
            }
        }
    }
    if (bytes.starts_with(b"PHN2Zy")
        || bytes.starts_with(b"PD94bW")
        || bytes.starts_with(b"PCFET0"))
        && bytes.len() > 2732
    {
        let mut head = [0u8; 2049];
        if let Ok(n) = BASE64.decode_slice(&bytes[..2732], &mut head)
            && let Some(dims) = image_header_dimensions(&head[..n])
        {
            return Some(dims);
        }
    }
    None
}

pub(crate) fn image_dims_from_base64(body_base64: &str) -> (u32, u32) {
    let raw = body_base64.as_bytes();
    if raw.is_empty() || raw.len() > MAX_IMAGE_INFO_B64_BYTES {
        return (0, 0);
    }
    let len = raw.len();
    let (h1, h2) = b64_hash128(raw);
    let (head, tail) = head_tail_16(raw);
    let slot = (h1 as usize) & (B64_DIMS_CACHE_SLOTS - 1);
    let cache = B64_DIMS_CACHE.get_or_init(|| {
        Mutex::new(Box::new(
            [B64DimsCacheEntry::default(); B64_DIMS_CACHE_SLOTS],
        ))
    });
    if let Ok(tbl) = cache.lock() {
        let e = &tbl[slot];
        if e.occupied
            && e.len == len
            && e.h1 == h1
            && e.h2 == h2
            && e.head == head
            && e.tail == tail
        {
            #[cfg(test)]
            TEST_B64_CACHE_HITS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return (e.width, e.height);
        }
    }
    let (width, height) = try_prefix_header_dimensions(raw).unwrap_or_else(|| {
        let bytes = BASE64.decode(raw).unwrap_or_default();
        image_header_dimensions(&bytes).unwrap_or((0, 0))
    });
    if let Ok(mut tbl) = cache.lock() {
        tbl[slot] = B64DimsCacheEntry {
            len,
            h1,
            h2,
            head,
            tail,
            width,
            height,
            occupied: true,
        };
    }
    (width, height)
}

pub(crate) struct ImageDims {
    width: u32,
    height: u32,
}

impl ToV8Object for ImageDims {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let obj = v8::Object::new(scope);
        v8_set_u32(scope, obj, "width", self.width);
        v8_set_u32(scope, obj, "height", self.height);
        Ok(obj.into())
    }
}

/// `op_image_info(body_base64)` — the dimensions op backing the Image
/// shim's `naturalWidth/naturalHeight`. Returns `{ width: w, height: h }`;
/// unparsable input yields 0×0 and the JS side keeps its old fallback, so
/// the load/error contract (#41: transport status decides) is untouched.
#[diting_op]
#[object]
pub(crate) fn op_image_info(#[string] body_base64: String) -> ImageDims {
    let (width, height) = image_dims_from_base64(&body_base64);
    ImageDims { width, height }
}

/// Natural dimensions from an image header alone via the unified
/// `diting_imgcodec::decode_image_dimensions` sniffer.
#[inline]
pub(super) fn image_header_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    diting_imgcodec::decode_image_dimensions(b)
}

#[cfg(feature = "screenshot")]
pub(crate) struct DecodedImageRgba {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

#[cfg(feature = "screenshot")]
impl ToV8Object for DecodedImageRgba {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, EncodeError> {
        let obj = v8::Object::new(scope);
        v8_set_u32(scope, obj, "width", self.width);
        v8_set_u32(scope, obj, "height", self.height);
        let len = self.rgba.len();
        if len > 0 {
            let store = v8::ArrayBuffer::new_backing_store_from_vec(self.rgba).make_shared();
            let ab = v8::ArrayBuffer::with_backing_store(scope, &store);
            if let Some(u8a) = v8::Uint8Array::new(scope, ab, 0, len)
                && let Some(k) = v8::String::new(scope, "rgba")
            {
                let _ = obj.set(scope, k.into(), u8a.into());
            }
        }
        Ok(obj.into())
    }
}

/// `op_decode_image_rgba(url, body_base64)` — lazily decode an `HTMLImageElement`
/// source (`data:` URL, cached fetched bytes in `JsState::image_bytes`, or
/// base64 fallback for `blob:` images) to straight-alpha RGBA8 for Canvas 2D
/// `drawImage(HTMLImageElement, ...)`. Zero decoding cost for images never
/// drawn to a canvas.
#[cfg(feature = "screenshot")]
#[diting_op]
#[object]
pub(crate) fn op_decode_image_rgba(
    state: &OpState,
    #[string] url: String,
    #[string] body_base64: String,
) -> DecodedImageRgba {
    let empty = || DecodedImageRgba {
        width: 0,
        height: 0,
        rgba: Vec::new(),
    };
    let decoded = if url.starts_with("data:") {
        diting_layout::image::decode_data_url(&url)
    } else {
        let cached_bytes = if !url.is_empty() {
            let shared = state.borrow::<super::SharedState>().clone();
            let guard = shared.borrow();
            let map = guard.image_bytes.borrow();
            map.get(&url).cloned()
        } else {
            None
        };
        if let Some(bytes) = cached_bytes {
            diting_layout::image::decode_bytes(&bytes)
        } else if !body_base64.is_empty() && body_base64.len() <= MAX_IMAGE_INFO_B64_BYTES {
            BASE64
                .decode(body_base64.as_bytes())
                .ok()
                .and_then(|raw| diting_layout::image::decode_bytes(&raw))
        } else {
            None
        }
    };
    let Some(img) = decoded else {
        return empty();
    };
    let expected = (img.width as usize)
        .checked_mul(img.height as usize)
        .and_then(|px| px.checked_mul(4))
        .unwrap_or(0);
    if img.width == 0 || img.height == 0 || img.rgba.len() != expected {
        return empty();
    }
    DecodedImageRgba {
        width: img.width,
        height: img.height,
        rgba: std::sync::Arc::unwrap_or_clone(img.rgba),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jpeg_rejects_zero_length_segment_and_stops_at_sos() {
        let bad_len = [
            0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x00, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x10, 0x00,
            0x20,
        ];
        assert_eq!(image_header_dimensions(&bad_len), None);

        let after_sos = [
            0xFF, 0xD8, 0xFF, 0xDA, 0x00, 0x02, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x10, 0x00,
            0x20,
        ];
        assert_eq!(image_header_dimensions(&after_sos), None);
    }

    #[test]
    fn png_requires_ihdr_chunk_type() {
        let mut bad_png = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];
        bad_png.extend_from_slice(&13u32.to_be_bytes());
        bad_png.extend_from_slice(b"FAKE");
        bad_png.extend_from_slice(&100u32.to_be_bytes());
        bad_png.extend_from_slice(&200u32.to_be_bytes());
        assert_eq!(image_header_dimensions(&bad_png), None);
    }

    #[test]
    fn supports_svg_and_rejects_pixel_bombs() {
        assert_eq!(
            image_header_dimensions(br#"<svg width="120" height="80"></svg>"#),
            Some((120, 80))
        );
        // 65535 x 65535 exceeds MAX_DECODED_PIXELS (64 MP).
        let mut bomb = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];
        bomb.extend_from_slice(&13u32.to_be_bytes());
        bomb.extend_from_slice(b"IHDR");
        bomb.extend_from_slice(&65535u32.to_be_bytes());
        bomb.extend_from_slice(&65535u32.to_be_bytes());
        assert_eq!(image_header_dimensions(&bomb), None);
    }

    #[test]
    fn prefix_header_sniff_covers_png_gif_webp_bmp_jpeg_and_svg_fallback() {
        // 1. PNG (> 1 KiB payload -> 64-byte base64 prefix fast path).
        let mut png = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&320u32.to_be_bytes());
        png.extend_from_slice(&180u32.to_be_bytes());
        png.resize(2048, 0xAA);
        let png_b64 = BASE64.encode(&png);
        assert!(png_b64.starts_with("iVBOR"));
        assert_eq!(
            try_prefix_header_dimensions(png_b64.as_bytes()),
            Some((320, 180))
        );
        assert_eq!(image_dims_from_base64(&png_b64), (320, 180));

        // 2. GIF: small (no GCT) + large 256-color GCT (768 B).
        let mut gif_small = Vec::new();
        gif_small.extend_from_slice(b"GIF89a");
        gif_small.extend_from_slice(&64u16.to_le_bytes());
        gif_small.extend_from_slice(&48u16.to_le_bytes());
        gif_small.extend_from_slice(&[0x00, 0x00, 0x00, 0x2C]);
        gif_small.resize(512, 0);
        let gif_small_b64 = BASE64.encode(&gif_small);
        assert!(gif_small_b64.starts_with("R0lGO"));
        assert_eq!(
            try_prefix_header_dimensions(gif_small_b64.as_bytes()),
            Some((64, 48))
        );

        let mut gif_gct = Vec::new();
        gif_gct.extend_from_slice(b"GIF89a");
        gif_gct.extend_from_slice(&111u16.to_le_bytes());
        gif_gct.extend_from_slice(&77u16.to_le_bytes());
        gif_gct.extend_from_slice(&[0xF7, 0, 0]);
        gif_gct.resize(13 + 768, 0);
        gif_gct.push(0x2C);
        gif_gct.resize(2048, 0);
        let gif_gct_b64 = BASE64.encode(&gif_gct);
        assert_eq!(
            try_prefix_header_dimensions(gif_gct_b64.as_bytes()),
            Some((111, 77))
        );
        assert_eq!(image_dims_from_base64(&gif_gct_b64), (111, 77));

        // 3. WebP (VP8X).
        let mut webp = Vec::new();
        webp.extend_from_slice(b"RIFF");
        webp.extend_from_slice(&1000u32.to_le_bytes());
        webp.extend_from_slice(b"WEBPVP8X");
        webp.extend_from_slice(&10u32.to_le_bytes());
        webp.extend_from_slice(&[0, 0, 0, 0]);
        let w_m1: u32 = 640 - 1;
        let h_m1: u32 = 400 - 1;
        webp.extend_from_slice(&[
            (w_m1 & 0xFF) as u8,
            ((w_m1 >> 8) & 0xFF) as u8,
            ((w_m1 >> 16) & 0xFF) as u8,
            (h_m1 & 0xFF) as u8,
            ((h_m1 >> 8) & 0xFF) as u8,
            ((h_m1 >> 16) & 0xFF) as u8,
        ]);
        webp.resize(1024, 0);
        let webp_b64 = BASE64.encode(&webp);
        assert!(webp_b64.starts_with("UklGR"));
        assert_eq!(
            try_prefix_header_dimensions(webp_b64.as_bytes()),
            Some((640, 400))
        );

        // 4. BMP (BITMAPINFOHEADER).
        let mut bmp = vec![0u8; 256];
        bmp[0..2].copy_from_slice(b"BM");
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&250i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&(-125i32).to_le_bytes());
        let bmp_b64 = BASE64.encode(&bmp);
        assert!(bmp_b64.starts_with("Qk"));
        assert_eq!(
            try_prefix_header_dimensions(bmp_b64.as_bytes()),
            Some((250, 125))
        );

        // 5. JPEG: early SOF (prefix hit) + late SOF after 10 KiB APP1 EXIF (full fallback).
        let mut jpg_early = vec![0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08];
        jpg_early.extend_from_slice(&240u16.to_be_bytes());
        jpg_early.extend_from_slice(&360u16.to_be_bytes());
        jpg_early.resize(4096, 0x00);
        let jpg_early_b64 = BASE64.encode(&jpg_early);
        assert!(jpg_early_b64.starts_with("/9j/"));
        assert_eq!(
            try_prefix_header_dimensions(jpg_early_b64.as_bytes()),
            Some((360, 240))
        );

        let mut jpg_late = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpg_late.extend_from_slice(&10002u16.to_be_bytes());
        jpg_late.resize(jpg_late.len() + 10000, 0x00);
        jpg_late.extend_from_slice(&[0xFF, 0xC0, 0x00, 0x0B, 0x08]);
        jpg_late.extend_from_slice(&512u16.to_be_bytes());
        jpg_late.extend_from_slice(&768u16.to_be_bytes());
        jpg_late.resize(jpg_late.len() + 256, 0x00);
        let jpg_late_b64 = BASE64.encode(&jpg_late);
        assert_eq!(try_prefix_header_dimensions(jpg_late_b64.as_bytes()), None);
        assert_eq!(image_dims_from_base64(&jpg_late_b64), (768, 512));

        // 6. SVG falls back cleanly to full decode.
        let svg_b64 = BASE64.encode(br#"<svg width="200" height="90"></svg>"#);
        assert_eq!(image_dims_from_base64(&svg_b64), (200, 90));
    }

    #[test]
    fn b64_dims_cache_serves_repeat_images_without_redecoding() {
        let mut png = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&444u32.to_be_bytes());
        png.extend_from_slice(&222u32.to_be_bytes());
        png.resize(2048, 0x55);
        let b64 = BASE64.encode(&png);

        assert_eq!(image_dims_from_base64(&b64), (444, 222));
        let before = TEST_B64_CACHE_HITS.load(std::sync::atomic::Ordering::Relaxed);
        assert_eq!(image_dims_from_base64(&b64), (444, 222));
        assert_eq!(image_dims_from_base64(&b64), (444, 222));
        let after = TEST_B64_CACHE_HITS.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            after >= before + 2,
            "expected cache hits: {before} -> {after}"
        );
    }
}
