//! Computed-value normalization and syntax matching for registered custom
//! properties (`@property` / `CSS.registerProperty`, CSS Properties & Values 1).

use super::props::{is_css_wide, is_ident, split_num, Alt};
use super::{Color, FontCtx};

#[derive(Clone, Copy, PartialEq, Eq)]
enum DimKind {
    Number,
    Integer,
    Percentage,
    Length,
    LengthPercentage,
    Angle,
    Time,
    Resolution,
    Auto,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ValUnit {
    Number,
    Px,
    Pct,
    PxPct,
    Deg,
    Sec,
    Dppx,
}

#[derive(Clone, Copy)]
struct DimVal {
    unit: ValUnit,
    val: f64,
    pct: f64,
}

fn fmt_num(x: f64) -> String {
    let x = if x.abs() < 1e-9 { 0.0 } else { x };
    let rounded = x.round();
    if (x - rounded).abs() < 1e-5 {
        format!("{}", rounded as i64)
    } else {
        let s = format!("{x:.4}");
        let s = s.trim_end_matches('0').trim_end_matches('.');
        s.to_string()
    }
}

fn format_color(c: Color) -> String {
    if c.3 == 255 {
        format!("rgb({}, {}, {})", c.0, c.1, c.2)
    } else if c.3 == 0 {
        format!("rgba({}, {}, {}, 0)", c.0, c.1, c.2)
    } else {
        let a = (c.3 as f64) / 255.0;
        format!("rgba({}, {}, {}, {})", c.0, c.1, c.2, fmt_num(a))
    }
}

fn parse_unit_atom(s: &str, kind: DimKind, fonts: &FontCtx) -> Option<DimVal> {
    let s = s.trim();
    let (num_s, unit_s) = split_num(s)?;
    let n: f64 = num_s.parse().ok()?;
    if !n.is_finite() {
        return None;
    }
    let u = unit_s.to_ascii_lowercase();
    if u.is_empty() {
        if matches!(
            kind,
            DimKind::Length | DimKind::LengthPercentage | DimKind::Angle | DimKind::Time
        ) && n == 0.0
        {
            let unit = match kind {
                DimKind::Angle => ValUnit::Deg,
                DimKind::Time => ValUnit::Sec,
                _ => ValUnit::Px,
            };
            return Some(DimVal {
                unit,
                val: 0.0,
                pct: 0.0,
            });
        }
        if kind == DimKind::Integer && num_s.contains(['.', 'e', 'E']) {
            return None;
        }
        return Some(DimVal {
            unit: ValUnit::Number,
            val: n,
            pct: 0.0,
        });
    }
    if u == "%" {
        return Some(DimVal {
            unit: ValUnit::Pct,
            val: 0.0,
            pct: n,
        });
    }
    let len_px = match u.as_str() {
        "px" => Some(n),
        "in" => Some(n * 96.0),
        "cm" => Some(n * (96.0 / 2.54)),
        "mm" => Some(n * (96.0 / 25.4)),
        "q" => Some(n * (96.0 / 101.6)),
        "pt" => Some(n * (96.0 / 72.0)),
        "pc" => Some(n * 16.0),
        "em" => Some(n * fonts.own as f64),
        "rem" => Some(n * fonts.root as f64),
        "ex" | "ch" => Some(n * fonts.own as f64 * 0.5),
        "rex" | "rch" => Some(n * fonts.root as f64 * 0.5),
        "lh" => Some(n * fonts.own as f64 * 1.2),
        "rlh" => Some(n * fonts.root as f64 * 1.2),
        "vw" | "svw" | "lvw" | "dvw" | "vi" | "svi" | "lvi" | "dvi" => {
            Some(n * fonts.viewport_w as f64 / 100.0)
        }
        "vh" | "svh" | "lvh" | "dvh" | "vb" | "svb" | "lvb" | "dvb" => {
            Some(n * fonts.viewport_h as f64 / 100.0)
        }
        "vmin" | "svmin" | "lvmin" | "dvmin" => {
            Some(n * fonts.viewport_w.min(fonts.viewport_h) as f64 / 100.0)
        }
        "vmax" | "svmax" | "lvmax" | "dvmax" => {
            Some(n * fonts.viewport_w.max(fonts.viewport_h) as f64 / 100.0)
        }
        _ => None,
    };
    if let Some(px) = len_px {
        return Some(DimVal {
            unit: ValUnit::Px,
            val: px,
            pct: 0.0,
        });
    }
    let deg = match u.as_str() {
        "deg" => Some(n),
        "grad" => Some(n * 0.9),
        "rad" => Some(n * (180.0 / std::f64::consts::PI)),
        "turn" => Some(n * 360.0),
        _ => None,
    };
    if let Some(d) = deg {
        return Some(DimVal {
            unit: ValUnit::Deg,
            val: d,
            pct: 0.0,
        });
    }
    let sec = match u.as_str() {
        "s" => Some(n),
        "ms" => Some(n / 1000.0),
        _ => None,
    };
    if let Some(sv) = sec {
        return Some(DimVal {
            unit: ValUnit::Sec,
            val: sv,
            pct: 0.0,
        });
    }
    let dppx = match u.as_str() {
        "dppx" | "x" => Some(n),
        "dpi" => Some(n / 96.0),
        "dpcm" => Some(n * (2.54 / 96.0)),
        _ => None,
    };
    if let Some(dv) = dppx {
        return Some(DimVal {
            unit: ValUnit::Dppx,
            val: dv,
            pct: 0.0,
        });
    }
    None
}

/// Nesting cap for parenthesised / functional sub-expressions in registered
/// custom property `calc()`/`min()`/`max()`/`clamp()` values.
const MAX_EXPR_DEPTH: u32 = 32;

struct ExprParser<'a> {
    src: &'a str,
    pos: usize,
    fonts: &'a FontCtx,
    depth: u32,
}

impl<'a> ExprParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.src.len() && self.src.as_bytes()[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.src.as_bytes().get(self.pos).copied()
    }

    fn parse_add(&mut self) -> Option<DimVal> {
        let mut lhs = self.parse_mul()?;
        loop {
            self.skip_ws();
            let b = self.src.as_bytes();
            if self.pos >= b.len() {
                break;
            }
            let op = b[self.pos];
            if op != b'+' && op != b'-' {
                break;
            }
            self.pos += 1;
            let rhs = self.parse_mul()?;
            let sign = if op == b'+' { 1.0 } else { -1.0 };
            lhs = add_vals(lhs, rhs, sign)?;
        }
        Some(lhs)
    }

    fn parse_mul(&mut self) -> Option<DimVal> {
        let mut lhs = self.parse_unary()?;
        loop {
            self.skip_ws();
            let b = self.src.as_bytes();
            if self.pos >= b.len() {
                break;
            }
            let op = b[self.pos];
            if op != b'*' && op != b'/' {
                break;
            }
            self.pos += 1;
            let rhs = self.parse_unary()?;
            lhs = if op == b'*' {
                mul_vals(lhs, rhs)?
            } else {
                div_vals(lhs, rhs)?
            };
        }
        Some(lhs)
    }

    fn parse_unary(&mut self) -> Option<DimVal> {
        self.skip_ws();
        let b = self.src.as_bytes();
        if self.pos < b.len() && (b[self.pos] == b'+' || b[self.pos] == b'-') {
            let neg = b[self.pos] == b'-';
            let next = b.get(self.pos + 1).copied();
            if next.is_some_and(|c| c == b'(' || c.is_ascii_alphabetic()) {
                self.pos += 1;
                let mut v = self.parse_primary()?;
                if neg {
                    v.val = -v.val;
                    v.pct = -v.pct;
                }
                return Some(v);
            }
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Option<DimVal> {
        if self.depth >= MAX_EXPR_DEPTH {
            return None;
        }
        self.depth += 1;
        let out = self.parse_primary_inner();
        self.depth -= 1;
        out
    }

    fn parse_primary_inner(&mut self) -> Option<DimVal> {
        self.skip_ws();
        let rest = &self.src[self.pos..];
        if rest.starts_with('(') {
            self.pos += 1;
            let v = self.parse_add()?;
            if self.peek() != Some(b')') {
                return None;
            }
            self.pos += 1;
            return Some(v);
        }
        for fn_name in ["calc(", "min(", "max(", "clamp("] {
            if rest
                .as_bytes()
                .get(..fn_name.len())
                .is_some_and(|b| b.eq_ignore_ascii_case(fn_name.as_bytes()))
            {
                self.pos += fn_name.len();
                let mut args = vec![self.parse_add()?];
                while self.peek() == Some(b',') {
                    self.pos += 1;
                    args.push(self.parse_add()?);
                }
                if self.peek() != Some(b')') {
                    return None;
                }
                self.pos += 1;
                return eval_math_fn(fn_name, &args);
            }
        }
        // Scan a single number+unit token.
        let start = self.pos;
        let bytes = self.src.as_bytes();
        if self.pos < bytes.len() && (bytes[self.pos] == b'+' || bytes[self.pos] == b'-') {
            self.pos += 1;
        }
        while self.pos < bytes.len() {
            let c = bytes[self.pos];
            let exp_sign = (c == b'+' || c == b'-')
                && self.pos > start
                && matches!(bytes[self.pos - 1], b'e' | b'E');
            if c.is_ascii_alphanumeric() || c == b'.' || c == b'%' || exp_sign {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return None;
        }
        parse_unit_atom(&self.src[start..self.pos], DimKind::Auto, self.fonts)
    }
}

fn add_vals(a: DimVal, b: DimVal, sign: f64) -> Option<DimVal> {
    match (a.unit, b.unit) {
        (u1, u2) if u1 == u2 => Some(DimVal {
            unit: u1,
            val: a.val + sign * b.val,
            pct: a.pct + sign * b.pct,
        }),
        (
            ValUnit::Px | ValUnit::Pct | ValUnit::PxPct,
            ValUnit::Px | ValUnit::Pct | ValUnit::PxPct,
        ) => Some(DimVal {
            unit: ValUnit::PxPct,
            val: a.val + sign * b.val,
            pct: a.pct + sign * b.pct,
        }),
        _ => None,
    }
}

fn mul_vals(a: DimVal, b: DimVal) -> Option<DimVal> {
    if a.unit == ValUnit::Number {
        Some(DimVal {
            unit: b.unit,
            val: b.val * a.val,
            pct: b.pct * a.val,
        })
    } else if b.unit == ValUnit::Number {
        Some(DimVal {
            unit: a.unit,
            val: a.val * b.val,
            pct: a.pct * b.val,
        })
    } else {
        None
    }
}

fn div_vals(a: DimVal, b: DimVal) -> Option<DimVal> {
    if b.unit != ValUnit::Number || b.val == 0.0 {
        return None;
    }
    Some(DimVal {
        unit: a.unit,
        val: a.val / b.val,
        pct: a.pct / b.val,
    })
}

fn eval_math_fn(name: &str, args: &[DimVal]) -> Option<DimVal> {
    match name {
        "calc(" if args.len() == 1 => Some(args[0]),
        "min(" if !args.is_empty() => {
            let u = args[0].unit;
            if u == ValUnit::PxPct || args.iter().any(|a| a.unit != u) {
                return None;
            }
            let best = if u == ValUnit::Pct {
                args.iter().map(|a| a.pct).fold(f64::INFINITY, f64::min)
            } else {
                args.iter().map(|a| a.val).fold(f64::INFINITY, f64::min)
            };
            Some(DimVal {
                unit: u,
                val: if u == ValUnit::Pct { 0.0 } else { best },
                pct: if u == ValUnit::Pct { best } else { 0.0 },
            })
        }
        "max(" if !args.is_empty() => {
            let u = args[0].unit;
            if u == ValUnit::PxPct || args.iter().any(|a| a.unit != u) {
                return None;
            }
            let best = if u == ValUnit::Pct {
                args.iter().map(|a| a.pct).fold(f64::NEG_INFINITY, f64::max)
            } else {
                args.iter().map(|a| a.val).fold(f64::NEG_INFINITY, f64::max)
            };
            Some(DimVal {
                unit: u,
                val: if u == ValUnit::Pct { 0.0 } else { best },
                pct: if u == ValUnit::Pct { best } else { 0.0 },
            })
        }
        "clamp(" if args.len() == 3 => {
            let u = args[0].unit;
            if u == ValUnit::PxPct || args.iter().any(|a| a.unit != u) {
                return None;
            }
            let (lo, mid, hi) = if u == ValUnit::Pct {
                (args[0].pct, args[1].pct, args[2].pct)
            } else {
                (args[0].val, args[1].val, args[2].val)
            };
            let clamped = mid.min(hi).max(lo);
            Some(DimVal {
                unit: u,
                val: if u == ValUnit::Pct { 0.0 } else { clamped },
                pct: if u == ValUnit::Pct { clamped } else { 0.0 },
            })
        }
        _ => None,
    }
}

fn eval_expr(v: &str, kind: DimKind, fonts: &FontCtx) -> Option<DimVal> {
    let v = v.trim();
    let lower = v.to_ascii_lowercase();
    let is_fn = (lower.starts_with("calc(")
        || lower.starts_with("min(")
        || lower.starts_with("max(")
        || lower.starts_with("clamp("))
        && lower.ends_with(')');
    if !is_fn {
        return parse_unit_atom(v, kind, fonts);
    }
    let mut p = ExprParser {
        src: v,
        pos: 0,
        fonts,
        depth: 0,
    };
    let val = p.parse_add()?;
    p.skip_ws();
    if p.pos != p.src.len() || !val.val.is_finite() || !val.pct.is_finite() {
        return None;
    }
    Some(val)
}

fn format_dim(dv: DimVal, kind: DimKind) -> Option<String> {
    match kind {
        DimKind::Number => (dv.unit == ValUnit::Number).then(|| fmt_num(dv.val)),
        DimKind::Integer => {
            (dv.unit == ValUnit::Number).then(|| format!("{}", dv.val.round() as i64))
        }
        DimKind::Percentage => (dv.unit == ValUnit::Pct).then(|| format!("{}%", fmt_num(dv.pct))),
        DimKind::Length => (dv.unit == ValUnit::Px).then(|| format!("{}px", fmt_num(dv.val))),
        DimKind::LengthPercentage => match dv.unit {
            ValUnit::Px => Some(format!("{}px", fmt_num(dv.val))),
            ValUnit::Pct => Some(format!("{}%", fmt_num(dv.pct))),
            ValUnit::PxPct => {
                if dv.pct.abs() < 1e-9 {
                    Some(format!("{}px", fmt_num(dv.val)))
                } else if dv.val.abs() < 1e-9 {
                    Some(format!("{}%", fmt_num(dv.pct)))
                } else {
                    Some(format!(
                        "calc({}% + {}px)",
                        fmt_num(dv.pct),
                        fmt_num(dv.val)
                    ))
                }
            }
            _ => None,
        },
        DimKind::Angle => (dv.unit == ValUnit::Deg).then(|| format!("{}deg", fmt_num(dv.val))),
        DimKind::Time => (dv.unit == ValUnit::Sec).then(|| format!("{}s", fmt_num(dv.val))),
        DimKind::Resolution => {
            (dv.unit == ValUnit::Dppx).then(|| format!("{}dppx", fmt_num(dv.val)))
        }
        DimKind::Auto => match dv.unit {
            ValUnit::Number => Some(fmt_num(dv.val)),
            ValUnit::Px => Some(format!("{}px", fmt_num(dv.val))),
            ValUnit::Pct => Some(format!("{}%", fmt_num(dv.pct))),
            ValUnit::PxPct => Some(format!(
                "calc({}% + {}px)",
                fmt_num(dv.pct),
                fmt_num(dv.val)
            )),
            ValUnit::Deg => Some(format!("{}deg", fmt_num(dv.val))),
            ValUnit::Sec => Some(format!("{}s", fmt_num(dv.val))),
            ValUnit::Dppx => Some(format!("{}dppx", fmt_num(dv.val))),
        },
    }
}

pub(super) fn split_top_ws(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut start: Option<usize> = None;
    for (i, b) in s.bytes().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => {
                quote = Some(b);
                if start.is_none() {
                    start = Some(i);
                }
            }
            b'(' => {
                depth += 1;
                if start.is_none() {
                    start = Some(i);
                }
            }
            b')' => {
                depth -= 1;
            }
            c if depth == 0 && c.is_ascii_whitespace() => {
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

fn normalize_url_token(v: &str) -> Option<String> {
    let v = v.trim();
    if v.len() < 5 || !v.as_bytes()[..4].eq_ignore_ascii_case(b"url(") || !v.ends_with(')') {
        return None;
    }
    let inner = v[4..v.len() - 1].trim();
    let unquoted = if (inner.starts_with('"') && inner.ends_with('"') && inner.len() >= 2)
        || (inner.starts_with('\'') && inner.ends_with('\'') && inner.len() >= 2)
    {
        &inner[1..inner.len() - 1]
    } else {
        inner
    };
    Some(format!("url(\"{unquoted}\")"))
}

fn normalize_transform_fn(v: &str, fonts: &FontCtx) -> Option<String> {
    let v = v.trim();
    if !v.ends_with(')') {
        return None;
    }
    let open = v.find('(')?;
    let name = &v[..open];
    if name.is_empty() || !is_ident(name) {
        return None;
    }
    // Verify the opening paren matches the final closing paren.
    let mut depth = 0i32;
    for (i, c) in v[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 && open + i != v.len() - 1 {
                    return None;
                }
            }
            _ => {}
        }
    }
    if depth != 0 {
        return None;
    }
    let args_str = &v[open + 1..v.len() - 1];
    let parts = super::split_top_level_commas(args_str);
    let mut norm = Vec::with_capacity(parts.len());
    for part in parts {
        let p = part.trim();
        if let Some(dv) = eval_expr(p, DimKind::Auto, fonts) {
            if let Some(s) = format_dim(dv, DimKind::Auto) {
                norm.push(s);
                continue;
            }
        }
        norm.push(p.to_string());
    }
    Some(format!("{name}({})", norm.join(", ")))
}

fn compute_typed(ty: &str, v: &str, fonts: &FontCtx) -> Option<String> {
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    match ty {
        "number" => format_dim(eval_expr(v, DimKind::Number, fonts)?, DimKind::Number),
        "integer" => format_dim(eval_expr(v, DimKind::Integer, fonts)?, DimKind::Integer),
        "percentage" => format_dim(
            eval_expr(v, DimKind::Percentage, fonts)?,
            DimKind::Percentage,
        ),
        "length" => format_dim(eval_expr(v, DimKind::Length, fonts)?, DimKind::Length),
        "length-percentage" => format_dim(
            eval_expr(v, DimKind::LengthPercentage, fonts)?,
            DimKind::LengthPercentage,
        ),
        "angle" => format_dim(eval_expr(v, DimKind::Angle, fonts)?, DimKind::Angle),
        "time" => format_dim(eval_expr(v, DimKind::Time, fonts)?, DimKind::Time),
        "resolution" => format_dim(
            eval_expr(v, DimKind::Resolution, fonts)?,
            DimKind::Resolution,
        ),
        "color" => {
            if v.eq_ignore_ascii_case("currentcolor") {
                return Some("currentcolor".to_string());
            }
            if v.eq_ignore_ascii_case("transparent") {
                return Some("rgba(0, 0, 0, 0)".to_string());
            }
            if let Some(c) = eval_contrast_color(v) {
                return Some(format_color(c));
            }
            super::parse_color(v).map(format_color)
        }
        "custom-ident" => (is_ident(v) && !is_css_wide(v)).then(|| v.to_string()),
        "url" => normalize_url_token(v),
        "image" => {
            if let Some(u) = normalize_url_token(v) {
                return Some(u);
            }
            let l = v.to_ascii_lowercase();
            (v.ends_with(')')
                && (l.starts_with("image-set(")
                    || l.contains("-gradient(")
                    || l.starts_with("cross-fade(")))
            .then(|| v.to_string())
        }
        "transform-function" => normalize_transform_fn(v, fonts),
        "transform-list" => {
            let items = split_top_ws(v);
            if items.is_empty() {
                return None;
            }
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(normalize_transform_fn(item, fonts)?);
            }
            Some(out.join(" "))
        }
        _ => None,
    }
}

fn eval_contrast_color(v: &str) -> Option<Color> {
    let t = v.trim();
    if t.len() < 16
        || !t.as_bytes()[..15].eq_ignore_ascii_case(b"contrast-color(")
        || !t.ends_with(')')
    {
        return None;
    }
    let inner = t[15..t.len() - 1].trim();
    let c = super::parse_color(inner)?;
    let lin = |ch: u8| -> f64 {
        let s = ch as f64 / 255.0;
        if s <= 0.04045 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    };
    let lum = 0.2126 * lin(c.0) + 0.7152 * lin(c.1) + 0.0722 * lin(c.2);
    // Contrast with black (L=0) vs white (L=1): (L+0.05)/0.05 > 1.05/(L+0.05) iff L > sqrt(0.0525)-0.05 ≈ 0.17912878
    if lum > 0.179_128_784_747_792 {
        Some(Color(0, 0, 0, 255))
    } else {
        Some(Color(255, 255, 255, 255))
    }
}

pub(crate) fn compute_registered_value(alts: &[Alt], raw: &str, fonts: &FontCtx) -> Option<String> {
    let v = raw.trim();
    if v.is_empty() {
        return None;
    }
    for alt in alts {
        match alt {
            Alt::Literal(lit) => {
                if v == lit {
                    return Some(lit.clone());
                }
            }
            Alt::Typed { ty, mult: ' ' } => {
                if let Some(out) = compute_typed(ty, v, fonts) {
                    return Some(out);
                }
            }
            Alt::Typed { ty, mult: '+' } => {
                let items = split_top_ws(v);
                if !items.is_empty() {
                    let mut out = Vec::with_capacity(items.len());
                    let mut ok = true;
                    for item in items {
                        match compute_typed(ty, item, fonts) {
                            Some(s) => out.push(s),
                            None => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok {
                        return Some(out.join(" "));
                    }
                }
            }
            Alt::Typed { ty, .. } => {
                let items = super::split_top_level_commas(v);
                if !items.is_empty() {
                    let mut out = Vec::with_capacity(items.len());
                    let mut ok = true;
                    for item in items {
                        match compute_typed(ty, item.trim(), fonts) {
                            Some(s) => out.push(s),
                            None => {
                                ok = false;
                                break;
                            }
                        }
                    }
                    if ok {
                        return Some(out.join(", "));
                    }
                }
            }
        }
    }
    None
}
