//! Native coordinate click/drag executors (including humanized minimum-jerk
//! trajectories), indexed click/input/file actions, and wait polling — split
//! from `interact.rs` (Phase F2: all non-CDP actions dispatch natively via V8).

use std::collections::HashMap;

use diting::diting_js::{
    NativeInputOp, NativeMouseEvent, NativeMouseKind, NativeTouchKind, NativeTouchPoint,
};
use serde_json::Value;

use super::commands::{DragWaypoint, SessionClickResponse};
use super::interact::ElementRefMeta;
use crate::page::Page;

pub(crate) fn mouse_button_code(button: &str) -> u8 {
    match button {
        "middle" => 1,
        "right" => 2,
        "back" => 3,
        "forward" => 4,
        _ => 0,
    }
}

pub(crate) fn mouse_button_mask(button: &str) -> u64 {
    match button {
        "right" => 2,
        "middle" => 4,
        "back" => 8,
        "forward" => 16,
        "none" => 0,
        _ => 1,
    }
}

/// Decide whether `click_xy` should dispatch a mobile touch tap (`touchstart`
/// → `touchend` → compatibility click) instead of the desktop mouse chain.
pub(crate) fn should_click_xy_use_touch(
    touch: Option<bool>,
    mobile_or_touch_emulated: bool,
    button: &str,
    click_count: u32,
) -> bool {
    match touch {
        Some(t) => t,
        None => mobile_or_touch_emulated && button == "left" && click_count == 1,
    }
}

/// Click or touch-tap at viewport coordinates through the native V8 input stack.
/// Uses `NativeInputOp::Touch(Start)` → `NativeInputOp::Touch(End)` when
/// `touch == Some(true)` or when mobile viewport / touch emulation is active
/// (unless `touch == Some(false)`); otherwise runs the desktop mouse chain.
pub(crate) async fn click_xy(
    page: &mut Page,
    x: f64,
    y: f64,
    button: &str,
    click_count: u32,
    touch: Option<bool>,
    touch_emulated: bool,
) -> Result<(), String> {
    let is_mobile = touch_emulated || page.viewport_override().is_some_and(|(_, _, m)| m);
    if should_click_xy_use_touch(touch, is_mobile, button, click_count) {
        let pt = NativeTouchPoint {
            id: 1,
            x,
            y,
            radius_x: 12.0,
            radius_y: 12.0,
            rotation_angle: 0.0,
            force: 1.0,
        };
        let start = NativeInputOp::Touch {
            kind: NativeTouchKind::Start,
            points: vec![pt],
        };
        page.inner
            .dispatch_native_input(&start, crate::page::INTERACTION_EVAL_TIMEOUT)
            .map_err(|e| format!("touch_start: {e}"))?;
        let end = NativeInputOp::Touch {
            kind: NativeTouchKind::End,
            points: vec![NativeTouchPoint { force: 0.0, ..pt }],
        };
        page.inner
            .dispatch_native_input(&end, crate::page::INTERACTION_EVAL_TIMEOUT)
            .map_err(|e| format!("touch_end: {e}"))?;
        return Ok(());
    }
    let code = mouse_button_code(button);
    let mask = mouse_button_mask(button);
    page.inner
        .dispatch_mouse_event_native(
            NativeMouseEvent {
                kind: NativeMouseKind::Down,
                x,
                y,
                button_code: code,
                buttons: mask,
                click_count: click_count as u64,
                modifiers: 0,
            },
            crate::page::INTERACTION_EVAL_TIMEOUT,
        )
        .map_err(|e| format!("mouse_down: {e}"))?;
    page.inner
        .dispatch_mouse_event_native(
            NativeMouseEvent {
                kind: NativeMouseKind::Up,
                x,
                y,
                button_code: code,
                buttons: 0,
                click_count: click_count as u64,
                modifiers: 0,
            },
            crate::page::INTERACTION_EVAL_TIMEOUT,
        )
        .map_err(|e| format!("mouse_up: {e}"))?;
    Ok(())
}

/// Scroll a selector, coordinate hit container, or first scrollable overflow
/// container via `NativeInputOp::Scroll`, returning whether scrolling occurred.
pub(crate) fn scroll_page(
    page: &mut Page,
    dx: f64,
    dy: f64,
    x: Option<f64>,
    y: Option<f64>,
    selector: Option<String>,
) -> Result<bool, String> {
    let op = NativeInputOp::Scroll {
        dx,
        dy,
        x,
        y,
        selector,
    };
    let val = page
        .inner
        .dispatch_native_input(&op, crate::page::INTERACTION_EVAL_TIMEOUT)?;
    Ok(val
        .get("scrolled")
        .and_then(Value::as_bool)
        .unwrap_or(false))
}

const MAX_DRAG_STEPS: u32 = 1_000;
const MAX_DRAG_DELAY_MS: u64 = 5_000;
const MAX_TOTAL_DRAG_MS: u64 = 30_000;

#[allow(clippy::too_many_arguments)]
pub(crate) async fn drag_xy(
    page: &mut Page,
    from_x: f64,
    from_y: f64,
    to_x: f64,
    to_y: f64,
    steps: u32,
    delay_ms: u64,
    humanize: bool,
    points: &[DragWaypoint],
) -> Result<(), String> {
    let steps = steps.min(MAX_DRAG_STEPS);
    let delay_ms = delay_ms.min(MAX_DRAG_DELAY_MS);
    page.inner
        .dispatch_mouse_event_native(
            NativeMouseEvent {
                kind: NativeMouseKind::Down,
                x: from_x,
                y: from_y,
                button_code: 0,
                buttons: 1,
                click_count: 1,
                modifiers: 0,
            },
            crate::page::INTERACTION_EVAL_TIMEOUT,
        )
        .map_err(|e| format!("mouse_down: {e}"))?;
    let started = std::time::Instant::now();
    let max_wall = std::time::Duration::from_millis(MAX_TOTAL_DRAG_MS);
    let mut slept_ms: u64 = 0;
    if !points.is_empty() {
        for pt in points.iter().take(MAX_DRAG_STEPS as usize) {
            if started.elapsed() >= max_wall {
                return Err("drag exceeded 30s wall-clock budget".to_string());
            }
            let sleep_for = pt
                .delay_ms
                .min(MAX_DRAG_DELAY_MS)
                .min(MAX_TOTAL_DRAG_MS.saturating_sub(slept_ms));
            if sleep_for > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(sleep_for)).await;
                slept_ms = slept_ms.saturating_add(sleep_for);
            }
            page.inner
                .dispatch_mouse_event_native(
                    NativeMouseEvent {
                        kind: NativeMouseKind::Move,
                        x: pt.x,
                        y: pt.y,
                        button_code: 0,
                        buttons: 1,
                        click_count: 0,
                        modifiers: 0,
                    },
                    crate::page::INTERACTION_EVAL_TIMEOUT,
                )
                .map_err(|e| format!("mouse_move: {e}"))?;
        }
    } else if humanize {
        let plan = humanized_drag_plan(
            from_x,
            from_y,
            to_x,
            to_y,
            steps,
            delay_ms,
            &mut XorShift64::from_entropy(),
        );
        for pt in &plan.points {
            if started.elapsed() >= max_wall {
                return Err("drag exceeded 30s wall-clock budget".to_string());
            }
            let sleep_for = pt.delay_ms.min(MAX_TOTAL_DRAG_MS.saturating_sub(slept_ms));
            if sleep_for > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(sleep_for)).await;
                slept_ms = slept_ms.saturating_add(sleep_for);
            }
            page.inner
                .dispatch_mouse_event_native(
                    NativeMouseEvent {
                        kind: NativeMouseKind::Move,
                        x: pt.x,
                        y: pt.y,
                        button_code: 0,
                        buttons: 1,
                        click_count: 0,
                        modifiers: 0,
                    },
                    crate::page::INTERACTION_EVAL_TIMEOUT,
                )
                .map_err(|e| format!("mouse_move: {e}"))?;
        }
        let settle_for = plan
            .settle_ms
            .min(MAX_TOTAL_DRAG_MS.saturating_sub(slept_ms));
        if settle_for > 0 && started.elapsed() < max_wall {
            tokio::time::sleep(std::time::Duration::from_millis(settle_for)).await;
        }
    } else {
        let n = steps as f64;
        for i in 1..=steps {
            if started.elapsed() >= max_wall {
                return Err("drag exceeded 30s wall-clock budget".to_string());
            }
            let sleep_for = delay_ms.min(MAX_TOTAL_DRAG_MS.saturating_sub(slept_ms));
            if sleep_for > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(sleep_for)).await;
                slept_ms = slept_ms.saturating_add(sleep_for);
            }
            let k = i as f64 / n;
            let x = from_x + (to_x - from_x) * k;
            let y = from_y + (to_y - from_y) * k;
            page.inner
                .dispatch_mouse_event_native(
                    NativeMouseEvent {
                        kind: NativeMouseKind::Move,
                        x,
                        y,
                        button_code: 0,
                        buttons: 1,
                        click_count: 0,
                        modifiers: 0,
                    },
                    crate::page::INTERACTION_EVAL_TIMEOUT,
                )
                .map_err(|e| format!("mouse_move: {e}"))?;
        }
    }
    page.inner
        .dispatch_mouse_event_native(
            NativeMouseEvent {
                kind: NativeMouseKind::Up,
                x: to_x,
                y: to_y,
                button_code: 0,
                buttons: 0,
                click_count: 1,
                modifiers: 0,
            },
            crate::page::INTERACTION_EVAL_TIMEOUT,
        )
        .map_err(|e| format!("mouse_up: {e}"))?;
    Ok(())
}

pub(super) struct XorShift64(pub(super) u64);

impl XorShift64 {
    fn from_entropy() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        let probe = &nanos as *const u64 as u64;
        let seed = nanos ^ probe.rotate_left(17) ^ 0x9E37_79B9_7F4A_7C15;
        XorShift64(if seed == 0 {
            0x853C_49E6_748F_EA9B
        } else {
            seed
        })
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
}

pub(super) struct DragPoint {
    pub(super) x: f64,
    pub(super) y: f64,
    pub(super) delay_ms: u64,
}

pub(super) struct DragPlan {
    pub(super) points: Vec<DragPoint>,
    pub(super) settle_ms: u64,
}

pub(super) fn humanized_drag_plan(
    from_x: f64,
    from_y: f64,
    to_x: f64,
    to_y: f64,
    steps: u32,
    mean_ms: u64,
    rng: &mut XorShift64,
) -> DragPlan {
    let dx = to_x - from_x;
    let dy = to_y - from_y;
    let dist = dx.hypot(dy);
    let (ux, uy, dist) = if dist.is_finite() && dist > f64::EPSILON {
        (dx / dist, dy / dist, dist)
    } else {
        (1.0, 0.0, 0.0)
    };
    let (px, py) = (-uy, ux);
    let mean = mean_ms.min(MAX_DRAG_DELAY_MS) as f64;
    let n = steps.clamp(2, MAX_DRAG_STEPS) as usize;

    let amp = 0.8 + rng.next_f64() * 1.7;
    let freq = 1.0 + rng.next_f64() * 1.5;
    let phase = rng.next_f64() * std::f64::consts::TAU;
    let overshoot = if dist > 60.0 && rng.next_f64() < 0.35 {
        (2.0 + rng.next_f64() * 4.0).min(dist * 0.04)
    } else {
        0.0
    };

    let mut points = Vec::with_capacity(n + 2);
    for i in 1..=n {
        let t = i as f64 / n as f64;
        let s = t * t * t * (10.0 + t * (-15.0 + 6.0 * t));
        let along = (dist + overshoot) * s;
        let env = (std::f64::consts::PI * t).sin();
        let wobble = amp * env * (0.55 + 0.45 * (phase + t * freq * std::f64::consts::TAU).sin());
        let x = from_x + ux * along + px * wobble;
        let y = from_y + uy * along + py * wobble;
        let mut delay = mean * (0.55 + rng.next_f64() * 0.95);
        if rng.next_f64() < 0.12 {
            delay += 30.0 + rng.next_f64() * 60.0;
        }
        if i == 1 {
            delay = mean * (3.0 + rng.next_f64() * 3.0);
        }
        points.push(DragPoint {
            x,
            y,
            delay_ms: delay.round() as u64,
        });
    }
    if overshoot > 0.0 {
        for frac in [0.6, 1.0] {
            let along = dist + overshoot * (1.0 - frac);
            points.push(DragPoint {
                x: from_x + ux * along,
                y: from_y + uy * along,
                delay_ms: (mean * (1.5 + rng.next_f64() * 1.5)).round() as u64,
            });
        }
    }
    let settle_ms = (mean * (5.0 + rng.next_f64() * 5.0)).round() as u64;
    DragPlan { points, settle_ms }
}

fn ref_label(index: usize, meta: &ElementRefMeta) -> String {
    let mut s = if meta.name.is_empty() {
        format!("e{index} ({})", meta.role)
    } else {
        format!("e{index} ({} {:?})", meta.role, meta.name)
    };
    if !meta.frame_path.is_empty() {
        s.push_str(&format!(" in frame {}", meta.frame_path.join(">")));
    }
    if !meta.shadow_path.is_empty() {
        s.push_str(&format!(" in shadow {}", meta.shadow_path.join(">")));
    }
    s
}

pub(crate) async fn click_by_index(
    page: &mut Page,
    element_map: &HashMap<usize, ElementRefMeta>,
    index: usize,
) -> Result<SessionClickResponse, String> {
    let meta = element_map.get(&index).ok_or_else(|| {
        format!(
            "invalid index: {} (stale or unknown ref e{} — run /snapshot or /state first)",
            index, index
        )
    })?;
    let label = ref_label(index, meta);
    let verdict = page.inner.click_element_by_nid(
        meta.nid,
        &label,
        &meta.tag,
        crate::page::INTERACTION_EVAL_TIMEOUT,
    );
    let clicked = verdict
        .get("clicked")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let _ = page.process_pending_navigation().await;
    if clicked {
        page.settle_after_action(5000).await;
    }
    let url = page.url();
    let body_text = page.inner.export_rendered_text(Some("body"));
    let text_after = Some(body_text.chars().take(2000).collect::<String>());
    Ok(SessionClickResponse {
        url,
        clicked,
        reason: verdict
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_string),
        detail: verdict
            .get("detail")
            .and_then(Value::as_str)
            .map(str::to_string),
        covered_by: verdict
            .get("covered_by")
            .and_then(Value::as_str)
            .map(str::to_string),
        text_after,
    })
}

pub(crate) fn input_by_index(
    page: &mut Page,
    element_map: &HashMap<usize, ElementRefMeta>,
    index: usize,
    text: &str,
    full_events: bool,
) -> Result<Value, String> {
    const MAX_INPUT_TEXT_BYTES: usize = 1024 * 1024;
    const MAX_FULL_EVENTS_CHARS: usize = 16_384;
    if text.len() > MAX_INPUT_TEXT_BYTES {
        return Err(format!(
            "input text exceeds maximum {MAX_INPUT_TEXT_BYTES} bytes"
        ));
    }
    if full_events && text.chars().count() > MAX_FULL_EVENTS_CHARS {
        return Err(format!(
            "full_events input text exceeds maximum {MAX_FULL_EVENTS_CHARS} chars"
        ));
    }
    let meta = element_map.get(&index).ok_or_else(|| {
        format!(
            "invalid index: {} (stale or unknown ref e{} — run /snapshot or /state first)",
            index, index
        )
    })?;
    let label = ref_label(index, meta);
    let parsed = page.inner.input_element_by_nid(
        meta.nid,
        &label,
        &meta.tag,
        text,
        full_events,
        crate::page::INTERACTION_EVAL_TIMEOUT,
    );
    Ok(parsed)
}

pub(crate) fn set_files_by_selector(
    page: &mut Page,
    selector: Option<&str>,
    files: &[Value],
) -> Result<Value, String> {
    const MAX_FILES_COUNT: usize = 64;
    const MAX_FILES_B64_BYTES: usize = 64 * 1024 * 1024;
    if files.len() > MAX_FILES_COUNT {
        return Err(format!("too many files (max {MAX_FILES_COUNT})"));
    }
    let total_b64: usize = files
        .iter()
        .filter_map(|f| f.get("content_base64").and_then(Value::as_str))
        .map(str::len)
        .sum();
    if total_b64 > MAX_FILES_B64_BYTES {
        return Err(format!(
            "files payload exceeds {MAX_FILES_B64_BYTES} base64 bytes"
        ));
    }
    let selector = match selector {
        Some(s) if !s.trim().is_empty() => s,
        _ => "",
    };
    Ok(page
        .inner
        .set_files_by_selector(selector, files, crate::page::INTERACTION_EVAL_TIMEOUT))
}

pub(super) async fn wait(
    page: &mut Page,
    selector: Option<&str>,
    predicate: Option<&str>,
    timeout_ms: u64,
) -> Result<String, String> {
    let timeout_ms = timeout_ms.clamp(1, 120_000);
    let started = std::time::Instant::now();
    let deadline = started + std::time::Duration::from_millis(timeout_ms);
    let mut last_error: Option<String> = None;
    loop {
        let eval_budget = deadline
            .saturating_duration_since(std::time::Instant::now())
            .min(crate::page::INTERACTION_EVAL_TIMEOUT)
            .max(std::time::Duration::from_millis(50));
        let detail = if let Some(sel) = selector {
            page.inner.probe_selector(sel, eval_budget)
        } else {
            let pred = predicate.unwrap_or("false");
            // Compile `pred` directly inside the host-evaluated IIFE rather
            // than calling JS `(0, eval)(...)`, which strict-CSP pages without
            // `'unsafe-eval'` reject with `EvalError`. Using
            // `evaluate_remote_outcome` preserves compile-time `SyntaxError`s
            // in `last_error` as well as runtime throws.
            let js = format!(
                "(function(){{ try {{ var v = ({pred}\n); \
                 if (!v) return {{truthy: false}}; \
                 return {{truthy: true, value: \
                 (typeof v === 'object' && v !== null \
                 ? JSON.stringify(v) : String(v)).slice(0, 200)}}; \
                 }} catch (e) {{ return {{truthy: false, \
                 error: String(e).slice(0, 200)}}; }} }})()"
            );
            let budget_ms = (eval_budget.as_millis() as u64).max(50);
            let outcome = page
                .inner
                .evaluate_remote_outcome(&js, true, false, budget_ms, None)
                .await;
            if let Some(exc) = outcome.exception {
                last_error = Some(exc.description.chars().take(200).collect());
                None
            } else {
                let v = outcome.info.value.unwrap_or(serde_json::Value::Null);
                if v.get("truthy").and_then(|t| t.as_bool()) == Some(true) {
                    v.get("value").cloned()
                } else {
                    last_error = v
                        .get("error")
                        .and_then(|e| e.as_str())
                        .map(str::to_string)
                        .or(last_error);
                    None
                }
            }
        };
        if let Some(detail) = detail {
            return Ok(serde_json::json!({
                "matched": true,
                "elapsed_ms": started.elapsed().as_millis() as u64,
                "detail": detail,
            })
            .to_string());
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            let what = selector
                .map(|s| format!("selector \"{s}\""))
                .unwrap_or_else(|| format!("predicate \"{}\"", predicate.unwrap_or("")));
            let mut msg = format!("timeout after {timeout_ms}ms waiting for {what}");
            if let Some(e) = last_error {
                msg.push_str(&format!(" (last error: {e})"));
            }
            return Err(msg);
        }
        let pump_ms = (remaining.as_millis() as u64).clamp(1, 50);
        let quiet_ms = pump_ms.min(25);
        page.inner
            .pump_event_loop_slice_with_grace(pump_ms, quiet_ms)
            .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn humanized_drag_plan_caps_huge_steps_and_delay() {
        let mut rng = XorShift64(42);
        let plan = humanized_drag_plan(0.0, 0.0, 100.0, 100.0, u32::MAX, u64::MAX, &mut rng);
        assert!(
            plan.points.len() <= (MAX_DRAG_STEPS as usize) + 2,
            "got {} points",
            plan.points.len()
        );
        assert!(plan.points.iter().all(|p| p.delay_ms <= 60_000));
    }

    #[test]
    fn round33_drag_handles_huge_coords() {
        let mut rng = XorShift64(7);
        let plan = humanized_drag_plan(-1e308, 0.0, 1e308, 0.0, 5, 10, &mut rng);
        assert!(
            plan.points
                .iter()
                .all(|p| p.x.is_finite() && p.y.is_finite()),
            "overflowing delta must not produce NaN drag waypoints"
        );
    }

    #[test]
    fn click_xy_touch_mode_respects_explicit_override_and_mobile_viewport() {
        assert!(!should_click_xy_use_touch(None, false, "left", 1));
        assert!(should_click_xy_use_touch(None, true, "left", 1));
        assert!(!should_click_xy_use_touch(None, true, "right", 1));
        assert!(!should_click_xy_use_touch(None, true, "left", 2));
        assert!(should_click_xy_use_touch(Some(true), false, "left", 1));
        assert!(!should_click_xy_use_touch(Some(false), true, "left", 1));
    }

    #[cfg(feature = "screenshot")]
    #[tokio::test]
    async fn session_scroll_and_mobile_click_xy_dispatch_natively() {
        use super::super::SessionManager;
        use super::super::commands::{ScrollDirection, SessionCommand};

        let mut mgr = SessionManager::new();
        let sid = mgr.create(
            None,
            false,
            vec![],
            None,
            None,
            Some((Some(390), Some(844), true)),
            false,
            false,
            None,
        );
        let html = r#"<!DOCTYPE html><html><body style="margin:0">
            <div id="scroller" style="position:fixed;left:0;top:0;width:300px;height:300px;overflow-y:auto">
                <div style="width:280px;height:600px">tall content</div>
            </div>
            <button id="tapme" style="position:fixed;left:10px;top:350px;width:120px;height:60px">Tap</button>
            <script>
                window.__ev = [];
                const btn = document.getElementById('tapme');
                for (const t of ['touchstart','pointerdown','touchend','pointerup','click']) {
                    btn.addEventListener(t, () => window.__ev.push(t));
                }
            </script>
        </body></html>"#;
        let _ = mgr
            .send(&sid, |reply| SessionCommand::SetContent {
                html: html.to_string(),
                reply,
            })
            .await
            .unwrap();

        let s1 = mgr
            .send(&sid, |reply| SessionCommand::ScrollTarget {
                dx: 0.0,
                dy: 200.0,
                x: None,
                y: None,
                selector: None,
                direction: ScrollDirection::Down,
                amount: 2,
                reply,
            })
            .await
            .unwrap();
        assert!(s1, "first local container scroll must report true");

        let s2 = mgr
            .send(&sid, |reply| SessionCommand::ScrollTarget {
                dx: 0.0,
                dy: 500.0,
                x: None,
                y: None,
                selector: None,
                direction: ScrollDirection::Down,
                amount: 5,
                reply,
            })
            .await
            .unwrap();
        assert!(s2, "second scroll reaches bottom");

        let s3 = mgr
            .send(&sid, |reply| SessionCommand::ScrollTarget {
                dx: 0.0,
                dy: 200.0,
                x: None,
                y: None,
                selector: None,
                direction: ScrollDirection::Down,
                amount: 2,
                reply,
            })
            .await
            .unwrap();
        assert!(!s3, "scroll at bottom must truthfully report false");

        let _ = mgr
            .send(&sid, |reply| SessionCommand::ClickXYTouch {
                x: 60.0,
                y: 380.0,
                button: "left".to_string(),
                click_count: 1,
                touch: None,
                reply,
            })
            .await
            .unwrap();

        let ev = mgr
            .send(&sid, |reply| SessionCommand::Eval {
                script: "window.__ev".to_string(),
                timeout_ms: None,
                reply,
            })
            .await
            .unwrap();
        assert_eq!(
            ev,
            serde_json::json!([
                "pointerdown",
                "touchstart",
                "pointerup",
                "touchend",
                "click"
            ])
        );
        let _ = mgr.close_and_wait(&sid).await;
    }
}
