//! Transitions, easing, and the individual translate/rotate/scale props.
//!
//! The public names stay re-exported from the crate root. This module
//! names the length and color types a transition value lerps, and the
//! transform blend it samples.

use crate::anim_sample::lerp_transform;
use crate::computed::ComputedStyle;
use crate::geom::{Color, Length, Transform2D};
use crate::len_parse::CssF32;

/// Parsed `animation` shorthand, v1 subset: ONE animation (the first of a
/// comma list), direction normal, play-state running. That covers the
/// declarative-SVG motion grammar (fade / rise / self-draw); the sampler
/// cycles through `iterations` iterations and holds the element at the final
/// iteration's state once past `delay + duration * iterations` when fill-mode
/// is `forwards`/`both`.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationSpec {
    pub name: String,
    /// Seconds; 0 means the animation snaps (only end states ever visible).
    pub duration: f32,
    /// Seconds before the animation starts; before it the element shows its
    /// underlying cascade value (unless `fill_backwards` is true).
    pub delay: f32,
    pub easing: Easing,
    pub fill_forwards: bool,
    pub fill_backwards: bool,
    /// Iteration count; `f32::INFINITY` for `infinite`. Non-integer counts
    /// are legal (the active duration ends mid-iteration). The sampler loops
    /// per-iteration (easing restarts each cycle) and the after-phase fill
    /// holds the fractional-final-iteration state.
    pub iterations: f32,
    pub paused: bool,
    /// `0` = normal, `1` = reverse, `2` = alternate, `3` = alternate-reverse.
    pub direction: u8,
}

impl Default for AnimationSpec {
    fn default() -> Self {
        Self {
            name: "none".to_string(),
            duration: 0.0,
            delay: 0.0,
            easing: Easing::CubicBezier(0.25, 0.1, 0.25, 1.0),
            fill_forwards: false,
            fill_backwards: false,
            iterations: 1.0,
            paused: false,
            direction: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepPos {
    Start,
    End,
    JumpStart,
    JumpEnd,
    JumpNone,
    JumpBoth,
}

/// Timing functions the sampler evaluates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Easing {
    Linear,
    CubicBezier(f32, f32, f32, f32),
    Steps(u32, StepPos),
}

/// One comma entry of the `transition` shorthand, shared shape with
/// AnimationSpec: `transition-property` (`None` = all), duration and delay
/// in seconds, timing function. Like animation lists, a comma-separated
/// transition list is tracked by its first entry only.
#[derive(Debug, Clone, PartialEq)]
pub struct TransitionSpec {
    pub property: Option<String>,
    pub duration: f32,
    pub delay: f32,
    pub easing: Easing,
    pub behavior_allow_discrete: bool,
}

/// `linear` / `ease` family keywords, `cubic-bezier(...)`, and `steps(...)`.
pub fn parse_easing_token(tok: &str) -> Option<Easing> {
    let low = tok.trim().to_ascii_lowercase();
    match low.as_str() {
        "linear" => Some(Easing::Linear),
        "ease" => Some(Easing::CubicBezier(0.25, 0.1, 0.25, 1.0)),
        "ease-in" => Some(Easing::CubicBezier(0.42, 0.0, 1.0, 1.0)),
        "ease-out" => Some(Easing::CubicBezier(0.0, 0.0, 0.58, 1.0)),
        "ease-in-out" => Some(Easing::CubicBezier(0.42, 0.0, 0.58, 1.0)),
        "step-start" => Some(Easing::Steps(1, StepPos::JumpStart)),
        "step-end" => Some(Easing::Steps(1, StepPos::JumpEnd)),
        _ => {
            if let Some(rest) = low.strip_prefix("cubic-bezier(") {
                let args: Vec<Option<f32>> = rest
                    .strip_suffix(')')?
                    .split(',')
                    .map(|a| a.trim().css_f32())
                    .collect();
                let pts: Option<Vec<f32>> = args.into_iter().collect();
                let pts = pts?;
                if pts.len() == 4 && pts.iter().all(|p| p.is_finite()) {
                    return Some(Easing::CubicBezier(pts[0], pts[1], pts[2], pts[3]));
                }
                return None;
            }
            if let Some(rest) = low.strip_prefix("steps(") {
                let inner = rest.strip_suffix(')')?;
                let parts: Vec<&str> = inner.split(',').map(str::trim).collect();
                if parts.is_empty() || parts.len() > 2 {
                    return None;
                }
                let n: u32 = parts[0].parse().ok()?;
                let pos = match parts.get(1).copied() {
                    None | Some("end") => StepPos::End,
                    Some("start") => StepPos::Start,
                    Some("jump-start") => StepPos::JumpStart,
                    Some("jump-end") => StepPos::JumpEnd,
                    Some("jump-none") => StepPos::JumpNone,
                    Some("jump-both") => StepPos::JumpBoth,
                    Some(_) => return None,
                };
                let min_n = if pos == StepPos::JumpNone { 2 } else { 1 };
                if n < min_n {
                    return None;
                }
                return Some(Easing::Steps(n, pos));
            }
            None
        }
    }
}

/// Shared duration / delay / easing accumulator for the first comma entry of
/// both `transition` and `animation` shorthands.
#[derive(Default)]
pub(crate) struct TimedShorthand {
    duration: Option<f32>,
    delay: f32,
    delay_set: bool,
    easing: Option<Easing>,
}

impl TimedShorthand {
    pub(crate) fn first_entry_tokens(v: &str) -> Vec<String> {
        let first_entry = crate::split_top_level_commas(v)
            .into_iter()
            .next()
            .unwrap_or_default();
        paren_aware_tokens(&first_entry)
    }

    /// Try to consume `tok` (with pre-lowercased `low`) as a time or easing
    /// token. Returns `Err(())` when a negative duration invalidates the rule.
    pub(crate) fn try_consume(&mut self, tok: &str, low: &str) -> Result<bool, ()> {
        let secs = low
            .strip_suffix("ms")
            .and_then(|n| n.css_f32().map(|n| n / 1000.0))
            .or_else(|| low.strip_suffix('s').and_then(|n| n.css_f32()));
        if let Some(s) = secs.filter(|s| s.is_finite()) {
            if self.duration.is_none() {
                if s < 0.0 {
                    return Err(());
                }
                self.duration = Some(s);
            } else if !self.delay_set {
                self.delay = s;
                self.delay_set = true;
            }
            return Ok(true);
        }
        if let Some(e) = parse_easing_token(tok) {
            self.easing = Some(e);
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn finish(self) -> (f32, f32, Easing) {
        (
            self.duration.unwrap_or(0.0),
            self.delay,
            self.easing
                .unwrap_or(Easing::CubicBezier(0.25, 0.1, 0.25, 1.0)),
        )
    }
}

/// `transition` shorthand: `<property> <duration> <easing> <delay> <behavior>`
/// in any order, times by position (first time = duration >= 0, second = delay
/// which may be negative). `transition-property: none` disables the entry
/// (returns None). Comma lists collapse to the first entry.
pub(crate) fn parse_transition_shorthand(v: &str) -> Option<TransitionSpec> {
    let mut timed = TimedShorthand::default();
    let mut property: Option<String> = None;
    let mut behavior_allow_discrete = false;
    for tok in TimedShorthand::first_entry_tokens(v) {
        let low = tok.to_ascii_lowercase();
        if timed.try_consume(&tok, &low).ok()? {
            continue;
        }
        if low == "allow-discrete" {
            behavior_allow_discrete = true;
            continue;
        }
        if low == "normal" {
            behavior_allow_discrete = false;
            continue;
        }
        if tok.contains('(') {
            return None;
        }
        if tok
            .chars()
            .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
            && !tok.is_empty()
        {
            match property {
                None if low == "none" => return None,
                None => {
                    property = Some(if tok.starts_with("--") { tok } else { low });
                }
                _ => {}
            }
        }
    }
    let (duration, delay, easing) = timed.finish();
    Some(TransitionSpec {
        property,
        duration,
        delay,
        easing,
        behavior_allow_discrete,
    })
}

/// The interpolable value set: opacity scalars, RGBA colors, and 2D
/// affines (batch 93; the affine lerps per component via `lerp_transform`,
/// the same path CSS keyframe animations use).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TransitionValue {
    Opacity(f32),
    Color([f32; 4]),
    Transform(Option<Transform2D>),
    LengthPx(f32),
}

impl TransitionValue {
    /// Pairwise lerp. Mismatched kinds (never produced by the register
    /// op, which snapshots one property) yield None and the caller snaps
    /// to the end value.
    pub fn lerp(a: TransitionValue, b: TransitionValue, p: f32) -> Option<TransitionValue> {
        match (a, b) {
            (TransitionValue::Opacity(x), TransitionValue::Opacity(y)) => {
                Some(TransitionValue::Opacity(x + (y - x) * p))
            }
            (TransitionValue::Color(x), TransitionValue::Color(y)) => {
                let mix = |i: usize| x[i] + (y[i] - x[i]) * p;
                Some(TransitionValue::Color([mix(0), mix(1), mix(2), mix(3)]))
            }
            (TransitionValue::Transform(x), TransitionValue::Transform(y)) => {
                lerp_transform(x, y, p).map(|t| TransitionValue::Transform(Some(t)))
            }
            (TransitionValue::LengthPx(x), TransitionValue::LengthPx(y)) => {
                Some(TransitionValue::LengthPx(x + (y - x) * p))
            }
            _ => None,
        }
    }
}

/// One registered property transition (CSS transitions batch): the JS
/// face detects a tracked-property style write, snapshots both computed
/// values, and registers one of these through the `add_css_transition`
/// op. `start` is page-timeline seconds; the /video path collapses it to
/// 0 so clips play transitions from their outset.
#[derive(Debug, Clone)]
pub struct CssTransition {
    pub nid: usize,
    pub property: String,
    pub from: TransitionValue,
    pub to: TransitionValue,
    pub start: f64,
    pub duration: f32,
    pub delay: f32,
    pub easing: Easing,
}

/// Exit-phase transition sampling (CSS transitions batch). Runs once per
/// style pass after the cascade visit: registered entries override the
/// resolved values. Per-node sampling inside the visit would instead let
/// a transitioning parent drag its whole subtree through the interpolated
/// value (children cascade the parent) — v1 collapses that corner and
/// keeps children on the pre-transition parent value. `t = None` is the
/// live path and no-ops: the style write already carries the end state,
/// so the cascade shows it and a registered entry would only re-derive
/// the same numbers.
pub fn sample_css_transitions(
    transitions: &[CssTransition],
    t: Option<f64>,
    styles: &mut std::collections::HashMap<diting_dom::NodeId, ComputedStyle>,
) {
    let Some(t) = t else { return };
    for tr in transitions {
        let Some(cs) = styles.get_mut(&diting_dom::NodeId(tr.nid as u32)) else {
            continue;
        };
        let elapsed = t - tr.start - tr.delay as f64;
        let p = if tr.duration <= 0.0 {
            if elapsed >= 0.0 {
                1.0
            } else {
                0.0
            }
        } else {
            ((elapsed / tr.duration as f64).clamp(0.0, 1.0)) as f32
        };
        let eased = tr.easing.map(p);
        let Some(v) = TransitionValue::lerp(tr.from, tr.to, eased) else {
            continue;
        };
        match (tr.property.as_str(), v) {
            ("opacity", TransitionValue::Opacity(o)) => cs.opacity = Some(o),
            ("color", TransitionValue::Color(c)) => {
                cs.color = Some(to_color(c));
            }
            ("background-color", TransitionValue::Color(c)) => {
                cs.background_color = Some(to_color(c));
            }
            ("transform", TransitionValue::Transform(m)) => {
                cs.transform = m;
            }
            ("left", TransitionValue::LengthPx(px)) => cs.left = Some(Length::Px(px)),
            ("top", TransitionValue::LengthPx(px)) => cs.top = Some(Length::Px(px)),
            ("right", TransitionValue::LengthPx(px)) => cs.right = Some(Length::Px(px)),
            ("bottom", TransitionValue::LengthPx(px)) => cs.bottom = Some(Length::Px(px)),
            ("width", TransitionValue::LengthPx(px)) => cs.width = Some(Length::Px(px)),
            ("height", TransitionValue::LengthPx(px)) => cs.height = Some(Length::Px(px)),
            _ => {}
        }
    }
}

fn to_color(c: [f32; 4]) -> Color {
    let ch = |x: f32| -> u8 { (x.round().clamp(0.0, 255.0)) as u8 };
    Color(ch(c[0]), ch(c[1]), ch(c[2]), ch(c[3]))
}

impl Easing {
    /// Map linear progress [0, 1] through the curve. `ease`-family curves
    /// stay monotone in x, so one Newton pass with a bisection fallback
    /// solves the parameter; a few iterations suffice at f32 precision.
    pub fn map(&self, p: f32) -> f32 {
        match *self {
            Easing::Linear => p,
            Easing::CubicBezier(x1, y1, x2, y2) => {
                let x = p.clamp(0.0, 1.0);
                let bezier = |t: f32, a: f32, b: f32| {
                    // Bernstein form of 3(1-t)^2 t a + 3(1-t) t^2 b + t^3
                    let u = 1.0 - t;
                    3.0 * u * u * t * a + 3.0 * u * t * t * b + t * t * t
                };
                let mut t = x;
                let mut solved = false;
                for _ in 0..8 {
                    let xt = bezier(t, x1, x2) - x;
                    if xt.abs() < 1e-5 {
                        solved = true;
                        break;
                    }
                    // derivative of the x component
                    let u = 1.0 - t;
                    let d = 3.0 * u * u * x1 + 6.0 * u * t * (x2 - x1) + 3.0 * t * t * (1.0 - x2);
                    if d.abs() < 1e-6 {
                        break;
                    }
                    t -= xt / d;
                }
                if !solved && !(0.0..=1.0).contains(&t) {
                    // Newton diverged (degenerate control points): bisect
                    let (mut lo, mut hi) = (0.0f32, 1.0f32);
                    for _ in 0..24 {
                        t = 0.5 * (lo + hi);
                        let xt = bezier(t, x1, x2);
                        if xt < x {
                            lo = t;
                        } else {
                            hi = t;
                        }
                    }
                }
                bezier(t.clamp(0.0, 1.0), y1, y2)
            }
            Easing::Steps(n, pos) => {
                let nf = n as f32;
                let mut k = (p.clamp(0.0, 1.0) * nf).floor();
                if matches!(pos, StepPos::Start | StepPos::JumpStart | StepPos::JumpBoth) {
                    k += 1.0;
                }
                let jumps = match pos {
                    StepPos::JumpBoth => nf + 1.0,
                    StepPos::JumpNone => (nf - 1.0).max(1.0),
                    _ => nf,
                };
                (k / jumps).clamp(0.0, 1.0)
            }
        }
    }
}

/// Split on whitespace at paren depth 0 so `cubic-bezier(.33, 1, .68, 1)`
/// stays one token.
pub(crate) fn paren_aware_tokens(v: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    for c in v.chars() {
        match c {
            '(' => {
                depth += 1;
                cur.push(c);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                cur.push(c);
            }
            _ if c.is_whitespace() && depth == 0 => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Length arithmetic for transform accumulation: same-unit adds fold, a
/// zero px collapses into the other side, and mixed px + percent fold into
/// `Length::Calc { percent, px }` so `translateX(-50%) translateX(20px)`
/// and `translate(calc(-50% + 20px), 0)` compose cleanly.
pub(crate) fn add_len(a: Length, b: Length) -> Option<Length> {
    let to_parts = |l: Length| -> Option<(f32, f32)> {
        match l {
            Length::Px(x) => Some((0.0, x)),
            Length::Percent(p) => Some((p, 0.0)),
            Length::Calc { percent, px } => Some((percent, px)),
            _ => None,
        }
    };
    let (p1, x1) = to_parts(a)?;
    let (p2, x2) = to_parts(b)?;
    let p = p1 + p2;
    let x = x1 + x2;
    Some(if p == 0.0 {
        Length::Px(x)
    } else if x == 0.0 {
        Length::Percent(p)
    } else {
        Length::Calc { percent: p, px: x }
    })
}

/// Scale a Length by a factor: px scales numerically, and a percent of the
/// box times the factor is the same percent scaled (w·f·s == Percent(f·s)).
pub(crate) fn mul_len(a: Length, s: f32) -> Length {
    match a {
        Length::Px(x) => Length::Px(x * s),
        Length::Percent(f) => Length::Percent(f * s),
        Length::Calc { percent, px } => Length::Calc {
            percent: percent * s,
            px: px * s,
        },
        other => other,
    }
}

/// Angle with explicit CSS unit (`deg`, `rad`, `turn`, `grad`, ASCII
/// case-insensitive). Rejects unitless values (including bare `"0"`).
pub(crate) fn parse_angle_unit_deg(s: &str) -> Option<f32> {
    let t = s.trim().to_ascii_lowercase();
    let (n, scale) = if let Some(n) = t.strip_suffix("deg") {
        (n, 1.0f32)
    } else if let Some(n) = t.strip_suffix("rad") {
        (n, 180.0 / std::f32::consts::PI)
    } else if let Some(n) = t.strip_suffix("turn") {
        (n, 360.0)
    } else {
        let n = t.strip_suffix("grad")?;
        (n, 0.9)
    };
    let deg = n.trim().css_f32()? * scale;
    deg.is_finite().then_some(deg)
}

/// Angle in CSS units: deg (the default suffix real sheets write), rad,
/// turn, grad, or bare `"0"`. Bare nonzero numbers are invalid CSS (Chrome rejects).
pub(crate) fn parse_angle_deg(s: &str) -> Option<f32> {
    if s.trim() == "0" {
        return Some(0.0);
    }
    parse_angle_unit_deg(s)
}

/// `translate: <x> [y [z]]` — CSS Transforms L2 individual property (#140).
/// Supports full font/viewport/calc lengths and optional 3rd `<length>` Z
/// component (projected to 2D).
pub(crate) fn parse_translate_prop(
    v: &str,
    fonts: &crate::geom::FontCtx,
) -> Option<(Length, Length)> {
    let v = v.trim();
    if v.eq_ignore_ascii_case("none") {
        return None;
    }
    let one = |s: &str| -> Option<Length> {
        let s = s.trim();
        if let Some(l) = crate::calc::eval_math_call(s, fonts) {
            return match l {
                Length::Px(px) if px.is_finite() => Some(Length::Px(px)),
                Length::Percent(p) if p.is_finite() => Some(Length::Percent(p)),
                Length::Calc { percent, px } if percent.is_finite() && px.is_finite() => {
                    Some(Length::Calc { percent, px })
                }
                _ => None,
            };
        }
        crate::geom::parse_css_length(s).and_then(|cl| match crate::geom::resolve_len(cl, fonts) {
            Length::Px(px) if px.is_finite() => Some(Length::Px(px)),
            Length::Percent(p) if p.is_finite() => Some(Length::Percent(p)),
            _ => None,
        })
    };
    let parts = paren_aware_tokens(v);
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let x = one(&parts[0])?;
    let y = if parts.len() >= 2 {
        one(&parts[1])?
    } else {
        Length::Px(0.0)
    };
    if parts.len() == 3 && !matches!(one(&parts[2]), Some(Length::Px(z)) if z == 0.0) {
        return None;
    }
    Some((x, y))
}

/// `rotate: <angle> | [z | 0 0 <nz>] <angle>` — Z-axis rotation in degrees.
pub(crate) fn parse_rotate_prop(v: &str) -> Option<f32> {
    let v = v.trim();
    if v.eq_ignore_ascii_case("none") {
        return None;
    }
    let parts: Vec<&str> = v.split_whitespace().collect();
    match parts.as_slice() {
        [ang] => parse_angle_deg(ang),
        [axis, ang] if axis.eq_ignore_ascii_case("z") => parse_angle_deg(ang),
        [ang, axis] if axis.eq_ignore_ascii_case("z") => parse_angle_deg(ang),
        [x, y, z, ang]
            if x.css_f32() == Some(0.0)
                && y.css_f32() == Some(0.0)
                && z.css_f32().is_some_and(|nz| nz.is_finite() && nz != 0.0) =>
        {
            let sign = if z.css_f32().unwrap_or(1.0) < 0.0 {
                -1.0
            } else {
                1.0
            };
            parse_angle_deg(ang).map(|d| d * sign)
        }
        _ => None,
    }
}

/// `scale: <x> [y [z]]` — supports `<number> | <percentage>` and optional 3rd
/// Z scale (projected to 2D).
pub(crate) fn parse_scale_prop(v: &str) -> Option<(f32, f32)> {
    let v = v.trim();
    if v.eq_ignore_ascii_case("none") {
        return None;
    }
    let num = |s: &str| -> Option<f32> {
        let s = s.trim();
        if let Some(pct) = s.strip_suffix('%') {
            return pct
                .trim()
                .css_f32()
                .filter(|n| n.is_finite())
                .map(|n| n / 100.0);
        }
        s.css_f32().filter(|n| n.is_finite())
    };
    let parts: Vec<&str> = v.split_whitespace().collect();
    match parts.as_slice() {
        [x] => {
            let s = num(x)?;
            Some((s, s))
        }
        [x, y] => Some((num(x)?, num(y)?)),
        [x, y, z] => {
            if (num(z)? - 1.0).abs() > 1e-6 {
                return None;
            }
            Some((num(x)?, num(y)?))
        }
        _ => None,
    }
}
