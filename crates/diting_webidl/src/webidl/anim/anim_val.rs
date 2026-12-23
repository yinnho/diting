//! Typed CSS value parsing, composition, transform math, and interpolation
//! for WAAPI and CSS Properties & Values 1 (split from `anim_interp_d2.rs`).

use std::f64::consts::PI;

#[derive(Clone, Debug)]
pub(crate) enum AnimVal {
    Length(f64),     // px
    Angle(f64),      // deg
    Time(f64),       // s
    Resolution(f64), // dppx
    Percentage(f64), // %
    Number(f64),
    Integer(f64),        // float during lerp/accumulate, round half-up on format
    LengthPct(f64, f64), // (pct, px)
    Color([f64; 4]),     // r, g, b in [0..255], a in [0..1]
    TransformFn(TfFunc),
    TransformList(Vec<TfFunc>),
    CommaList(Vec<AnimVal>),
    SpaceList(Vec<AnimVal>),
    Discrete(String),
}

#[derive(Clone, Debug)]
pub(crate) struct TfFunc {
    pub(super) name: String,
    pub(super) args: Vec<TfArg>,
}

#[derive(Clone, Debug)]
pub(crate) enum TfArg {
    Px(f64),
    Pct(f64),
    PxPct(f64, f64),
    Deg(f64),
    Num(f64),
}

fn fmt_num(x: f64) -> String {
    let x = if x.abs() < 1e-9 { 0.0 } else { x };
    let r = x.round();
    if (x - r).abs() < 1e-5 {
        format!("{}", r as i64)
    } else {
        let s = format!("{x:.6}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        if s == "-0" {
            "0".to_string()
        } else {
            s.to_string()
        }
    }
}

pub(crate) fn split_num_unit(s: &str) -> Option<(f64, &str)> {
    let s = s.trim();
    let b = s.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let d0 = i;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
    }
    let mut seen = i > d0;
    if i < b.len() && b[i] == b'.' {
        let f0 = i + 1;
        let mut j = f0;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > f0 {
            seen = true;
            i = j;
        }
    }
    if !seen {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        let e0 = j;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if j > e0 {
            i = j;
        }
    }
    let n = s[..i].parse::<f64>().ok()?;
    if !n.is_finite() {
        return None;
    }
    Some((n, &s[i..]))
}

pub(crate) fn split_top_commas(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (i, c) in s.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = (depth - 1).max(0),
            ',' if depth == 0 => {
                out.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(s[start..].trim());
    out
}

pub(crate) fn split_top_ws(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut start: Option<usize> = None;
    for (i, c) in s.char_indices() {
        match c {
            '(' => {
                depth += 1;
                if start.is_none() {
                    start = Some(i);
                }
            }
            ')' => depth = (depth - 1).max(0),
            c if depth == 0 && c.is_whitespace() => {
                if let Some(st) = start.take() {
                    out.push(&s[st..i]);
                }
            }
            _ => {
                if start.is_none() {
                    start = Some(i);
                }
            }
        }
    }
    if let Some(st) = start {
        out.push(&s[st..]);
    }
    out
}

pub(crate) fn parse_length_px(s: &str, fonts: &diting_css::FontCtx) -> Option<f64> {
    diting_css::eval_typed_dim(s, "<length>", fonts).map(|(px, _)| px)
}

fn parse_angle_deg(s: &str, fonts: &diting_css::FontCtx) -> Option<f64> {
    diting_css::eval_typed_dim(s, "<angle>", fonts).map(|(deg, _)| deg)
}

fn parse_time_s(s: &str, fonts: &diting_css::FontCtx) -> Option<f64> {
    diting_css::eval_typed_dim(s, "<time>", fonts).map(|(sec, _)| sec)
}

fn parse_res_dppx(s: &str, fonts: &diting_css::FontCtx) -> Option<f64> {
    diting_css::eval_typed_dim(s, "<resolution>", fonts).map(|(dppx, _)| dppx)
}

fn parse_lp(s: &str, fonts: &diting_css::FontCtx) -> Option<(f64, f64)> {
    diting_css::eval_typed_dim(s, "<length-percentage>", fonts).map(|(px, pct)| (pct, px))
}

pub(crate) fn parse_color_rgba(s: &str, cur_color: Option<[f64; 4]>) -> Option<[f64; 4]> {
    let t = s.trim();
    if t.eq_ignore_ascii_case("currentcolor") {
        return Some(cur_color.unwrap_or([0.0, 0.0, 0.0, 1.0]));
    }
    if t.eq_ignore_ascii_case("transparent") {
        return Some([0.0, 0.0, 0.0, 0.0]);
    }
    let low = t.to_ascii_lowercase();
    if low.starts_with("contrast-color(") && t.ends_with(')') {
        let inner = &t[15..t.len() - 1];
        let c = parse_color_rgba(inner, cur_color)?;
        let lin = |ch: f64| -> f64 {
            let v = (ch / 255.0).clamp(0.0, 1.0);
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        let lum = 0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2]);
        return Some(if lum > 0.179_128_784_747_792 {
            [0.0, 0.0, 0.0, 1.0]
        } else {
            [255.0, 255.0, 255.0, 1.0]
        });
    }
    let [r, g, b, a] = crate::webidl::cssom::css_color::parse_color_rgba8(t)?;
    Some([
        f64::from(r),
        f64::from(g),
        f64::from(b),
        f64::from(a) / 255.0,
    ])
}

fn parse_tf_fn(s: &str, fonts: &diting_css::FontCtx) -> Option<TfFunc> {
    let t = s.trim();
    if !t.ends_with(')') {
        return None;
    }
    let open = t.find('(')?;
    let name = t[..open].trim();
    if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let mut depth = 0i32;
    for (i, c) in t[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 && open + i != t.len() - 1 {
                    return None;
                }
            }
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    let inner = &t[open + 1..t.len() - 1];
    let parts = split_top_commas(inner);
    let mut args = Vec::with_capacity(parts.len());
    let low_name = name.to_ascii_lowercase();
    for (idx, p) in parts.into_iter().enumerate() {
        let p = p.trim();
        if p.is_empty() {
            return None;
        }
        let arg = if let Some((n, "")) = split_num_unit(p) {
            if n == 0.0 && (low_name.starts_with("translate") || low_name == "perspective") {
                TfArg::Px(0.0)
            } else if n == 0.0
                && (low_name == "rotate"
                    || low_name == "rotatex"
                    || low_name == "rotatey"
                    || low_name == "rotatez"
                    || (low_name == "rotate3d" && idx == 3)
                    || low_name.starts_with("skew"))
            {
                TfArg::Deg(0.0)
            } else {
                TfArg::Num(n)
            }
        } else if let Some(px) = parse_length_px(p, fonts) {
            TfArg::Px(px)
        } else if let Some((pc, "%")) = split_num_unit(p) {
            TfArg::Pct(pc)
        } else if let Some((pc, px)) = parse_lp(p, fonts) {
            if px == 0.0 {
                TfArg::Pct(pc)
            } else {
                TfArg::PxPct(pc, px)
            }
        } else if let Some(d) = parse_angle_deg(p, fonts) {
            TfArg::Deg(d)
        } else {
            let (n, _) = diting_css::eval_typed_dim(p, "<number>", fonts)?;
            TfArg::Num(n)
        };
        args.push(arg);
    }
    Some(TfFunc {
        name: name.to_string(),
        args,
    })
}

pub(crate) fn parse_atom_for_type(
    ty: &str,
    v: &str,
    cur_color: Option<[f64; 4]>,
    fonts: &diting_css::FontCtx,
) -> Option<AnimVal> {
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    match ty {
        "length" => parse_length_px(v, fonts).map(AnimVal::Length),
        "angle" => parse_angle_deg(v, fonts).map(AnimVal::Angle),
        "time" => parse_time_s(v, fonts).map(AnimVal::Time),
        "resolution" => parse_res_dppx(v, fonts).map(AnimVal::Resolution),
        "percentage" => diting_css::eval_typed_dim(v, "<percentage>", fonts)
            .map(|(_, pct)| AnimVal::Percentage(pct)),
        "number" => {
            diting_css::eval_typed_dim(v, "<number>", fonts).map(|(n, _)| AnimVal::Number(n))
        }
        "integer" => {
            diting_css::eval_typed_dim(v, "<integer>", fonts).map(|(n, _)| AnimVal::Integer(n))
        }
        "length-percentage" => parse_lp(v, fonts).map(|(p, l)| AnimVal::LengthPct(p, l)),
        "color" => parse_color_rgba(v, cur_color).map(AnimVal::Color),
        "transform-function" => parse_tf_fn(v, fonts).map(AnimVal::TransformFn),
        "transform-list" => {
            let items = split_top_ws(v);
            if items.is_empty() {
                return None;
            }
            let fns: Option<Vec<TfFunc>> =
                items.into_iter().map(|it| parse_tf_fn(it, fonts)).collect();
            fns.map(AnimVal::TransformList)
        }
        "custom-ident" => {
            let ok = !v.is_empty()
                && !v.contains(char::is_whitespace)
                && !matches!(
                    v.to_ascii_lowercase().as_str(),
                    "initial" | "inherit" | "unset" | "revert" | "revert-layer"
                );
            ok.then(|| AnimVal::Discrete(v.to_string()))
        }
        "url" => {
            (v.len() >= 5 && v.as_bytes()[..4].eq_ignore_ascii_case(b"url(") && v.ends_with(')'))
                .then(|| {
                    let inner = v[4..v.len() - 1].trim().trim_matches(['"', '\'']);
                    AnimVal::Discrete(format!("url(\"{inner}\")"))
                })
        }
        "image" => {
            let l = v.to_ascii_lowercase();
            if l.starts_with("url(") && v.ends_with(')') {
                let inner = v[4..v.len() - 1].trim().trim_matches(['"', '\'']);
                return Some(AnimVal::Discrete(format!("url(\"{inner}\")")));
            }
            (v.ends_with(')')
                && (l.starts_with("image-set(")
                    || l.contains("-gradient(")
                    || l.starts_with("cross-fade(")))
            .then(|| AnimVal::Discrete(v.to_string()))
        }
        _ => None,
    }
}

pub(crate) fn parse_for_syntax(
    syntax: &str,
    raw: &str,
    cur_color: Option<[f64; 4]>,
    fonts: &diting_css::FontCtx,
) -> Option<AnimVal> {
    let v = raw.trim();
    if syntax.trim() == "*" {
        return Some(AnimVal::Discrete(v.to_string()));
    }
    if v.is_empty() || v.to_ascii_lowercase().contains("var(") {
        return None;
    }
    for part in syntax.split('|') {
        let p = part.trim();
        if let Some(body) = p.strip_prefix('<') {
            if let Some(ty) = body.strip_suffix('>') {
                if let Some(val) = parse_atom_for_type(ty, v, cur_color, fonts) {
                    return Some(val);
                }
            } else if let Some(ty) = body.strip_suffix(">#") {
                let items = split_top_commas(v);
                if !items.is_empty() {
                    let parsed: Option<Vec<AnimVal>> = items
                        .into_iter()
                        .map(|it| parse_atom_for_type(ty, it, cur_color, fonts))
                        .collect();
                    if let Some(list) = parsed {
                        return Some(AnimVal::CommaList(list));
                    }
                }
            } else if let Some(ty) = body.strip_suffix(">+") {
                let items = split_top_ws(v);
                if !items.is_empty() {
                    let parsed: Option<Vec<AnimVal>> = items
                        .into_iter()
                        .map(|it| parse_atom_for_type(ty, it, cur_color, fonts))
                        .collect();
                    if let Some(list) = parsed {
                        return Some(AnimVal::SpaceList(list));
                    }
                }
            }
        } else if v == p {
            return Some(AnimVal::Discrete(p.to_string()));
        }
    }
    None
}

// ============================================================================
// Transform 2D matrix fallback & identity helpers
// ============================================================================

fn tf_identity_like(f: &TfFunc) -> TfFunc {
    let low = f.name.to_ascii_lowercase();
    let is_scale = matches!(
        low.as_str(),
        "scale" | "scalex" | "scaley" | "scalez" | "scale3d"
    );
    let args = f
        .args
        .iter()
        .map(|a| match a {
            TfArg::Px(_) => TfArg::Px(0.0),
            TfArg::Pct(_) => TfArg::Pct(0.0),
            TfArg::PxPct(_, _) => TfArg::PxPct(0.0, 0.0),
            TfArg::Deg(_) => TfArg::Deg(0.0),
            TfArg::Num(_) => TfArg::Num(if is_scale { 1.0 } else { 0.0 }),
        })
        .collect();
    TfFunc {
        name: f.name.clone(),
        args,
    }
}

fn tf_arg_add(a: &TfArg, b: &TfArg, is_scale: bool, accumulate: bool) -> Option<TfArg> {
    let bias = if is_scale && accumulate { 1.0 } else { 0.0 };
    match (a, b) {
        (TfArg::Px(x), TfArg::Px(y)) => Some(TfArg::Px(x + y)),
        (TfArg::Pct(x), TfArg::Pct(y)) => Some(TfArg::Pct(x + y)),
        (TfArg::Px(x), TfArg::Pct(y)) => Some(TfArg::PxPct(*y, *x)),
        (TfArg::Pct(x), TfArg::Px(y)) => Some(TfArg::PxPct(*x, *y)),
        (TfArg::PxPct(p1, l1), TfArg::PxPct(p2, l2)) => Some(TfArg::PxPct(p1 + p2, l1 + l2)),
        (TfArg::PxPct(p1, l1), TfArg::Px(l2)) => Some(TfArg::PxPct(*p1, l1 + l2)),
        (TfArg::Px(l1), TfArg::PxPct(p2, l2)) => Some(TfArg::PxPct(*p2, l1 + l2)),
        (TfArg::PxPct(p1, l1), TfArg::Pct(p2)) => Some(TfArg::PxPct(p1 + p2, *l1)),
        (TfArg::Pct(p1), TfArg::PxPct(p2, l2)) => Some(TfArg::PxPct(p1 + p2, *l2)),
        (TfArg::Deg(x), TfArg::Deg(y)) => Some(TfArg::Deg(x + y)),
        (TfArg::Num(x), TfArg::Num(y)) => Some(TfArg::Num(x + y - bias)),
        _ => None,
    }
}

fn tf_arg_lerp(a: &TfArg, b: &TfArg, p: f64) -> Option<TfArg> {
    match (a, b) {
        (TfArg::Px(x), TfArg::Px(y)) => Some(TfArg::Px(x + (y - x) * p)),
        (TfArg::Pct(x), TfArg::Pct(y)) => Some(TfArg::Pct(x + (y - x) * p)),
        (TfArg::Px(x), TfArg::Pct(y)) => Some(TfArg::PxPct(y * p, x * (1.0 - p))),
        (TfArg::Pct(x), TfArg::Px(y)) => Some(TfArg::PxPct(x * (1.0 - p), y * p)),
        (TfArg::PxPct(p1, l1), TfArg::PxPct(p2, l2)) => {
            Some(TfArg::PxPct(p1 + (p2 - p1) * p, l1 + (l2 - l1) * p))
        }
        (TfArg::PxPct(p1, l1), TfArg::Px(l2)) => {
            Some(TfArg::PxPct(p1 * (1.0 - p), l1 + (l2 - l1) * p))
        }
        (TfArg::Px(l1), TfArg::PxPct(p2, l2)) => Some(TfArg::PxPct(p2 * p, l1 + (l2 - l1) * p)),
        (TfArg::PxPct(p1, l1), TfArg::Pct(p2)) => {
            Some(TfArg::PxPct(p1 + (p2 - p1) * p, l1 * (1.0 - p)))
        }
        (TfArg::Pct(p1), TfArg::PxPct(p2, l2)) => Some(TfArg::PxPct(p1 + (p2 - p1) * p, l2 * p)),
        (TfArg::Deg(x), TfArg::Deg(y)) => Some(TfArg::Deg(x + (y - x) * p)),
        (TfArg::Num(x), TfArg::Num(y)) => Some(TfArg::Num(x + (y - x) * p)),
        _ => None,
    }
}

fn tf_fn_to_mat2d(f: &TfFunc) -> Option<[f64; 6]> {
    let low = f.name.to_ascii_lowercase();
    let px = |i: usize| -> Option<f64> {
        match f.args.get(i)? {
            TfArg::Px(v) => Some(*v),
            TfArg::Num(v) if *v == 0.0 => Some(0.0),
            _ => None,
        }
    };
    let num = |i: usize| -> Option<f64> {
        match f.args.get(i)? {
            TfArg::Num(v) => Some(*v),
            _ => None,
        }
    };
    let deg = |i: usize| -> Option<f64> {
        match f.args.get(i)? {
            TfArg::Deg(v) => Some(*v),
            TfArg::Num(v) if *v == 0.0 => Some(0.0),
            _ => None,
        }
    };
    match low.as_str() {
        "translatex" => Some([1.0, 0.0, 0.0, 1.0, px(0)?, 0.0]),
        "translatey" => Some([1.0, 0.0, 0.0, 1.0, 0.0, px(0)?]),
        "translate" => Some([1.0, 0.0, 0.0, 1.0, px(0)?, px(1).unwrap_or(0.0)]),
        "scalex" => Some([num(0)?, 0.0, 0.0, 1.0, 0.0, 0.0]),
        "scaley" => Some([1.0, 0.0, 0.0, num(0)?, 0.0, 0.0]),
        "scale" => {
            let sx = num(0)?;
            let sy = num(1).unwrap_or(sx);
            Some([sx, 0.0, 0.0, sy, 0.0, 0.0])
        }
        "rotate" | "rotatez" => {
            let rad = deg(0)? * PI / 180.0;
            let (s, c) = rad.sin_cos();
            Some([c, s, -s, c, 0.0, 0.0])
        }
        "skewx" => {
            let rad = deg(0)? * PI / 180.0;
            Some([1.0, 0.0, rad.tan(), 1.0, 0.0, 0.0])
        }
        "skewy" => {
            let rad = deg(0)? * PI / 180.0;
            Some([1.0, rad.tan(), 0.0, 1.0, 0.0, 0.0])
        }
        "matrix" if f.args.len() == 6 => {
            Some([num(0)?, num(1)?, num(2)?, num(3)?, num(4)?, num(5)?])
        }
        _ => None,
    }
}

fn mat_mul(m1: [f64; 6], m2: [f64; 6]) -> [f64; 6] {
    [
        m1[0] * m2[0] + m1[2] * m2[1],
        m1[1] * m2[0] + m1[3] * m2[1],
        m1[0] * m2[2] + m1[2] * m2[3],
        m1[1] * m2[2] + m1[3] * m2[3],
        m1[0] * m2[4] + m1[2] * m2[5] + m1[4],
        m1[1] * m2[4] + m1[3] * m2[5] + m1[5],
    ]
}

fn list_to_mat2d(list: &[TfFunc]) -> Option<[f64; 6]> {
    let mut acc = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    for f in list {
        acc = mat_mul(acc, tf_fn_to_mat2d(f)?);
    }
    Some(acc)
}

fn lerp_mat2d(a: [f64; 6], b: [f64; 6], p: f64) -> TfFunc {
    let decomp = |m: [f64; 6]| -> (f64, f64, f64, f64, f64, f64) {
        let mut r0x = m[0];
        let mut r0y = m[1];
        let mut r1x = m[2];
        let mut r1y = m[3];
        let mut sx = (r0x * r0x + r0y * r0y).sqrt();
        if sx > 1e-12 {
            r0x /= sx;
            r0y /= sx;
        }
        let mut skew = r0x * r1x + r0y * r1y;
        r1x -= r0x * skew;
        r1y -= r0y * skew;
        let sy = (r1x * r1x + r1y * r1y).sqrt();
        if sy > 1e-12 {
            r1x /= sy;
            r1y /= sy;
            skew /= sy;
        }
        if r0x * r1y - r0y * r1x < 0.0 {
            sx = -sx;
            r0x = -r0x;
            r0y = -r0y;
        }
        let angle = if r0x < 0.0 && r0y.abs() < 1e-9 {
            -PI
        } else {
            r0y.atan2(r0x)
        };
        (m[4], m[5], sx, sy, skew, angle)
    };
    let (tx0, ty0, sx0, sy0, sk0, a0) = decomp(a);
    let (tx1, ty1, sx1, sy1, sk1, a1) = decomp(b);
    let tx = tx0 + (tx1 - tx0) * p;
    let ty = ty0 + (ty1 - ty0) * p;
    let sx = sx0 + (sx1 - sx0) * p;
    let sy = sy0 + (sy1 - sy0) * p;
    let sk = sk0 + (sk1 - sk0) * p;
    let ang = a0 + (a1 - a0) * p;
    let (s, c) = ang.sin_cos();
    let m_rot = [c, s, -s, c, tx, ty];
    let m_sk = [1.0, 0.0, sk, 1.0, 0.0, 0.0];
    let m_sc = [sx, 0.0, 0.0, sy, 0.0, 0.0];
    let m = mat_mul(mat_mul(m_rot, m_sk), m_sc);
    TfFunc {
        name: "matrix".to_string(),
        args: m.into_iter().map(TfArg::Num).collect(),
    }
}

fn tf_fn_lerp(a: &TfFunc, b: &TfFunc, p: f64) -> Option<TfFunc> {
    if a.name.eq_ignore_ascii_case(&b.name) && a.args.len() == b.args.len() {
        let args: Option<Vec<TfArg>> = a
            .args
            .iter()
            .zip(b.args.iter())
            .map(|(x, y)| tf_arg_lerp(x, y, p))
            .collect();
        if let Some(args) = args {
            return Some(TfFunc {
                name: a.name.clone(),
                args,
            });
        }
    }
    if let (Some(ma), Some(mb)) = (tf_fn_to_mat2d(a), tf_fn_to_mat2d(b)) {
        return Some(lerp_mat2d(ma, mb, p));
    }
    let ma = super::anim_mat3d::tf_fn_to_mat4(a)?;
    let mb = super::anim_mat3d::tf_fn_to_mat4(b)?;
    super::anim_mat3d::lerp_mat4(ma, mb, p)
}

fn tf_fn_compose(base: &TfFunc, over: &TfFunc, accumulate: bool) -> Option<TfFunc> {
    if !base.name.eq_ignore_ascii_case(&over.name) || base.args.len() != over.args.len() {
        return None;
    }
    let low = base.name.to_ascii_lowercase();
    let is_scale = matches!(
        low.as_str(),
        "scale" | "scalex" | "scaley" | "scalez" | "scale3d"
    );
    let args: Option<Vec<TfArg>> = base
        .args
        .iter()
        .zip(over.args.iter())
        .map(|(x, y)| tf_arg_add(x, y, is_scale, accumulate))
        .collect();
    args.map(|args| TfFunc {
        name: base.name.clone(),
        args,
    })
}

fn tf_list_lerp(a: &[TfFunc], b: &[TfFunc], p: f64) -> Option<Vec<TfFunc>> {
    if (p == 0.0 && a.is_empty()) || (p == 1.0 && b.is_empty()) {
        return Some(Vec::new());
    }
    let min_len = a.len().min(b.len());
    let prefix_ok = (0..min_len)
        .all(|i| a[i].name.eq_ignore_ascii_case(&b[i].name) && a[i].args.len() == b[i].args.len());
    if prefix_ok {
        let max_len = a.len().max(b.len());
        let mut out = Vec::with_capacity(max_len);
        let mut ok = true;
        for i in 0..max_len {
            let fa = a.get(i).cloned().unwrap_or_else(|| tf_identity_like(&b[i]));
            let fb = b.get(i).cloned().unwrap_or_else(|| tf_identity_like(&a[i]));
            match tf_fn_lerp(&fa, &fb, p) {
                Some(f) => out.push(f),
                None => {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            return Some(out);
        }
    }
    if let (Some(ma), Some(mb)) = (list_to_mat2d(a), list_to_mat2d(b)) {
        return Some(vec![lerp_mat2d(ma, mb, p)]);
    }
    let ma = super::anim_mat3d::list_to_mat4(a)?;
    let mb = super::anim_mat3d::list_to_mat4(b)?;
    Some(vec![super::anim_mat3d::lerp_mat4(ma, mb, p)?])
}

// ============================================================================
// Core AnimVal operations: compose (add / accumulate), lerp, format
// ============================================================================

pub(crate) fn anim_compose(base: &AnimVal, over: &AnimVal, is_add: bool) -> AnimVal {
    match (base, over) {
        (AnimVal::Length(a), AnimVal::Length(b)) => AnimVal::Length(a + b),
        (AnimVal::Angle(a), AnimVal::Angle(b)) => AnimVal::Angle(a + b),
        (AnimVal::Time(a), AnimVal::Time(b)) => AnimVal::Time(a + b),
        (AnimVal::Resolution(a), AnimVal::Resolution(b)) => AnimVal::Resolution(a + b),
        (AnimVal::Percentage(a), AnimVal::Percentage(b)) => AnimVal::Percentage(a + b),
        (AnimVal::Number(a), AnimVal::Number(b)) => AnimVal::Number(a + b),
        (AnimVal::Integer(a), AnimVal::Integer(b)) => AnimVal::Integer(a + b),
        (AnimVal::LengthPct(p1, l1), AnimVal::LengthPct(p2, l2)) => {
            AnimVal::LengthPct(p1 + p2, l1 + l2)
        }
        (AnimVal::Color(a), AnimVal::Color(b)) => {
            AnimVal::Color([a[0] + b[0], a[1] + b[1], a[2] + b[2], a[3] + b[3]])
        }
        (AnimVal::TransformFn(a), AnimVal::TransformFn(b)) => tf_fn_compose(a, b, true)
            .map(AnimVal::TransformFn)
            .unwrap_or_else(|| over.clone()),
        (AnimVal::TransformList(a), AnimVal::TransformList(b)) => {
            if is_add {
                let mut v = a.clone();
                v.extend(b.iter().cloned());
                AnimVal::TransformList(v)
            } else if a.len() == b.len() {
                let acc: Option<Vec<TfFunc>> = a
                    .iter()
                    .zip(b.iter())
                    .map(|(x, y)| tf_fn_compose(x, y, true))
                    .collect();
                acc.map(AnimVal::TransformList)
                    .unwrap_or_else(|| over.clone())
            } else {
                over.clone()
            }
        }
        (AnimVal::CommaList(a), AnimVal::CommaList(b)) if a.len() == b.len() => AnimVal::CommaList(
            a.iter()
                .zip(b.iter())
                .map(|(x, y)| anim_compose(x, y, is_add))
                .collect(),
        ),
        (AnimVal::SpaceList(a), AnimVal::SpaceList(b)) if a.len() == b.len() => AnimVal::SpaceList(
            a.iter()
                .zip(b.iter())
                .map(|(x, y)| anim_compose(x, y, is_add))
                .collect(),
        ),
        _ => over.clone(),
    }
}

pub(crate) fn anim_accumulate_iters(base: &AnimVal, end_kf: &AnimVal, iters: u32) -> AnimVal {
    let mut cur = base.clone();
    for _ in 0..iters {
        cur = anim_compose(end_kf, &cur, false);
    }
    cur
}

pub(crate) fn can_smooth_lerp(a: &AnimVal, b: &AnimVal) -> bool {
    match (a, b) {
        (AnimVal::Length(_), AnimVal::Length(_))
        | (AnimVal::Angle(_), AnimVal::Angle(_))
        | (AnimVal::Time(_), AnimVal::Time(_))
        | (AnimVal::Resolution(_), AnimVal::Resolution(_))
        | (AnimVal::Percentage(_), AnimVal::Percentage(_))
        | (AnimVal::Number(_), AnimVal::Number(_))
        | (AnimVal::Integer(_), AnimVal::Integer(_))
        | (AnimVal::LengthPct(_, _), AnimVal::LengthPct(_, _))
        | (AnimVal::Color(_), AnimVal::Color(_)) => true,
        (AnimVal::TransformFn(x), AnimVal::TransformFn(y)) => tf_fn_lerp(x, y, 0.5).is_some(),
        (AnimVal::TransformList(x), AnimVal::TransformList(y)) => tf_list_lerp(x, y, 0.5).is_some(),
        (AnimVal::CommaList(x), AnimVal::CommaList(y))
        | (AnimVal::SpaceList(x), AnimVal::SpaceList(y)) => {
            x.len() == y.len()
                && !x.is_empty()
                && x.iter().zip(y.iter()).all(|(u, v)| can_smooth_lerp(u, v))
        }
        _ => false,
    }
}

pub(crate) fn anim_lerp(a: &AnimVal, b: &AnimVal, p: f64) -> AnimVal {
    match (a, b) {
        (AnimVal::Length(x), AnimVal::Length(y)) => AnimVal::Length(x + (y - x) * p),
        (AnimVal::Angle(x), AnimVal::Angle(y)) => AnimVal::Angle(x + (y - x) * p),
        (AnimVal::Time(x), AnimVal::Time(y)) => AnimVal::Time(x + (y - x) * p),
        (AnimVal::Resolution(x), AnimVal::Resolution(y)) => AnimVal::Resolution(x + (y - x) * p),
        (AnimVal::Percentage(x), AnimVal::Percentage(y)) => AnimVal::Percentage(x + (y - x) * p),
        (AnimVal::Number(x), AnimVal::Number(y)) => AnimVal::Number(x + (y - x) * p),
        (AnimVal::Integer(x), AnimVal::Integer(y)) => AnimVal::Integer(x + (y - x) * p),
        (AnimVal::LengthPct(p1, l1), AnimVal::LengthPct(p2, l2)) => {
            AnimVal::LengthPct(p1 + (p2 - p1) * p, l1 + (l2 - l1) * p)
        }
        (AnimVal::Color(x), AnimVal::Color(y)) => AnimVal::Color([
            x[0] + (y[0] - x[0]) * p,
            x[1] + (y[1] - x[1]) * p,
            x[2] + (y[2] - x[2]) * p,
            x[3] + (y[3] - x[3]) * p,
        ]),
        (AnimVal::TransformFn(x), AnimVal::TransformFn(y)) => tf_fn_lerp(x, y, p)
            .map(AnimVal::TransformFn)
            .unwrap_or_else(|| if p < 0.5 { a.clone() } else { b.clone() }),
        (AnimVal::TransformList(x), AnimVal::TransformList(y)) => tf_list_lerp(x, y, p)
            .map(AnimVal::TransformList)
            .unwrap_or_else(|| if p < 0.5 { a.clone() } else { b.clone() }),
        (AnimVal::CommaList(x), AnimVal::CommaList(y)) if x.len() == y.len() => {
            if can_smooth_lerp(a, b) {
                AnimVal::CommaList(
                    x.iter()
                        .zip(y.iter())
                        .map(|(u, v)| anim_lerp(u, v, p))
                        .collect(),
                )
            } else if p < 0.5 {
                a.clone()
            } else {
                b.clone()
            }
        }
        (AnimVal::SpaceList(x), AnimVal::SpaceList(y)) if x.len() == y.len() => {
            if can_smooth_lerp(a, b) {
                AnimVal::SpaceList(
                    x.iter()
                        .zip(y.iter())
                        .map(|(u, v)| anim_lerp(u, v, p))
                        .collect(),
                )
            } else if p < 0.5 {
                a.clone()
            } else {
                b.clone()
            }
        }
        _ => {
            if p < 0.5 {
                a.clone()
            } else {
                b.clone()
            }
        }
    }
}

fn format_tf_fn(f: &TfFunc) -> String {
    let args: Vec<String> = f
        .args
        .iter()
        .map(|a| match a {
            TfArg::Px(v) => format!("{}px", fmt_num(*v)),
            TfArg::Pct(v) => format!("{}%", fmt_num(*v)),
            TfArg::PxPct(pc, px) => {
                if pc.abs() < 1e-9 {
                    format!("{}px", fmt_num(*px))
                } else if px.abs() < 1e-9 {
                    format!("{}%", fmt_num(*pc))
                } else {
                    format!("calc({}% + {}px)", fmt_num(*pc), fmt_num(*px))
                }
            }
            TfArg::Deg(v) => format!("{}deg", fmt_num(*v)),
            TfArg::Num(v) => fmt_num(*v),
        })
        .collect();
    format!("{}({})", f.name, args.join(", "))
}

pub(crate) fn format_anim_val(v: &AnimVal) -> String {
    match v {
        AnimVal::Length(x) => format!("{}px", fmt_num(*x)),
        AnimVal::Angle(x) => format!("{}deg", fmt_num(*x)),
        AnimVal::Time(x) => format!("{}s", fmt_num(*x)),
        AnimVal::Resolution(x) => format!("{}dppx", fmt_num(*x)),
        AnimVal::Percentage(x) => format!("{}%", fmt_num(*x)),
        AnimVal::Number(x) => fmt_num(*x),
        AnimVal::Integer(x) => format!("{}", (x + 0.5).floor() as i64),
        AnimVal::LengthPct(pc, px) => {
            if pc.abs() < 1e-9 {
                format!("{}px", fmt_num(*px))
            } else if px.abs() < 1e-9 {
                format!("{}%", fmt_num(*pc))
            } else {
                format!("calc({}% + {}px)", fmt_num(*pc), fmt_num(*px))
            }
        }
        AnimVal::Color(c) => {
            let r = c[0].round().clamp(0.0, 255.0) as u8;
            let g = c[1].round().clamp(0.0, 255.0) as u8;
            let b = c[2].round().clamp(0.0, 255.0) as u8;
            let a = c[3].clamp(0.0, 1.0);
            if (a - 1.0).abs() < 1e-4 {
                format!("rgb({r}, {g}, {b})")
            } else if a < 1e-4 {
                format!("rgba({r}, {g}, {b}, 0)")
            } else {
                format!("rgba({r}, {g}, {b}, {})", fmt_num(a))
            }
        }
        AnimVal::TransformFn(f) => format_tf_fn(f),
        AnimVal::TransformList(list) => list.iter().map(format_tf_fn).collect::<Vec<_>>().join(" "),
        AnimVal::CommaList(list) => list
            .iter()
            .map(format_anim_val)
            .collect::<Vec<_>>()
            .join(", "),
        AnimVal::SpaceList(list) => list
            .iter()
            .map(format_anim_val)
            .collect::<Vec<_>>()
            .join(" "),
        AnimVal::Discrete(s) => s.clone(),
    }
}

/// Format an interpolated `AnimVal` for `getComputedStyle(el)`.
///
/// CSS Transforms 1 §6: the resolved value of the standard `transform` property
/// serializes as `"none"` when empty and as `matrix(a, b, c, d, tx, ty)` when
/// convertible to a 2D affine matrix. Registered custom properties (`--*` with
/// `<transform-list>` / `<transform-function>`) keep function syntax.
pub(crate) fn format_computed_anim_val(prop: &str, v: &AnimVal) -> String {
    if prop == "transform" {
        let fmt_mat4 = |m: super::anim_mat3d::Mat4| -> String {
            if super::anim_mat3d::is_mat4_2d(&m) {
                format!(
                    "matrix({}, {}, {}, {}, {}, {})",
                    fmt_num(m[0]),
                    fmt_num(m[1]),
                    fmt_num(m[4]),
                    fmt_num(m[5]),
                    fmt_num(m[12]),
                    fmt_num(m[13]),
                )
            } else {
                let parts: Vec<String> = m.iter().map(|&v| fmt_num(v)).collect();
                format!("matrix3d({})", parts.join(", "))
            }
        };
        match v {
            AnimVal::TransformList(list) if list.is_empty() => return "none".to_string(),
            AnimVal::TransformList(list) => {
                if let Some([a, b, c, d, tx, ty]) = list_to_mat2d(list) {
                    return format!(
                        "matrix({}, {}, {}, {}, {}, {})",
                        fmt_num(a),
                        fmt_num(b),
                        fmt_num(c),
                        fmt_num(d),
                        fmt_num(tx),
                        fmt_num(ty),
                    );
                }
                if let Some(m4) = super::anim_mat3d::list_to_mat4(list) {
                    return fmt_mat4(m4);
                }
            }
            AnimVal::TransformFn(f) => {
                if let Some([a, b, c, d, tx, ty]) = tf_fn_to_mat2d(f) {
                    return format!(
                        "matrix({}, {}, {}, {}, {}, {})",
                        fmt_num(a),
                        fmt_num(b),
                        fmt_num(c),
                        fmt_num(d),
                        fmt_num(tx),
                        fmt_num(ty),
                    );
                }
                if let Some(m4) = super::anim_mat3d::tf_fn_to_mat4(f) {
                    return fmt_mat4(m4);
                }
            }
            _ => {}
        }
    }
    format_anim_val(v)
}

// ============================================================================
// WAAPI sampling for getComputedStyle
// ============================================================================
