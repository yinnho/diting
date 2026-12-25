//! Pure-Rust, zero-UI image encoding (PNG RGBA8, baseline JPEG RGB8/RGBA8) and
//! lightweight header-only image dimension sniffing (PNG, JPEG, GIF, WebP, BMP,
//! SVG) shared across `diting_layout` and `diting_js` in every feature profile.

pub mod headers;
pub mod jpeg_encode;

pub use headers::{
    decode_data_url_dimensions, decode_image_dimensions, parse_svg_attr_len, parse_view_box,
    SvgAttrLen,
};
pub use jpeg_encode::{encode_jpeg_rgb, encode_jpeg_rgba_420, JpegEncodeError};

/// Maximum decoded pixel count accepted by image header sniffers and decoders
/// (64 MP pixel-bomb guard).
pub const MAX_DECODED_PIXELS: u64 = 64 * 1024 * 1024;

/// Maximum single-axis dimension accepted for JPEG headers/decoders.
pub const MAX_JPEG_SIDE: usize = 16_384;

/// `true` when a `w × h` image has non-zero extent and fits [`MAX_DECODED_PIXELS`].
#[inline]
pub fn dims_within_budget(w: u64, h: u64) -> bool {
    w > 0 && h > 0 && w.checked_mul(h).is_some_and(|px| px <= MAX_DECODED_PIXELS)
}

/// Encode an 8-bit straight-alpha RGBA frame as PNG — single shared encoder for
/// screenshots, authoring page pumps, session frames, and HTML `<canvas>`.
pub fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    encode_png_rgba_with_compression(width, height, rgba, diting_png::Compression::Fast)
}

pub fn encode_png_rgba_fastest(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    encode_png_rgba_with_compression(width, height, rgba, diting_png::Compression::Fastest)
}

#[optimize(speed)]
fn encode_png_rgba_with_compression(
    width: u32,
    height: u32,
    rgba: &[u8],
    compression: diting_png::Compression,
) -> Result<Vec<u8>, String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| format!("png encode dimensions overflow: {width}x{height}"))?;
    if width == 0 || height == 0 {
        return Err(format!("invalid png dimensions: {width}x{height}"));
    }
    if rgba.len() != expected {
        return Err(format!(
            "png buffer is {} bytes, expected {expected} for {width}x{height}",
            rgba.len()
        ));
    }
    let cap = (width as usize)
        .checked_mul(height as usize)
        .unwrap_or(0)
        .min(16 * 1024 * 1024);
    let mut out = Vec::with_capacity(cap);
    {
        let mut encoder = diting_png::Encoder::new(std::io::Cursor::new(&mut out), width, height);
        encoder.set_color(diting_png::ColorType::Rgba);
        encoder.set_depth(diting_png::BitDepth::Eight);
        encoder.set_compression(compression);
        let mut writer = encoder
            .write_header()
            .map_err(|e| format!("png encode header: {e}"))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| format!("png encode data: {e}"))?;
        writer
            .finish()
            .map_err(|e| format!("png encode finish: {e}"))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_png_and_jpeg_roundtrip_dimensions() {
        let rgba = vec![0x80u8; 8 * 6 * 4];
        let png = encode_png_rgba(8, 6, &rgba).expect("png encode");
        assert_eq!(decode_image_dimensions(&png), Some((8, 6)));

        let jpg = encode_jpeg_rgba_420(8, 6, &rgba, 85).expect("jpeg encode");
        assert_eq!(&jpg[..2], &[0xFF, 0xD8]);
        assert_eq!(decode_image_dimensions(&jpg), Some((8, 6)));
    }
}
