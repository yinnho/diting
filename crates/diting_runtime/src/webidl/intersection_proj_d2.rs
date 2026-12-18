//! Phase 9A IntersectionObserver geometry projection helpers:
//! - CSS `clip-path` bounding box (`inset`, `circle`, `ellipse`, `polygon`, `xywh`, `rect`)
//! - 4x4 CSS 2D/3D transform matrix parsing, near-plane homogeneous clipping,
//!   and perpendicular/degenerate 3D area detection
//! - Cross-frame (same-origin iframe / nested iframe) viewport clipping &
//!   ancestor frame-chain projection into top/root viewport coordinates.

use v8::Local;

use super::blob_form_d1e::{call_global, get_prop};
use super::intersection_geom::{
    cs_px, cs_str, flat_tree_parent, parse_margin_px, query_local_geom_full, rect_nums,
    snap_margin_collapse, RootClipContext, TargetGeom,
};
use super::value_families::call_method;

// ============================================================================
// 1. CSS `clip-path` bounding box parser
// ============================================================================

pub(super) fn parse_len_pct(tok: &str, basis: f64) -> Option<f64> {
    let t = tok.trim();
    if t.is_empty() {
        return None;
    }
    if let Some(p) = t.strip_suffix('%') {
        let n = p.trim().parse::<f64>().ok()?;
        return n.is_finite().then_some(basis * n / 100.0);
    }
    if let Some(px) = t.strip_suffix("px") {
        let n = px.trim().parse::<f64>().ok()?;
        return n.is_finite().then_some(n);
    }
    if let Some(rem) = t.strip_suffix("rem").or_else(|| t.strip_suffix("em")) {
        let n = rem.trim().parse::<f64>().ok()?;
        return n.is_finite().then_some(n * 16.0);
    }
    if let Some(pt) = t.strip_suffix("pt") {
        let n = pt.trim().parse::<f64>().ok()?;
        return n.is_finite().then_some(n * (96.0 / 72.0));
    }
    let n = t.parse::<f64>().ok()?;
    (n == 0.0).then_some(0.0)
}

fn parse_pos_tok(tok: &str, basis: f64, is_x: bool) -> Option<f64> {
    match tok.to_ascii_lowercase().as_str() {
        "left" if is_x => Some(0.0),
        "right" if is_x => Some(basis),
        "top" if !is_x => Some(0.0),
        "bottom" if !is_x => Some(basis),
        "center" => Some(basis * 0.5),
        _ => parse_len_pct(tok, basis),
    }
}

pub(super) fn extract_fn_args<'a>(raw: &'a str, name: &str) -> Option<&'a str> {
    let lower = raw.to_ascii_lowercase();
    let needle = format!("{name}(");
    let pos = lower.find(&needle)?;
    let start = pos + needle.len();
    let after = &raw[start..];
    let mut depth = 1i32;
    for (i, ch) in after.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(after[..i].trim());
                }
            }
            _ => {}
        }
    }
    None
}

/// Parse `clip-path` basic shape into an axis-aligned bounding box in viewport
/// coordinates `(x0, y0, x1, y1)`. Returns `None` for `"none"` or unparsed shapes.
pub(super) fn parse_clip_path_bbox(
    clip_path: &str,
    bx: f64,
    by: f64,
    bw: f64,
    bh: f64,
) -> Option<(f64, f64, f64, f64)> {
    let trimmed = clip_path.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return None;
    }
    if let Some(args) = extract_fn_args(trimmed, "inset") {
        let before_round = args
            .split_whitespace()
            .take_while(|t| !t.eq_ignore_ascii_case("round"))
            .collect::<Vec<_>>();
        let (t, r, b, l) = match before_round.as_slice() {
            [a] => (
                parse_len_pct(a, bh)?,
                parse_len_pct(a, bw)?,
                parse_len_pct(a, bh)?,
                parse_len_pct(a, bw)?,
            ),
            [tb, lr] => (
                parse_len_pct(tb, bh)?,
                parse_len_pct(lr, bw)?,
                parse_len_pct(tb, bh)?,
                parse_len_pct(lr, bw)?,
            ),
            [t, lr, b] => (
                parse_len_pct(t, bh)?,
                parse_len_pct(lr, bw)?,
                parse_len_pct(b, bh)?,
                parse_len_pct(lr, bw)?,
            ),
            [t, r, b, l] => (
                parse_len_pct(t, bh)?,
                parse_len_pct(r, bw)?,
                parse_len_pct(b, bh)?,
                parse_len_pct(l, bw)?,
            ),
            _ => return None,
        };
        return Some((bx + l, by + t, bx + bw - r, by + bh - b));
    }
    if let Some(args) = extract_fn_args(trimmed, "polygon") {
        let mut pts = Vec::new();
        for seg in args.split(',') {
            let s = seg.trim();
            if s.eq_ignore_ascii_case("nonzero") || s.eq_ignore_ascii_case("evenodd") {
                continue;
            }
            let toks: Vec<&str> = s.split_whitespace().collect();
            if toks.len() != 2 {
                return None;
            }
            let x = parse_len_pct(toks[0], bw)?;
            let y = parse_len_pct(toks[1], bh)?;
            pts.push((bx + x, by + y));
        }
        if pts.is_empty() {
            return Some((bx, by, bx - 1.0, by - 1.0));
        }
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for (x, y) in pts {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        return Some((min_x, min_y, max_x, max_y));
    }
    if let Some(args) = extract_fn_args(trimmed, "circle") {
        let toks: Vec<&str> = args.split_whitespace().collect();
        let at_pos = toks.iter().position(|t| t.eq_ignore_ascii_case("at"));
        let (r_toks, pos_toks) = match at_pos {
            Some(i) => (&toks[..i], &toks[i + 1..]),
            None => (&toks[..], &[][..]),
        };
        let cx = pos_toks
            .first()
            .and_then(|t| parse_pos_tok(t, bw, true))
            .unwrap_or(bw * 0.5);
        let cy = pos_toks
            .get(1)
            .and_then(|t| parse_pos_tok(t, bh, false))
            .unwrap_or(bh * 0.5);
        let r = match r_toks.first().copied() {
            None | Some("closest-side") => cx.min(bw - cx).min(cy).min(bh - cy).max(0.0),
            Some("farthest-side") => cx.max(bw - cx).max(cy).max(bh - cy).max(0.0),
            Some(tok) => {
                let diag = (bw * bw + bh * bh).sqrt() / std::f64::consts::SQRT_2;
                parse_len_pct(tok, diag)?.max(0.0)
            }
        };
        return Some((bx + cx - r, by + cy - r, bx + cx + r, by + cy + r));
    }
    if let Some(args) = extract_fn_args(trimmed, "ellipse") {
        let toks: Vec<&str> = args.split_whitespace().collect();
        let at_pos = toks.iter().position(|t| t.eq_ignore_ascii_case("at"));
        let (r_toks, pos_toks) = match at_pos {
            Some(i) => (&toks[..i], &toks[i + 1..]),
            None => (&toks[..], &[][..]),
        };
        let cx = pos_toks
            .first()
            .and_then(|t| parse_pos_tok(t, bw, true))
            .unwrap_or(bw * 0.5);
        let cy = pos_toks
            .get(1)
            .and_then(|t| parse_pos_tok(t, bh, false))
            .unwrap_or(bh * 0.5);
        let rx = match r_toks.first().copied() {
            None | Some("closest-side") => cx.min(bw - cx).max(0.0),
            Some("farthest-side") => cx.max(bw - cx).max(0.0),
            Some(tok) => parse_len_pct(tok, bw)?.max(0.0),
        };
        let ry = match r_toks.get(1).copied() {
            None | Some("closest-side") => cy.min(bh - cy).max(0.0),
            Some("farthest-side") => cy.max(bh - cy).max(0.0),
            Some(tok) => parse_len_pct(tok, bh)?.max(0.0),
        };
        return Some((bx + cx - rx, by + cy - ry, bx + cx + rx, by + cy + ry));
    }
    if let Some(args) = extract_fn_args(trimmed, "xywh") {
        let toks: Vec<&str> = args
            .split_whitespace()
            .take_while(|t| !t.eq_ignore_ascii_case("round"))
            .collect();
        if toks.len() == 4 {
            let x = parse_len_pct(toks[0], bw)?;
            let y = parse_len_pct(toks[1], bh)?;
            let w = parse_len_pct(toks[2], bw)?.max(0.0);
            let h = parse_len_pct(toks[3], bh)?.max(0.0);
            return Some((bx + x, by + y, bx + x + w, by + y + h));
        }
    }
    if let Some(args) = extract_fn_args(trimmed, "rect") {
        let toks: Vec<&str> = args
            .split_whitespace()
            .take_while(|t| !t.eq_ignore_ascii_case("round"))
            .collect();
        if toks.len() == 4 {
            let t = if toks[0].eq_ignore_ascii_case("auto") {
                0.0
            } else {
                parse_len_pct(toks[0], bh)?
            };
            let r = if toks[1].eq_ignore_ascii_case("auto") {
                bw
            } else {
                parse_len_pct(toks[1], bw)?
            };
            let b = if toks[2].eq_ignore_ascii_case("auto") {
                bh
            } else {
                parse_len_pct(toks[2], bh)?
            };
            let l = if toks[3].eq_ignore_ascii_case("auto") {
                0.0
            } else {
                parse_len_pct(toks[3], bw)?
            };
            return Some((bx + l, by + t, bx + r, by + b));
        }
    }
    None
}

pub(super) fn elem_clip_path_bbox_from_cs(
    scope: &mut v8::PinScope<'_, '_>,
    cs: Local<v8::Object>,
    bx: f64,
    by: f64,
    bw: f64,
    bh: f64,
) -> Option<(f64, f64, f64, f64)> {
    let cp = cs_str(scope, cs, "clipPath");
    parse_clip_path_bbox(&cp, bx, by, bw, bh)
}

// ============================================================================
// 2. CSS 2D/3D transform 4x4 projection & degenerate/perpendicular check
// ============================================================================

fn mat4_identity() -> [f64; 16] {
    [
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ]
}

fn mat4_mul(a: &[f64; 16], b: &[f64; 16]) -> [f64; 16] {
    let mut out = [0.0f64; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}

fn parse_angle_rad(tok: &str) -> Option<f64> {
    let t = tok.trim().to_ascii_lowercase();
    if let Some(r) = t.strip_suffix("deg") {
        return r.trim().parse::<f64>().ok().map(f64::to_radians);
    }
    if let Some(r) = t.strip_suffix("rad") {
        return r.trim().parse::<f64>().ok();
    }
    if let Some(r) = t.strip_suffix("grad") {
        return r.trim().parse::<f64>().ok().map(|g| (g * 0.9).to_radians());
    }
    if let Some(r) = t.strip_suffix("turn") {
        return r
            .trim()
            .parse::<f64>()
            .ok()
            .map(|v| v * std::f64::consts::TAU);
    }
    t.parse::<f64>().ok().filter(|&v| v == 0.0)
}

fn parse_computed_transform_mat4(tf: &str) -> Option<[f64; 16]> {
    let mut rest = tf.trim();
    if rest.is_empty() || rest.eq_ignore_ascii_case("none") {
        return None;
    }
    let mut m = mat4_identity();
    let mut count = 0usize;
    while !rest.is_empty() {
        let open = rest.find('(')?;
        let name = rest[..open].trim().to_ascii_lowercase();
        let after = &rest[open + 1..];
        let mut depth = 1i32;
        let mut close_idx = None;
        for (i, b) in after.bytes().enumerate() {
            match b {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        close_idx = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let close = close_idx?;
        let parts: Vec<&str> = after[..close].split(',').map(str::trim).collect();
        let step: [f64; 16] = match name.as_str() {
            "matrix" if parts.len() == 6 => {
                let n: Vec<f64> = parts
                    .iter()
                    .filter_map(|p| p.parse::<f64>().ok().filter(|v| v.is_finite()))
                    .collect();
                if n.len() != 6 {
                    return None;
                }
                [
                    n[0], n[1], 0.0, 0.0, n[2], n[3], 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, n[4], n[5],
                    0.0, 1.0,
                ]
            }
            "matrix3d" if parts.len() == 16 => {
                let mut s = [0.0f64; 16];
                for (i, p) in parts.iter().enumerate() {
                    let v = p.parse::<f64>().ok().filter(|v| v.is_finite())?;
                    s[i] = v;
                }
                s
            }
            "perspective" if parts.len() == 1 => {
                if parts[0].eq_ignore_ascii_case("none") {
                    mat4_identity()
                } else {
                    let d = parse_len_pct(parts[0], 0.0)?.max(1.0);
                    let mut s = mat4_identity();
                    s[11] = -1.0 / d;
                    s
                }
            }
            "rotate" | "rotatez" if parts.len() == 1 => {
                let r = parse_angle_rad(parts[0])?;
                let (sn, cs) = (r.sin(), r.cos());
                let mut s = mat4_identity();
                s[0] = cs;
                s[1] = sn;
                s[4] = -sn;
                s[5] = cs;
                s
            }
            "rotatex" if parts.len() == 1 => {
                let r = parse_angle_rad(parts[0])?;
                let (sn, cs) = (r.sin(), r.cos());
                let mut s = mat4_identity();
                s[5] = cs;
                s[6] = sn;
                s[9] = -sn;
                s[10] = cs;
                s
            }
            "rotatey" if parts.len() == 1 => {
                let r = parse_angle_rad(parts[0])?;
                let (sn, cs) = (r.sin(), r.cos());
                let mut s = mat4_identity();
                s[0] = cs;
                s[2] = -sn;
                s[8] = sn;
                s[10] = cs;
                s
            }
            "scale" | "scalex" | "scaley" | "scalez" | "scale3d" => {
                let mut s = mat4_identity();
                let p0 = parts.first().and_then(|x| x.parse::<f64>().ok())?;
                match name.as_str() {
                    "scalex" => s[0] = p0,
                    "scaley" => s[5] = p0,
                    "scalez" => s[10] = p0,
                    "scale" => {
                        s[0] = p0;
                        s[5] = parts
                            .get(1)
                            .and_then(|x| x.parse::<f64>().ok())
                            .unwrap_or(p0);
                    }
                    _ => {
                        s[0] = p0;
                        s[5] = parts.get(1).and_then(|x| x.parse::<f64>().ok())?;
                        s[10] = parts.get(2).and_then(|x| x.parse::<f64>().ok())?;
                    }
                }
                s
            }
            "translate" | "translatex" | "translatey" | "translatez" | "translate3d" => {
                let mut s = mat4_identity();
                let p0 = parts
                    .first()
                    .and_then(|x| parse_len_pct(x, 0.0))
                    .unwrap_or(0.0);
                match name.as_str() {
                    "translatex" => s[12] = p0,
                    "translatey" => s[13] = p0,
                    "translatez" => s[14] = p0,
                    "translate" => {
                        s[12] = p0;
                        s[13] = parts
                            .get(1)
                            .and_then(|x| parse_len_pct(x, 0.0))
                            .unwrap_or(0.0);
                    }
                    _ => {
                        s[12] = p0;
                        s[13] = parts
                            .get(1)
                            .and_then(|x| parse_len_pct(x, 0.0))
                            .unwrap_or(0.0);
                        s[14] = parts
                            .get(2)
                            .and_then(|x| parse_len_pct(x, 0.0))
                            .unwrap_or(0.0);
                    }
                }
                s
            }
            _ => return None,
        };
        m = mat4_mul(&m, &step);
        count += 1;
        rest = after[close + 1..].trim_start();
    }
    (count > 0 && m.iter().all(|v| v.is_finite())).then_some(m)
}

fn mat4_transform_pt(m: &[f64; 16], x: f64, y: f64) -> [f64; 4] {
    [
        m[0] * x + m[4] * y + m[12],
        m[1] * x + m[5] * y + m[13],
        m[2] * x + m[6] * y + m[14],
        m[3] * x + m[7] * y + m[15],
    ]
}

/// Clip a 2D quad in homogeneous space against `w >= W_MIN` (Sutherland-Hodgman),
/// divide by `w`, check for degenerate/perpendicular 3D projection (zero area),
/// and return the projected axis-aligned bounding box in the parent's viewport.
fn project_rect_mat4(
    local_rect: (f64, f64, f64, f64),
    origin_local: (f64, f64),
    box_vp_origin: (f64, f64),
    m: &[f64; 16],
) -> Option<(f64, f64, f64, f64)> {
    const W_MIN: f64 = 1e-4;
    let (lx0, ly0, lx1, ly1) = local_rect;
    let (ox, oy) = origin_local;
    let (bx, by) = box_vp_origin;
    let corners = [
        mat4_transform_pt(m, lx0 - ox, ly0 - oy),
        mat4_transform_pt(m, lx1 - ox, ly0 - oy),
        mat4_transform_pt(m, lx1 - ox, ly1 - oy),
        mat4_transform_pt(m, lx0 - ox, ly1 - oy),
    ];
    let mut clipped: Vec<[f64; 4]> = Vec::with_capacity(8);
    for i in 0..4 {
        let a = corners[i];
        let b = corners[(i + 1) % 4];
        let a_in = a[3] >= W_MIN;
        let b_in = b[3] >= W_MIN;
        if a_in {
            clipped.push(a);
        }
        if a_in != b_in {
            let denom = b[3] - a[3];
            if denom.abs() > 1e-12 {
                let t = ((W_MIN - a[3]) / denom).clamp(0.0, 1.0);
                clipped.push([
                    a[0] + t * (b[0] - a[0]),
                    a[1] + t * (b[1] - a[1]),
                    a[2] + t * (b[2] - a[2]),
                    W_MIN,
                ]);
            }
        }
    }
    if clipped.len() < 3 {
        return None;
    }
    let pts: Vec<(f64, f64)> = clipped
        .iter()
        .map(|p| (bx + ox + p[0] / p[3], by + oy + p[1] / p[3]))
        .collect();
    if pts.iter().any(|(x, y)| !x.is_finite() || !y.is_finite()) {
        return None;
    }
    // Shoelace area check: catches perpendicular 3D rotations like `rotateX(90deg)`
    // / `rotateY(90deg)` / singular matrices whose projected 2D quad collapses to a line.
    let mut twice_area = 0.0;
    for i in 0..pts.len() {
        let (x0, y0) = pts[i];
        let (x1, y1) = pts[(i + 1) % pts.len()];
        twice_area += x0 * y1 - x1 * y0;
    }
    let src_area = ((lx1 - lx0).abs() * (ly1 - ly0).abs()).max(1.0);
    if (twice_area.abs() * 0.5) < (src_area * 1e-4).min(1e-3) {
        return None;
    }
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for (x, y) in pts {
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    Some((min_x, min_y, max_x, max_y))
}

fn parse_transform_origin_xy(raw: &str, bw: f64, bh: f64) -> (f64, f64) {
    let toks: Vec<&str> = raw.split_whitespace().collect();
    let ox = toks
        .first()
        .and_then(|t| parse_pos_tok(t, bw, true))
        .unwrap_or(bw * 0.5);
    let oy = toks
        .get(1)
        .and_then(|t| parse_pos_tok(t, bh, false))
        .unwrap_or(bh * 0.5);
    (ox, oy)
}

/// True iff `cs` carries a singular/perpendicular 3D CSS transform (`rotateX(90deg)` etc.).
pub(super) fn has_degenerate_3d_transform_from_cs(
    scope: &mut v8::PinScope<'_, '_>,
    cs: Local<v8::Object>,
) -> bool {
    let tf = cs_str(scope, cs, "transform");
    let Some(m) = parse_computed_transform_mat4(&tf) else {
        return false;
    };
    project_rect_mat4((0.0, 0.0, 100.0, 100.0), (50.0, 50.0), (0.0, 0.0), &m).is_none()
}

// ============================================================================
// 3. Cross-frame (iframe) chain projection
// ============================================================================

fn enclosing_frame_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(fe) = get_prop(scope, doc, "_iframeEl")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        return Some(fe);
    }
    get_prop(scope, doc, "defaultView")
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        .and_then(|w| get_prop(scope, w, "frameElement"))
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

fn doc_of_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let nt = get_prop(scope, node, "nodeType")
        .and_then(|v| v.int32_value(scope))
        .unwrap_or(0);
    if nt == 9 {
        return Some(Local::new(scope, node));
    }
    get_prop(scope, node, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
}

/// True iff `to` sits inside an iframe that must be projected up to `root_ctx`'s document.
pub(super) fn needs_iframe_projection(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    root_ctx: &RootClipContext<'_>,
    to: Local<v8::Object>,
) -> bool {
    let Some(target_doc) = doc_of_node(scope, to) else {
        return false;
    };
    if let Some(root_el) = root_ctx.root_el {
        if let Some(root_doc) = doc_of_node(scope, root_el) {
            return !target_doc.strict_equals(root_doc.into())
                && enclosing_frame_el(scope, target_doc).is_some();
        }
        return false;
    }
    // Implicit root: top-level document viewport. If `target_doc` has an enclosing
    // `frameElement`, project through it even when the observer was created inside the iframe.
    let _ = global;
    enclosing_frame_el(scope, target_doc).is_some()
}

fn iframe_viewport_wh(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    doc: Local<v8::Object>,
    el_in_doc: Local<v8::Object>,
) -> (f64, f64) {
    if let Some(ivp) = call_global(scope, global, "_ditingIframeViewport", &[el_in_doc.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let w = get_prop(scope, ivp, "w")
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n >= 0.0);
        let h = get_prop(scope, ivp, "h")
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n >= 0.0);
        if let (Some(w), Some(h)) = (w, h) {
            return (w, h);
        }
    }
    if let Some(de) =
        get_prop(scope, doc, "documentElement").and_then(|v| Local::<v8::Object>::try_from(v).ok())
    {
        let cw = get_prop(scope, de, "clientWidth")
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n >= 0.0)
            .unwrap_or(300.0);
        let ch = get_prop(scope, de, "clientHeight")
            .and_then(|v| v.number_value(scope))
            .filter(|n| n.is_finite() && *n >= 0.0)
            .unwrap_or(150.0);
        return (cw, ch);
    }
    (300.0, 150.0)
}

fn clip_ancestors_in_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    start_el: Local<v8::Object>,
    stop_root: Option<Local<v8::Object>>,
    scroll_margin: &str,
    mut rect: (f64, f64, f64, f64),
    cache: &mut super::intersection_api::IoPassCache,
) -> Option<(f64, f64, f64, f64)> {
    let target_fixed = cache.eval_target_style(scope, global, start_el).pos_fixed;
    if target_fixed && stop_root.is_none() {
        return Some(rect);
    }
    let has_nonzero_sm = !scroll_margin.is_empty() && scroll_margin != "0px 0px 0px 0px";
    let mut cur = flat_tree_parent(scope, start_el);
    for _ in 0..4096 {
        let Some(anc) = cur else {
            break;
        };
        if stop_root.is_some_and(|r| anc.strict_equals(r.into()))
            || (stop_root.is_none() && super::domcore_elem_box_d2::is_viewport_root(scope, anc))
        {
            break;
        }
        let (deg_3d, cb_opt, cp_bbox) = cache.eval_ancestor_clip(scope, global, anc);
        if deg_3d {
            return None;
        }
        if let Some(cb) = cb_opt {
            let (mut cx0, mut cy0, mut cx1, mut cy1) = (
                if cb.ox_clips { cb.x } else { f64::NEG_INFINITY },
                if cb.oy_clips { cb.y } else { f64::NEG_INFINITY },
                if cb.ox_clips {
                    cb.x + cb.w
                } else {
                    f64::INFINITY
                },
                if cb.oy_clips {
                    cb.y + cb.h
                } else {
                    f64::INFINITY
                },
            );
            if let Some((px0, py0, px1, py1)) = cp_bbox {
                cx0 = cx0.max(px0);
                cy0 = cy0.max(py0);
                cx1 = cx1.min(px1);
                cy1 = cy1.min(py1);
            }
            if cb.is_scroll_container && has_nonzero_sm {
                let (smt, smr, smb, sml) = parse_margin_px(scroll_margin, cb.w, cb.h);
                if cx0.is_finite() {
                    let (nx0, nx1) = snap_margin_collapse(cx0 - sml, cx1 + smr);
                    cx0 = nx0;
                    cx1 = nx1;
                }
                if cy0.is_finite() {
                    let (ny0, ny1) = snap_margin_collapse(cy0 - smt, cy1 + smb);
                    cy0 = ny0;
                    cy1 = ny1;
                }
            }
            rect.0 = rect.0.max(cx0);
            rect.1 = rect.1.max(cy0);
            rect.2 = rect.2.min(cx1);
            rect.3 = rect.3.min(cy1);
            if cb.pos_fixed && stop_root.is_none() {
                break;
            }
        }
        cur = flat_tree_parent(scope, anc);
    }
    Some(rect)
}

fn untransformed_frame_vp_box(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    frame_el: Local<v8::Object>,
) -> (f64, f64, f64, f64) {
    if let Some(lg) = query_local_geom_full(scope, global, frame_el) {
        let mut x = lg[0];
        let mut y = lg[1];
        let nid_opt = super::domcore_node_d2::nid_i32(scope, frame_el);
        let is_fixed = nid_opt
            .is_some_and(|n| super::domcore_elem_box_d2::is_node_viewport_fixed(scope, global, n));
        if !is_fixed {
            let (sx, sy) = super::domcore_elem_box_d2::root_scroll_xy(scope, global);
            x -= sx;
            y -= sy;
        }
        return (x, y, lg[2], lg[3]);
    }
    let bcr = call_method(scope, frame_el, "getBoundingClientRect", &[])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok());
    bcr.map(|r| rect_nums(scope, r))
        .unwrap_or((0.0, 0.0, 300.0, 150.0))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_iframe_chain_projection(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    root_ctx: &RootClipContext<'_>,
    to: Local<v8::Object>,
    rx: f64,
    ry: f64,
    rw: f64,
    rh: f64,
    cache: &mut super::intersection_api::IoPassCache,
) -> TargetGeom {
    let empty = TargetGeom {
        active: true,
        rx,
        ry,
        rw,
        rh,
        ix0: 0.0,
        iy0: 0.0,
        iw: 0.0,
        ih: 0.0,
        overlaps: false,
        ratio: 0.0,
        zero_root_bounds: !root_ctx.root_has_box,
        used_iframe: true,
    };
    if !root_ctx.root_has_box || cache.has_display_none_chain(scope, global, to) {
        return TargetGeom {
            zero_root_bounds: true,
            ..empty
        };
    }
    let tstyle = cache.eval_target_style(scope, global, to);
    if tstyle.deg_3d {
        return TargetGeom {
            zero_root_bounds: true,
            ..empty
        };
    }

    let root_doc = root_ctx
        .root_el
        .and_then(|r| doc_of_node(scope, r))
        .or_else(|| {
            get_prop(scope, global, "document").and_then(|v| Local::<v8::Object>::try_from(v).ok())
        });

    let mut rect = (rx, ry, rx + rw, ry + rh);
    if let Some(ref cp_raw) = tstyle.clip_path {
        if let Some((px0, py0, px1, py1)) = parse_clip_path_bbox(cp_raw, rx, ry, rw, rh) {
            rect = (
                rect.0.max(px0),
                rect.1.max(py0),
                rect.2.min(px1),
                rect.3.min(py1),
            );
        }
    }

    let mut cur_el = to;
    let Some(mut cur_doc) = doc_of_node(scope, to) else {
        return empty;
    };
    let mut total_dx = 0.0f64;
    let mut total_dy = 0.0f64;
    let mut any_transformed = false;
    let mut target_clipped_in_own_frame = rect;
    let mut saved_own_frame = false;

    for _ in 0..16 {
        let reached_root_doc = root_doc
            .as_ref()
            .is_some_and(|rd| cur_doc.strict_equals((*rd).into()));
        let stop_el = if reached_root_doc {
            root_ctx.root_el
        } else {
            None
        };
        let Some(clipped) = clip_ancestors_in_doc(
            scope,
            global,
            cur_el,
            stop_el,
            &root_ctx.scroll_margin,
            rect,
            cache,
        ) else {
            return empty;
        };
        rect = clipped;
        if rect.0 > rect.2 || rect.1 > rect.3 {
            return empty;
        }
        if reached_root_doc {
            break;
        }
        let Some(frame_el) = enclosing_frame_el(scope, cur_doc) else {
            break;
        };
        // Clip against this iframe's own viewport `(0, 0, iw, ih)`.
        let (iw, ih) = iframe_viewport_wh(scope, global, cur_doc, cur_el);
        rect = (
            rect.0.max(0.0),
            rect.1.max(0.0),
            rect.2.min(iw),
            rect.3.min(ih),
        );
        if !saved_own_frame {
            target_clipped_in_own_frame = rect;
            saved_own_frame = true;
        }
        if rect.0 > rect.2 || rect.1 > rect.3 {
            return empty;
        }
        let conn = get_prop(scope, frame_el, "isConnected").is_some_and(|v| v.boolean_value(scope));
        if !conn || cache.has_display_none_chain(scope, global, frame_el) {
            return empty;
        }

        let (fx, fy, fw, fh) = untransformed_frame_vp_box(scope, global, frame_el);
        let (cb_l, cb_t, tf_str, to_str, frame_cp) =
            call_global(scope, global, "getComputedStyle", &[frame_el.into()])
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .map(|cs| {
                    let bl = cs_px(scope, cs, "borderLeftWidth") + cs_px(scope, cs, "paddingLeft");
                    let bt = cs_px(scope, cs, "borderTopWidth") + cs_px(scope, cs, "paddingTop");
                    let tf = cs_str(scope, cs, "transform");
                    let torig = cs_str(scope, cs, "transformOrigin");
                    let cp = elem_clip_path_bbox_from_cs(scope, cs, fx, fy, fw, fh);
                    (bl, bt, tf, torig, cp)
                })
                .unwrap_or((0.0, 0.0, String::new(), String::new(), None));

        let local_in_frame = (rect.0 + cb_l, rect.1 + cb_t, rect.2 + cb_l, rect.3 + cb_t);
        if let Some(m) = parse_computed_transform_mat4(&tf_str) {
            any_transformed = true;
            let origin = parse_transform_origin_xy(&to_str, fw, fh);
            let Some(proj) = project_rect_mat4(local_in_frame, origin, (fx, fy), &m) else {
                return empty;
            };
            rect = proj;
        } else {
            let dx = fx + cb_l;
            let dy = fy + cb_t;
            total_dx += dx;
            total_dy += dy;
            rect = (rect.0 + dx, rect.1 + dy, rect.2 + dx, rect.3 + dy);
        }

        if let Some((px0, py0, px1, py1)) = frame_cp {
            rect = (
                rect.0.max(px0),
                rect.1.max(py0),
                rect.2.min(px1),
                rect.3.min(py1),
            );
            if rect.0 > rect.2 || rect.1 > rect.3 {
                return empty;
            }
        }

        if let Some(r_el) = root_ctx.root_el {
            if frame_el.strict_equals(r_el.into()) {
                break;
            }
        }
        cur_el = frame_el;
        let Some(parent_doc) = doc_of_node(scope, frame_el) else {
            break;
        };
        cur_doc = parent_doc;
    }

    // Clip against the root viewport / explicit root clip rect.
    rect = (
        rect.0.max(root_ctx.clip_x0),
        rect.1.max(root_ctx.clip_y0),
        rect.2.min(root_ctx.clip_x1),
        rect.3.min(root_ctx.clip_y1),
    );
    let overlaps = rect.0 <= rect.2 && rect.1 <= rect.3;
    if !overlaps {
        return empty;
    }

    // Map back into target's viewport coordinates.
    let (ix0, iy0, ix1, iy1) = if !any_transformed {
        (
            (rect.0 - total_dx).clamp(rx, rx + rw),
            (rect.1 - total_dy).clamp(ry, ry + rh),
            (rect.2 - total_dx).clamp(rx, rx + rw),
            (rect.3 - total_dy).clamp(ry, ry + rh),
        )
    } else {
        target_clipped_in_own_frame
    };
    let overlaps = ix0 <= ix1 && iy0 <= iy1;
    let iw = if overlaps { (ix1 - ix0).max(0.0) } else { 0.0 };
    let ih = if overlaps { (iy1 - iy0).max(0.0) } else { 0.0 };
    let area = rw * rh;
    let ratio = if !overlaps {
        0.0
    } else if area <= 0.0
        || ((ix0 - rx).abs() < 0.05
            && (ix1 - (rx + rw)).abs() < 0.05
            && (iy0 - ry).abs() < 0.05
            && (iy1 - (ry + rh)).abs() < 0.05)
    {
        1.0
    } else {
        ((iw * ih) / area).clamp(0.0, 1.0)
    };
    TargetGeom {
        active: true,
        rx,
        ry,
        rw,
        rh,
        ix0,
        iy0,
        iw,
        ih,
        overlaps,
        ratio,
        zero_root_bounds: false,
        used_iframe: true,
    }
}

// ============================================================================
// 4. IntersectionObserver v2: visual effects & paint-order occlusion
// ============================================================================

use super::intersection_geom::{
    color_is_visible, expand_for_filter_css, extract_shadow_lengths, mat4_is_3d,
    split_top_level_commas,
};

fn elem_stacking_order(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    el: Local<'_, v8::Object>,
) -> (i32, bool, bool) {
    let gcs_k = v8::String::new(scope, "getComputedStyle").unwrap();
    let Some(gcs_fn) = global
        .get(scope, gcs_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return (0, false, false);
    };
    let mut top_z = 0i32;
    let mut is_stacked = false;
    let mut has_preserve_3d_parent = false;
    let mut cur = Some(el);
    let mut depth = 0usize;
    while let Some(node) = cur {
        if depth > 64 {
            break;
        }
        if let Some(cs) = gcs_fn
            .call(scope, global.into(), &[node.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let pos = cs_str(scope, cs, "position");
            let zi_raw = cs_str(scope, cs, "z-index");
            let zi = zi_raw.parse::<i32>().ok();
            let op = cs_str(scope, cs, "opacity").parse::<f64>().unwrap_or(1.0);
            let tf = cs_str(scope, cs, "transform");
            let ts = cs_str(scope, cs, "transform-style");
            if depth > 0 && ts == "preserve-3d" {
                has_preserve_3d_parent = true;
            }
            let positioned = matches!(pos.as_str(), "relative" | "absolute" | "fixed" | "sticky");
            if let Some(z) = zi {
                if positioned || depth == 0 {
                    top_z = z;
                    is_stacked = true;
                }
            } else if positioned || op < 1.0 || (!tf.is_empty() && tf != "none") {
                is_stacked = true;
            }
        }
        cur = flat_tree_parent(scope, node);
        depth += 1;
    }
    (top_z, is_stacked, has_preserve_3d_parent)
}

fn has_target_visual_effects(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    start_el: Local<'_, v8::Object>,
) -> bool {
    let gcs_k = v8::String::new(scope, "getComputedStyle").unwrap();
    let Some(gcs_fn) = global
        .get(scope, gcs_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return false;
    };
    let mut cur_el = Some(start_el);
    for _ in 0..128 {
        let Some(el) = cur_el else {
            break;
        };
        if let Some(cs) = gcs_fn
            .call(scope, global.into(), &[el.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let op = cs_str(scope, cs, "opacity").parse::<f64>().unwrap_or(1.0);
            if op < 1.0 - 1e-6 {
                return true;
            }
            for prop in [
                "filter",
                "backdrop-filter",
                "clip-path",
                "mask-image",
                "-webkit-mask-image",
                "perspective",
                "-webkit-box-reflect",
            ] {
                let v = cs_str(scope, cs, prop);
                if !v.is_empty() && v != "none" {
                    return true;
                }
            }
            let mbm = cs_str(scope, cs, "mix-blend-mode");
            if !mbm.is_empty() && mbm != "normal" {
                return true;
            }
            let tf = cs_str(scope, cs, "transform");
            if !tf.is_empty() && tf != "none" {
                if let Some(m) = parse_computed_transform_mat4(&tf) {
                    if mat4_is_3d(&m) {
                        return true;
                    }
                }
            }
        }
        if let Some(p) = flat_tree_parent(scope, el) {
            cur_el = Some(p);
        } else if let Some(doc) = doc_of_node(scope, el) {
            cur_el = enclosing_frame_el(scope, doc);
        } else {
            break;
        }
    }
    false
}

fn is_occluded_in_doc(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    doc: Local<'_, v8::Object>,
    subject: Local<'_, v8::Object>,
    (tx0, ty0, tx1, ty1): (f64, f64, f64, f64),
) -> bool {
    if tx1 <= tx0 || ty1 <= ty0 {
        return false;
    }
    let gcs_k = v8::String::new(scope, "getComputedStyle").unwrap();
    let Some(gcs_fn) = global
        .get(scope, gcs_k.into())
        .and_then(|v| Local::<v8::Function>::try_from(v).ok())
    else {
        return false;
    };
    let (subj_z, subj_stacked, subj_p3d) = elem_stacking_order(scope, global, subject);
    let sel = v8::String::new(scope, "*").unwrap();
    let Some(all) = call_method(scope, doc, "querySelectorAll", &[sel.into()])
        .and_then(|v| Local::<v8::Object>::try_from(v).ok())
    else {
        return false;
    };
    let len = get_prop(scope, all, "length")
        .and_then(|v| v.uint32_value(scope))
        .unwrap_or(0)
        .min(2048);
    let mut seen_subject = false;
    for i in 0..len {
        let Some(el) = all
            .get_index(scope, i)
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if el.strict_equals(subject.into()) {
            seen_subject = true;
            continue;
        }
        let tag = get_prop(scope, el, "localName")
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default();
        if matches!(
            tag.as_str(),
            "html"
                | "head"
                | "body"
                | "style"
                | "script"
                | "meta"
                | "link"
                | "title"
                | "defs"
                | "filter"
                | "clippath"
                | "mask"
                | "fegaussianblur"
                | "feoffset"
                | "fedropshadow"
                | "fecolormatrix"
                | "femerge"
                | "femergenode"
                | "fecomposite"
                | "feblend"
        ) {
            continue;
        }
        if call_method(scope, el, "contains", &[subject.into()])
            .is_some_and(|v| v.boolean_value(scope))
            || call_method(scope, subject, "contains", &[el.into()])
                .is_some_and(|v| v.boolean_value(scope))
        {
            continue;
        }
        let Some(cs) = gcs_fn
            .call(scope, global.into(), &[el.into()])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        if cs_str(scope, cs, "display") == "none" {
            continue;
        }
        let vis = cs_str(scope, cs, "visibility");
        if !vis.is_empty() && vis != "visible" {
            continue;
        }
        let op = cs_str(scope, cs, "opacity").parse::<f64>().unwrap_or(1.0);
        if op <= 0.0 {
            continue;
        }
        let (el_z, el_stacked, el_p3d) = elem_stacking_order(scope, global, el);
        let Some(rect_o) = call_method(scope, el, "getBoundingClientRect", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        else {
            continue;
        };
        let (mut ex, mut ey, mut ew, mut eh) = rect_nums(scope, rect_o);
        if ew == 0.0 && eh == 0.0 {
            if let Some((sx, sy, sw, sh)) =
                super::intersection_api::svg_elem_vp_rect(scope, el, &tag)
            {
                ex = sx;
                ey = sy;
                ew = sw;
                eh = sh;
            }
        }
        let base_r = (ex, ey, ex + ew, ey + eh);
        let refl_css = super::intersection_api::matched_box_reflect(scope, doc, el, cs);
        if let Some((px0, py0, px1, py1)) =
            super::intersection_api::box_reflect_rect(&refl_css, base_r)
        {
            if px0 < tx1 && px1 > tx0 && py0 < ty1 && py1 > ty0 {
                return true;
            }
        }
        let mut paints_after = if el_z != subj_z {
            el_z > subj_z
        } else if el_stacked != subj_stacked {
            el_stacked
        } else {
            seen_subject
        };
        // 3D preserve-3d depth test against z=0 plane of subject.
        let tf = cs_str(scope, cs, "transform");
        if (el_p3d || subj_p3d) && !tf.is_empty() && tf != "none" {
            if let Some(m) = parse_computed_transform_mat4(&tf) {
                if mat4_is_3d(&m) {
                    let (ox, oy) =
                        parse_transform_origin_xy(&cs_str(scope, cs, "transform-origin"), ew, eh);
                    let mut max_z = f64::NEG_INFINITY;
                    for &(cx, cy) in &[(0.0, 0.0), (ew, 0.0), (0.0, eh), (ew, eh)] {
                        let pt = mat4_transform_pt(&m, cx - ox, cy - oy);
                        let z = if pt[3].abs() > 1e-6 {
                            pt[2] / pt[3]
                        } else {
                            pt[2]
                        };
                        if z > max_z {
                            max_z = z;
                        }
                    }
                    if max_z > 0.01 {
                        paints_after = true;
                    } else if max_z < -0.01 {
                        paints_after = false;
                    }
                }
            }
        }
        if !paints_after {
            continue;
        }
        let mut paint_rects: Vec<(f64, f64, f64, f64)> = Vec::new();
        let bg = cs_str(scope, cs, "background-color");
        let bgi = cs_str(scope, cs, "background-image");
        let has_border = ["top", "right", "bottom", "left"].iter().any(|side| {
            cs_px(scope, cs, &format!("border-{side}-width")) > 0.0
                && cs_str(scope, cs, &format!("border-{side}-style")) != "none"
                && color_is_visible(&cs_str(scope, cs, &format!("border-{side}-color")))
        });
        let is_replaced = matches!(
            tag.as_str(),
            "img"
                | "canvas"
                | "video"
                | "iframe"
                | "input"
                | "textarea"
                | "select"
                | "button"
                | "rect"
                | "circle"
                | "ellipse"
                | "path"
                | "polygon"
                | "foreignobject"
        );
        let has_visible_text = if color_is_visible(&cs_str(scope, cs, "color")) {
            get_prop(scope, el, "childNodes")
                .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                .is_some_and(|cn| {
                    let cl = get_prop(scope, cn, "length")
                        .and_then(|v| v.uint32_value(scope))
                        .unwrap_or(0);
                    for j in 0..cl.min(16) {
                        if let Some(ch) = cn
                            .get_index(scope, j)
                            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
                        {
                            if get_prop(scope, ch, "nodeType").and_then(|v| v.int32_value(scope))
                                == Some(3)
                                && get_prop(scope, ch, "data").is_some_and(|d| {
                                    !d.to_rust_string_lossy(scope).trim().is_empty()
                                })
                            {
                                return true;
                            }
                        }
                    }
                    false
                })
        } else {
            false
        };
        let base_paints = color_is_visible(&bg)
            || (!bgi.is_empty() && bgi != "none")
            || has_border
            || is_replaced
            || has_visible_text;
        let filter_s = cs_str(scope, cs, "filter");
        if let Some(fr) = expand_for_filter_css(scope, doc, &filter_s, base_r) {
            paint_rects.push(fr);
        } else if base_paints && ew > 0.0 && eh > 0.0 {
            paint_rects.push(base_r);
        }
        let bsh = cs_str(scope, cs, "box-shadow");
        if !bsh.is_empty() && bsh != "none" {
            for part in split_top_level_commas(&bsh) {
                let (is_inset, nums) = extract_shadow_lengths(part);
                if !is_inset && nums.len() >= 2 {
                    let ox = nums[0];
                    let oy = nums[1];
                    let blur = nums.get(2).copied().unwrap_or(0.0).abs() * 1.5;
                    let spread = nums.get(3).copied().unwrap_or(0.0);
                    let sx0 = base_r.0 + ox - spread - blur;
                    let sy0 = base_r.1 + oy - spread - blur;
                    let sx1 = base_r.2 + ox + spread + blur;
                    let sy1 = base_r.3 + oy + spread + blur;
                    if sx1 > sx0 && sy1 > sy0 {
                        paint_rects.push((sx0, sy0, sx1, sy1));
                    }
                }
            }
        }
        let tsh = cs_str(scope, cs, "text-shadow");
        if !tsh.is_empty() && tsh != "none" {
            for part in split_top_level_commas(&tsh) {
                let (_, nums) = extract_shadow_lengths(part);
                if nums.len() >= 2 {
                    let ox = nums[0];
                    let oy = nums[1];
                    let blur = nums.get(2).copied().unwrap_or(0.0).abs() * 1.5;
                    let sx0 = base_r.0 + ox - blur;
                    let sy0 = base_r.1 + oy - blur;
                    let sx1 = base_r.2 + ox + blur;
                    let sy1 = base_r.3 + oy + blur;
                    if sx1 > sx0 && sy1 > sy0 {
                        paint_rects.push((sx0, sy0, sx1, sy1));
                    }
                }
            }
        }
        for (px0, py0, px1, py1) in paint_rects {
            if px0 < tx1 && px1 > tx0 && py0 < ty1 && py1 > ty0 {
                return true;
            }
        }
    }
    false
}

pub(super) fn evaluate_target_visibility(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<'_, v8::Object>,
    target: Local<'_, v8::Object>,
    ix0: f64,
    iy0: f64,
    iw: f64,
    ih: f64,
) -> bool {
    if has_target_visual_effects(scope, global, target) {
        return false;
    }
    let Some(mut cur_doc) = doc_of_node(scope, target) else {
        return true;
    };
    let mut cur_subj = target;
    let mut rx0 = ix0;
    let mut ry0 = iy0;
    let mut rx1 = ix0 + iw;
    let mut ry1 = iy0 + ih;
    for _ in 0..8 {
        if is_occluded_in_doc(scope, global, cur_doc, cur_subj, (rx0, ry0, rx1, ry1)) {
            return false;
        }
        let Some(frame_el) = enclosing_frame_el(scope, cur_doc) else {
            break;
        };
        if let Some(frect) = call_method(scope, frame_el, "getBoundingClientRect", &[])
            .and_then(|v| Local::<v8::Object>::try_from(v).ok())
        {
            let (fx, fy, fw, fh) = rect_nums(scope, frect);
            rx0 = (fx + rx0).max(fx);
            ry0 = (fy + ry0).max(fy);
            rx1 = (fx + rx1).min(fx + fw);
            ry1 = (fy + ry1).min(fy + fh);
        }
        cur_subj = frame_el;
        let Some(parent_doc) = doc_of_node(scope, frame_el) else {
            break;
        };
        cur_doc = parent_doc;
    }
    true
}
