//! Computed-value normalization and syntax matching for registered custom
//! properties (`@property` / `CSS.registerProperty`, CSS Properties & Values 1).

use std::borrow::Cow;

use super::props::split_num;
use super::props_syntax::{
    extract_valid_url_inner, is_css_wide_or_default, is_valid_transform_fn_name_and_arity,
    parse_css_string_token, parse_single_ident, serialize_css_string, strip_css_comments,
    trim_css_ws, Alt,
};
use super::{Color, FontCtx};

/// Context for resolving computed values of registered custom properties
/// (`lh`/`rlh` line heights, `currentcolor`, `light-dark()`, and relative URLs).
#[derive(Clone, Copy, Debug)]
pub struct PropComputeCtx<'a> {
    pub fonts: &'a FontCtx,
    pub line_height_px: Option<f32>,
    pub root_line_height_px: Option<f32>,
    pub color: Color,
    pub dark_scheme: bool,
    pub base_url: Option<&'a str>,
}

static DEFAULT_FONT_CTX: FontCtx = FontCtx {
    own: super::DEFAULT_ROOT_FONT_SIZE,
    root: super::DEFAULT_ROOT_FONT_SIZE,
    viewport_w: super::DEFAULT_VIEWPORT.0,
    viewport_h: super::DEFAULT_VIEWPORT.1,
};

impl Default for PropComputeCtx<'static> {
    fn default() -> Self {
        Self {
            fonts: &DEFAULT_FONT_CTX,
            line_height_px: None,
            root_line_height_px: None,
            color: Color(0, 0, 0, 255),
            dark_scheme: false,
            base_url: None,
        }
    }
}

impl<'a> PropComputeCtx<'a> {
    pub fn from_fonts(fonts: &'a FontCtx) -> Self {
        Self {
            fonts,
            line_height_px: None,
            root_line_height_px: None,
            color: Color(0, 0, 0, 255),
            dark_scheme: false,
            base_url: None,
        }
    }
}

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
    /// Dimensional powers `[px, deg, sec, dppx]` (`[0,0,0,0]` = scalar number).
    Dim([i8; 4]),
    Pct,
    PxPct,
}

impl ValUnit {
    const NUMBER: Self = Self::Dim([0, 0, 0, 0]);
    const PX: Self = Self::Dim([1, 0, 0, 0]);
    const DEG: Self = Self::Dim([0, 1, 0, 0]);
    const SEC: Self = Self::Dim([0, 0, 1, 0]);
    const DPPX: Self = Self::Dim([0, 0, 0, 1]);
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

fn parse_unit_atom(s: &str, kind: DimKind, ctx: &PropComputeCtx<'_>) -> Option<DimVal> {
    let fonts = ctx.fonts;
    let s = s.trim();
    let (num_s, unit_s) = split_num(s)?;
    let n: f64 = num_s.parse().ok()?;
    if !n.is_finite() {
        return None;
    }
    let u = unit_s.to_ascii_lowercase();
    if u.is_empty() {
        if matches!(kind, DimKind::Length | DimKind::LengthPercentage) && n == 0.0 {
            return Some(DimVal {
                unit: ValUnit::PX,
                val: 0.0,
                pct: 0.0,
            });
        }
        if kind == DimKind::Integer && num_s.contains(['.', 'e', 'E']) {
            return None;
        }
        return Some(DimVal {
            unit: ValUnit::NUMBER,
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
        "cap" | "ic" => Some(n * fonts.own as f64),
        "rcap" | "ric" => Some(n * fonts.root as f64),
        "lh" => Some(n * ctx.line_height_px.unwrap_or(fonts.own * 1.2) as f64),
        "rlh" => Some(n * ctx.root_line_height_px.unwrap_or(fonts.root * 1.2) as f64),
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
            unit: ValUnit::PX,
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
            unit: ValUnit::DEG,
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
            unit: ValUnit::SEC,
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
            unit: ValUnit::DPPX,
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
    ctx: &'a PropComputeCtx<'a>,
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
        if rest
            .as_bytes()
            .get(..6)
            .is_some_and(|b| b.eq_ignore_ascii_case(b"round("))
        {
            self.pos += 6;
            self.skip_ws();
            let mut strategy = "nearest";
            for kw in ["nearest", "up", "down", "to-zero"] {
                let r = &self.src[self.pos..];
                if r.as_bytes()
                    .get(..kw.len())
                    .is_some_and(|b| b.eq_ignore_ascii_case(kw.as_bytes()))
                    && r.as_bytes()
                        .get(kw.len())
                        .is_some_and(|c| c.is_ascii_whitespace() || *c == b',')
                {
                    let saved = self.pos;
                    self.pos += kw.len();
                    if self.peek() == Some(b',') {
                        self.pos += 1;
                        strategy = kw;
                        break;
                    }
                    self.pos = saved;
                }
            }
            let a = self.parse_add()?;
            let b = if self.peek() == Some(b',') {
                self.pos += 1;
                Some(self.parse_add()?)
            } else {
                None
            };
            if self.peek() != Some(b')') {
                return None;
            }
            self.pos += 1;
            return eval_round_fn(strategy, a, b);
        }
        for fn_name in [
            "calc(", "min(", "max(", "clamp(", "sign(", "abs(", "mod(", "rem(", "sin(", "cos(",
            "tan(", "asin(", "acos(", "atan(", "atan2(", "pow(", "sqrt(", "hypot(", "log(", "exp(",
        ] {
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
        // CSS Values 4 math constants (`pi`, `e`, `infinity`, `-infinity`, `nan`).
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
        let tok = &self.src[start..self.pos];
        if tok.eq_ignore_ascii_case("pi") {
            return Some(DimVal {
                unit: ValUnit::NUMBER,
                val: std::f64::consts::PI,
                pct: 0.0,
            });
        }
        if tok.eq_ignore_ascii_case("e") {
            return Some(DimVal {
                unit: ValUnit::NUMBER,
                val: std::f64::consts::E,
                pct: 0.0,
            });
        }
        if tok.eq_ignore_ascii_case("infinity") {
            return Some(DimVal {
                unit: ValUnit::NUMBER,
                val: f64::INFINITY,
                pct: 0.0,
            });
        }
        if tok.eq_ignore_ascii_case("-infinity") {
            return Some(DimVal {
                unit: ValUnit::NUMBER,
                val: f64::NEG_INFINITY,
                pct: 0.0,
            });
        }
        if tok.eq_ignore_ascii_case("nan") {
            return Some(DimVal {
                unit: ValUnit::NUMBER,
                val: f64::NAN,
                pct: 0.0,
            });
        }
        parse_unit_atom(tok, DimKind::Auto, self.ctx)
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
            ValUnit::PX | ValUnit::Pct | ValUnit::PxPct,
            ValUnit::PX | ValUnit::Pct | ValUnit::PxPct,
        ) => Some(DimVal {
            unit: ValUnit::PxPct,
            val: a.val + sign * b.val,
            pct: a.pct + sign * b.pct,
        }),
        _ => None,
    }
}

fn mul_vals(a: DimVal, b: DimVal) -> Option<DimVal> {
    if a.unit == ValUnit::NUMBER {
        Some(DimVal {
            unit: b.unit,
            val: b.val * a.val,
            pct: b.pct * a.val,
        })
    } else if b.unit == ValUnit::NUMBER {
        Some(DimVal {
            unit: a.unit,
            val: a.val * b.val,
            pct: a.pct * b.val,
        })
    } else if let (ValUnit::Dim(da), ValUnit::Dim(db)) = (a.unit, b.unit) {
        let dims = [
            da[0].checked_add(db[0])?,
            da[1].checked_add(db[1])?,
            da[2].checked_add(db[2])?,
            da[3].checked_add(db[3])?,
        ];
        Some(DimVal {
            unit: ValUnit::Dim(dims),
            val: a.val * b.val,
            pct: 0.0,
        })
    } else {
        None
    }
}

fn div_vals(a: DimVal, b: DimVal) -> Option<DimVal> {
    if b.unit == ValUnit::NUMBER {
        return Some(DimVal {
            unit: a.unit,
            val: a.val / b.val,
            pct: a.pct / b.val,
        });
    }
    if let (ValUnit::Dim(da), ValUnit::Dim(db)) = (a.unit, b.unit) {
        let dims = [
            da[0].checked_sub(db[0])?,
            da[1].checked_sub(db[1])?,
            da[2].checked_sub(db[2])?,
            da[3].checked_sub(db[3])?,
        ];
        return Some(DimVal {
            unit: ValUnit::Dim(dims),
            val: a.val / b.val,
            pct: 0.0,
        });
    }
    if a.unit == ValUnit::Pct && b.unit == ValUnit::Pct {
        return Some(DimVal {
            unit: ValUnit::NUMBER,
            val: a.pct / b.pct,
            pct: 0.0,
        });
    }
    None
}

fn eval_round_fn(strategy: &str, a: DimVal, b: Option<DimVal>) -> Option<DimVal> {
    let b = b.unwrap_or(DimVal {
        unit: ValUnit::NUMBER,
        val: 1.0,
        pct: 0.0,
    });
    if a.unit != b.unit || a.unit == ValUnit::PxPct {
        return None;
    }
    let (x, y_raw) = if a.unit == ValUnit::Pct {
        (a.pct, b.pct)
    } else {
        (a.val, b.val)
    };
    let step = y_raw.abs();
    let r = if !x.is_finite() || !step.is_finite() || step == 0.0 {
        f64::NAN
    } else {
        let q = x / step;
        match strategy {
            "up" => q.ceil() * step,
            "down" => q.floor() * step,
            "to-zero" => q.trunc() * step,
            _ => (q + 0.5).floor() * step,
        }
    };
    Some(DimVal {
        unit: a.unit,
        val: if a.unit == ValUnit::Pct { 0.0 } else { r },
        pct: if a.unit == ValUnit::Pct { r } else { 0.0 },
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
        "sign(" if args.len() == 1 => {
            let a = args[0];
            if a.unit == ValUnit::PxPct {
                return None;
            }
            let x = if a.unit == ValUnit::Pct { a.pct } else { a.val };
            let r = if x.is_nan() {
                f64::NAN
            } else if x > 0.0 {
                1.0
            } else if x < 0.0 {
                -1.0
            } else {
                x // preserves +0.0 / -0.0
            };
            Some(DimVal {
                unit: ValUnit::NUMBER,
                val: r,
                pct: 0.0,
            })
        }
        "abs(" if args.len() == 1 => {
            let a = args[0];
            if a.unit == ValUnit::PxPct {
                return None;
            }
            Some(DimVal {
                unit: a.unit,
                val: a.val.abs(),
                pct: a.pct.abs(),
            })
        }
        "mod(" | "rem(" if args.len() == 2 => {
            let (a, b) = (args[0], args[1]);
            if a.unit != b.unit || a.unit == ValUnit::PxPct {
                return None;
            }
            let (x, y) = if a.unit == ValUnit::Pct {
                (a.pct, b.pct)
            } else {
                (a.val, b.val)
            };
            let r = if name == "rem(" {
                x % y
            } else {
                x - y * (x / y).floor()
            };
            Some(DimVal {
                unit: a.unit,
                val: if a.unit == ValUnit::Pct { 0.0 } else { r },
                pct: if a.unit == ValUnit::Pct { r } else { 0.0 },
            })
        }
        "sin(" | "cos(" | "tan(" if args.len() == 1 => {
            let a = args[0];
            let rad = match a.unit {
                ValUnit::DEG => a.val.to_radians(),
                ValUnit::NUMBER => a.val,
                _ => return None,
            };
            let r = match name {
                "sin(" => rad.sin(),
                "cos(" => rad.cos(),
                _ => rad.tan(),
            };
            Some(DimVal {
                unit: ValUnit::NUMBER,
                val: r,
                pct: 0.0,
            })
        }
        "asin(" | "acos(" | "atan(" if args.len() == 1 && args[0].unit == ValUnit::NUMBER => {
            let x = args[0].val;
            let rad = match name {
                "asin(" => x.asin(),
                "acos(" => x.acos(),
                _ => x.atan(),
            };
            Some(DimVal {
                unit: ValUnit::DEG,
                val: rad.to_degrees(),
                pct: 0.0,
            })
        }
        "atan2("
            if args.len() == 2
                && args[0].unit == args[1].unit
                && args[0].unit != ValUnit::PxPct =>
        {
            let (y, x) = if args[0].unit == ValUnit::Pct {
                (args[0].pct, args[1].pct)
            } else {
                (args[0].val, args[1].val)
            };
            Some(DimVal {
                unit: ValUnit::DEG,
                val: y.atan2(x).to_degrees(),
                pct: 0.0,
            })
        }
        "pow("
            if args.len() == 2
                && args[0].unit == ValUnit::NUMBER
                && args[1].unit == ValUnit::NUMBER =>
        {
            Some(DimVal {
                unit: ValUnit::NUMBER,
                val: args[0].val.powf(args[1].val),
                pct: 0.0,
            })
        }
        "sqrt(" if args.len() == 1 && args[0].unit == ValUnit::NUMBER => Some(DimVal {
            unit: ValUnit::NUMBER,
            val: args[0].val.sqrt(),
            pct: 0.0,
        }),
        "exp(" if args.len() == 1 && args[0].unit == ValUnit::NUMBER => Some(DimVal {
            unit: ValUnit::NUMBER,
            val: args[0].val.exp(),
            pct: 0.0,
        }),
        "log("
            if (args.len() == 1 || args.len() == 2)
                && args.iter().all(|a| a.unit == ValUnit::NUMBER) =>
        {
            let r = if args.len() == 2 {
                args[0].val.log(args[1].val)
            } else {
                args[0].val.ln()
            };
            Some(DimVal {
                unit: ValUnit::NUMBER,
                val: r,
                pct: 0.0,
            })
        }
        "hypot(" if !args.is_empty() => {
            let u = args[0].unit;
            if u == ValUnit::PxPct || args.iter().any(|a| a.unit != u) {
                return None;
            }
            let sum_sq: f64 = args
                .iter()
                .map(|a| {
                    let x = if u == ValUnit::Pct { a.pct } else { a.val };
                    x * x
                })
                .sum();
            let r = sum_sq.sqrt();
            Some(DimVal {
                unit: u,
                val: if u == ValUnit::Pct { 0.0 } else { r },
                pct: if u == ValUnit::Pct { r } else { 0.0 },
            })
        }
        _ => None,
    }
}

/// Evaluate a CSS Values 4 math/dimension expression into canonical `(val, pct)`
/// for a given syntax type (`"<length>"`, `"<angle>"`, `"<time>"`,
/// `"<resolution>"`, `"<percentage>"`, `"<number>"`, `"<integer>"`,
/// `"<length-percentage>"`). Single-stack math backend shared by both cascade
/// (`props_compute`) and WAAPI/CSSTransition (`anim_val`).
pub fn eval_typed_dim(v: &str, syntax: &str, fonts: &FontCtx) -> Option<(f64, f64)> {
    let kind = match syntax {
        "<length>" => DimKind::Length,
        "<length-percentage>" => DimKind::LengthPercentage,
        "<percentage>" => DimKind::Percentage,
        "<number>" => DimKind::Number,
        "<integer>" => DimKind::Integer,
        "<angle>" => DimKind::Angle,
        "<time>" => DimKind::Time,
        "<resolution>" => DimKind::Resolution,
        _ => return None,
    };
    let ctx = PropComputeCtx::from_fonts(fonts);
    let d = eval_expr(v, kind, &ctx)?;
    match (syntax, d.unit) {
        ("<length>", ValUnit::PX) if d.val.is_finite() => Some((d.val, 0.0)),
        ("<length-percentage>", ValUnit::PX) if d.val.is_finite() => Some((d.val, 0.0)),
        ("<length-percentage>", ValUnit::Pct) if d.pct.is_finite() => Some((0.0, d.pct)),
        ("<length-percentage>", ValUnit::PxPct) if d.val.is_finite() && d.pct.is_finite() => {
            Some((d.val, d.pct))
        }
        ("<percentage>", ValUnit::Pct) if d.pct.is_finite() => Some((0.0, d.pct)),
        ("<number>", ValUnit::NUMBER) if d.val.is_finite() => Some((d.val, 0.0)),
        ("<integer>", ValUnit::NUMBER) if d.val.is_finite() => Some(((d.val + 0.5).floor(), 0.0)),
        ("<angle>", ValUnit::DEG) if d.val.is_finite() => Some((d.val, 0.0)),
        ("<time>", ValUnit::SEC) if d.val.is_finite() => Some((d.val, 0.0)),
        ("<resolution>", ValUnit::DPPX) if d.val.is_finite() && d.val >= 0.0 => Some((d.val, 0.0)),
        _ => None,
    }
}

fn eval_expr(v: &str, kind: DimKind, ctx: &PropComputeCtx<'_>) -> Option<DimVal> {
    let v = v.trim();
    let lower = v.to_ascii_lowercase();
    let is_fn = (lower.starts_with("calc(")
        || lower.starts_with("min(")
        || lower.starts_with("max(")
        || lower.starts_with("clamp(")
        || lower.starts_with("sign(")
        || lower.starts_with("abs(")
        || lower.starts_with("round(")
        || lower.starts_with("mod(")
        || lower.starts_with("rem(")
        || lower.starts_with("sin(")
        || lower.starts_with("cos(")
        || lower.starts_with("tan(")
        || lower.starts_with("asin(")
        || lower.starts_with("acos(")
        || lower.starts_with("atan(")
        || lower.starts_with("atan2(")
        || lower.starts_with("pow(")
        || lower.starts_with("sqrt(")
        || lower.starts_with("hypot(")
        || lower.starts_with("log(")
        || lower.starts_with("exp("))
        && lower.ends_with(')');
    if !is_fn {
        return parse_unit_atom(v, kind, ctx);
    }
    let mut p = ExprParser {
        src: v,
        pos: 0,
        ctx,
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
        DimKind::Number => (dv.unit == ValUnit::NUMBER).then(|| fmt_num(dv.val)),
        DimKind::Integer => {
            (dv.unit == ValUnit::NUMBER).then(|| format!("{}", dv.val.round() as i64))
        }
        DimKind::Percentage => (dv.unit == ValUnit::Pct).then(|| format!("{}%", fmt_num(dv.pct))),
        DimKind::Length => (dv.unit == ValUnit::PX).then(|| format!("{}px", fmt_num(dv.val))),
        DimKind::LengthPercentage => match dv.unit {
            ValUnit::PX => Some(format!("{}px", fmt_num(dv.val))),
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
        DimKind::Angle => (dv.unit == ValUnit::DEG).then(|| format!("{}deg", fmt_num(dv.val))),
        DimKind::Time => (dv.unit == ValUnit::SEC).then(|| format!("{}s", fmt_num(dv.val))),
        DimKind::Resolution => {
            (dv.unit == ValUnit::DPPX && dv.val >= 0.0).then(|| format!("{}dppx", fmt_num(dv.val)))
        }
        DimKind::Auto => match dv.unit {
            ValUnit::NUMBER => Some(fmt_num(dv.val)),
            ValUnit::PX => Some(format!("{}px", fmt_num(dv.val))),
            ValUnit::Pct => Some(format!("{}%", fmt_num(dv.pct))),
            ValUnit::PxPct => Some(format!(
                "calc({}% + {}px)",
                fmt_num(dv.pct),
                fmt_num(dv.val)
            )),
            ValUnit::DEG => Some(format!("{}deg", fmt_num(dv.val))),
            ValUnit::SEC => Some(format!("{}s", fmt_num(dv.val))),
            ValUnit::DPPX => Some(format!("{}dppx", fmt_num(dv.val))),
            ValUnit::Dim(_) => None,
        },
    }
}

pub(super) fn split_top_ws(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut start: Option<usize> = None;
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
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
        i += 1;
    }
    if let Some(st) = start {
        out.push(&s[st..]);
    }
    out
}

fn format_resolved_url(inner: &str, base_url: Option<&str>) -> String {
    let resolved = if !inner.is_empty() && !inner.starts_with('#') {
        base_url
            .and_then(|b| url::Url::parse(b).ok())
            .and_then(|b| b.join(inner).ok())
            .map(|u| u.to_string())
            .unwrap_or_else(|| inner.to_string())
    } else {
        inner.to_string()
    };
    format!("url({})", serialize_css_string(&resolved))
}

fn normalize_url_token(v: &str, base_url: Option<&str>) -> Option<String> {
    let inner = extract_valid_url_inner(v)?;
    Some(format_resolved_url(&inner, base_url))
}

/// Resolve relative `url(...)` references inside a CSS image list
/// (`background-image` / `mask-image`) against `base_url`.
pub(crate) fn resolve_urls_in_image_list<'a>(v: &'a str, base_url: Option<&str>) -> Cow<'a, str> {
    let Some(base) = base_url else {
        return Cow::Borrowed(v);
    };
    if !v
        .as_bytes()
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"url("))
    {
        return Cow::Borrowed(v);
    }
    let bytes = v.as_bytes();
    let mut out = String::with_capacity(v.len() + 32);
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' && i + 1 < bytes.len() {
                out.push('\\');
                i += 1;
                if let Some(ch) = v[i..].chars().next() {
                    out.push(ch);
                    i += ch.len_utf8();
                }
            } else {
                if b == q {
                    quote = None;
                }
                if let Some(ch) = v[i..].chars().next() {
                    out.push(ch);
                    i += ch.len_utf8();
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if i + 4 <= bytes.len()
            && bytes[i..i + 4].eq_ignore_ascii_case(b"url(")
            && (i == 0
                || !(bytes[i - 1].is_ascii_alphanumeric()
                    || bytes[i - 1] == b'-'
                    || bytes[i - 1] == b'_'))
        {
            let mut j = i + 4;
            let mut uq: Option<u8> = None;
            let mut found = None;
            while j < bytes.len() {
                let c = bytes[j];
                if let Some(qc) = uq {
                    if c == b'\\' && j + 1 < bytes.len() {
                        j += 2;
                        continue;
                    }
                    if c == qc {
                        uq = None;
                    }
                    j += 1;
                    continue;
                }
                if c == b'"' || c == b'\'' {
                    uq = Some(c);
                    j += 1;
                    continue;
                }
                if c == b')' {
                    found = Some(j);
                    break;
                }
                j += 1;
            }
            if let Some(end) = found {
                if let Some(norm) = normalize_url_token(&v[i..=end], Some(base)) {
                    out.push_str(&norm);
                    i = end + 1;
                    continue;
                }
            }
        }
        let ch = v[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    Cow::Owned(out)
}

fn replace_currentcolor<'a>(v: &'a str, cc: &str) -> Cow<'a, str> {
    if !v
        .as_bytes()
        .windows(12)
        .any(|w| w.eq_ignore_ascii_case(b"currentcolor"))
    {
        return Cow::Borrowed(v);
    }
    let bytes = v.as_bytes();
    let mut out = String::with_capacity(v.len() + 16);
    let mut i = 0usize;
    while i < bytes.len() {
        let is_id = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
        if i + 12 <= bytes.len()
            && bytes[i..i + 12].eq_ignore_ascii_case(b"currentcolor")
            && (i == 0 || !is_id(bytes[i - 1]))
            && (i + 12 == bytes.len() || !is_id(bytes[i + 12]))
        {
            out.push_str(cc);
            i += 12;
        } else {
            let ch = v[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    Cow::Owned(out)
}

fn normalize_transform_fn(v: &str, ctx: &PropComputeCtx<'_>) -> Option<String> {
    let v = trim_css_ws(v);
    if !v.ends_with(')') {
        return None;
    }
    let open = v.find('(')?;
    let name = &v[..open];
    if name.is_empty() {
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
    let args_str = trim_css_ws(&v[open + 1..v.len() - 1]);
    if args_str.is_empty() {
        return None;
    }
    let parts = super::split_top_level_commas(args_str);
    if !is_valid_transform_fn_name_and_arity(name, parts.len()) {
        return None;
    }
    let is_persp = name.eq_ignore_ascii_case("perspective");
    let mut norm = Vec::with_capacity(parts.len());
    for part in parts {
        let p = trim_css_ws(&part);
        if p.is_empty() {
            return None;
        }
        if is_persp && p.eq_ignore_ascii_case("none") {
            norm.push("none".to_string());
            continue;
        }
        let dv = eval_expr(p, DimKind::Auto, ctx)?;
        let s = format_dim(dv, DimKind::Auto)?;
        norm.push(s);
    }
    Some(format!("{name}({})", norm.join(", ")))
}

fn compute_typed(ty: &str, v: &str, ctx: &PropComputeCtx<'_>) -> Option<String> {
    let v = trim_css_ws(v);
    if v.is_empty() {
        return None;
    }
    match ty {
        "number" => format_dim(eval_expr(v, DimKind::Number, ctx)?, DimKind::Number),
        "integer" => format_dim(eval_expr(v, DimKind::Integer, ctx)?, DimKind::Integer),
        "percentage" => format_dim(eval_expr(v, DimKind::Percentage, ctx)?, DimKind::Percentage),
        "length" => format_dim(eval_expr(v, DimKind::Length, ctx)?, DimKind::Length),
        "length-percentage" => format_dim(
            eval_expr(v, DimKind::LengthPercentage, ctx)?,
            DimKind::LengthPercentage,
        ),
        "angle" => format_dim(eval_expr(v, DimKind::Angle, ctx)?, DimKind::Angle),
        "time" => format_dim(eval_expr(v, DimKind::Time, ctx)?, DimKind::Time),
        "resolution" => format_dim(eval_expr(v, DimKind::Resolution, ctx)?, DimKind::Resolution),
        "color" => {
            if v.eq_ignore_ascii_case("transparent") {
                return Some("rgba(0, 0, 0, 0)".to_string());
            }
            let cc_str = format_color(ctx.color);
            let replaced = replace_currentcolor(v, &cc_str);
            if let Some(c) = eval_contrast_color(&replaced) {
                return Some(format_color(c));
            }
            if let Some((c, modern)) =
                super::color_modern::parse_with_scheme(&replaced, ctx.dark_scheme)
            {
                return Some(match modern {
                    Some(mc) => mc.to_css(),
                    None => format_color(c),
                });
            }
            super::parse_color(&replaced).map(format_color)
        }
        "custom-ident" => {
            let ident = parse_single_ident(v)?;
            (!is_css_wide_or_default(&ident)).then_some(ident)
        }
        "string" => {
            let (decoded, rest) = parse_css_string_token(v, true)?;
            trim_css_ws(rest)
                .is_empty()
                .then(|| serialize_css_string(&decoded))
        }
        "url" => normalize_url_token(v, ctx.base_url),
        "image" => {
            let mut budget = 64usize;
            compute_typed_image(v, ctx, 0, &mut budget)
        }
        "transform-function" => normalize_transform_fn(v, ctx),
        "transform-list" => {
            let items = split_top_ws(v);
            if items.is_empty() {
                return None;
            }
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(normalize_transform_fn(item, ctx)?);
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

pub(crate) fn compute_registered_value(
    alts: &[Alt],
    raw: &str,
    ctx: &PropComputeCtx<'_>,
) -> Option<String> {
    let clean = strip_css_comments(raw);
    let v = trim_css_ws(&clean);
    if v.is_empty() {
        return None;
    }
    for alt in alts {
        match alt {
            Alt::Literal { ident, mult: ' ' } => {
                if parse_single_ident(v).as_deref() == Some(ident.as_str()) {
                    return Some(ident.clone());
                }
            }
            Alt::Literal { ident, mult: '+' } => {
                let items = split_top_ws(v);
                if !items.is_empty()
                    && items
                        .iter()
                        .all(|it| parse_single_ident(it).as_deref() == Some(ident.as_str()))
                {
                    let out: Vec<&str> = vec![ident.as_str(); items.len()];
                    return Some(out.join(" "));
                }
            }
            Alt::Literal { ident, .. } => {
                let items = super::split_top_level_commas(v);
                if !items.is_empty()
                    && items
                        .iter()
                        .all(|it| parse_single_ident(it.trim()).as_deref() == Some(ident.as_str()))
                {
                    let out: Vec<&str> = vec![ident.as_str(); items.len()];
                    return Some(out.join(", "));
                }
            }
            Alt::Typed { ty, mult: ' ' } => {
                if let Some(out) = compute_typed(ty, v, ctx) {
                    return Some(out);
                }
            }
            Alt::Typed { ty, mult: '+' } => {
                let items = split_top_ws(v);
                if !items.is_empty() {
                    let mut out = Vec::with_capacity(items.len());
                    let mut ok = true;
                    for item in items {
                        match compute_typed(ty, item, ctx) {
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
                        match compute_typed(ty, item.trim(), ctx) {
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

const MAX_LIGHT_DARK_DEPTH: u8 = 16;

fn compute_typed_image(
    v: &str,
    ctx: &PropComputeCtx<'_>,
    depth: u8,
    budget: &mut usize,
) -> Option<String> {
    if *budget == 0 {
        return None;
    }
    *budget -= 1;
    if let Some(u) = normalize_url_token(v, ctx.base_url) {
        return Some(u);
    }
    let l = v.to_ascii_lowercase();
    if let Some(inner) = l
        .strip_prefix("light-dark(")
        .and_then(|_| v.ends_with(')').then(|| &v[11..v.len() - 1]))
    {
        if depth >= MAX_LIGHT_DARK_DEPTH {
            return None;
        }
        let parts = super::split_top_level_commas(inner);
        if parts.len() == 2 {
            let a = trim_css_ws(&parts[0]);
            let b = trim_css_ws(&parts[1]);
            let a_val = if a.eq_ignore_ascii_case("none") {
                Some("none".to_string())
            } else {
                compute_typed_image(a, ctx, depth + 1, budget)
            };
            let b_val = if b.eq_ignore_ascii_case("none") {
                Some("none".to_string())
            } else {
                compute_typed_image(b, ctx, depth + 1, budget)
            };
            if let (Some(av), Some(bv)) = (a_val, b_val) {
                return Some(if ctx.dark_scheme { bv } else { av });
            }
        }
        return None;
    }
    (v.ends_with(')')
        && (l.starts_with("image-set(")
            || l.contains("-gradient(")
            || l.starts_with("cross-fade(")))
    .then(|| resolve_urls_in_image_list(v, ctx.base_url).into_owned())
}

#[cfg(test)]
mod light_dark_security_tests {
    use super::*;

    #[test]
    fn compute_typed_image_light_dark_caps_depth_and_binary_tree_budget() {
        let ctx = PropComputeCtx {
            dark_scheme: true,
            ..PropComputeCtx::default()
        };
        assert_eq!(
            compute_typed(
                "image",
                "light-dark(url(a.png), light-dark(url(b.png), url(c.png)))",
                &ctx
            ),
            Some("url(\"c.png\")".to_string())
        );

        // Build a 20-level binary tree of `light-dark(...)` (~2^20 nodes without budget).
        let mut expr = "none".to_string();
        for _ in 0..20 {
            expr = format!("light-dark({expr}, {expr})");
            if expr.len() > 32_768 {
                break;
            }
        }
        let started = std::time::Instant::now();
        let res = compute_typed("image", &expr, &ctx);
        assert!(res.is_none(), "deep/wide light-dark tree must hit cap");
        assert!(started.elapsed() < std::time::Duration::from_millis(100));
    }
}
