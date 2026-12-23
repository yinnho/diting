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
    let _ = sample_css_animation_with_ctx(style, keyframes, t, None, &FontCtx::default());
}

/// Sample declarative `@keyframes` onto `style`. Returns `true` if any `--*`
/// custom property was modified (signalling the caller to re-substitute
/// `var()`-bearing author declarations on this element).
pub fn sample_css_animation_with_ctx(
    style: &mut ComputedStyle,
    keyframes: &KeyframesMap,
    t: Option<f64>,
    parent: Option<&ComputedStyle>,
    fonts: &FontCtx,
) -> bool {
    let Some(anim) = style.animation.clone() else {
        return false;
    };
    if anim.name.is_empty() || anim.name.eq_ignore_ascii_case("none") {
        return false;
    }
    let Some(kf) = keyframes.get(&anim.name) else {
        return false;
    };
    let eff_t = if anim.paused {
        Some(0.0)
    } else {
        match t {
            Some(v) => Some(v),
            None if anim.delay < 0.0 => Some(0.0),
            None => None,
        }
    };
    let apply_dir = |iter_p: f32, iter_idx: u32| -> f32 {
        let rev = match anim.direction {
            1 => true,
            2 => iter_idx % 2 == 1,
            3 => iter_idx.is_multiple_of(2),
            _ => false,
        };
        if rev {
            1.0 - iter_p
        } else {
            iter_p
        }
    };
    let progress = match eff_t {
        None => apply_dir(1.0, 0),
        Some(t) => {
            if !t.is_finite() || !anim.delay.is_finite() || !anim.duration.is_finite() {
                return false;
            }
            let elapsed = t as f32 - anim.delay;
            if !elapsed.is_finite() {
                return false;
            }
            if elapsed < 0.0 {
                if !anim.fill_backwards {
                    return false;
                }
                anim.easing.map(apply_dir(0.0, 0))
            } else {
                let active = anim.duration * anim.iterations;
                if anim.duration <= 0.0 || elapsed >= active {
                    if !anim.fill_forwards {
                        return false;
                    }
                    let (raw_p, idx) = if anim.iterations == 0.0 {
                        (0.0, 0)
                    } else if !anim.iterations.is_finite() {
                        (1.0, 0)
                    } else if anim.iterations.fract() == 0.0 {
                        (1.0, (anim.iterations as u32).saturating_sub(1))
                    } else {
                        (anim.iterations.fract(), anim.iterations.floor() as u32)
                    };
                    anim.easing.map(apply_dir(raw_p, idx))
                } else {
                    let iter_idx = (elapsed / anim.duration).floor() as u32;
                    let raw_p = (elapsed / anim.duration) % 1.0;
                    anim.easing.map(apply_dir(raw_p, iter_idx))
                }
            }
        }
    };
    if !progress.is_finite() {
        return false;
    }
    apply_stops(style, kf, progress, parent, fonts)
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
    fonts: &FontCtx,
) -> Option<String> {
    match ty {
        "length" => {
            let (x, _) = crate::props_compute::eval_typed_dim(a, "<length>", fonts)?;
            let (y, _) = crate::props_compute::eval_typed_dim(b, "<length>", fonts)?;
            Some(format!("{}px", fmt_kf_num(x + (y - x) * p)))
        }
        "angle" => {
            let (x, _) = crate::props_compute::eval_typed_dim(a, "<angle>", fonts)?;
            let (y, _) = crate::props_compute::eval_typed_dim(b, "<angle>", fonts)?;
            Some(format!("{}deg", fmt_kf_num(x + (y - x) * p)))
        }
        "time" => {
            let (x, _) = crate::props_compute::eval_typed_dim(a, "<time>", fonts)?;
            let (y, _) = crate::props_compute::eval_typed_dim(b, "<time>", fonts)?;
            Some(format!("{}s", fmt_kf_num(x + (y - x) * p)))
        }
        "resolution" => {
            let (x, _) = crate::props_compute::eval_typed_dim(a, "<resolution>", fonts)?;
            let (y, _) = crate::props_compute::eval_typed_dim(b, "<resolution>", fonts)?;
            Some(format!("{}dppx", fmt_kf_num(x + (y - x) * p)))
        }
        "percentage" => {
            let (_, x) = crate::props_compute::eval_typed_dim(a, "<percentage>", fonts)?;
            let (_, y) = crate::props_compute::eval_typed_dim(b, "<percentage>", fonts)?;
            Some(format!("{}%", fmt_kf_num(x + (y - x) * p)))
        }
        "number" => {
            let (x, _) = crate::props_compute::eval_typed_dim(a, "<number>", fonts)?;
            let (y, _) = crate::props_compute::eval_typed_dim(b, "<number>", fonts)?;
            Some(fmt_kf_num(x + (y - x) * p))
        }
        "integer" => {
            let (x, _) = crate::props_compute::eval_typed_dim(a, "<integer>", fonts)?;
            let (y, _) = crate::props_compute::eval_typed_dim(b, "<integer>", fonts)?;
            let v = (x + (y - x) * p + 0.5).floor() as i64;
            Some(format!("{v}"))
        }
        "length-percentage" => {
            let (l0, p0) = crate::props_compute::eval_typed_dim(a, "<length-percentage>", fonts)?;
            let (l1, p1) = crate::props_compute::eval_typed_dim(b, "<length-percentage>", fonts)?;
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
    fonts: &FontCtx,
) -> String {
    for part in syntax.split('|') {
        let part = part.trim();
        if let Some(body) = part.strip_prefix('<') {
            if let Some(ty) = body.strip_suffix('>') {
                if let Some(res) = interp_typed_atom(ty, a, b, p, cur_color, fonts) {
                    return res;
                }
            } else if let Some(ty) = body.strip_suffix(">#") {
                let la = crate::split_top_level_commas(a);
                let lb = crate::split_top_level_commas(b);
                if la.len() == lb.len() && !la.is_empty() {
                    let items: Option<Vec<String>> = la
                        .iter()
                        .zip(lb.iter())
                        .map(|(x, y)| {
                            interp_typed_atom(ty, x.trim(), y.trim(), p, cur_color, fonts)
                        })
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
                        .map(|(x, y)| interp_typed_atom(ty, x, y, p, cur_color, fonts))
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

#[derive(Clone, Debug)]
enum KfCustomVal {
    /// Property omitted on this stop: fall back to underlying value.
    Absent,
    /// Property explicitly set to a resolved value.
    Value(String),
    /// Property explicitly resolved to guaranteed-invalid (e.g. `initial` on
    /// an unregistered or `*`-without-initial-value property).
    GuaranteedInvalid,
}

fn resolve_kf_custom_val(
    prop: &str,
    raw: &str,
    style: &ComputedStyle,
    parent: Option<&ComputedStyle>,
    fonts: &FontCtx,
) -> KfCustomVal {
    let trimmed = raw.trim();
    let low = trimmed.to_ascii_lowercase();
    if low == "initial" {
        return match crate::props::lookup_with_fonts(&CustomProps::new(), prop, fonts) {
            Some(v) => KfCustomVal::Value(v),
            None => KfCustomVal::GuaranteedInvalid,
        };
    }
    if low == "inherit" {
        return match parent
            .and_then(|p| crate::props::lookup_with_fonts(&p.custom, prop, fonts))
            .or_else(|| crate::props::lookup_with_fonts(&CustomProps::new(), prop, fonts))
        {
            Some(v) => KfCustomVal::Value(v),
            None => KfCustomVal::GuaranteedInvalid,
        };
    }
    if matches!(low.as_str(), "unset" | "revert" | "revert-layer") {
        let v = if crate::props::is_non_inherited(prop) {
            crate::props::lookup_with_fonts(&CustomProps::new(), prop, fonts)
        } else {
            parent
                .and_then(|p| crate::props::lookup_with_fonts(&p.custom, prop, fonts))
                .or_else(|| crate::props::lookup_with_fonts(&CustomProps::new(), prop, fonts))
        };
        return match v {
            Some(val) => KfCustomVal::Value(val),
            None => KfCustomVal::GuaranteedInvalid,
        };
    }
    let Some(sub) = substitute_vars(trimmed, &style.custom, 0) else {
        return KfCustomVal::GuaranteedInvalid;
    };
    let prop_ctx = crate::props_compute::PropComputeCtx {
        color: style.color.unwrap_or(Color(0, 0, 0, 255)),
        ..crate::props_compute::PropComputeCtx::from_fonts(fonts)
    };
    match crate::props::compute_registered_with_ctx(prop, &sub, &prop_ctx) {
        None => KfCustomVal::Value(sub),
        Some(Some(computed)) => KfCustomVal::Value(computed),
        Some(None) => KfCustomVal::GuaranteedInvalid,
    }
}

/// Apply the keyframe bracket around `p` to the animated properties,
/// with the element's underlying cascade values as the fallback for stops
/// that omit them (CSS missing-keyframe semantics, including implicit neutral
/// `0%` and `100%` stops when omitted from `@keyframes`).
fn apply_stops(
    style: &mut ComputedStyle,
    kf: &Keyframes,
    p: f32,
    parent: Option<&ComputedStyle>,
    fonts: &FontCtx,
) -> bool {
    let stops = &kf.stops;
    if stops.is_empty() {
        return false;
    }
    let empty_stop = KeyframeStop {
        offset: 0.0,
        decls: Vec::new(),
    };
    let (s0, s1, local): (&KeyframeStop, &KeyframeStop, f32) = if p < 0.0 {
        if stops[0].offset > 0.0 {
            let span = stops[0].offset;
            (&empty_stop, &stops[0], p / span)
        } else if stops.len() >= 2 && stops[1].offset > stops[0].offset {
            let span = stops[1].offset - stops[0].offset;
            (&stops[0], &stops[1], (p - stops[0].offset) / span)
        } else {
            (&stops[0], &stops[0], 0.0)
        }
    } else if p > 1.0 {
        let last = stops.last().unwrap();
        if last.offset < 1.0 {
            let span = 1.0 - last.offset;
            (last, &empty_stop, (p - last.offset) / span)
        } else if stops.len() >= 2 {
            let prev = &stops[stops.len() - 2];
            let span = last.offset - prev.offset;
            if span > 0.0 {
                (prev, last, (p - prev.offset) / span)
            } else {
                (last, last, 1.0)
            }
        } else {
            (last, last, 1.0)
        }
    } else if p < stops[0].offset {
        let span = stops[0].offset;
        let loc = if span <= 0.0 {
            1.0
        } else {
            (p / span).clamp(0.0, 1.0)
        };
        (&empty_stop, &stops[0], loc)
    } else if let Some(last) = stops.last().filter(|last| p > last.offset) {
        let span = 1.0 - last.offset;
        let loc = if span <= 0.0 {
            1.0
        } else {
            ((p - last.offset) / span).clamp(0.0, 1.0)
        };
        (last, &empty_stop, loc)
    } else {
        let mut i0 = 0;
        for (i, s) in stops.iter().enumerate() {
            if s.offset <= p {
                i0 = i;
            } else {
                break;
            }
        }
        match stops.get(i0 + 1) {
            Some(next) => {
                let span = next.offset - stops[i0].offset;
                let loc = if span <= 0.0 {
                    1.0
                } else {
                    ((p - stops[i0].offset) / span).clamp(0.0, 1.0)
                };
                (&stops[i0], next, loc)
            }
            None => (&stops[i0], &stops[i0], 1.0),
        }
    };

    // Sample `font-size` first so relative `em` units in `width` and `--*`
    // registered `<length>` keyframes resolve against the interpolated font size.
    let mut eff_fonts = *fonts;
    if stops
        .iter()
        .any(|st| st.decls.iter().any(|(k, _)| k == "font-size"))
    {
        let base_fs = style.font_size.unwrap_or(eff_fonts.own);
        let stop_fs = |stop: &KeyframeStop| -> Option<f32> {
            let (_, raw) = stop.decls.iter().rev().find(|(k, _)| k == "font-size")?;
            let sub = substitute_vars(raw, &style.custom, 0).unwrap_or_else(|| raw.clone());
            crate::props_compute::eval_typed_dim(&sub, "<length>", fonts).map(|(px, _)| px as f32)
        };
        let f0 = stop_fs(s0).unwrap_or(base_fs);
        let f1 = stop_fs(s1).unwrap_or(base_fs);
        let fs = lerp(f0, f1, local).max(0.0);
        style.font_size = Some(fs);
        eff_fonts.own = fs;
    }

    // Build per-stop custom property maps FIRST so intra-keyframe `--a` -> `--b: var(--a)`
    // and `--endColor: green; color: var(--endColor)` resolve against that stop's own
    // custom declarations before standard keyframe properties are sampled.
    let resolve_stop_customs = |stop: &KeyframeStop, base_style: &ComputedStyle| -> CustomProps {
        let mut raw_map: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for (k, v) in &stop.decls {
            if k.starts_with("--") {
                raw_map.insert(k.clone(), v.clone());
            }
        }
        if raw_map.is_empty() {
            return base_style.custom.clone();
        }
        let mut tmp = ComputedStyle {
            custom: base_style.custom.clone(),
            color: base_style.color,
            ..ComputedStyle::default()
        };
        crate::vars::resolve_custom_properties(&mut tmp, &raw_map, &eff_fonts, parent);
        tmp.custom
    };
    let s0_custom = resolve_stop_customs(s0, style);
    let s1_custom = resolve_stop_customs(s1, style);

    let mut custom_names: Vec<&str> = Vec::new();
    for st in stops {
        for (k, _) in &st.decls {
            if k.starts_with("--") && !custom_names.contains(&k.as_str()) {
                custom_names.push(k.as_str());
            }
        }
    }
    let mut custom_changed = false;
    if !custom_names.is_empty() {
        let mut updates: Vec<(String, Option<String>)> = Vec::new();
        for name in custom_names {
            let base = crate::props::lookup_with_fonts(&style.custom, name, &eff_fonts);
            let eval_stop = |stop: &KeyframeStop, sc: &CustomProps| -> KfCustomVal {
                match stop.decls.iter().rev().find(|(k, _)| k == name) {
                    Some((_, v)) => {
                        let tmp_s = ComputedStyle {
                            custom: sc.clone(),
                            color: style.color,
                            ..ComputedStyle::default()
                        };
                        resolve_kf_custom_val(name, v, &tmp_s, parent, &eff_fonts)
                    }
                    None => KfCustomVal::Absent,
                }
            };
            let resolve_end = |kv: KfCustomVal| -> Option<String> {
                match kv {
                    KfCustomVal::Value(v) => Some(v),
                    KfCustomVal::Absent => base.clone(),
                    KfCustomVal::GuaranteedInvalid => None,
                }
            };
            let r0 = resolve_end(eval_stop(s0, &s0_custom));
            let r1 = resolve_end(eval_stop(s1, &s1_custom));
            let val: Option<String> = match (r0, r1) {
                (Some(a), Some(b)) => {
                    let interp = if let Some((syntax, _, _)) = crate::props::registered_info(name) {
                        if syntax == "*" {
                            if local < 0.5 {
                                a
                            } else {
                                b
                            }
                        } else {
                            interp_custom_registered(
                                &syntax,
                                &a,
                                &b,
                                local as f64,
                                style.color,
                                &eff_fonts,
                            )
                        }
                    } else if local < 0.5 {
                        a
                    } else {
                        b
                    };
                    Some(interp)
                }
                (a, b) => {
                    if local < 0.5 {
                        a
                    } else {
                        b
                    }
                }
            };
            updates.push((name.to_string(), val));
        }
        if !updates.is_empty() {
            custom_changed = true;
            for (k, v) in updates {
                match v {
                    Some(val) => {
                        style.custom.insert(k, val);
                    }
                    None => {
                        style.custom.remove(&k);
                    }
                }
            }
            if let Some(with_var) = style.raw_custom_with_var.as_deref().cloned() {
                recompute_dependent_custom_props(&with_var, style, &eff_fonts);
            }
        }
    }

    if stops
        .iter()
        .any(|st| st.decls.iter().any(|(k, _)| k == "width"))
    {
        let base_w = match style.width {
            Some(Length::Px(px)) => Some(px),
            _ => None,
        };
        let stop_w = |stop: &KeyframeStop, sc: &CustomProps| -> Option<f32> {
            let (_, raw) = stop.decls.iter().rev().find(|(k, _)| k == "width")?;
            let sub = substitute_vars(raw, sc, 0).unwrap_or_else(|| raw.clone());
            crate::props_compute::eval_typed_dim(&sub, "<length>", &eff_fonts)
                .map(|(px, _)| px as f32)
        };
        if let (Some(w0), Some(w1)) = (
            stop_w(s0, &s0_custom).or(base_w),
            stop_w(s1, &s1_custom).or(base_w),
        ) {
            style.width = Some(Length::Px(lerp(w0, w1, local).max(0.0)));
            style.width_expr = None;
        }
    }

    let base_opacity = style.opacity.unwrap_or(1.0);
    let v0 = stop_num(s0, "opacity", &s0_custom).unwrap_or(base_opacity);
    let v1 = stop_num(s1, "opacity", &s1_custom).unwrap_or(base_opacity);
    style.opacity = Some(lerp(v0, v1, local).clamp(0.0, 1.0));

    let base_dash = style.svg_dashoffset.unwrap_or(0.0);
    let d0 = stop_num(s0, "stroke-dashoffset", &s0_custom).unwrap_or(base_dash);
    let d1 = stop_num(s1, "stroke-dashoffset", &s1_custom).unwrap_or(base_dash);
    style.svg_dashoffset = Some(lerp(d0, d1, local));

    let underlying = style.transform;
    let resolve = |st: StopTransform| match st {
        StopTransform::Absent => underlying,
        StopTransform::Identity => None,
        StopTransform::T(t) => Some(t),
    };
    let t0 = resolve(stop_transform(s0, &s0_custom));
    let t1 = resolve(stop_transform(s1, &s1_custom));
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
        let c0 = stop_color(s0, "color", &s0_custom).unwrap_or(base);
        let c1 = stop_color(s1, "color", &s1_custom).unwrap_or(base);
        style.color = Some(lerp_color(c0, c1, local));
        style.color_modern = None;
    }
    if stops
        .iter()
        .any(|st| st.decls.iter().any(|(k, _)| k == "background-color"))
    {
        let base = style.background_color.unwrap_or(Color(0, 0, 0, 0));
        let c0 = stop_color(s0, "background-color", &s0_custom).unwrap_or(base);
        let c1 = stop_color(s1, "background-color", &s1_custom).unwrap_or(base);
        style.background_color = Some(lerp_color(c0, c1, local));
        style.background_color_modern = None;
    }

    if stops
        .iter()
        .any(|st| st.decls.iter().any(|(k, _)| k == "clip-path"))
    {
        let stop_raw = |stop: &KeyframeStop, sc: &CustomProps| -> Option<String> {
            let (_, raw) = stop.decls.iter().rev().find(|(k, _)| k == "clip-path")?;
            let sub = substitute_vars(raw, sc, 0).unwrap_or_else(|| raw.clone());
            Some(sub.trim().to_string())
        };
        let base_cp = style.clip_path.clone().unwrap_or_else(|| "none".into());
        let a = stop_raw(s0, &s0_custom).unwrap_or_else(|| base_cp.clone());
        let b = stop_raw(s1, &s1_custom).unwrap_or(base_cp);
        let interp = interp_clip_path(&a, &b, local as f64);
        style.clip_path = if interp.eq_ignore_ascii_case("none") {
            None
        } else {
            Some(interp)
        };
    }

    // Apply any other standard or shorthand declarations inside keyframes
    // (e.g. `border: 1px solid var(--endColor)`, `margin-left`, etc.) using
    // discrete stop selection (and smooth `border_color` lerp when both stops
    // declare borders).
    let (active_stop, active_custom) = if local < 0.5 {
        (s0, &s0_custom)
    } else {
        (s1, &s1_custom)
    };
    for (k, raw) in &active_stop.decls {
        if k.starts_with("--")
            || matches!(
                k.as_str(),
                "font-size"
                    | "width"
                    | "opacity"
                    | "stroke-dashoffset"
                    | "transform"
                    | "color"
                    | "background-color"
                    | "clip-path"
            )
        {
            continue;
        }
        if let Some(sub) = substitute_vars(raw, active_custom, 0) {
            crate::apply_decl::apply_resolved_normal_decl(style, k, &sub, &eff_fonts, parent);
        }
    }
    custom_changed
}

fn extract_var_refs(raw: &str) -> Vec<&str> {
    let bytes = raw.as_bytes();
    let mut refs = Vec::new();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        if bytes[i..i + 4].eq_ignore_ascii_case(b"var(")
            && (i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'-'
                    || bytes[i - 1] == b'_'))
        {
            let mut j = i + 4;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j + 2 <= bytes.len() && &bytes[j..j + 2] == b"--" {
                let start = j;
                while j < bytes.len()
                    && !matches!(
                        bytes[j],
                        b',' | b')' | b' ' | b'\t' | b'\n' | b'\r' | b'\x0c'
                    )
                {
                    j += 1;
                }
                if j > start + 2 {
                    refs.push(&raw[start..j]);
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }
    refs
}

/// Recompute custom properties whose authored values reference `var(...)` in
/// topological dependency order after animated custom properties update.
/// Failed substitutions, invalid registered syntax (IACVT), and cyclic chains
/// clear stale pre-animation values instead of preserving them.
fn recompute_dependent_custom_props(
    with_var: &[(String, String)],
    style: &mut ComputedStyle,
    eff_fonts: &FontCtx,
) {
    let n = with_var.len();
    if n == 0 {
        return;
    }
    let idx_by_name: std::collections::HashMap<&str, usize> = with_var
        .iter()
        .enumerate()
        .map(|(i, (k, _))| (k.as_str(), i))
        .collect();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indeg: Vec<usize> = vec![0; n];
    for (i, (_, raw_v)) in with_var.iter().enumerate() {
        let mut seen = std::collections::HashSet::new();
        for dep in extract_var_refs(raw_v) {
            if let Some(&d_idx) = idx_by_name.get(dep) {
                if seen.insert(d_idx) {
                    adj[d_idx].push(i);
                    indeg[i] += 1;
                }
            }
        }
    }
    let mut queue: std::collections::VecDeque<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
    let mut order = Vec::with_capacity(n);
    while let Some(u) = queue.pop_front() {
        order.push(u);
        for &v in &adj[u] {
            indeg[v] -= 1;
            if indeg[v] == 0 {
                queue.push_back(v);
            }
        }
    }
    let prop_ctx = crate::props_compute::PropComputeCtx {
        color: style.color.unwrap_or(Color(0, 0, 0, 255)),
        ..crate::props_compute::PropComputeCtx::from_fonts(eff_fonts)
    };
    let mut visited = vec![false; n];
    for i in order {
        visited[i] = true;
        let (k, raw_v) = &with_var[i];
        let resolved = substitute_vars(raw_v.trim(), &style.custom, 0).and_then(|sub| {
            match crate::props::compute_registered_with_ctx(k, &sub, &prop_ctx) {
                None => Some(sub),
                Some(Some(c)) => Some(c),
                Some(None) => None,
            }
        });
        match resolved {
            Some(rv) => {
                style.custom.insert(k.clone(), rv);
            }
            None => {
                style.custom.remove(k);
            }
        }
    }
    for (i, (k, _)) in with_var.iter().enumerate() {
        if !visited[i] {
            style.custom.remove(k);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::recompute_dependent_custom_props;
    use crate::{ComputedStyle, FontCtx};

    #[test]
    fn recompute_dependent_custom_props_topo_order_and_clears_cycles_or_missing() {
        let mut style = ComputedStyle::default();
        // Simulated animated property updated to `20px`, plus stale values on
        // dependent / cyclic / broken properties.
        style.custom.insert("--anim".into(), "20px".into());
        style.custom.insert("--b".into(), "stale-b".into());
        style.custom.insert("--a".into(), "stale-a".into());
        style.custom.insert("--cyc1".into(), "stale-cyc1".into());
        style.custom.insert("--cyc2".into(), "stale-cyc2".into());
        style
            .custom
            .insert("--broken".into(), "stale-broken".into());

        // Listed in reverse dependency order (`--b` depends on `--a` which depends on `--anim`).
        let with_var = vec![
            ("--b".to_string(), "var(--a)".to_string()),
            ("--a".to_string(), "var(--anim)".to_string()),
            ("--cyc1".to_string(), "var(--cyc2)".to_string()),
            ("--cyc2".to_string(), "var(--cyc1)".to_string()),
            ("--broken".to_string(), "var(--does-not-exist)".to_string()),
        ];

        recompute_dependent_custom_props(&with_var, &mut style, &FontCtx::default());

        assert_eq!(style.custom.get("--a").map(String::as_str), Some("20px"));
        assert_eq!(
            style.custom.get("--b").map(String::as_str),
            Some("20px"),
            "reverse-ordered dependent chain must resolve in topological order"
        );
        assert!(
            !style.custom.contains_key("--cyc1") && !style.custom.contains_key("--cyc2"),
            "cyclic custom properties must clear stale pre-animation values"
        );
        assert!(
            !style.custom.contains_key("--broken"),
            "failed var() substitution must clear stale pre-animation value"
        );
    }
}
