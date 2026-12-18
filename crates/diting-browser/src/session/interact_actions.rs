//! Mouse/pointer synthesis, coordinate click/drag executors (including
//! humanized minimum-jerk trajectories), indexed click/input/file actions,
//! and wait polling — split from `interact.rs`.

use std::collections::HashMap;

use serde_json::Value;

use super::commands::SessionClickResponse;
use super::interact::{ElementRefMeta, INPUT_HELPERS};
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

fn modifier_flags(modifiers: u64) -> (bool, bool, bool, bool) {
    // CDP Input.Modifier: Alt=1, Ctrl=2, Meta=4, Shift=8.
    (
        modifiers & 1 != 0,
        modifiers & 2 != 0,
        modifiers & 4 != 0,
        modifiers & 8 != 0,
    )
}

// Shared mouse-event builders: the CDP bridge and the session commands
// (session_click_xy / session_drag) must synthesize identical event chains,
// so the JS lives here rather than duplicated per layer. `modifiers` is the
// CDP Input.Modifier bitfield (Alt=1, Ctrl=2, Meta=4, Shift=8).

fn js_coord(v: f64) -> String {
    if v.is_finite() {
        format!("{v}")
    } else {
        "NaN".to_string()
    }
}

pub(crate) fn mouse_down_js(
    x: f64,
    y: f64,
    button_code: u8,
    buttons: u64,
    click_count: u64,
    modifiers: u64,
) -> String {
    let (alt_key, ctrl_key, meta_key, shift_key) = modifier_flags(modifiers);
    let (x, y) = (js_coord(x), js_coord(y));
    format!(
        "(function() {{\
            if ({button_code} === 0 && globalThis.__diting_scrollbarMouseDown && globalThis.__diting_scrollbarMouseDown({x},{y})) {{\
                globalThis.__diting_mouse_down = {{scrollbar:true,button:0}};\
                return;\
            }}\
            var hit = globalThis.__diting_hitTarget ? globalThis.__diting_hitTarget({x},{y}) : null;\
            var target = (hit && hit.el) || globalThis.__diting_click_target || document.activeElement || document.body;\
            if (!target) return;\
            var ex = hit ? hit.x : {x}, ey = hit ? hit.y : {y};\
            if (globalThis.__diting_hoverMove) globalThis.__diting_hoverMove(hit ? hit.el : null, ex, ey);\
            if (globalThis.__diting_pressActive) globalThis.__diting_pressActive(target);\
            globalThis.__diting_click_target = target;\
            globalThis.__diting_mouse_down = {{target:target,button:{button_code},clickCount:{click_count}}};\
            globalThis.__diting_inFrameScope(globalThis.__diting_frameScopeOf(target), function(win) {{\
                var pd = globalThis.__diting_markTrusted(new PointerEvent('pointerdown', {{bubbles:true,cancelable:true,composed:true,view:win,clientX:ex,clientY:ey,button:{button_code},buttons:{buttons},pointerId:1,pointerType:'mouse',isPrimary:true,pressure:{buttons}!==0?0.5:0,width:1,height:1}}));\
                if (target.dispatchEvent(pd)) {{\
                    var evt = globalThis.__diting_markTrusted(new MouseEvent('mousedown', {{bubbles:true,cancelable:true,view:win,clientX:ex,clientY:ey,button:{button_code},buttons:{buttons},detail:{click_count},altKey:{alt_key},ctrlKey:{ctrl_key},metaKey:{meta_key},shiftKey:{shift_key}}}));\
                    if (target.dispatchEvent(evt)) {{ globalThis.__diting_focusTextEntry(target); if ({button_code} === 0) globalThis.__diting_rangeMouseDown(target, ex, ey); }}\
                }}\
            }});\
        }})()",
        x = x,
        y = y,
        button_code = button_code,
        buttons = buttons,
        click_count = click_count,
        alt_key = alt_key,
        ctrl_key = ctrl_key,
        meta_key = meta_key,
        shift_key = shift_key,
    )
}

pub(crate) fn mouse_move_js(x: f64, y: f64, buttons: u64, modifiers: u64) -> String {
    let (alt_key, ctrl_key, meta_key, shift_key) = modifier_flags(modifiers);
    let (x, y) = (js_coord(x), js_coord(y));
    format!(
        "(function() {{\
            var cap = globalThis.__diting_pointerCaptureFor ? globalThis.__diting_pointerCaptureFor(1) : null;\
            var hit = cap ? {{el:cap, x:{x}, y:{y}}} : (globalThis.__diting_hitTarget ? globalThis.__diting_hitTarget({x},{y}) : null);\
            var target = (hit && hit.el) || document.body;\
            if (!target) return;\
            var ex = hit ? hit.x : {x}, ey = hit ? hit.y : {y};\
            if (globalThis.__diting_hoverMove) globalThis.__diting_hoverMove(hit ? hit.el : null, ex, ey);\
            globalThis.__diting_inFrameScope(globalThis.__diting_frameScopeOf(target), function(win) {{\
                var pm = globalThis.__diting_markTrusted(new PointerEvent('pointermove', {{bubbles:true,cancelable:true,composed:true,view:win,clientX:ex,clientY:ey,button:0,buttons:{buttons},pointerId:1,pointerType:'mouse',isPrimary:true,pressure:{buttons}!==0?0.5:0,width:1,height:1}}));\
                target.dispatchEvent(pm);\
                var evt = globalThis.__diting_markTrusted(new MouseEvent('mousemove', {{bubbles:true,cancelable:true,view:win,clientX:ex,clientY:ey,button:0,buttons:{buttons},detail:0,altKey:{alt_key},ctrlKey:{ctrl_key},metaKey:{meta_key},shiftKey:{shift_key}}}));\
                target.dispatchEvent(evt);\
            }});\
        }})()",
        x = x,
        y = y,
        buttons = buttons,
        alt_key = alt_key,
        ctrl_key = ctrl_key,
        meta_key = meta_key,
        shift_key = shift_key,
    )
}

pub(crate) fn mouse_up_js(
    x: f64,
    y: f64,
    button_code: u8,
    click_count: u64,
    modifiers: u64,
) -> String {
    let (alt_key, ctrl_key, meta_key, shift_key) = modifier_flags(modifiers);
    let (x, y) = (js_coord(x), js_coord(y));
    format!(
        "(function() {{\
            var cap = globalThis.__diting_pointerCaptureFor ? globalThis.__diting_pointerCaptureFor(1) : null;\
            var hit = cap ? {{el:cap, x:{x}, y:{y}}} : (globalThis.__diting_hitTarget ? globalThis.__diting_hitTarget({x},{y}) : null);\
            var target = (hit && hit.el) || globalThis.__diting_click_target || document.activeElement || document.body;\
            if (!target) return;\
            var ex = hit ? hit.x : {x}, ey = hit ? hit.y : {y};\
            var down = globalThis.__diting_mouse_down;\
            globalThis.__diting_mouse_down = null;\
            if (down && down.scrollbar) return;\
            if (globalThis.__diting_hoverMove) globalThis.__diting_hoverMove(hit ? hit.el : null, ex, ey);\
            if (globalThis.__diting_pressActive) globalThis.__diting_pressActive(null);\
            globalThis.__diting_inFrameScope(globalThis.__diting_frameScopeOf(target), function(win) {{\
                var pu = globalThis.__diting_markTrusted(new PointerEvent('pointerup', {{bubbles:true,cancelable:true,composed:true,view:win,clientX:ex,clientY:ey,button:{button_code},buttons:0,pointerId:1,pointerType:'mouse',isPrimary:true,pressure:0,width:1,height:1}}));\
                target.dispatchEvent(pu);\
                var evt = globalThis.__diting_markTrusted(new MouseEvent('mouseup', {{bubbles:true,cancelable:true,view:win,clientX:ex,clientY:ey,button:{button_code},buttons:0,detail:{click_count},altKey:{alt_key},ctrlKey:{ctrl_key},metaKey:{meta_key},shiftKey:{shift_key}}}));\
                target.dispatchEvent(evt);\
                var rd = globalThis.__diting_range_down; globalThis.__diting_range_down = null;\
                if (rd && rd.el && String(rd.el.value) !== rd.old) rd.el.dispatchEvent(new Event('change', {{bubbles:true}}));\
                if (!down || down.button !== {button_code}) return;\
                var clickTarget = down.target;\
                while (clickTarget && clickTarget !== target && !(clickTarget.contains && clickTarget.contains(target))) {{\
                    clickTarget = clickTarget.parentElement;\
                }}\
                if (!clickTarget) return;\
                if ({button_code} !== 0) {{\
                    var aux = globalThis.__diting_markTrusted(new MouseEvent('auxclick', {{bubbles:true,cancelable:true,composed:true,view:win,clientX:ex,clientY:ey,button:{button_code},buttons:0,detail:{click_count},altKey:{alt_key},ctrlKey:{ctrl_key},metaKey:{meta_key},shiftKey:{shift_key}}}));\
                    clickTarget.dispatchEvent(aux);\
                    return;\
                }}\
                var click = globalThis.__diting_markTrusted(new MouseEvent('click', {{bubbles:true,cancelable:true,view:win,clientX:ex,clientY:ey,button:0,buttons:0,detail:{click_count},altKey:{alt_key},ctrlKey:{ctrl_key},metaKey:{meta_key},shiftKey:{shift_key}}}));\
                globalThis.__diting_dispatchTrustedClick(clickTarget, click, {click_count} >= 3);\
                if ({click_count} === 2) {{\
                    var dbl = globalThis.__diting_markTrusted(new MouseEvent('dblclick', {{bubbles:true,cancelable:true,view:win,clientX:ex,clientY:ey,button:0,buttons:0,detail:2,altKey:{alt_key},ctrlKey:{ctrl_key},metaKey:{meta_key},shiftKey:{shift_key}}}));\
                    clickTarget.dispatchEvent(dbl);\
                }}\
            }});\
            if (cap && globalThis.__diting_pointerCaptureRelease) globalThis.__diting_pointerCaptureRelease(1);\
        }})()",
        x = x,
        y = y,
        button_code = button_code,
        click_count = click_count,
        alt_key = alt_key,
        ctrl_key = ctrl_key,
        meta_key = meta_key,
        shift_key = shift_key,
    )
}

fn eval_interaction(page: &mut Page, js: &str) -> Result<serde_json::Value, String> {
    page.evaluate_with_timeout_result(js, crate::page::INTERACTION_EVAL_TIMEOUT)
}

/// Click at viewport coordinates through the real mouse chain — same JS the
/// CDP bridge dispatches, so pages can't tell the two apart.
pub(crate) async fn click_xy(
    page: &mut Page,
    x: f64,
    y: f64,
    button: &str,
    click_count: u32,
) -> Result<(), String> {
    let code = mouse_button_code(button);
    let mask = mouse_button_mask(button);
    eval_interaction(page, INPUT_HELPERS).map_err(|e| format!("helpers: {e}"))?;
    eval_interaction(
        page,
        &mouse_down_js(x, y, code, mask, click_count as u64, 0),
    )
    .map_err(|e| format!("mouse_down: {e}"))?;
    eval_interaction(page, &mouse_up_js(x, y, code, click_count as u64, 0))
        .map_err(|e| format!("mouse_up: {e}"))?;
    Ok(())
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
) -> Result<(), String> {
    let steps = steps.min(MAX_DRAG_STEPS);
    let delay_ms = delay_ms.min(MAX_DRAG_DELAY_MS);
    eval_interaction(page, INPUT_HELPERS).map_err(|e| format!("helpers: {e}"))?;
    eval_interaction(page, &mouse_down_js(from_x, from_y, 0, 1, 1, 0))
        .map_err(|e| format!("mouse_down: {e}"))?;
    let started = std::time::Instant::now();
    let max_wall = std::time::Duration::from_millis(MAX_TOTAL_DRAG_MS);
    let mut slept_ms: u64 = 0;
    if humanize {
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
            eval_interaction(page, &mouse_move_js(pt.x, pt.y, 1, 0))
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
            eval_interaction(page, &mouse_move_js(x, y, 1, 0))
                .map_err(|e| format!("mouse_move: {e}"))?;
        }
    }
    eval_interaction(page, &mouse_up_js(to_x, to_y, 0, 1, 0))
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

const CLICK_RECHECK_SCRIPT: &str = r#"(function() {
    var el = globalThis._wrap && globalThis._wrap(NID);
    var refLabel = REF_LABEL;
    var expectedTag = EXPECTED_TAG;
    if (!el || !el.tagName) return JSON.stringify({clicked: false, reason: 'gone', detail: 'stale ref ' + refLabel + ' is no longer in the DOM — re-run /snapshot'});
    if (!el.isConnected) return JSON.stringify({clicked: false, reason: 'detached', detail: 'stale ref ' + refLabel + ' was detached from the DOM — re-run /snapshot'});
    var actualTag = String(el.tagName).toLowerCase();
    if (expectedTag && actualTag !== expectedTag) {
        return JSON.stringify({clicked: false, reason: 'stale_ref', detail: 'stale ref ' + refLabel + ' expected <' + expectedTag + '> but resolved to <' + actualTag + '> — re-run /snapshot'});
    }
    function composedDisabledOrInert(node) {
        if (node.disabled || (node.matches && node.matches(':disabled'))) return true;
        var cur = node;
        for (var d = 0; cur && d < 64; d++) {
            if (cur.nodeType === 1) {
                if (cur.hasAttribute && (cur.hasAttribute('inert') || cur.getAttribute('aria-disabled') === 'true')) return true;
            }
            if (cur.parentElement) {
                cur = cur.parentElement;
            } else if (cur.getRootNode) {
                var rn = cur.getRootNode();
                if (rn && rn.host) { cur = rn.host; }
                else if (rn && rn._iframeEl) { cur = rn._iframeEl; }
                else if (cur._ownerDoc && cur._ownerDoc._iframeEl) { cur = cur._ownerDoc._iframeEl; }
                else { break; }
            } else {
                break;
            }
        }
        return false;
    }
    if (composedDisabledOrInert(el))
        return JSON.stringify({clicked: false, reason: 'disabled'});
    var frameScope = (globalThis.__diting_frameScopeOf && globalThis.__diting_frameScopeOf(el)) || null;
    var ownerDoc = (frameScope && frameScope[0]) || el.ownerDocument || document;
    var gcs = (frameScope && frameScope[1] && frameScope[1].getComputedStyle)
        || (ownerDoc && ownerDoc.defaultView && ownerDoc.defaultView.getComputedStyle)
        || window.getComputedStyle;
    var cs = gcs ? gcs(el) : null;
    if (cs && (cs.display === 'none' || cs.visibility === 'hidden' || cs.visibility === 'collapse'))
        return JSON.stringify({clicked: false, reason: 'not_visible'});
    if (typeof el.checkVisibility === 'function' &&
        !el.checkVisibility({checkVisibilityCSS: true}))
        return JSON.stringify({clicked: false, reason: 'not_visible'});
    el.scrollIntoView({block: 'center'});
    var r = el.getBoundingClientRect();
    if (r.width <= 0 && r.height <= 0)
        return JSON.stringify({clicked: false, reason: 'not_visible'});
    var cx = r.left + r.width / 2, cy = r.top + r.height / 2;
    var hit = (ownerDoc && ownerDoc.elementFromPoint) ? ownerDoc.elementFromPoint(cx, cy) : null;
    for (var sd = 0; hit && hit !== el && hit.shadowRoot && typeof hit.shadowRoot.elementFromPoint === 'function' && sd < 16; sd++) {
        var innerHit = hit.shadowRoot.elementFromPoint(cx, cy);
        if (!innerHit || innerHit === hit) break;
        hit = innerHit;
    }
    function composedContains(anc, node) {
        if (!anc || !node) return false;
        if (anc === node || (anc.contains && anc.contains(node))) return true;
        var cur = node;
        for (var d = 0; cur && d < 64; d++) {
            if (cur === anc) return true;
            cur = cur.parentNode || (cur.host ? cur.host : null);
        }
        return false;
    }
    if (!hit || (!composedContains(el, hit) && !composedContains(hit, el))) {
        function desc(e) {
            if (!e || !e.tagName) return 'unknown';
            var s = '<' + String(e.tagName).toLowerCase();
            if (e.id) s += ' id="' + e.id + '"';
            var cls = String(e.className || '');
            if (cls) s += ' class="' + cls.substring(0, 60) + '"';
            return s + '>';
        }
        return JSON.stringify({clicked: false, reason: 'covered_by',
            covered_by: hit ? desc(hit) : 'nothing (center point outside the viewport)'});
    }
    var runClick = function() {
        if (globalThis.__diting_focusTextEntry) globalThis.__diting_focusTextEntry(el);
        el.click();
    };
    if (globalThis.__diting_inFrameScope && frameScope) {
        globalThis.__diting_inFrameScope(frameScope, runClick);
    } else {
        runClick();
    }
    return JSON.stringify({clicked: true});
})()"#;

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
    page.evaluate_with_timeout(INPUT_HELPERS, crate::page::INTERACTION_EVAL_TIMEOUT);
    let label_lit =
        serde_json::to_string(&ref_label(index, meta)).unwrap_or_else(|_| "\"\"".into());
    let tag_lit = serde_json::to_string(&meta.tag).unwrap_or_else(|_| "\"\"".into());
    let js = CLICK_RECHECK_SCRIPT
        .replacen("NID", &meta.nid.to_string(), 1)
        .replacen("REF_LABEL", &label_lit, 1)
        .replacen("EXPECTED_TAG", &tag_lit, 1);
    let result = page.evaluate_with_timeout(&js, crate::page::INTERACTION_EVAL_TIMEOUT);
    let verdict = result
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or_else(|| serde_json::json!({"clicked": false, "reason": "no verdict"}));
    let clicked = verdict
        .get("clicked")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let _ = page.process_pending_navigation().await;
    if clicked {
        page.settle_after_action(5000).await;
    }
    let url = page.url();
    let text_after = page
        .evaluate_with_timeout("document.body.innerText", std::time::Duration::from_secs(5))
        .as_str()
        .map(|s| s.chars().take(2000).collect::<String>());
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
    let nid = meta.nid;
    let expected_tag_lit = serde_json::to_string(&meta.tag).unwrap_or_else(|_| "\"\"".into());
    let ref_label_lit =
        serde_json::to_string(&ref_label(index, meta)).unwrap_or_else(|_| "\"\"".into());
    page.evaluate_with_timeout(INPUT_HELPERS, crate::page::INTERACTION_EVAL_TIMEOUT);
    let text_lit = serde_json::to_string(text).expect("str serialization is infallible");
    let stale_check = format!(
        r#"if (!el || !el.tagName) return JSON.stringify({{filled:false,reason:'no-element',detail:'stale ref ' + {ref_label_lit} + ' is no longer in the DOM — re-run /snapshot'}}); if (!el.isConnected) return JSON.stringify({{filled:false,reason:'detached',detail:'stale ref ' + {ref_label_lit} + ' was detached — re-run /snapshot'}}); if ({expected_tag_lit} && String(el.tagName).toLowerCase() !== {expected_tag_lit}) return JSON.stringify({{filled:false,reason:'stale_ref',detail:'stale ref ' + {ref_label_lit} + ' expected <' + {expected_tag_lit} + '> — re-run /snapshot'}}); var _ic = el; for (var _d = 0; _ic && _d < 64; _d++) {{ if (_ic.nodeType === 1 && _ic.hasAttribute && _ic.hasAttribute('inert')) return '{{"filled":false,"reason":"disabled"}}'; _ic = _ic.parentElement || (_ic.getRootNode && (_ic.getRootNode().host || _ic.getRootNode()._iframeEl)) || null; }}"#
    );
    let select_branch = format!(
        r#"if (el.tagName === 'SELECT') {{ if (el.disabled) return '{{"filled":false,"reason":"disabled"}}'; var want = String({text}); var wantTrim = want.trim(); var wantLow = wantTrim.toLowerCase(); var opts = Array.from(el.options || []); var hit = opts.find(function(o) {{ return !o.disabled && o.value === want; }}) || opts.find(function(o) {{ return !o.disabled && (o.text || '').trim() === wantTrim; }}) || opts.find(function(o) {{ return !o.disabled && (o.value.toLowerCase() === wantLow || (o.text || '').trim().toLowerCase() === wantLow); }}); if (!hit) return '{{"filled":false,"reason":"option-not-found"}}'; el.focus(); hit.selected = true; el.value = hit.value; el.dispatchEvent(new Event('input', {{bubbles: true}})); el.dispatchEvent(new Event('change', {{bubbles: true}})); return JSON.stringify({{filled: true, tag: 'select', id: el.id || '', name: el.getAttribute('name') || '', value: el.value}}); }}"#,
        text = text_lit,
    );
    let guard = "if (el.disabled) return '{\"filled\":false,\"reason\":\"disabled\"}'; if (el.readOnly || (el.closest && el.closest('[aria-readonly=\"true\"]'))) return '{\"filled\":false,\"reason\":\"readonly\"}';";
    let set_value = "if (el._valueTracker) el._valueTracker.setValue(''); var proto = el.tagName === 'TEXTAREA' ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype; var p = Object.getOwnPropertyDescriptor(proto, 'value');";
    let js_body: String = if full_events {
        format!(
            r#"(function() {{ var el = globalThis._wrap && globalThis._wrap({nid}); {stale_check} var run = function() {{ {select_branch} if (el.tagName !== 'INPUT' && el.tagName !== 'TEXTAREA') return '{{"filled":false,"reason":"wrong-tag"}}'; {guard} el.focus(); {set_value} var text = {text}; var cur = ''; for (var i = 0; i < text.length; i++) {{ var ch = text[i]; if (ch === '\r') continue; var enter = ch === '\n'; var key = enter ? 'Enter' : ch; var kc = enter ? 13 : ch.charCodeAt(0); var kev = function(t) {{ return new KeyboardEvent(t, {{key: key, keyCode: kc, which: kc, bubbles: true, cancelable: true}}); }}; var kd = el.dispatchEvent(kev('keydown')); if (!enter || el.tagName === 'TEXTAREA') {{ if (p && p.set) p.set.call(el, cur + ch); else el.value = cur + ch; cur = cur + ch; el.dispatchEvent(new Event('input', {{bubbles: true}})); }} var kp = el.dispatchEvent(kev('keypress')); if (enter && el.tagName !== 'TEXTAREA' && kd && kp && globalThis.__diting_enterDefault) globalThis.__diting_enterDefault(el); el.dispatchEvent(kev('keyup')); }} el.dispatchEvent(new Event('change', {{bubbles: true}})); el.blur(); return JSON.stringify({{filled: true, tag: el.tagName.toLowerCase(), id: el.id || '', name: el.getAttribute('name') || '', value: el.value}}); }}; return (globalThis.__diting_inFrameScope && globalThis.__diting_frameScopeOf) ? globalThis.__diting_inFrameScope(globalThis.__diting_frameScopeOf(el), run) : run(); }})()"#,
            nid = nid,
            stale_check = stale_check,
            select_branch = select_branch,
            guard = guard,
            set_value = set_value,
            text = text_lit,
        )
    } else {
        format!(
            r#"(function() {{ var el = globalThis._wrap && globalThis._wrap({nid}); {stale_check} var run = function() {{ {select_branch} if (el.tagName !== 'INPUT' && el.tagName !== 'TEXTAREA') return '{{"filled":false,"reason":"wrong-tag"}}'; {guard} el.focus(); {set_value} if (p && p.set) p.set.call(el, {text}); else el.value = {text}; el.dispatchEvent(new Event('input', {{bubbles: true}})); el.dispatchEvent(new Event('change', {{bubbles: true}})); return JSON.stringify({{filled: true, tag: el.tagName.toLowerCase(), id: el.id || '', name: el.getAttribute('name') || '', value: el.value}}); }}; return (globalThis.__diting_inFrameScope && globalThis.__diting_frameScopeOf) ? globalThis.__diting_inFrameScope(globalThis.__diting_frameScopeOf(el), run) : run(); }})()"#,
            nid = nid,
            stale_check = stale_check,
            select_branch = select_branch,
            guard = guard,
            set_value = set_value,
            text = text_lit,
        )
    };
    let result = page.evaluate_with_timeout(&js_body, crate::page::INTERACTION_EVAL_TIMEOUT);
    let parsed = result
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or_else(|| serde_json::json!({"filled": false, "reason": "script-error"}));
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
    let selector_json = serde_json::to_string(selector).map_err(|e| e.to_string())?;
    let specs = serde_json::to_string(files).map_err(|e| e.to_string())?;
    let js = format!(
        r#"(function() {{
    var el;
    var mode = 'selector';
    var armedAgoMs = null;
    if ({selector_json}) {{
        el = document.querySelector({selector_json});
        if (!el) return JSON.stringify({{set: false, error: "selector matched no element"}});
    }} else {{
        var rec = globalThis.__ditingFileChooser;
        if (!rec || !rec.el) return JSON.stringify({{set: false, error: "no pending file chooser — a page-side INPUT[type=file].click() arms it (upload widgets do this inside their own click handler)"}});
        el = rec.el;
        mode = 'chooser';
        armedAgoMs = Date.now() - rec.at;
    }}
    if (el.tagName !== 'INPUT' || (el.getAttribute('type') || '').toLowerCase() !== 'file')
        return JSON.stringify({{set: false, error: "not a file input"}});
    var specs = {specs};
    var out = [];
    for (var i = 0; i < specs.length; i++) {{
        var s = specs[i] || {{}};
        var bin;
        try {{ bin = atob(s.content_base64 || ''); }} catch (e) {{
            return JSON.stringify({{set: false, error: "invalid base64 for " + (s.name || ("file " + i))}});
        }}
        var bytes = new Uint8Array(bin.length);
        for (var j = 0; j < bin.length; j++) bytes[j] = bin.charCodeAt(j);
        var extMime = {{
            jpg:'image/jpeg', jpeg:'image/jpeg', png:'image/png', gif:'image/gif',
            webp:'image/webp', bmp:'image/bmp', svg:'image/svg+xml', ico:'image/x-icon',
            avif:'image/avif', heic:'image/heic',
            pdf:'application/pdf', json:'application/json', txt:'text/plain',
            csv:'text/csv', html:'text/html', xml:'application/xml', zip:'application/zip',
            mp4:'video/mp4', webm:'video/webm', mov:'video/quicktime',
            mp3:'audio/mpeg', wav:'audio/wav', m4a:'audio/mp4'
        }};
        var ext = String(s.name || '').split('.').pop().toLowerCase();
        var opts = {{ type: s.mime_type || extMime[ext] || 'application/octet-stream' }};
        if (s.last_modified != null) opts.lastModified = Number(s.last_modified);
        out.push(new File([bytes], String(s.name || 'blob'), opts));
    }}
    el.files = out;
    el.dispatchEvent(new Event('input', {{bubbles: true}}));
    el.dispatchEvent(new Event('change', {{bubbles: true}}));
    var resp = {{
        set: true,
        mode: mode,
        count: out.length,
        value: el.value,
        files: out.map(function(f) {{ return {{name: f.name, size: f.size, type: f.type}}; }})
    }};
    if (mode === 'selector') resp.selector = {selector_json};
    if (armedAgoMs != null) resp.armed_ms_ago = armedAgoMs;
    return JSON.stringify(resp);
}})()"#,
        selector_json = selector_json,
        specs = specs,
    );
    let result = page.evaluate_with_timeout(&js, crate::page::INTERACTION_EVAL_TIMEOUT);
    let parsed = result
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .ok_or_else(|| "files assignment did not return a JSON string".to_string())?;
    Ok(parsed)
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
            let sel_lit = serde_json::to_string(sel).unwrap_or_else(|_| "\"\"".to_string());
            let js = format!(
                "(function(){{ var el = document.querySelector({sel_lit}); \
                 if (!el) return null; \
                 return {{tag: el.tagName, \
                 text: (el.textContent || '').trim().slice(0, 200)}}; }})()"
            );
            let v = page.evaluate_with_timeout(&js, eval_budget);
            if v.is_null() {
                None
            } else {
                Some(v)
            }
        } else {
            let pred = predicate.unwrap_or("false");
            let pred_lit = serde_json::to_string(&format!("({pred}\n)"))
                .unwrap_or_else(|_| "\"(false)\"".to_string());
            let js = format!(
                "(function(){{ try {{ var v = (0, eval)({pred_lit}); \
                 if (!v) return {{truthy: false}}; \
                 return {{truthy: true, value: \
                 (typeof v === 'object' && v !== null \
                 ? JSON.stringify(v) : String(v)).slice(0, 200)}}; \
                 }} catch (e) {{ return {{truthy: false, \
                 error: String(e).slice(0, 200)}}; }} }})()"
            );
            let v = page.evaluate_with_timeout(&js, eval_budget);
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
        // Stay strictly within the caller's slice budget (notably the 120ms
        // cooperative wait slices in `manager.rs`) and re-evaluate every
        // 25-50ms so QR/DOM transitions resolve promptly without overshooting.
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
    fn round33_mouse_js_never_emits_bare_inf_and_drag_handles_huge_coords() {
        for js in [
            mouse_down_js(f64::INFINITY, f64::NEG_INFINITY, 0, 1, 1, 0),
            mouse_move_js(f64::NAN, f64::INFINITY, 1, 0),
            mouse_up_js(f64::NEG_INFINITY, 0.0, 0, 1, 0),
        ] {
            assert!(!js.contains("inf"), "must not emit bare Rust inf: {js}");
            assert!(js.contains("NaN"), "non-finite coord maps to NaN: {js}");
        }
        let mut rng = XorShift64(7);
        let plan = humanized_drag_plan(-1e308, 0.0, 1e308, 0.0, 5, 10, &mut rng);
        assert!(
            plan.points
                .iter()
                .all(|p| p.x.is_finite() && p.y.is_finite()),
            "overflowing delta must not produce NaN drag waypoints"
        );
    }
}
