//! Thin CDP `Input.dispatchTouchEvent` and `Input.dispatchDragEvent` protocol
//! shell delegating to the unified native Rust V8 input engine in
//! `diting_js::runtime::native_{touch_wheel,drag}` (Wave L3 — zero JS injection).

use diting::diting_js::{NativeInputOp, NativeTouchKind, NativeTouchPoint};
use serde_json::{Value, json};

use super::params::string;
use super::{Failure, Out, SharedHub, page_of_mut};

pub(super) fn is_handled(method: &str) -> bool {
    matches!(
        method,
        "Input.dispatchTouchEvent" | "Input.dispatchDragEvent"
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
        "Input.dispatchTouchEvent" => handle_touch(hub, id, session, params).await,
        "Input.dispatchDragEvent" => super::drag_extra::handle_drag(hub, id, session, params).await,
        _ => Err(Failure::NotFound(method.to_string())),
    }
}

async fn handle_touch(
    hub: SharedHub,
    id: &Value,
    session: &str,
    params: &Value,
) -> Result<Out, Failure> {
    let kind_str = string(params, "type")?;
    let kind = match kind_str {
        "touchStart" => NativeTouchKind::Start,
        "touchEnd" => NativeTouchKind::End,
        "touchMove" => NativeTouchKind::Move,
        "touchCancel" => NativeTouchKind::Cancel,
        _ => {
            return Err(Failure::Invalid(format!(
                "Invalid touch event type: {kind_str}"
            )));
        }
    };
    let points = params
        .get("touchPoints")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::Invalid("touchPoints must be an array".to_string()))?;
    const MAX_TOUCH_POINTS: usize = 64;
    if points.len() > MAX_TOUCH_POINTS {
        return Err(Failure::Invalid(
            "touchPoints exceeds maximum limit".to_string(),
        ));
    }
    let (engine, ignore) = {
        let mut guard = hub.lock().await;
        let page = page_of_mut(&mut guard, session)?;
        match kind {
            NativeTouchKind::Start => page.touch_active = true,
            NativeTouchKind::End | NativeTouchKind::Cancel => {
                if !page.touch_active {
                    return Err(Failure::Invalid(
                        "Must send a TouchStart first to start a new touch.".to_string(),
                    ));
                }
                if points.is_empty() {
                    page.touch_active = false;
                }
            }
            NativeTouchKind::Move => {}
        }
        (page.engine_session.clone(), page.ignore_input_events)
    };
    let mut out = Out::default();
    if !ignore {
        let native_pts: Vec<NativeTouchPoint> = points
            .iter()
            .enumerate()
            .map(|(i, p)| NativeTouchPoint {
                id: p.get("id").and_then(Value::as_i64).unwrap_or(i as i64),
                x: p.get("x").and_then(Value::as_f64).unwrap_or(0.0),
                y: p.get("y").and_then(Value::as_f64).unwrap_or(0.0),
                radius_x: p.get("radiusX").and_then(Value::as_f64).unwrap_or(1.0),
                radius_y: p.get("radiusY").and_then(Value::as_f64).unwrap_or(1.0),
                rotation_angle: p
                    .get("rotationAngle")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
                force: p.get("force").and_then(Value::as_f64).unwrap_or(0.0),
            })
            .collect();
        super::runtime::dispatch_input_and_flush(
            &hub,
            session,
            &engine,
            NativeInputOp::Touch {
                kind,
                points: native_pts,
            },
            &mut out,
        )
        .await?;
    }
    out.frames.push(super::ok(id, Some(session), json!({})));
    Ok(out)
}
