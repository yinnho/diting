//! Image header dimension sniffing (`op_image_info`), backed by the single
//! shared `diting_imgcodec::decode_image_dimensions` parser (PNG, JPEG, GIF,
//! WebP, BMP, SVG + 64 MP pixel-bomb guard).

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use diting_ops::diting_op;
use diting_runtime::op_glue::{v8_set_u32, EncodeError, ToV8Object};

const MAX_IMAGE_INFO_B64_BYTES: usize = 64 * 1024 * 1024;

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
    if body_base64.len() > MAX_IMAGE_INFO_B64_BYTES {
        return ImageDims {
            width: 0,
            height: 0,
        };
    }
    let bytes = BASE64.decode(body_base64.as_bytes()).unwrap_or_default();
    let (width, height) = image_header_dimensions(&bytes).unwrap_or((0, 0));
    ImageDims { width, height }
}

/// Natural dimensions from an image header alone via the unified
/// `diting_imgcodec::decode_image_dimensions` sniffer.
#[inline]
pub(super) fn image_header_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    diting_imgcodec::decode_image_dimensions(b)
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
}
