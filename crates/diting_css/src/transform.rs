//! Transform / transform-origin parsing.
//!
//! This module names the length resolver, the angle parser, and the
//! length arithmetic a function list composes with.

use crate::calc::eval_math_call;
use crate::geom::{FontCtx, Length, Transform2D, parse_css_length, resolve_len};
use crate::len_parse::{CssF32, split_sides};
use crate::transition::{add_len, mul_len, parse_angle_deg};

/// Parse `transform-origin`. Keywords become percentages (left/top 0%,
/// center 50%, right/bottom 100%). One value is x, except a lone `top` or
/// `bottom` which is y and x stays center. Two values are x then y, or a
/// horizontal keyword and a vertical keyword in either order (`center left`,
/// `top center`). A length after a y-keyword (`top 10px`) is invalid. An
/// optional third value is a z length (not a percent); omitted z is 0.
pub(crate) fn parse_transform_origin(v: &str, fonts: &FontCtx) -> Option<(Length, Length, Length)> {
    let len = |val: &str| -> Option<Length> {
        let t = val.trim();
        if let Some(l) = eval_math_call(t, fonts) {
            return Some(l);
        }
        parse_css_length(t).map(|l| resolve_len(l, fonts))
    };
    let one = |tok: &str| -> Option<Length> {
        match tok {
            "left" | "top" => Some(Length::Percent(0.0)),
            "center" => Some(Length::Percent(50.0)),
            "right" | "bottom" => Some(Length::Percent(100.0)),
            _ => len(tok),
        }
    };
    let is_h = |t: &str| matches!(t, "left" | "center" | "right");
    let is_v = |t: &str| matches!(t, "top" | "center" | "bottom");
    let is_x = |t: &str| is_h(t) || len(t).is_some();
    let is_y = |t: &str| is_v(t) || len(t).is_some();
    let toks = split_sides(v);
    if toks.is_empty() || toks.len() > 3 {
        return None;
    }
    let low: Vec<String> = toks.iter().map(|t| t.to_ascii_lowercase()).collect();
    let z = if low.len() == 3 {
        // z is a length. A percent or a keyword drops the declaration.
        if matches!(
            low[2].as_str(),
            "left" | "right" | "top" | "bottom" | "center"
        ) {
            return None;
        }
        match len(&low[2])? {
            Length::Px(px) if px.is_finite() => Length::Px(px),
            _ => return None,
        }
    } else {
        Length::Px(0.0)
    };
    let (x, y) = match low.len() {
        1 => {
            if matches!(low[0].as_str(), "top" | "bottom") {
                (Length::Percent(50.0), one(&low[0])?)
            } else {
                (one(&low[0])?, Length::Percent(50.0))
            }
        }
        _ => {
            let (a, b) = (low[0].as_str(), low[1].as_str());
            if is_x(a) && is_y(b) {
                (one(a)?, one(b)?)
            } else if is_h(b) && is_v(a) {
                // `top left` / `center left`: the horizontal keyword is not first.
                (one(b)?, one(a)?)
            } else {
                return None;
            }
        }
    };
    Some((x, y, z))
}

/// Parse a `transform` declaration into one 2D affine [`Transform2D`]
/// (transform batch; obscura #740 lineage, widened twice). The translate
/// family (translate/translate3d — z parses and drops, 3D flattens to 2D
/// here — /translateX/translateY) and the scale family accumulate exactly;
/// rotate/skewX/skewY/matrix join the same composition. The GSAP tween
/// output this exists for writes deg/rad angles and full `matrix(…)` forms.
/// `none` and anything unparsable yield None — spec: one unknown function
/// invalidates the whole declaration, so the element renders untransformed.
/// component keeps symbolic lengths; the transition register op reuses this
/// so a before/after snapshot matches the sampler's affine.
/// Standalone callers (svg presentation attributes, @supports probes, the
/// transition register) parse without a viewport — they fold against the
/// default pair. The cascade threads the page's real viewport through
/// `parse_transform_with_vp` so `translateX(100vw)` — the deck/carousel
/// idiom — resolves to actual pixels.
pub fn parse_transform(v: &str) -> Option<Transform2D> {
    parse_transform_with_fonts(v, &FontCtx::default())
}

pub fn parse_transform_with_vp(v: &str, vw: f32, vh: f32) -> Option<Transform2D> {
    parse_transform_with_fonts(
        v,
        &FontCtx {
            viewport_w: vw,
            viewport_h: vh,
            ..FontCtx::default()
        },
    )
}

fn split_balanced_args(args: &str) -> Option<Vec<&str>> {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let has_comma = has_top_level_comma(trimmed);
    let mut saw_comma = false;
    let mut saw_ws_sep = false;
    let bytes = trimmed.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            b',' if depth == 0 => {
                if saw_ws_sep {
                    return None;
                }
                let seg = trimmed[start..i].trim();
                if seg.is_empty() {
                    return None;
                }
                parts.push(seg);
                saw_comma = true;
                start = i + 1;
            }
            c if depth == 0 && c.is_ascii_whitespace() && !saw_comma => {
                // Only treat whitespace as a separator if no top-level comma
                // appears in `trimmed`.
                if !has_comma {
                    let seg = trimmed[start..i].trim();
                    if !seg.is_empty() {
                        parts.push(seg);
                        saw_ws_sep = true;
                    }
                    while i + 1 < bytes.len() && bytes[i + 1].is_ascii_whitespace() {
                        i += 1;
                    }
                    start = i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    if depth != 0 {
        return None;
    }
    let tail = trimmed[start..].trim();
    if tail.is_empty() {
        if saw_comma {
            return None;
        }
    } else {
        parts.push(tail);
    }
    (!parts.is_empty()).then_some(parts)
}

fn has_top_level_comma(s: &str) -> bool {
    let mut depth = 0i32;
    for b in s.bytes() {
        match b {
            b'(' => depth += 1,
            b')' => depth = (depth - 1).max(0),
            b',' if depth == 0 => return true,
            _ => {}
        }
    }
    false
}

fn next_transform_call(rest: &str) -> Option<(&str, &str, &str)> {
    let rest = rest.trim_start();
    if rest.is_empty() {
        return None;
    }
    let open = rest.find('(')?;
    let name = rest[..open].trim();
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }
    let after = &rest[open + 1..];
    let mut depth = 1i32;
    for (idx, b) in after.bytes().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some((name, &after[..idx], &after[idx + 1..]));
                }
            }
            _ => {}
        }
    }
    None
}

pub fn parse_transform_with_fonts(v: &str, fonts: &FontCtx) -> Option<Transform2D> {
    let v = v.trim();
    if v.is_empty() || v.eq_ignore_ascii_case("none") {
        return None; // `none` is the initial value → no transform
    }
    let one = |s: &str| -> Option<Length> {
        let s = s.trim();
        if let Some(l) = eval_math_call(s, fonts) {
            return match l {
                Length::Px(px) if px.is_finite() => Some(Length::Px(px)),
                Length::Percent(p) if p.is_finite() => Some(Length::Percent(p)),
                Length::Calc { percent, px } if percent.is_finite() && px.is_finite() => {
                    Some(Length::Calc { percent, px })
                }
                _ => None,
            };
        }
        parse_css_length(s).and_then(|cl| match resolve_len(cl, fonts) {
            Length::Px(px) if px.is_finite() => Some(Length::Px(px)),
            Length::Percent(p) if p.is_finite() => Some(Length::Percent(p)),
            _ => None,
        })
    };
    let z_len = |s: &str| -> Option<f32> {
        match one(s)? {
            Length::Px(px) => Some(px),
            // Per CSS Transforms 2, Z translation / perspective must be a
            // `<length>`, never `<percentage>`.
            _ => None,
        }
    };
    let px_only = |l: Length| match l {
        Length::Px(v) => Some(v),
        _ => None,
    };
    let num = |s: &str| -> Option<f32> {
        let s = s.trim();
        let n = s.css_f32()?;
        n.is_finite().then_some(n)
    };
    let scale_val = |s: &str| -> Option<f32> {
        let s = s.trim();
        if let Some(pct) = s.strip_suffix('%') {
            let p = pct.trim().css_f32()?;
            return p.is_finite().then_some(p / 100.0);
        }
        num(s)
    };
    let angle = parse_angle_deg;
    let mut t = Transform2D {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        tx: Length::Px(0.0),
        ty: Length::Px(0.0),
    };
    let compose_linear = |t: &mut Transform2D, fa: f32, fb: f32, fc: f32, fd: f32| -> Option<()> {
        let (a, b, c, d) = (t.a, t.b, t.c, t.d);
        let na = a * fa + c * fb;
        let nb = b * fa + d * fb;
        let nc = a * fc + c * fd;
        let nd = b * fc + d * fd;
        if !(na.is_finite() && nb.is_finite() && nc.is_finite() && nd.is_finite()) {
            return None;
        }
        t.a = na;
        t.b = nb;
        t.c = nc;
        t.d = nd;
        Some(())
    };
    let compose_translate = |t: &mut Transform2D, x: Length, y: Length| -> Option<()> {
        if t.is_axis_aligned() {
            t.tx = add_len(mul_len(x, t.a), t.tx)?;
            t.ty = add_len(mul_len(y, t.d), t.ty)?;
        } else {
            let (px, py) = (px_only(x)?, px_only(y)?);
            let dx = t.a * px + t.c * py;
            let dy = t.b * px + t.d * py;
            if !dx.is_finite() || !dy.is_finite() {
                return None;
            }
            t.tx = add_len(Length::Px(dx), t.tx)?;
            t.ty = add_len(Length::Px(dy), t.ty)?;
        }
        Some(())
    };
    const MAX_TRANSFORM_FUNCS: usize = 256;
    let mut rest = v;
    let mut fn_count = 0usize;
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        fn_count += 1;
        if fn_count > MAX_TRANSFORM_FUNCS {
            return None;
        }
        let (raw_name, args, tail) = next_transform_call(rest)?;
        let parts = split_balanced_args(args)?;
        match raw_name.to_ascii_lowercase().as_str() {
            "translate" => {
                let (a, b) = match parts.as_slice() {
                    [x] => (one(x)?, Length::Px(0.0)),
                    [x, y] => (one(x)?, one(y)?),
                    _ => return None,
                };
                compose_translate(&mut t, a, b)?;
            }
            "translate3d" => {
                let [x, y, z] = parts.as_slice() else {
                    return None;
                };
                z_len(z)?;
                compose_translate(&mut t, one(x)?, one(y)?)?;
            }
            "translatex" => {
                let [x] = parts.as_slice() else { return None };
                let a = one(x)?;
                if t.is_axis_aligned() {
                    compose_translate(&mut t, a, Length::Px(0.0))?;
                } else {
                    let v = px_only(a)?;
                    let (dx, dy) = (t.a * v, t.b * v);
                    if !dx.is_finite() || !dy.is_finite() {
                        return None;
                    }
                    t.tx = add_len(Length::Px(dx), t.tx)?;
                    t.ty = add_len(Length::Px(dy), t.ty)?;
                }
            }
            "translatey" => {
                let [y] = parts.as_slice() else { return None };
                let b = one(y)?;
                if t.is_axis_aligned() {
                    compose_translate(&mut t, Length::Px(0.0), b)?;
                } else {
                    let v = px_only(b)?;
                    let (dx, dy) = (t.c * v, t.d * v);
                    if !dx.is_finite() || !dy.is_finite() {
                        return None;
                    }
                    t.tx = add_len(Length::Px(dx), t.tx)?;
                    t.ty = add_len(Length::Px(dy), t.ty)?;
                }
            }
            "translatez" => {
                let [z] = parts.as_slice() else { return None };
                if z_len(z)? != 0.0 {
                    return None;
                }
            }
            "scale" => {
                let (fsx, fsy) = match parts.as_slice() {
                    [x] => {
                        let s = scale_val(x)?;
                        (s, s)
                    }
                    [x, y] => (scale_val(x)?, scale_val(y)?),
                    _ => return None,
                };
                compose_linear(&mut t, fsx, 0.0, 0.0, fsy)?;
            }
            "scale3d" => {
                let [x, y, z] = parts.as_slice() else {
                    return None;
                };
                if (scale_val(z)? - 1.0).abs() > 1e-6 {
                    return None;
                }
                compose_linear(&mut t, scale_val(x)?, 0.0, 0.0, scale_val(y)?)?;
            }
            "scalex" => {
                let [x] = parts.as_slice() else { return None };
                compose_linear(&mut t, scale_val(x)?, 0.0, 0.0, 1.0)?;
            }
            "scaley" => {
                let [y] = parts.as_slice() else { return None };
                compose_linear(&mut t, 1.0, 0.0, 0.0, scale_val(y)?)?;
            }
            "scalez" => {
                let [z] = parts.as_slice() else { return None };
                if (scale_val(z)? - 1.0).abs() > 1e-6 {
                    return None;
                }
            }
            "rotate" | "rotatez" => {
                let [arg] = parts.as_slice() else { return None };
                let rad = angle(arg)?.to_radians();
                let (s, c) = (rad.sin(), rad.cos());
                compose_linear(&mut t, c, s, -s, c)?;
            }
            "rotatex" | "rotatey" => {
                let [arg] = parts.as_slice() else { return None };
                if angle(arg)? != 0.0 {
                    return None;
                }
            }
            "rotate3d" => {
                let [vx, vy, vz, ang] = parts.as_slice() else {
                    return None;
                };
                let (rx, ry, rz) = (num(vx)?, num(vy)?, num(vz)?);
                let deg = angle(ang)?;
                if deg != 0.0 {
                    if rx != 0.0 || ry != 0.0 {
                        return None;
                    }
                    if rz != 0.0 {
                        let sign = if rz < 0.0 { -1.0 } else { 1.0 };
                        let rad = (deg * sign).to_radians();
                        let (s, c) = (rad.sin(), rad.cos());
                        compose_linear(&mut t, c, s, -s, c)?;
                    }
                }
            }
            "skew" => {
                let (ax, ay) = match parts.as_slice() {
                    [x] => (angle(x)?.to_radians().tan(), 0.0),
                    [x, y] => (angle(x)?.to_radians().tan(), angle(y)?.to_radians().tan()),
                    _ => return None,
                };
                compose_linear(&mut t, 1.0, ay, ax, 1.0)?;
            }
            "skewx" => {
                let [arg] = parts.as_slice() else { return None };
                compose_linear(&mut t, 1.0, 0.0, angle(arg)?.to_radians().tan(), 1.0)?;
            }
            "skewy" => {
                let [arg] = parts.as_slice() else { return None };
                compose_linear(&mut t, 1.0, angle(arg)?.to_radians().tan(), 0.0, 1.0)?;
            }
            "matrix" => {
                let [fa, fb, fc, fd, fe, ff] = parts.as_slice() else {
                    return None;
                };
                let (fa, fb, fc, fd) = (num(fa)?, num(fb)?, num(fc)?, num(fd)?);
                let (fe, ff) = (num(fe)?, num(ff)?);
                compose_translate(&mut t, Length::Px(fe), Length::Px(ff))?;
                compose_linear(&mut t, fa, fb, fc, fd)?;
            }
            "matrix3d" => {
                if parts.len() != 16 {
                    return None;
                }
                let mut m = [0.0f32; 16];
                for (i, p) in parts.iter().enumerate() {
                    m[i] = num(p)?;
                }
                let planar = m[2] == 0.0
                    && m[3] == 0.0
                    && m[6] == 0.0
                    && m[7] == 0.0
                    && m[8] == 0.0
                    && m[9] == 0.0
                    && (m[10] - 1.0).abs() <= 1e-6
                    && m[11] == 0.0
                    && m[14] == 0.0
                    && (m[15] - 1.0).abs() <= 1e-6;
                if !planar {
                    return None;
                }
                compose_translate(&mut t, Length::Px(m[12]), Length::Px(m[13]))?;
                compose_linear(&mut t, m[0], m[1], m[4], m[5])?;
            }
            "perspective" => {
                let [p] = parts.as_slice() else { return None };
                if !p.trim().eq_ignore_ascii_case("none") {
                    return None;
                }
            }
            _ => return None,
        }
        rest = tail;
    }
    (fn_count > 0).then_some(t)
}

fn mat4_identity() -> [f64; 16] {
    [
        1.0, 0.0, 0.0, 0.0, //
        0.0, 1.0, 0.0, 0.0, //
        0.0, 0.0, 1.0, 0.0, //
        0.0, 0.0, 0.0, 1.0,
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

/// Parse a CSS Transforms Level 2 transform list (including 3D functions like
/// `perspective()`, `rotateX()`, `rotateY()`, `rotate3d()`, `translate3d()`,
/// `translateZ()`, `scale3d()`, `scaleZ()`, `matrix3d()`) into a column-major
/// 4x4 matrix. Percentage translations resolve to `0` here (non-percentage
/// transforms compute exact matrices).
pub fn parse_transform_3d_mat4(value: &str, fonts: &FontCtx) -> Option<[f64; 16]> {
    let mut rest = value.trim();
    if rest.is_empty() || rest.eq_ignore_ascii_case("none") {
        return None;
    }
    let mut m = mat4_identity();
    let mut fn_count = 0usize;

    let parse_len_px = |tok: &str, allow_pct: bool| -> Option<f64> {
        let s = tok.trim();
        let l = eval_math_call(s, fonts)
            .or_else(|| parse_css_length(s).map(|cl| resolve_len(cl, fonts)))?;
        match l {
            Length::Px(px) if px.is_finite() => Some(f64::from(px)),
            Length::Percent(p) if allow_pct && p.is_finite() => Some(0.0),
            Length::Calc { percent, px } if allow_pct && percent.is_finite() && px.is_finite() => {
                Some(f64::from(px))
            }
            _ => None,
        }
    };
    let parse_ang_rad = |tok: &str| -> Option<f64> {
        let deg = f64::from(parse_angle_deg(tok)?);
        Some(deg.to_radians())
    };
    let parse_num = |tok: &str| -> Option<f64> {
        let n = f64::from(tok.trim().css_f32()?);
        n.is_finite().then_some(n)
    };
    let parse_scale = |tok: &str| -> Option<f64> {
        let s = tok.trim();
        if let Some(pct) = s.strip_suffix('%') {
            let p = f64::from(pct.trim().css_f32()?);
            return p.is_finite().then_some(p / 100.0);
        }
        parse_num(s)
    };

    while !rest.is_empty() {
        let (raw_name, inner_raw, tail_raw) = next_transform_call(rest)?;
        let name = raw_name.to_ascii_lowercase();
        let inner = inner_raw.trim();
        let tail = tail_raw.trim_start();
        let mut parts: Vec<&str> = Vec::new();
        {
            let mut depth = 0i32;
            let mut start = 0usize;
            for (i, b) in inner.bytes().enumerate() {
                match b {
                    b'(' => depth += 1,
                    b')' => depth -= 1,
                    b',' if depth == 0 => {
                        parts.push(inner[start..i].trim());
                        start = i + 1;
                    }
                    _ => {}
                }
            }
            parts.push(inner[start..].trim());
        }
        if parts.iter().any(|p| p.is_empty()) {
            return None;
        }
        fn_count += 1;

        let step: [f64; 16] = match name.as_str() {
            "translate" => {
                let (tx, ty) = match parts.as_slice() {
                    [x] => (parse_len_px(x, true)?, 0.0),
                    [x, y] => (parse_len_px(x, true)?, parse_len_px(y, true)?),
                    _ => return None,
                };
                let mut s = mat4_identity();
                s[12] = tx;
                s[13] = ty;
                s
            }
            "translatex" => {
                let [x] = parts.as_slice() else { return None };
                let mut s = mat4_identity();
                s[12] = parse_len_px(x, true)?;
                s
            }
            "translatey" => {
                let [y] = parts.as_slice() else { return None };
                let mut s = mat4_identity();
                s[13] = parse_len_px(y, true)?;
                s
            }
            "translatez" => {
                let [z] = parts.as_slice() else { return None };
                let mut s = mat4_identity();
                s[14] = parse_len_px(z, false)?;
                s
            }
            "translate3d" => {
                let [x, y, z] = parts.as_slice() else {
                    return None;
                };
                let mut s = mat4_identity();
                s[12] = parse_len_px(x, true)?;
                s[13] = parse_len_px(y, true)?;
                s[14] = parse_len_px(z, false)?;
                s
            }
            "scale" => {
                let (sx, sy) = match parts.as_slice() {
                    [x] => {
                        let v = parse_scale(x)?;
                        (v, v)
                    }
                    [x, y] => (parse_scale(x)?, parse_scale(y)?),
                    _ => return None,
                };
                let mut s = mat4_identity();
                s[0] = sx;
                s[5] = sy;
                s
            }
            "scalex" => {
                let [x] = parts.as_slice() else { return None };
                let mut s = mat4_identity();
                s[0] = parse_scale(x)?;
                s
            }
            "scaley" => {
                let [y] = parts.as_slice() else { return None };
                let mut s = mat4_identity();
                s[5] = parse_scale(y)?;
                s
            }
            "scalez" => {
                let [z] = parts.as_slice() else { return None };
                let mut s = mat4_identity();
                s[10] = parse_scale(z)?;
                s
            }
            "scale3d" => {
                let [x, y, z] = parts.as_slice() else {
                    return None;
                };
                let mut s = mat4_identity();
                s[0] = parse_scale(x)?;
                s[5] = parse_scale(y)?;
                s[10] = parse_scale(z)?;
                s
            }
            "rotate" | "rotatez" => {
                let [a] = parts.as_slice() else { return None };
                let r = parse_ang_rad(a)?;
                let (sn, cs) = (r.sin(), r.cos());
                let mut s = mat4_identity();
                s[0] = cs;
                s[1] = sn;
                s[4] = -sn;
                s[5] = cs;
                s
            }
            "rotatex" => {
                let [a] = parts.as_slice() else { return None };
                let r = parse_ang_rad(a)?;
                let (sn, cs) = (r.sin(), r.cos());
                let mut s = mat4_identity();
                s[5] = cs;
                s[6] = sn;
                s[9] = -sn;
                s[10] = cs;
                s
            }
            "rotatey" => {
                let [a] = parts.as_slice() else { return None };
                let r = parse_ang_rad(a)?;
                let (sn, cs) = (r.sin(), r.cos());
                let mut s = mat4_identity();
                s[0] = cs;
                s[2] = -sn;
                s[8] = sn;
                s[10] = cs;
                s
            }
            "rotate3d" => {
                let [vx, vy, vz, ang] = parts.as_slice() else {
                    return None;
                };
                let (mut x, mut y, mut z) = (parse_num(vx)?, parse_num(vy)?, parse_num(vz)?);
                let r = parse_ang_rad(ang)?;
                let len = (x * x + y * y + z * z).sqrt();
                if len <= 1e-12 {
                    mat4_identity()
                } else {
                    x /= len;
                    y /= len;
                    z /= len;
                    let sn = r.sin();
                    let cs = r.cos();
                    let t = 1.0 - cs;
                    [
                        t * x * x + cs,
                        t * x * y + sn * z,
                        t * x * z - sn * y,
                        0.0,
                        t * x * y - sn * z,
                        t * y * y + cs,
                        t * y * z + sn * x,
                        0.0,
                        t * x * z + sn * y,
                        t * y * z - sn * x,
                        t * z * z + cs,
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                        1.0,
                    ]
                }
            }
            "skew" => {
                let (ax, ay) = match parts.as_slice() {
                    [x] => (parse_ang_rad(x)?.tan(), 0.0),
                    [x, y] => (parse_ang_rad(x)?.tan(), parse_ang_rad(y)?.tan()),
                    _ => return None,
                };
                let mut s = mat4_identity();
                s[4] = ax;
                s[1] = ay;
                s
            }
            "skewx" => {
                let [x] = parts.as_slice() else { return None };
                let mut s = mat4_identity();
                s[4] = parse_ang_rad(x)?.tan();
                s
            }
            "skewy" => {
                let [y] = parts.as_slice() else { return None };
                let mut s = mat4_identity();
                s[1] = parse_ang_rad(y)?.tan();
                s
            }
            "perspective" => {
                let [p] = parts.as_slice() else { return None };
                if p.eq_ignore_ascii_case("none") {
                    mat4_identity()
                } else {
                    let d = parse_len_px(p, false)?;
                    if d < 0.0 {
                        return None;
                    }
                    let d_eff = d.max(1.0);
                    let mut s = mat4_identity();
                    s[11] = -1.0 / d_eff;
                    s
                }
            }
            "matrix" => {
                let [fa, fb, fc, fd, fe, ff] = parts.as_slice() else {
                    return None;
                };
                [
                    parse_num(fa)?,
                    parse_num(fb)?,
                    0.0,
                    0.0,
                    parse_num(fc)?,
                    parse_num(fd)?,
                    0.0,
                    0.0,
                    0.0,
                    0.0,
                    1.0,
                    0.0,
                    parse_num(fe)?,
                    parse_num(ff)?,
                    0.0,
                    1.0,
                ]
            }
            "matrix3d" => {
                if parts.len() != 16 {
                    return None;
                }
                let mut s = [0.0f64; 16];
                for (i, p) in parts.iter().enumerate() {
                    s[i] = parse_num(p)?;
                }
                s
            }
            _ => return None,
        };
        m = mat4_mul(&m, &step);
        rest = tail;
    }
    (fn_count > 0 && m.iter().all(|v| v.is_finite())).then_some(m)
}
