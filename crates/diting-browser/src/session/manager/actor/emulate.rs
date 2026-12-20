//! `SessionCommand::Emulate` on the session thread — the `Emulation.*`
//! page-state pins. Split from actor.rs for the god-file cap; params are
//! already checked on the face, this only applies them to the page.

use serde_json::Value;
use tokio::sync::oneshot;

use super::super::super::commands::EmulateOp;
use super::super::super::record::RecordedAction;
use super::SessionActor;

impl SessionActor {
    /// Apply one emulation pin. A refusal the page itself can only answer
    /// — a timezone the runtime does not know — comes back as Chrome's
    /// word; the face maps it to `invalid`.
    pub(super) async fn on_emulate(
        &mut self,
        op: EmulateOp,
        reply: oneshot::Sender<Result<(), String>>,
    ) {
        let page = &mut self.page;
        let result = match op {
            EmulateOp::EmulatedMedia { features, media } => {
                page.inner.set_emulated_media(Some(features), Some(media));
                Ok(())
            }
            EmulateOp::TouchEmulation {
                enabled,
                max_points,
            } => {
                page.inner.set_touch_emulation(enabled, max_points);
                Ok(())
            }
            EmulateOp::Timezone { timezone } => {
                // An empty id clears the zone — the face sends `None`
                // for both "cleared" and "never set".
                if let Some(tz) = &timezone {
                    if !tz.is_empty() && !page.inner.timezone_id_supported(tz) {
                        Err("Invalid timezone id".to_string())
                    } else {
                        page.inner
                            .set_timezone_override((!tz.is_empty()).then(|| tz.clone()));
                        Ok(())
                    }
                } else {
                    page.inner.set_timezone_override(None);
                    Ok(())
                }
            }
            EmulateOp::Locale { locale } => {
                page.inner.set_locale_override(locale);
                Ok(())
            }
            EmulateOp::UserAgent {
                user_agent,
                accept_language,
                platform,
            } => {
                const MAX_UA_FIELD_BYTES: usize = 4096;
                let bad = |s: &str| s.len() > MAX_UA_FIELD_BYTES || s.contains(['\r', '\n', '\0']);
                if bad(&user_agent)
                    || accept_language.as_deref().is_some_and(bad)
                    || platform.as_deref().is_some_and(bad)
                {
                    Err("Invalid user agent override header value".to_string())
                } else {
                    page.inner
                        .set_user_agent_override(
                            &user_agent,
                            accept_language.as_deref(),
                            platform.as_deref(),
                        )
                        .await;
                    Ok(())
                }
            }
            EmulateOp::DeviceMetrics {
                width,
                height,
                mobile,
                ratio,
                panel,
                orientation,
            } => {
                if !width.is_finite()
                    || !height.is_finite()
                    || !ratio.is_finite()
                    || width < 0.0
                    || height < 0.0
                    || ratio < 0.0
                {
                    Err("Invalid device metrics".to_string())
                } else {
                    page.inner
                        .set_viewport_override(width, height, mobile, Some(ratio));
                    page.inner.set_screen_override(panel, orientation);
                    Ok(())
                }
            }
            EmulateOp::ClearDeviceMetrics => {
                page.inner.clear_viewport_override();
                Ok(())
            }
            EmulateOp::ScrollbarsHidden { hidden } => {
                page.inner.set_scrollbars_hidden(hidden);
                Ok(())
            }
        };
        let _ = reply.send(result);
    }

    pub(super) async fn on_viewport(
        &mut self,
        width: Option<u32>,
        height: Option<u32>,
        mobile: bool,
        reply: oneshot::Sender<Result<Value, String>>,
    ) {
        let Self { page, recorder, .. } = self;
        // Unspecified dimensions keep the current ones
        // (Chrome's setDeviceMetricsOverride rule), so
        // read the live values before overriding.
        let probe = "(function(){return [innerWidth, innerHeight]})()";
        let current = {
            let v = page.evaluate_with_timeout(probe, crate::page::INTERACTION_EVAL_TIMEOUT);
            match (
                v.get(0).and_then(Value::as_f64),
                v.get(1).and_then(Value::as_f64),
            ) {
                (Some(w), Some(h)) if w > 0.0 && h > 0.0 => (w as f32, h as f32),
                _ => (1920.0, 1000.0),
            }
        };
        let w = width.map(|v| v.clamp(1, 16384) as f32).unwrap_or(current.0);
        let h = height
            .map(|v| v.clamp(1, 16384) as f32)
            .unwrap_or(current.1);
        page.set_viewport_override(w, h, mobile, None);
        let val = serde_json::json!({
            "width": w as u32,
            "height": h as u32,
            "mobile": mobile,
        });
        recorder.push(RecordedAction::Viewport {
            width: Some(w as u32),
            height: Some(h as u32),
            mobile,
        });
        let _ = reply.send(Ok(val));
    }
}
