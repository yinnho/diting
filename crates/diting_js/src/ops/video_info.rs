//! Video container header metadata, the media sibling of image_info.rs.
//!
//! Delegates container header parsing (MP4/QuickTime ISO BMFF + WebM/Matroska
//! EBML) to `diting_runtime::media_probe` so the native `HTMLMediaElement`
//! loader and `_OPS.op_video_info` share one single parser.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use diting_ops::diting_op;

pub(super) use diting_runtime::media_probe::probe_media_header as video_header_meta;

/// `op_video_info(body_base64)` — the media-element sibling of
/// op_image_info: container-header metadata (MP4/QuickTime + WebM/Matroska →
/// width/height/duration/track presence) backing the media metadata face. Same
/// contract: `{"ok":false}` on unparsable input and the caller keeps the stub
/// face, so nothing changes for sources we can't read.
const MAX_VIDEO_INFO_B64_BYTES: usize = 128 * 1024 * 1024;

#[diting_op]
#[string]
pub(crate) fn op_video_info(#[string] body_base64: String) -> String {
    if body_base64.len() > MAX_VIDEO_INFO_B64_BYTES {
        return r#"{"ok":false}"#.to_string();
    }
    let bytes = BASE64.decode(body_base64.as_bytes()).unwrap_or_default();
    match video_header_meta(&bytes) {
        Some(m) => {
            let duration = match m.duration_secs {
                Some(d) => serde_json::json!(d),
                // No duration marker: the HTML face answers Infinity.
                None => serde_json::json!({ "infinite": true }),
            };
            serde_json::json!({
                "ok": true,
                "width": m.width,
                "height": m.height,
                "duration": duration,
                "hasVideo": m.has_video,
                "hasAudio": m.has_audio
            })
            .to_string()
        }
        None => r#"{"ok":false}"#.to_string(),
    }
}
