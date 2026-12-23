//! Keyframe sampling onto a computed style.
//!
//! `sample_css_animation` stays re-exported from the crate root. This
//! module names the keyframe table, the transform parser, and `var()`.

use crate::computed::ComputedStyle;
use crate::custom_props::CustomProps;
use crate::geom::{Color, FontCtx, Length, Transform2D};
use crate::len_parse::CssF32;
use crate::transform::parse_transform;
use crate::vars::substitute_vars;
use crate::{KeyframeStop, Keyframes, KeyframesMap};

pub fn sample_css_animation(style: &mut ComputedStyle, keyframes: &KeyframesMap, t: Option<f64>) {
    sample_css_animation_with_ctx(style, keyframes, t, None, &FontCtx::default());
}

pub fn sample_css_animation_with_ctx(
    style: &mut ComputedStyle,
    keyframes: &KeyframesMap,
    t: Option<f64>,
    parent: Option<&ComputedStyle>,
    fonts: &FontCtx,
) {
    let Some(anim) = style.animation.clone() else {
        return;
    };
    let Some(kf) = keyframes.get(&anim.name) else {
        return;
    };
    let eff_t = match t {
        Some(v) => Some(v),
        None if anim.delay < 0.0 || anim.paused => Some(0.0),
        None => None,
    };
    let progress = match eff_t {
        None => 1.0,
        Some(t) => {
            if !t.is_finite() || !anim.delay.is_finite() || !anim.duration.is_finite() {
                return;
            }
            let elapsed = t as f32 - anim.delay;
            // Strict: t == delay is the first instant of the active phase
            // (progress 0, from-stop applies), not the pre-delay hold.
            if !elapsed.is_finite() || elapsed < 0.0 {
                return;
            }
            // Active duration spans iteration-count cycles (CSS Animations 1).
            // `infinite` multiplies out to +inf, so the animation never ends;
            // a zero count never enters the active phase at all.
            let active = anim.duration * anim.iterations;
            if anim.duration <= 0.0 || elapsed >= active {
                if !anim.fill_forwards {
                    return;
                }
                // After-phase fill holds the final iteration's state (Web
                // Animations after-phase iteration progress): the fractional
                // part of the count, or the 100% keyframe when it lands on a
                // whole/infinite iteration (a zero count holds the 0% one).
                if anim.iterations == 0.0 {
                    0.0
                } else if !anim.iterations.is_finite() || anim.iterations.fract() == 0.0 {
                    1.0
                } else {
                    anim.iterations.fract()
                }
            } else {
                // Easing transforms progress within each iteration, so it
                // restarts every cycle.
                anim.easing.map((elapsed / anim.duration) % 1.0)
            }
        }
    };
    if !progress.is_finite() {
        return;
    }
    apply_stops(style, kf, progress.clamp(0.0, 1.0), parent, fonts);
}

fn lerp(a: f32, b: f32, l: f32) -> f32 {
    a + (b - a) * l
}

/// A keyframe transform value, keeping "stop lacks the property" (use the
/// underlying transform) apart from `transform: none` (identity).
enum StopTransform {
    Absent,
    Identity,
    T(Transform2D),
}

fn stop_transform(stop: &KeyframeStop, custom: &CustomProps) -> StopTransform {
    let Some((_, raw)) = stop.decls.iter().rev().find(|(k, _)| k == "transform") else {
        return StopTransform::Absent;
    };
    let sub = substitute_vars(raw, custom, 0).unwrap_or_else(|| raw.clone());
    if sub.trim() == "none" {
        return StopTransform::Identity;
    }
    parse_transform(&sub)
        .map(StopTransform::T)
        .unwrap_or(StopTransform::Absent)
}

fn stop_num(stop: &KeyframeStop, prop: &str, custom: &CustomProps) -> Option<f32> {
    let (_, raw) = stop.decls.iter().rev().find(|(k, _)| k == prop)?;
    let sub = substitute_vars(raw, custom, 0).unwrap_or_else(|| raw.clone());
    sub.trim().css_f32().filter(|n| n.is_finite())
}

fn lerp_len(a: Length, b: Length, l: f32) -> Length {
    match (a, b) {
        (Length::Px(x), Length::Px(y)) => Length::Px(lerp(x, y, l)),
        (Length::Percent(x), Length::Percent(y)) => Length::Percent(lerp(x, y, l)),
        // Mixed units have no box to resolve against mid-flight: snap to
        // the nearer side (discrete interpolation).
        _ => {
            if l < 0.5 {
                a
            } else {
                b
            }
        }
    }
}

/// Interpolate two transforms. `None` on a side is identity for this
/// purpose (`transform: none` in a `to` stop); the mixed-unit lengths snap
/// discretely, everything else lerps componentwise.
pub(crate) fn lerp_transform(
    a: Option<Transform2D>,
    b: Option<Transform2D>,
    l: f32,
) -> Option<Transform2D> {
    let mix_to_identity = |x: &Transform2D, l: f32| Transform2D {
        a: lerp(x.a, 1.0, l),
        b: lerp(x.b, 0.0, l),
        c: lerp(x.c, 0.0, l),
        d: lerp(x.d, 1.0, l),
        tx: lerp_len(x.tx, Length::Px(0.0), l),
        ty: lerp_len(x.ty, Length::Px(0.0), l),
    };
    match (a, b) {
        (None, None) => None,
        (Some(x), None) => Some(mix_to_identity(&x, l)),
        (None, Some(y)) => Some(mix_to_identity(&y, 1.0 - l)),
        (Some(x), Some(y)) => Some(Transform2D {
            a: lerp(x.a, y.a, l),
            b: lerp(x.b, y.b, l),
            c: lerp(x.c, y.c, l),
            d: lerp(x.d, y.d, l),
            tx: lerp_len(x.tx, y.tx, l),
            ty: lerp_len(x.ty, y.ty, l),
        }),
    }
}

fn fmt_kf_num(x: f64) -> String {
    let x = if x.abs() < 1e-9 { 0.0 } else { x };
    let r = x.round();
    if (x - r).abs() < 1e-5 {
        format!("{}", r as i64)
    } else {
        let s = format!("{x:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

fn interp_clip_path(a: &str, b: &str, p: f64) -> String {
    let ta = a.trim();
    let tb = b.trim();
    if let (Some(ia), Some(ib)) = (
        ta.strip_prefix("inset(").and_then(|s| s.strip_suffix(')')),
        tb.strip_prefix("inset(").and_then(|s| s.strip_suffix(')')),
    ) {
        let pa = ia.split("round").next().unwrap_or(ia).trim();
        let pb = ib.split("round").next().unwrap_or(ib).trim();
        let expand4 = |s: &str| -> Option<[(f64, f64); 4]> {
            let toks: Vec<(f64, f64)> = s
                .split_whitespace()
                .map(|t| {
                    if t == "0" {
                        Some((0.0, 0.0))
                    } else {
                        parse_lp(t)
                    }
                })
                .collect::<Option<Vec<_>>>()?;
            match toks.len() {
                1 => Some([toks[0], toks[0], toks[0], toks[0]]),
                2 => Some([toks[0], toks[1], toks[0], toks[1]]),
                3 => Some([toks[0], toks[1], toks[2], toks[1]]),
                4 => Some([toks[0], toks[1], toks[2], toks[3]]),
                _ => None,
            }
        };
        if let (Some(va), Some(vb)) = (expand4(pa), expand4(pb)) {
            let fmt_side = |(p0, l0): (f64, f64), (p1, l1): (f64, f64)| -> String {
                let pm = p0 + (p1 - p0) * p;
                let lm = l0 + (l1 - l0) * p;
                if pm.abs() < 1e-9 {
                    format!("{}px", fmt_kf_num(lm))
                } else if lm.abs() < 1e-9 {
                    format!("{}%", fmt_kf_num(pm))
                } else {
                    format!("calc({}% + {}px)", fmt_kf_num(pm), fmt_kf_num(lm))
                }
            };
            return format!(
                "inset({} {} {} {})",
                fmt_side(va[0], vb[0]),
                fmt_side(va[1], vb[1]),
                fmt_side(va[2], vb[2]),
                fmt_side(va[3], vb[3]),
            );
        }
    }
    if p < 0.5 {
        ta.to_string()
    } else {
        tb.to_string()
    }
}

fn lerp_color_str(a: &str, b: &str, p: f64, cur_color: Option<Color>) -> Option<String> {
    let parse_c = |s: &str| -> Option<Color> {
        let t = s.trim();
        if t.eq_ignore_ascii_case("currentcolor") {
            return Some(cur_color.unwrap_or(Color(0, 0, 0, 255)));
        }
        if t.eq_ignore_ascii_case("transparent") {
            return Some(Color(0, 0, 0, 0));
        }
        crate::parse_color(t)
    };
    let ca = parse_c(a)?;
    let cb = parse_c(b)?;
    let mix = |x: u8, y: u8| -> u8 {
        ((x as f64) + ((y as f64) - (x as f64)) * p)
            .round()
            .clamp(0.0, 255.0) as u8
    };
    let r = mix(ca.0, cb.0);
    let g = mix(ca.1, cb.1);
    let bl = mix(ca.2, cb.2);
    let al = mix(ca.3, cb.3);
    if al == 255 {
        Some(format!("rgb({r}, {g}, {bl})"))
    } else if al == 0 {
        Some(format!("rgba({r}, {g}, {bl}, 0)"))
    } else {
        Some(format!(
            "rgba({r}, {g}, {bl}, {})",
            fmt_kf_num(al as f64 / 255.0)
        ))
    }
}

fn parse_dim_pair(s: &str, unit: &str) -> Option<f64> {
    let t = s.trim();
    if unit.is_empty() {
        return t.parse::<f64>().ok().filter(|v| v.is_finite());
    }
    let body = t.strip_suffix(unit)?;
    body.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

fn parse_lp(s: &str) -> Option<(f64, f64)> {
    let t = s.trim();
    if let Some(px) = parse_dim_pair(t, "px") {
        return Some((0.0, px));
    }
    if let Some(pc) = parse_dim_pair(t, "%") {
        return Some((pc, 0.0));
    }
    if let Some(inner) = t.strip_prefix("calc(").and_then(|r| r.strip_suffix(')')) {
        let mut pct = 0.0;
        let mut px = 0.0;
        let mut sign = 1.0;
        let mut ok = false;
        for tok in inner.split_whitespace() {
            if tok == "+" {
                sign = 1.0;
            } else if tok == "-" {
                sign = -1.0;
            } else if let Some(pc) = parse_dim_pair(tok, "%") {
                pct += sign * pc;
                ok = true;
            } else {
                let l = parse_dim_pair(tok, "px")?;
                px += sign * l;
                ok = true;
            }
        }
        if ok {
            return Some((pct, px));
        }
    }
    None
}

fn interp_typed_atom(
    ty: &str,
    a: &str,
    b: &str,
    p: f64,
    cur_color: Option<Color>,
) -> Option<String> {
    match ty {
        "length" => {
            let x = parse_dim_pair(a, "px")?;
            let y = parse_dim_pair(b, "px")?;
            Some(format!("{}px", fmt_kf_num(x + (y - x) * p)))
        }
        "angle" => {
            let x = parse_dim_pair(a, "deg")?;
            let y = parse_dim_pair(b, "deg")?;
            Some(format!("{}deg", fmt_kf_num(x + (y - x) * p)))
        }
        "time" => {
            let x = parse_dim_pair(a, "s")?;
            let y = parse_dim_pair(b, "s")?;
            Some(format!("{}s", fmt_kf_num(x + (y - x) * p)))
        }
        "resolution" => {
            let x = parse_dim_pair(a, "dppx")?;
            let y = parse_dim_pair(b, "dppx")?;
            Some(format!("{}dppx", fmt_kf_num(x + (y - x) * p)))
        }
        "percentage" => {
            let x = parse_dim_pair(a, "%")?;
            let y = parse_dim_pair(b, "%")?;
            Some(format!("{}%", fmt_kf_num(x + (y - x) * p)))
        }
        "number" => {
            let x = parse_dim_pair(a, "")?;
            let y = parse_dim_pair(b, "")?;
            Some(fmt_kf_num(x + (y - x) * p))
        }
        "integer" => {
            let x = parse_dim_pair(a, "")?;
            let y = parse_dim_pair(b, "")?;
            let v = (x + (y - x) * p + 0.5).floor() as i64;
            Some(format!("{v}"))
        }
        "length-percentage" => {
            let (p0, l0) = parse_lp(a)?;
            let (p1, l1) = parse_lp(b)?;
            let pm = p0 + (p1 - p0) * p;
            let lm = l0 + (l1 - l0) * p;
            if pm.abs() < 1e-9 {
                Some(format!("{}px", fmt_kf_num(lm)))
            } else if lm.abs() < 1e-9 {
                Some(format!("{}%", fmt_kf_num(pm)))
            } else {
                Some(format!("calc({}% + {}px)", fmt_kf_num(pm), fmt_kf_num(lm)))
            }
        }
        "color" => lerp_color_str(a, b, p, cur_color),
        _ => None,
    }
}

fn interp_custom_registered(
    syntax: &str,
    a: &str,
    b: &str,
    p: f64,
    cur_color: Option<Color>,
) -> String {
    for part in syntax.split('|') {
        let part = part.trim();
        if let Some(body) = part.strip_prefix('<') {
            if let Some(ty) = body.strip_suffix('>') {
                if let Some(res) = interp_typed_atom(ty, a, b, p, cur_color) {
                    return res;
                }
            } else if let Some(ty) = body.strip_suffix(">#") {
                let la = crate::split_top_level_commas(a);
                let lb = crate::split_top_level_commas(b);
                if la.len() == lb.len() && !la.is_empty() {
                    let items: Option<Vec<String>> = la
                        .iter()
                        .zip(lb.iter())
                        .map(|(x, y)| interp_typed_atom(ty, x.trim(), y.trim(), p, cur_color))
                        .collect();
                    if let Some(v) = items {
                        return v.join(", ");
                    }
                }
            } else if let Some(ty) = body.strip_suffix(">+") {
                let la = crate::props_compute::split_top_ws(a);
                let lb = crate::props_compute::split_top_ws(b);
                if la.len() == lb.len() && !la.is_empty() {
                    let items: Option<Vec<String>> = la
                        .iter()
                        .zip(lb.iter())
                        .map(|(x, y)| interp_typed_atom(ty, x, y, p, cur_color))
                        .collect();
                    if let Some(v) = items {
                        return v.join(" ");
                    }
                }
            }
        }
    }
    if p < 0.5 {
        a.to_string()
    } else {
        b.to_string()
    }
}

fn resolve_kf_custom_val(
    prop: &str,
    raw: &str,
    style: &ComputedStyle,
    parent: Option<&ComputedStyle>,
    fonts: &FontCtx,
) -> Option<String> {
    let trimmed = raw.trim();
    let low = trimmed.to_ascii_lowercase();
    if low == "initial" {
        return crate::props::lookup_with_fonts(&CustomProps::new(), prop, fonts);
    }
    if low == "inherit" {
        return parent
            .and_then(|p| crate::props::lookup_with_fonts(&p.custom, prop, fonts))
            .or_else(|| crate::props::lookup_with_fonts(&CustomProps::new(), prop, fonts));
    }
    if matches!(low.as_str(), "unset" | "revert" | "revert-layer") {
        if crate::props::is_non_inherited(prop) {
            return crate::props::lookup_with_fonts(&CustomProps::new(), prop, fonts);
        }
        return parent
            .and_then(|p| crate::props::lookup_with_fonts(&p.custom, prop, fonts))
            .or_else(|| crate::props::lookup_with_fonts(&CustomProps::new(), prop, fonts));
    }
    let sub = substitute_vars(trimmed, &style.custom, 0)?;
    match crate::props::compute_registered(prop, &sub, fonts) {
        None => Some(sub),
        Some(Some(computed)) => Some(computed),
        Some(None) => None,
    }
}

/// Apply the keyframe bracket around `p` to the animated properties,
/// with the element's underlying cascade values as the fallback for stops
/// that omit them (CSS missing-keyframe semantics).
fn apply_stops(
    style: &mut ComputedStyle,
    kf: &Keyframes,
    p: f32,
    parent: Option<&ComputedStyle>,
    fonts: &FontCtx,
) {
    let stops = &kf.stops;
    if stops.is_empty() {
        return;
    }
    let mut i0 = 0;
    for (i, s) in stops.iter().enumerate() {
        if s.offset <= p {
            i0 = i;
        } else {
            break;
        }
    }
    let (local, s1) = match stops.get(i0 + 1) {
        Some(next) => {
            let span = next.offset - stops[i0].offset;
            let local = if span <= 0.0 {
                1.0
            } else {
                ((p - stops[i0].offset) / span).clamp(0.0, 1.0)
            };
            (local, next)
        }
        None => (1.0, &stops[i0]),
    };
    let s0 = &stops[i0];

    let base_opacity = style.opacity.unwrap_or(1.0);
    let v0 = stop_num(s0, "opacity", &style.custom).unwrap_or(base_opacity);
    let v1 = stop_num(s1, "opacity", &style.custom).unwrap_or(base_opacity);
    style.opacity = Some(lerp(v0, v1, local).clamp(0.0, 1.0));

    let base_dash = style.svg_dashoffset.unwrap_or(0.0);
    let d0 = stop_num(s0, "stroke-dashoffset", &style.custom).unwrap_or(base_dash);
    let d1 = stop_num(s1, "stroke-dashoffset", &style.custom).unwrap_or(base_dash);
    style.svg_dashoffset = Some(lerp(d0, d1, local));

    let underlying = style.transform;
    let resolve = |st: StopTransform| match st {
        StopTransform::Absent => underlying,
        StopTransform::Identity => None,
        StopTransform::T(t) => Some(t),
    };
    let t0 = resolve(stop_transform(s0, &style.custom));
    let t1 = resolve(stop_transform(s1, &style.custom));
    style.transform = lerp_transform(t0, t1, local);

    // Sample `color` and `background-color` when any stop animates them.
    let stop_color = |stop: &KeyframeStop, prop: &str, custom: &CustomProps| -> Option<Color> {
        let (_, raw) = stop.decls.iter().rev().find(|(k, _)| k == prop)?;
        let sub = substitute_vars(raw, custom, 0).unwrap_or_else(|| raw.clone());
        crate::color::parse_color(&sub)
    };
    let lerp_color = |a: Color, b: Color, t: f32| -> Color {
        let ch = |x: u8, y: u8| {
            ((x as f32) + ((y as f32) - (x as f32)) * t)
                .round()
                .clamp(0.0, 255.0) as u8
        };
        Color(ch(a.0, b.0), ch(a.1, b.1), ch(a.2, b.2), ch(a.3, b.3))
    };
    if stops
        .iter()
        .any(|st| st.decls.iter().any(|(k, _)| k == "color"))
    {
        let base = style.color.unwrap_or(Color(0, 0, 0, 255));
        let c0 = stop_color(s0, "color", &style.custom).unwrap_or(base);
        let c1 = stop_color(s1, "color", &style.custom).unwrap_or(base);
        style.color = Some(lerp_color(c0, c1, local));
        style.color_modern = None;
    }
    if stops
        .iter()
        .any(|st| st.decls.iter().any(|(k, _)| k == "background-color"))
    {
        let base = style.background_color.unwrap_or(Color(0, 0, 0, 0));
        let c0 = stop_color(s0, "background-color", &style.custom).unwrap_or(base);
        let c1 = stop_color(s1, "background-color", &style.custom).unwrap_or(base);
        style.background_color = Some(lerp_color(c0, c1, local));
        style.background_color_modern = None;
    }

    if stops
        .iter()
        .any(|st| st.decls.iter().any(|(k, _)| k == "clip-path"))
    {
        let stop_raw = |stop: &KeyframeStop| -> Option<String> {
            let (_, raw) = stop.decls.iter().rev().find(|(k, _)| k == "clip-path")?;
            let sub = substitute_vars(raw, &style.custom, 0).unwrap_or_else(|| raw.clone());
            Some(sub.trim().to_string())
        };
        let base_cp = style.clip_path.clone().unwrap_or_else(|| "none".into());
        let a = stop_raw(s0).unwrap_or_else(|| base_cp.clone());
        let b = stop_raw(s1).unwrap_or(base_cp);
        let interp = interp_clip_path(&a, &b, local as f64);
        style.clip_path = if interp.eq_ignore_ascii_case("none") {
            None
        } else {
            Some(interp)
        };
    }

    // Sample `--*` custom properties declared across keyframe stops.
    let mut custom_names: Vec<&str> = Vec::new();
    for st in stops {
        for (k, _) in &st.decls {
            if k.starts_with("--") && !custom_names.contains(&k.as_str()) {
                custom_names.push(k.as_str());
            }
        }
    }
    if !custom_names.is_empty() {
        let mut updates: Vec<(String, String)> = Vec::new();
        for name in custom_names {
            let base = crate::props::lookup_with_fonts(&style.custom, name, fonts);
            let raw0 = s0
                .decls
                .iter()
                .rev()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str());
            let raw1 = s1
                .decls
                .iter()
                .rev()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str());
            let r0 = raw0
                .and_then(|v| resolve_kf_custom_val(name, v, style, parent, fonts))
                .or_else(|| base.clone());
            let r1 = raw1
                .and_then(|v| resolve_kf_custom_val(name, v, style, parent, fonts))
                .or_else(|| base.clone());
            if let (Some(a), Some(b)) = (r0, r1) {
                let val = if let Some((syntax, _, _)) = crate::props::registered_info(name) {
                    if syntax == "*" {
                        if local < 0.5 {
                            a
                        } else {
                            b
                        }
                    } else {
                        interp_custom_registered(&syntax, &a, &b, local as f64, style.color)
                    }
                } else if local < 0.5 {
                    a
                } else {
                    b
                };
                updates.push((name.to_string(), val));
            }
        }
        if !updates.is_empty() {
            style.custom.extend(updates);
            if let Some(with_var) = style.raw_custom_with_var.as_deref().cloned() {
                for (k, raw_v) in with_var {
                    if let Some(sub) = substitute_vars(raw_v.trim(), &style.custom, 0) {
                        let resolved = match crate::props::compute_registered(&k, &sub, fonts) {
                            None => Some(sub),
                            Some(Some(c)) => Some(c),
                            Some(None) => None,
                        };
                        if let Some(rv) = resolved {
                            style.custom.insert(k, rv);
                        }
                    }
                }
            }
        }
    }
}
