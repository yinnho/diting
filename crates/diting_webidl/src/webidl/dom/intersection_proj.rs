//! Phase 9A IntersectionObserver geometry projection helpers:
//! - CSS `clip-path` bounding box (`inset`, `circle`, `ellipse`, `polygon`, `xywh`, `rect`)
//! - 4x4 CSS 2D/3D transform matrix parsing, near-plane homogeneous clipping,
//!   and perpendicular/degenerate 3D area detection
//! - Cross-frame (same-origin iframe / nested iframe) viewport clipping &
//!   ancestor frame-chain projection into top/root viewport coordinates.

use v8::Local;

use super::intersection_geom::{
    cs_px, cs_str, flat_tree_parent, query_local_geom_full, rect_nums, RootClipContext, TargetGeom,
};
use crate::webidl::core::v8_util::{
    as_obj, idx_obj, prop_bool, prop_f64, prop_i32, prop_obj, prop_u32,
};
use crate::webidl::core::value_families::call_method;
use crate::webidl::fetch::blob_form::{call_global, get_prop};

// ============================================================================
// 1. CSS `clip-path` bounding box parser
// ============================================================================

pub(crate) fn parse_len_pct(tok: &str, basis: f64) -> Option<f64> {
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

pub(crate) fn extract_fn_args<'a>(raw: &'a str, name: &str) -> Option<&'a str> {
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
pub(crate) fn parse_clip_path_bbox(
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

fn resolve_svg_url_clip_path(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
    trimmed: &str,
) -> Option<(f64, f64, f64, f64)> {
    let args = extract_fn_args(trimmed, "url")?;
    let unquoted = args.trim().trim_matches('"').trim_matches('\'').trim();
    let frag = unquoted
        .strip_prefix('#')
        .or_else(|| unquoted.split('#').nth(1))?;
    if frag.is_empty() {
        return None;
    }
    let doc = doc_of_node(scope, el)?;
    let fid = v8::String::new(scope, frag)?;
    let cp_el = call_method(scope, doc, "getElementById", &[fid.into()]).and_then(as_obj)?;
    let kids = prop_obj(scope, cp_el, "children")?;
    let klen = prop_u32(scope, kids, "length").unwrap_or(0);
    if klen == 0 {
        return None;
    }
    let attr_f = |scope: &mut v8::PinScope<'_, '_>, node: Local<'_, v8::Object>, name: &str| {
        let k = v8::String::new(scope, name)?;
        call_method(scope, node, "getAttribute", &[k.into()])
            .filter(|v| v.is_string())
            .and_then(|v| {
                let s = v.to_rust_string_lossy(scope);
                s.trim().trim_end_matches("px").trim().parse::<f64>().ok()
            })
            .filter(|n| n.is_finite())
    };
    let mut min_x = f64::INFINITY;
    let mut min_y = f64::INFINITY;
    let mut max_x = f64::NEG_INFINITY;
    let mut max_y = f64::NEG_INFINITY;
    for i in 0..klen.min(64) {
        let Some(ch) = idx_obj(scope, kids, i) else {
            continue;
        };
        let tag = get_prop(scope, ch, "localName")
            .map(|v| v.to_rust_string_lossy(scope).to_ascii_lowercase())
            .unwrap_or_default();
        let bb = match tag.as_str() {
            "circle" => {
                let cx = attr_f(scope, ch, "cx").unwrap_or(0.0);
                let cy = attr_f(scope, ch, "cy").unwrap_or(0.0);
                let r = attr_f(scope, ch, "r").unwrap_or(0.0).max(0.0);
                Some((cx - r, cy - r, cx + r, cy + r))
            }
            "ellipse" => {
                let cx = attr_f(scope, ch, "cx").unwrap_or(0.0);
                let cy = attr_f(scope, ch, "cy").unwrap_or(0.0);
                let rx = attr_f(scope, ch, "rx").unwrap_or(0.0).max(0.0);
                let ry = attr_f(scope, ch, "ry").unwrap_or(0.0).max(0.0);
                Some((cx - rx, cy - ry, cx + rx, cy + ry))
            }
            "rect" => {
                let x = attr_f(scope, ch, "x").unwrap_or(0.0);
                let y = attr_f(scope, ch, "y").unwrap_or(0.0);
                let w = attr_f(scope, ch, "width").unwrap_or(0.0).max(0.0);
                let h = attr_f(scope, ch, "height").unwrap_or(0.0).max(0.0);
                Some((x, y, x + w, y + h))
            }
            "polygon" => {
                let pk = v8::String::new(scope, "points")?;
                let raw = call_method(scope, ch, "getAttribute", &[pk.into()])
                    .filter(|v| v.is_string())
                    .map(|v| v.to_rust_string_lossy(scope))
                    .unwrap_or_default();
                let nums: Vec<f64> = raw
                    .split(|c: char| c == ',' || c.is_whitespace())
                    .filter_map(|t| t.parse::<f64>().ok().filter(|n| n.is_finite()))
                    .collect();
                if nums.len() >= 2 {
                    let (mut px0, mut py0, mut px1, mut py1) = (
                        f64::INFINITY,
                        f64::INFINITY,
                        f64::NEG_INFINITY,
                        f64::NEG_INFINITY,
                    );
                    for pair in nums.as_chunks::<2>().0 {
                        px0 = px0.min(pair[0]);
                        py0 = py0.min(pair[1]);
                        px1 = px1.max(pair[0]);
                        py1 = py1.max(pair[1]);
                    }
                    Some((px0, py0, px1, py1))
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some((x0, y0, x1, y1)) = bb {
            min_x = min_x.min(x0);
            min_y = min_y.min(y0);
            max_x = max_x.max(x1);
            max_y = max_y.max(y1);
        }
    }
    if !min_x.is_finite() || !min_y.is_finite() || !max_x.is_finite() || !max_y.is_finite() {
        return None;
    }
    // Find nearest enclosing `<svg>` element to map SVG user units -> viewport px.
    let mut svg_el = None;
    let mut cur = Some(Local::new(scope, el));
    for _ in 0..64 {
        let Some(node) = cur else {
            break;
        };
        let is_svg = get_prop(scope, node, "localName")
            .is_some_and(|v| v.to_rust_string_lossy(scope).eq_ignore_ascii_case("svg"));
        if is_svg {
            svg_el = Some(node);
            break;
        }
        cur = flat_tree_parent(scope, node);
    }
    let svg = svg_el?;
    let srect = call_method(scope, svg, "getBoundingClientRect", &[]).and_then(as_obj)?;
    let (sx, sy, sw, sh) = rect_nums(scope, srect);
    let vbk = v8::String::new(scope, "viewBox")?;
    let vb_nums: Vec<f64> = call_method(scope, svg, "getAttribute", &[vbk.into()])
        .filter(|v| v.is_string())
        .map(|v| {
            v.to_rust_string_lossy(scope)
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter_map(|t| t.parse::<f64>().ok().filter(|n| n.is_finite()))
                .collect()
        })
        .unwrap_or_default();
    let (scale, vbx, vby, ox, oy) = if vb_nums.len() == 4 && vb_nums[2] > 0.0 && vb_nums[3] > 0.0 {
        let s = (sw / vb_nums[2]).min(sh / vb_nums[3]);
        (
            s,
            vb_nums[0],
            vb_nums[1],
            sx + (sw - vb_nums[2] * s) * 0.5,
            sy + (sh - vb_nums[3] * s) * 0.5,
        )
    } else {
        (1.0, 0.0, 0.0, sx, sy)
    };
    Some((
        ox + (min_x - vbx) * scale,
        oy + (min_y - vby) * scale,
        ox + (max_x - vbx) * scale,
        oy + (max_y - vby) * scale,
    ))
}

pub(crate) fn parse_clip_path_bbox_for_el(
    scope: &mut v8::PinScope<'_, '_>,
    el: Local<'_, v8::Object>,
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
    if trimmed.to_ascii_lowercase().contains("url(") {
        if let Some(bb) = resolve_svg_url_clip_path(scope, el, trimmed) {
            return Some(bb);
        }
    }
    parse_clip_path_bbox(trimmed, bx, by, bw, bh)
}

pub(crate) fn elem_clip_path_bbox_from_cs(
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

pub(crate) fn parse_computed_transform_mat4(tf: &str) -> Option<[f64; 16]> {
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

pub(crate) fn mat4_transform_pt(m: &[f64; 16], x: f64, y: f64) -> [f64; 4] {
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
pub(crate) fn project_rect_mat4(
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

pub(crate) fn parse_transform_origin_xy(raw: &str, bw: f64, bh: f64) -> (f64, f64) {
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
pub(crate) fn has_degenerate_3d_transform_from_cs(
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

pub(crate) fn enclosing_frame_el<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    doc: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    if let Some(fe) = get_prop(scope, doc, "_iframeEl")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(as_obj)
    {
        if prop_bool(scope, fe, "_isAuxPopup") {
            return None;
        }
        return Some(fe);
    }
    v8::tc_scope!(let tc, scope);
    let fe = prop_obj(tc, doc, "defaultView")
        .and_then(|w| get_prop(tc, w, "frameElement"))
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(as_obj);
    if tc.has_caught() {
        crate::webidl::core::v8_util::tc_reset_safe!(tc);
        return None;
    }
    fe.filter(|el| !prop_bool(tc, *el, "_isAuxPopup"))
}

pub(crate) fn doc_of_node<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    node: Local<'_, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let nt = prop_i32(scope, node, "nodeType").unwrap_or(0);
    if nt == 9 {
        return Some(Local::new(scope, node));
    }
    get_prop(scope, node, "ownerDocument")
        .filter(|v| v.is_object() && !v.is_null())
        .and_then(as_obj)
}

/// True iff `to` sits inside an iframe that must be projected up to `root_ctx`'s document.
pub(crate) fn needs_iframe_projection(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    root_ctx: &RootClipContext<'_>,
    to: Local<v8::Object>,
) -> bool {
    if matches!(
        root_ctx.root_kind,
        super::intersection_root::RootKind::Document(_)
    ) {
        return false;
    }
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
    if let Some(ivp) =
        call_global(scope, global, "_ditingIframeViewport", &[el_in_doc.into()]).and_then(as_obj)
    {
        let w = prop_f64(scope, ivp, "w").filter(|n| n.is_finite() && *n >= 0.0);
        let h = prop_f64(scope, ivp, "h").filter(|n| n.is_finite() && *n >= 0.0);
        if let (Some(w), Some(h)) = (w, h) {
            return (w, h);
        }
    }
    if let Some(de) = prop_obj(scope, doc, "documentElement") {
        let cw = prop_f64(scope, de, "clientWidth")
            .filter(|n| n.is_finite() && *n >= 0.0)
            .unwrap_or(300.0);
        let ch = prop_f64(scope, de, "clientHeight")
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
    let mut cur = super::intersection_root::containing_block_parent(scope, global, start_el);
    for _ in 0..4096 {
        let Some(anc) = cur else {
            break;
        };
        if stop_root.is_some_and(|r| anc.strict_equals(r.into()))
            || (stop_root.is_none() && super::domcore_elem_box::is_viewport_root(scope, anc))
        {
            break;
        }
        if super::intersection_root::body_propagates_overflow_to_viewport(scope, global, anc) {
            cur = super::intersection_root::containing_block_parent(scope, global, anc);
            continue;
        }
        let (deg_3d, cb_opt, cp_bbox) = cache.eval_ancestor_clip(scope, global, anc);
        if deg_3d {
            return None;
        }
        if let Some(cb) = cb_opt {
            let (cx0, cy0, cx1, cy1) =
                super::intersection_api::observer_cache::compute_ancestor_clip_box(
                    &cb,
                    cp_bbox,
                    scroll_margin,
                    has_nonzero_sm,
                );
            rect.0 = rect.0.max(cx0);
            rect.1 = rect.1.max(cy0);
            rect.2 = rect.2.min(cx1);
            rect.3 = rect.3.min(cy1);
            if cb.pos_fixed && stop_root.is_none() {
                break;
            }
        }
        cur = super::intersection_root::containing_block_parent(scope, global, anc);
    }
    Some(rect)
}

pub(crate) fn untransformed_frame_vp_box(
    scope: &mut v8::PinScope<'_, '_>,
    global: Local<v8::Object>,
    frame_el: Local<v8::Object>,
) -> (f64, f64, f64, f64) {
    // When `frame_el` itself lives inside a parent iframe document, measure it
    // against THAT parent iframe's viewport (which already accounts for the
    // parent iframe's own root scroll and scroller chain — NEVER subtract the
    // top-level document's `root_scroll_xy` here!).
    if crate::webidl::cssom::font_presence::is_iframe_doc_fast(scope, global, frame_el) {
        if let Some(nid) = super::domcore_node::nid_i32(scope, frame_el) {
            if let Some(ivp) =
                call_global(scope, global, "_ditingIframeViewport", &[frame_el.into()])
                    .and_then(as_obj)
            {
                let iw = prop_f64(scope, ivp, "w").unwrap_or(300.0) as f32;
                let ih = prop_f64(scope, ivp, "h").unwrap_or(150.0) as f32;
                if let Some(r) = crate::layout_host::with_layout_host_ref(scope, |h| {
                    h.layout_rect(nid, Some((iw, ih)))
                })
                .flatten()
                {
                    return (r[0], r[1], r[2], r[3]);
                }
            }
        }
        let bcr = call_method(scope, frame_el, "getBoundingClientRect", &[]).and_then(as_obj);
        return bcr
            .map(|r| rect_nums(scope, r))
            .unwrap_or((0.0, 0.0, 300.0, 150.0));
    }
    if let Some(lg) = query_local_geom_full(scope, global, frame_el) {
        let mut x = lg[0];
        let mut y = lg[1];
        let nid_opt = super::domcore_node::nid_i32(scope, frame_el);
        let is_fixed = nid_opt
            .is_some_and(|n| super::domcore_elem_box::is_node_viewport_fixed(scope, global, n));
        if !is_fixed {
            let (sx, sy) = super::domcore_elem_box::root_scroll_xy(scope, global);
            x -= sx;
            y -= sy;
        }
        return (x, y, lg[2], lg[3]);
    }
    let bcr = call_method(scope, frame_el, "getBoundingClientRect", &[]).and_then(as_obj);
    bcr.map(|r| rect_nums(scope, r))
        .unwrap_or((0.0, 0.0, 300.0, 150.0))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn evaluate_iframe_chain_projection(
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
    let target_doc_opt = doc_of_node(scope, to);
    let top_doc_opt = prop_obj(scope, global, "document");
    let implicit_cross_origin = matches!(
        root_ctx.root_kind,
        super::intersection_root::RootKind::Implicit
    ) && target_doc_opt.zip(top_doc_opt).is_some_and(|(td, topd)| {
        !super::intersection_root::is_same_origin_domain(scope, global, td, topd)
    });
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
        null_root_bounds: implicit_cross_origin,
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
        .or_else(|| prop_obj(scope, global, "document"));

    let (rx, ry, rw, rh) =
        super::intersection_root::expand_svg_stroke_rect(scope, global, to, rx, ry, rw, rh);
    let mut rect = (rx, ry, rx + rw, ry + rh);
    if let Some(ref cp_raw) = tstyle.clip_path {
        if let Some((px0, py0, px1, py1)) =
            parse_clip_path_bbox_for_el(scope, to, cp_raw, rx, ry, rw, rh)
        {
            rect = (
                rect.0.max(px0),
                rect.1.max(py0),
                rect.2.min(px1),
                rect.3.min(py1),
            );
        }
    }

    let mut cur_el = to;
    let Some(target_doc) = target_doc_opt else {
        return empty;
    };
    let mut cur_doc = target_doc;
    let mut total_dx = 0.0f64;
    let mut total_dy = 0.0f64;
    let mut any_transformed = false;
    let mut target_clipped_in_own_frame = rect;
    let mut saved_own_frame = false;
    // W3C IO #431: `scrollMargin` propagates upward across same-origin-domain
    // ancestor frames and permanently stops at the first cross-origin-domain frame.
    let mut sm_allowed = true;

    for _ in 0..16 {
        let reached_root_doc = root_doc
            .as_ref()
            .is_some_and(|rd| cur_doc.strict_equals((*rd).into()));
        let stop_el = if reached_root_doc {
            root_ctx.root_el
        } else {
            None
        };
        let eff_sm = if sm_allowed {
            root_ctx.scroll_margin.as_str()
        } else {
            ""
        };
        let Some(clipped) =
            clip_ancestors_in_doc(scope, global, cur_el, stop_el, eff_sm, rect, cache)
        else {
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
        // Clip against this iframe's own viewport `(0, 0, iw, ih)`, expanding by
        // `scrollMargin` while still within the target's same-origin-domain chain.
        let (iw, ih) = iframe_viewport_wh(scope, global, cur_doc, cur_el);
        let (vp_x0, vp_x1, vp_y0, vp_y1) = if sm_allowed
            && !root_ctx.scroll_margin.is_empty()
            && root_ctx.scroll_margin != "0px 0px 0px 0px"
        {
            let (smt, smr, smb, sml) =
                super::intersection_geom::parse_margin_px(&root_ctx.scroll_margin, iw, ih);
            let (x0, x1) = super::intersection_geom::snap_margin_collapse(-sml, iw + smr);
            let (y0, y1) = super::intersection_geom::snap_margin_collapse(-smt, ih + smb);
            (x0, x1, y0, y1)
        } else {
            (0.0, iw, 0.0, ih)
        };
        rect = (
            rect.0.max(vp_x0),
            rect.1.max(vp_y0),
            rect.2.min(vp_x1),
            rect.3.min(vp_y1),
        );
        if !saved_own_frame {
            target_clipped_in_own_frame = rect;
            saved_own_frame = true;
        }
        if rect.0 > rect.2 || rect.1 > rect.3 {
            return empty;
        }
        let conn = prop_bool(scope, frame_el, "isConnected");
        if !conn || cache.has_display_none_chain(scope, global, frame_el) {
            return empty;
        }

        let (fx, fy, fw, fh) = untransformed_frame_vp_box(scope, global, frame_el);
        let (cb_l, cb_t, tf_str, to_str, frame_cp) =
            call_global(scope, global, "getComputedStyle", &[frame_el.into()])
                .and_then(as_obj)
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
        if sm_allowed
            && !super::intersection_root::is_same_origin_domain(
                scope, global, target_doc, parent_doc,
            )
        {
            sm_allowed = false;
        }
        cur_doc = parent_doc;
    }

    // Clip against the root viewport / explicit root clip rect.
    // For cross-origin implicit roots, suppress `rootMargin` (W3C IO §3.2.8);
    // suppress `scrollMargin` whenever a cross-origin boundary was crossed (#431).
    let (rc_x0, rc_y0, rc_x1, rc_y1) = if implicit_cross_origin {
        (
            root_ctx.raw_x0,
            root_ctx.raw_y0,
            root_ctx.raw_x1,
            root_ctx.raw_y1,
        )
    } else if !sm_allowed {
        (
            root_ctx.rb_x0,
            root_ctx.rb_y0,
            root_ctx.rb_x1,
            root_ctx.rb_y1,
        )
    } else {
        (
            root_ctx.clip_x0,
            root_ctx.clip_y0,
            root_ctx.clip_x1,
            root_ctx.clip_y1,
        )
    };
    rect = (
        rect.0.max(rc_x0),
        rect.1.max(rc_y0),
        rect.2.min(rc_x1),
        rect.3.min(rc_y1),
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
    let eps_x = (rw * 2.5e-4).min(0.25);
    let eps_y = (rh * 2.5e-4).min(0.25);
    let ratio = if !overlaps {
        0.0
    } else if area <= 0.0
        || ((ix0 - rx).abs() <= eps_x
            && (ix1 - (rx + rw)).abs() <= eps_x
            && (iy0 - ry).abs() <= eps_y
            && (iy1 - (ry + rh)).abs() <= eps_y)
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
        null_root_bounds: implicit_cross_origin,
        used_iframe: true,
    }
}

// ============================================================================
// 4. IntersectionObserver v2 (split into `intersection_v2.rs`)
// ============================================================================

pub(crate) use super::intersection_v2::evaluate_target_visibility;
