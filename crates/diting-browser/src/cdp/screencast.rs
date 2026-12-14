//! `Page.startScreencast`, `Page.stopScreencast`, and `Page.screencastFrameAck`.
//!
//! Emits `Page.screencastVisibilityChanged` and an immediate JPEG/PNG
//! `Page.screencastFrame` on `Page.startScreencast` with an incrementing
//! `sessionId` so clients awaiting a fresh published frame (e.g. layout-policy)
//! receive valid encoded bytes and metadata without needing extra `Hub` fields.

#[cfg(feature = "screenshot")]
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

use super::params::{number, optional_integer, optional_number, optional_string};
use super::{ack, ok, page_of, Failure, Out, SharedHub};

#[cfg(feature = "screenshot")]
static NEXT_FRAME_SESSION_ID: AtomicU64 = AtomicU64::new(0);

pub(super) fn is_handled(method: &str) -> bool {
    matches!(
        method,
        "Page.startScreencast" | "Page.stopScreencast" | "Page.screencastFrameAck"
    )
}

pub(super) async fn handle_page(
    hub: SharedHub,
    id: &Value,
    session: &str,
    method: &str,
    params: &Value,
) -> Result<Out, Failure> {
    match method {
        "Page.startScreencast" => start_screencast(hub, id, session, params).await,
        "Page.stopScreencast" => {
            if let Some(slot) = hub.lock().await.sessions.get_mut(session) {
                slot.screencast_on = false;
            }
            Ok(ack(id, session))
        }
        "Page.screencastFrameAck" => {
            let _sid = number(params, "sessionId")?;
            Ok(ack(id, session))
        }
        _ => Err(Failure::NotFound(method.to_string())),
    }
}

async fn start_screencast(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let format = optional_string(params, "format")?.unwrap_or("jpeg");
    if !matches!(format, "jpeg" | "png") {
        return Err(Failure::Invalid(format!(
            "Invalid screencast format: {format}"
        )));
    }
    let quality = optional_number(params, "quality")?
        .map(|q| q.round().clamp(1.0, 100.0) as u8)
        .unwrap_or(80);
    let max_width = optional_integer(params, "maxWidth")?.filter(|&w| w > 0);
    let max_height = optional_integer(params, "maxHeight")?.filter(|&h| h > 0);
    let _every_nth = optional_integer(params, "everyNthFrame")?;

    let mut out = Out::default();
    let (local, level, visible) = {
        let mut guard = hub.lock().await;
        let target_id = page_of(&guard, session)?.target_id.clone();
        let visible = guard.active_target.is_none()
            || guard.active_target.as_deref() == Some(target_id.as_str());
        if let Some(slot) = guard.sessions.get_mut(session) {
            slot.screencast_on = true;
        }
        let local = guard.sessions.get(session).map(|s| s.client).unwrap_or(0);
        let level = guard.level(Some(session));
        super::deliver(
            &guard,
            &mut out,
            local,
            (local, level.clone()),
            "Page.screencastVisibilityChanged",
            json!({ "visible": visible }),
        );
        (local, level, visible)
    };

    #[cfg(feature = "screenshot")]
    if visible {
        if let Ok(snap) =
            super::screenshot::capture_viewport_rgba(hub.clone(), session, &mut out).await
        {
            if let Ok(data) = encode_frame(&snap.image, format, quality, max_width, max_height) {
                let frame_sid = NEXT_FRAME_SESSION_ID.fetch_add(1, Ordering::Relaxed) + 1;
                let ts = super::now_secs();
                let guard = hub.lock().await;
                super::deliver(
                    &guard,
                    &mut out,
                    local,
                    (local, level),
                    "Page.screencastFrame",
                    json!({
                        "data": data,
                        "metadata": {
                            "offsetTop": 0,
                            "pageScaleFactor": 1,
                            "deviceWidth": snap.device_width,
                            "deviceHeight": snap.device_height,
                            "scrollOffsetX": snap.scroll_x,
                            "scrollOffsetY": snap.scroll_y,
                            "timestamp": ts,
                        },
                        "sessionId": frame_sid,
                    }),
                );
            }
        }
    }
    #[cfg(not(feature = "screenshot"))]
    {
        let _ = (quality, max_width, max_height, local, level, visible);
    }

    out.frames.push(ok(id, Some(session), json!({})));
    Ok(out)
}

#[cfg(feature = "screenshot")]
fn encode_frame(
    image: &diting::diting_layout::image::DecodedImage,
    format: &str,
    quality: u8,
    max_width: Option<i64>,
    max_height: Option<i64>,
) -> Result<String, String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use diting::diting_layout::image::{encode_jpeg_rgb, encode_png_rgba};

    if image.width == 0 || image.height == 0 {
        return Err("screencast frame has zero dimensions".to_string());
    }
    let expected_src = (image.width as usize)
        .checked_mul(image.height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "screencast source dimensions overflow".to_string())?;
    if image.rgba.len() < expected_src {
        return Err("screencast source buffer truncated".to_string());
    }
    let src_w = image.width;
    let src_h = image.height;
    let mut scale = 1.0f64;
    if let Some(mw) = max_width {
        if mw > 0 && src_w as i64 > mw {
            scale = scale.min(mw as f64 / src_w as f64);
        }
    }
    if let Some(mh) = max_height {
        if mh > 0 && src_h as i64 > mh {
            scale = scale.min(mh as f64 / src_h as f64);
        }
    }
    let dst_w = ((src_w as f64 * scale).round() as u32).max(1);
    let dst_h = ((src_h as f64 * scale).round() as u32).max(1);
    if u64::from(dst_w).saturating_mul(u64::from(dst_h)) > super::screenshot::MAX_PIXELS {
        return Err("screencast frame exceeds maximum pixel budget".to_string());
    }

    let resized: Option<Vec<u8>> = if dst_w == src_w && dst_h == src_h {
        None
    } else {
        let out_bytes = (dst_w as usize)
            .checked_mul(dst_h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| "screencast frame dimensions overflow".to_string())?;
        let mut out = vec![255u8; out_bytes];
        for y in 0..dst_h {
            let sy =
                (((y as u64) * (src_h as u64)) / (dst_h as u64)).min((src_h - 1) as u64) as usize;
            for x in 0..dst_w {
                let sx = (((x as u64) * (src_w as u64)) / (dst_w as u64)).min((src_w - 1) as u64)
                    as usize;
                let si = (sy * src_w as usize + sx) * 4;
                let di = (y as usize * dst_w as usize + x as usize) * 4;
                if si + 4 <= image.rgba.len() && di + 4 <= out.len() {
                    out[di..di + 4].copy_from_slice(&image.rgba[si..si + 4]);
                }
            }
        }
        Some(out)
    };
    let rgba: &[u8] = resized.as_deref().unwrap_or(image.rgba.as_slice());

    let bytes = if format == "png" {
        encode_png_rgba(dst_w, dst_h, rgba)?
    } else {
        let rgb_len = (dst_w as usize)
            .checked_mul(dst_h as usize)
            .and_then(|n| n.checked_mul(3))
            .ok_or_else(|| "screencast rgb dimensions overflow".to_string())?;
        let mut rgb = Vec::with_capacity(rgb_len);
        for px in rgba.as_chunks::<4>().0 {
            let a = px[3] as u16;
            let inv = 255 - a;
            rgb.push(((px[0] as u16 * a + 255 * inv) / 255) as u8);
            rgb.push(((px[1] as u16 * a + 255 * inv) / 255) as u8);
            rgb.push(((px[2] as u16 * a + 255 * inv) / 255) as u8);
        }
        let mut jpeg = Vec::new();
        encode_jpeg_rgb(&mut jpeg, &rgb, dst_w, dst_h, quality)
            .map_err(|e| format!("jpeg encode failed: {e}"))?;
        jpeg
    };
    Ok(STANDARD.encode(bytes))
}
