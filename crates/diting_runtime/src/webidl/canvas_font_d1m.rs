//! Phase D1m-1: Native Canvas 2D `font` shorthand parser (`_ditingParseFont`)
//! and per-context WeakMap `_dFontSlots` (Chrome 145/157 k117a–k semantics).
//!
//! Replaces: `canvas_font.js`

use v8::{self, FunctionCallbackArguments, FunctionCallbackInfo, Local, ReturnValue};

use super::blob_form_d1e::{call_method, get_prop, set_prop, v8_str};
use super::dom_shims_d1c::install_hidden_val;
use super::finalize_window::{make_native_fn, RawCb};
use super::tail_dom_canvas::new_wm;

pub(crate) fn canvas_font_d1m_external_refs() -> [RawCb; 1] {
    [cb_diting_parse_font]
}

fn kw_size(k: &str) -> Option<f64> {
    Some(match k {
        "xx-small" => 9.0,
        "x-small" => 10.0,
        "small" => 13.0,
        "medium" => 16.0,
        "large" => 18.0,
        "x-large" => 24.0,
        "xx-large" => 32.0,
        "xxx-large" => 48.0,
        _ => return None,
    })
}

fn is_stretch(k: &str) -> bool {
    matches!(
        k,
        "condensed"
            | "ultra-condensed"
            | "extra-condensed"
            | "semi-condensed"
            | "semi-expanded"
            | "expanded"
            | "extra-expanded"
            | "ultra-expanded"
    )
}

fn is_generic(k: &str) -> bool {
    matches!(
        k,
        "serif"
            | "sans-serif"
            | "monospace"
            | "cursive"
            | "fantasy"
            | "system-ui"
            | "math"
            | "emoji"
            | "fangsong"
            | "ui-serif"
            | "ui-sans-serif"
            | "ui-monospace"
            | "ui-rounded"
    )
}

fn is_css_wide(k: &str) -> bool {
    matches!(
        k,
        "inherit" | "initial" | "unset" | "revert" | "revert-layer"
    )
}

fn is_unit(u: &str) -> bool {
    matches!(
        u,
        "px" | "pt"
            | "pc"
            | "in"
            | "cm"
            | "mm"
            | "q"
            | "em"
            | "rem"
            | "ex"
            | "ch"
            | "vw"
            | "vh"
            | "vmin"
            | "vmax"
            | "svw"
            | "svh"
            | "dvw"
            | "dvh"
            | "lvw"
            | "lvh"
            | "svmin"
            | "svmax"
            | "dvmin"
            | "dvmax"
            | "lvmin"
            | "lvmax"
            | "cqw"
            | "cqh"
            | "cqi"
            | "cqb"
            | "cqmin"
            | "cqmax"
    )
}

#[derive(Debug, Clone)]
enum Tok {
    Ws,
    Str(String),
    Dim(f64, String),
    Pct(f64),
    Num(f64),
    Func(String),
    Ident(String),
    Delim(char),
}

fn css_escape(chars: &[char], j: usize) -> (String, usize) {
    let n = chars.len();
    if j + 1 >= n {
        return ("\u{FFFD}".to_string(), n);
    }
    let d = chars[j + 1];
    if d == '\n' {
        return (String::new(), j + 2);
    }
    let mut h = String::new();
    let mut k = j + 1;
    while k < n && h.len() < 6 && chars[k].is_ascii_hexdigit() {
        h.push(chars[k]);
        k += 1;
    }
    if !h.is_empty() {
        if k < n && chars[k] == ' ' {
            k += 1;
        }
        let cp = u32::from_str_radix(&h, 16).unwrap_or(0);
        if cp == 0 || cp > 0x10FFFF || (0xD800..=0xDFFF).contains(&cp) {
            return ("\u{FFFD}".to_string(), k);
        }
        let ch = char::from_u32(cp).unwrap_or('\u{FFFD}');
        return (ch.to_string(), k);
    }
    (d.to_string(), j + 2)
}

fn is_ident_start_ch(c: char) -> bool {
    let cc = c as u32;
    c.is_ascii_alphabetic() || c == '_' || cc >= 0xA0
}

fn is_ident_cont_ch(c: char) -> bool {
    let cc = c as u32;
    c.is_ascii_alphanumeric() || c == '_' || c == '-' || cc >= 0xA0
}

fn read_ident(chars: &[char], i: usize) -> Option<(String, usize)> {
    let n = chars.len();
    let mut j = i;
    let mut v = String::new();
    if j < n && chars[j] == '-' {
        v.push('-');
        j += 1;
        if j < n && chars[j] == '-' {
            v.push('-');
            j += 1;
        }
    }
    if j >= n {
        return None;
    }
    if chars[j] == '\\' {
        let (ch, next) = css_escape(chars, j);
        v.push_str(&ch);
        j = next;
    } else if is_ident_start_ch(chars[j]) {
        v.push(chars[j]);
        j += 1;
    } else {
        return None;
    }
    while j < n {
        if chars[j] == '\\' {
            let (ch, next) = css_escape(chars, j);
            v.push_str(&ch);
            j = next;
        } else if is_ident_cont_ch(chars[j]) {
            v.push(chars[j]);
            j += 1;
        } else {
            break;
        }
    }
    Some((v, j))
}

fn scan_num(chars: &[char], i: usize) -> Option<(f64, usize)> {
    let n = chars.len();
    let mut j = i;
    if j < n && (chars[j] == '+' || chars[j] == '-') {
        j += 1;
    }
    let mut has_int = false;
    while j < n && chars[j].is_ascii_digit() {
        has_int = true;
        j += 1;
    }
    let mut has_frac = false;
    if j < n && chars[j] == '.' {
        let dot = j;
        j += 1;
        while j < n && chars[j].is_ascii_digit() {
            has_frac = true;
            j += 1;
        }
        if !has_frac {
            if has_int {
                j = dot; // '700.' leaves '.' as stray delim
            } else {
                return None;
            }
        }
    }
    if !has_int && !has_frac {
        return None;
    }
    let save = j;
    if j < n && (chars[j] == 'e' || chars[j] == 'E') {
        j += 1;
        if j < n && (chars[j] == '+' || chars[j] == '-') {
            j += 1;
        }
        let es = j;
        while j < n && chars[j].is_ascii_digit() {
            j += 1;
        }
        if j == es {
            j = save;
        }
    }
    let s: String = chars[i..j].iter().collect();
    let v = s.parse::<f64>().ok()?;
    Some((v, j))
}

fn tokenize(s: &str) -> Option<Vec<Tok>> {
    let chars: Vec<char> = s.chars().collect();
    let n = chars.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let c = chars[i];
        if matches!(c, ' ' | '\t' | '\n' | '\x0C' | '\r') {
            while i < n && matches!(chars[i], ' ' | '\t' | '\n' | '\x0C' | '\r') {
                i += 1;
            }
            out.push(Tok::Ws);
            continue;
        }
        if c == '/' && i + 1 < n && chars[i + 1] == '*' {
            let mut e = i + 2;
            let mut found = false;
            while e + 1 < n {
                if chars[e] == '*' && chars[e + 1] == '/' {
                    i = e + 2;
                    found = true;
                    break;
                }
                e += 1;
            }
            if !found {
                return None;
            }
            continue;
        }
        if c == '"' || c == '\'' {
            let mut j = i + 1;
            let mut buf = String::new();
            while j < n {
                let d = chars[j];
                if d == '\\' {
                    let (ch, next) = css_escape(&chars, j);
                    buf.push_str(&ch);
                    j = next;
                    continue;
                }
                if d == c {
                    j += 1;
                    break;
                }
                if d == '\n' {
                    return None;
                }
                buf.push(d);
                j += 1;
            }
            out.push(Tok::Str(buf));
            i = j;
            continue;
        }
        if let Some((val, next_i)) = scan_num(&chars, i) {
            i = next_i;
            if let Some((id, id_next)) = read_ident(&chars, i) {
                out.push(Tok::Dim(val, id.to_ascii_lowercase()));
                i = id_next;
                continue;
            }
            if i < n && chars[i] == '%' {
                out.push(Tok::Pct(val));
                i += 1;
                continue;
            }
            out.push(Tok::Num(val));
            continue;
        }
        if let Some((id, id_next)) = read_ident(&chars, i) {
            if id_next < n && chars[id_next] == '(' {
                out.push(Tok::Func(id));
                i = id_next + 1;
                continue;
            }
            out.push(Tok::Ident(id));
            i = id_next;
            continue;
        }
        out.push(Tok::Delim(c));
        i += 1;
    }
    Some(out)
}

#[derive(Clone)]
struct CalcVal {
    v: f64,
    u: Option<String>,
}

struct CalcParser<'a> {
    toks: &'a [Tok],
    i: usize,
}

impl<'a> CalcParser<'a> {
    fn skip_ws(&mut self) {
        while self.i < self.toks.len() && matches!(self.toks[self.i], Tok::Ws) {
            self.i += 1;
        }
    }

    fn p_prim(&mut self) -> Option<CalcVal> {
        self.skip_ws();
        let t = self.toks.get(self.i)?;
        match t {
            Tok::Delim('(') => {
                self.i += 1;
                let r = self.p_add()?;
                self.skip_ws();
                if !matches!(self.toks.get(self.i), Some(Tok::Delim(')'))) {
                    return None;
                }
                self.i += 1;
                Some(r)
            }
            Tok::Delim('-') => {
                self.i += 1;
                let r = self.p_prim()?;
                Some(CalcVal { v: -r.v, u: r.u })
            }
            Tok::Delim('+') => {
                self.i += 1;
                self.p_prim()
            }
            Tok::Num(v) => {
                let val = *v;
                self.i += 1;
                Some(CalcVal { v: val, u: None })
            }
            Tok::Dim(v, u) => {
                let (val, unit) = (*v, u.clone());
                self.i += 1;
                if is_unit(&unit) {
                    Some(CalcVal {
                        v: val,
                        u: Some(unit),
                    })
                } else {
                    None
                }
            }
            Tok::Pct(v) => {
                let val = *v * 0.1;
                self.i += 1;
                Some(CalcVal {
                    v: val,
                    u: Some("px".to_string()),
                })
            }
            _ => None,
        }
    }

    fn p_mul(&mut self) -> Option<CalcVal> {
        let mut a = self.p_prim()?;
        loop {
            self.skip_ws();
            let op = match self.toks.get(self.i) {
                Some(Tok::Delim('*')) => '*',
                Some(Tok::Delim('/')) => '/',
                _ => return Some(a),
            };
            self.i += 1;
            let b = self.p_prim()?;
            if op == '*' {
                if a.u.is_some() && b.u.is_some() {
                    return None;
                }
                a = CalcVal {
                    v: a.v * b.v,
                    u: a.u.or(b.u),
                };
            } else {
                if b.u.is_some() || b.v == 0.0 {
                    return None;
                }
                a = CalcVal {
                    v: a.v / b.v,
                    u: a.u,
                };
            }
        }
    }

    fn p_add(&mut self) -> Option<CalcVal> {
        let mut a = self.p_mul()?;
        loop {
            self.skip_ws();
            let op = match self.toks.get(self.i) {
                Some(Tok::Delim('+')) => '+',
                Some(Tok::Delim('-')) => '-',
                _ => return Some(a),
            };
            self.i += 1;
            let b = self.p_mul()?;
            if a.u != b.u {
                return None;
            }
            a = CalcVal {
                v: if op == '+' { a.v + b.v } else { a.v - b.v },
                u: a.u,
            };
        }
    }
}

fn parse_calc(toks: &[Tok], start: usize) -> Option<(f64, String, usize)> {
    let mut p = CalcParser { toks, i: start + 1 };
    let r = p.p_add()?;
    p.skip_ws();
    if !matches!(toks.get(p.i), Some(Tok::Delim(')'))) {
        return None;
    }
    p.i += 1;
    let u = r.u?;
    Some((r.v, u, p.i))
}

fn unit_px(u: &str, mono: bool, vw: f64, vh: f64) -> f64 {
    match u {
        "px" => return 1.0,
        "pt" => return 4.0 / 3.0,
        "pc" => return 16.0,
        "in" => return 96.0,
        "cm" => return 96.0 / 2.54,
        "mm" => return 96.0 / 25.4,
        "q" => return 96.0 / 101.6,
        "em" | "rem" => return 10.0,
        "ex" => return if mono { 3.64593 } else { 4.487305 },
        "ch" => return if mono { 4.0625 } else { 5.0 },
        _ => {}
    }
    let mn = vw.min(vh);
    let mx = vw.max(vh);
    match u {
        "vw" | "svw" | "dvw" | "lvw" | "cqw" => vw / 100.0,
        "vh" | "svh" | "dvh" | "lvh" | "cqh" => vh / 100.0,
        "vmin" | "svmin" | "dvmin" | "lvmin" | "cqi" | "cqb" | "cqmin" => mn / 100.0,
        "vmax" | "svmax" | "dvmax" | "lvmax" | "cqmax" => mx / 100.0,
        _ => f64::NAN,
    }
}

fn valid_ident_name(n: &str) -> bool {
    if n.is_empty() {
        return false;
    }
    for (k, ch) in n.chars().enumerate() {
        let cc = ch as u32;
        let ok = ch.is_ascii_alphabetic()
            || ch == '_'
            || cc >= 0xA0
            || (k > 0 && ch.is_ascii_digit())
            || ch == '-';
        if !ok {
            return false;
        }
    }
    !n.as_bytes()[0].is_ascii_digit()
}

fn serial_quote(name: &str, quoted: bool) -> bool {
    if name.is_empty() || !valid_ident_name(name) || name.starts_with("--") {
        return true;
    }
    quoted && is_generic(&name.to_ascii_lowercase())
}

fn serial_px_js(scope: &mut v8::PinScope<'_, '_>, v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    let f32_v = (v as f32) as f64;
    let nv = v8::Number::new(scope, f32_v);
    let Some(no) = nv.to_object(scope) else {
        return format!("{f32_v}");
    };
    let p6 = v8::Integer::new(scope, 6);
    let tp = call_method(scope, no, "toPrecision", &[p6.into()])
        .map(|x| x.to_rust_string_lossy(scope))
        .unwrap_or_else(|| format!("{f32_v}"));
    if tp.contains('e') {
        tp
    } else {
        let parsed = tp.parse::<f64>().unwrap_or(f32_v);
        v8::Number::new(scope, parsed).to_rust_string_lossy(scope)
    }
}

fn render_px_js(scope: &mut v8::PinScope<'_, '_>, v: f64) -> f64 {
    if v == 0.0 {
        return 0.0;
    }
    let f32_v = (v as f32) as f64;
    let nv = v8::Number::new(scope, f32_v);
    let Some(no) = nv.to_object(scope) else {
        return f32_v;
    };
    let p6 = v8::Integer::new(scope, 6);
    let tf = call_method(scope, no, "toFixed", &[p6.into()])
        .map(|x| x.to_rust_string_lossy(scope))
        .unwrap_or_else(|| format!("{f32_v:.6}"));
    let num = tf.parse::<f64>().unwrap_or(0.0);
    let mut s = v8::Number::new(scope, num).to_rust_string_lossy(scope);
    if let Some(d) = s.find('.') {
        if d + 3 < s.len() {
            s.truncate(d + 3);
        }
    }
    s.parse::<f64>().unwrap_or(0.0)
}

enum SizeTok {
    Rel(bool), // true = larger, false = smaller
    Kw(f64),
    Dim(f64, String),
    Pct(f64),
    Calc(f64, String),
}

unsafe extern "C" fn cb_diting_parse_font(info: *const FunctionCallbackInfo) {
    let info = unsafe { &*info };
    let parts = info.get_parts();
    let args = FunctionCallbackArguments::from_function_callback_info_parts(info, &parts);
    let mut rv = ReturnValue::<v8::Value>::from_function_callback_info(info);
    v8::callback_scope!(unsafe scope, info);
    let global = scope.get_current_context().global(scope);
    let input_s = {
        v8::tc_scope!(let tc, scope);
        let Some(s) = args.get(0).to_string(tc) else {
            rv.set_null();
            return;
        };
        if tc.has_caught() {
            rv.set_null();
            return;
        }
        s.to_rust_string_lossy(tc)
    };
    let Some(toks) = tokenize(&input_s) else {
        rv.set_null();
        return;
    };
    let n = toks.len();
    let mut i = 0usize;
    let mut style: Option<&'static str> = None;
    let mut weight: Option<f64> = None;
    let mut weight_num = false;
    let mut style_set = false;
    let mut weight_set = false;
    let mut variant_set = false;
    let mut variant = false;
    let mut st: Option<SizeTok> = None;

    while i < n {
        match &toks[i] {
            Tok::Ws => {
                i += 1;
            }
            Tok::Ident(v) => {
                let k = v.to_ascii_lowercase();
                if k == "normal" {
                    i += 1;
                    continue;
                }
                if k == "italic" || k == "oblique" {
                    if style_set {
                        rv.set_null();
                        return;
                    }
                    style_set = true;
                    style = Some("italic");
                    i += 1;
                    if k == "oblique" {
                        let mut j = i;
                        while j < n && matches!(toks[j], Tok::Ws) {
                            j += 1;
                        }
                        if let Some(Tok::Dim(ang, u)) = toks.get(j) {
                            let deg = match u.as_str() {
                                "deg" => Some(*ang),
                                "grad" => Some(
                                    (*ang * (std::f64::consts::PI / 200.0))
                                        * (180.0 / std::f64::consts::PI),
                                ),
                                "rad" => Some(*ang * 180.0 / std::f64::consts::PI),
                                "turn" => Some(*ang * 360.0),
                                _ => None,
                            };
                            if let Some(d) = deg {
                                if d.is_nan() || d.abs() > 90.0 {
                                    rv.set_null();
                                    return;
                                }
                                style = Some("angle");
                                i = j + 1;
                            }
                        }
                    }
                    continue;
                }
                if k == "small-caps" {
                    if variant_set {
                        rv.set_null();
                        return;
                    }
                    variant_set = true;
                    variant = true;
                    i += 1;
                    continue;
                }
                if k == "bold" || k == "bolder" {
                    if weight_set {
                        rv.set_null();
                        return;
                    }
                    weight_set = true;
                    weight = Some(700.0);
                    i += 1;
                    continue;
                }
                if k == "lighter" {
                    if weight_set {
                        rv.set_null();
                        return;
                    }
                    weight_set = true;
                    weight = Some(100.0);
                    i += 1;
                    continue;
                }
                if is_stretch(&k) {
                    i += 1;
                    continue;
                }
                if k == "larger" || k == "smaller" {
                    st = Some(SizeTok::Rel(k == "larger"));
                    i += 1;
                    break;
                }
                if let Some(sz) = kw_size(&k) {
                    st = Some(SizeTok::Kw(sz));
                    i += 1;
                    break;
                }
                rv.set_null();
                return;
            }
            Tok::Num(v) => {
                if weight_set || !(1.0..=1000.0).contains(v) {
                    rv.set_null();
                    return;
                }
                weight_set = true;
                weight = Some(*v);
                weight_num = true;
                i += 1;
            }
            Tok::Dim(v, u) => {
                if !is_unit(u) {
                    rv.set_null();
                    return;
                }
                st = Some(SizeTok::Dim(*v, u.clone()));
                i += 1;
                break;
            }
            Tok::Pct(v) => {
                st = Some(SizeTok::Pct(*v));
                i += 1;
                break;
            }
            Tok::Func(name) => {
                if !name.eq_ignore_ascii_case("calc") {
                    rv.set_null();
                    return;
                }
                let Some((cv, cu, next_i)) = parse_calc(&toks, i) else {
                    rv.set_null();
                    return;
                };
                st = Some(SizeTok::Calc(cv, cu));
                i = next_i;
                break;
            }
            _ => {
                rv.set_null();
                return;
            }
        }
    }
    let Some(size_tok) = st else {
        rv.set_null();
        return;
    };

    // Optional line-height
    while i < n && matches!(toks[i], Tok::Ws) {
        i += 1;
    }
    if matches!(toks.get(i), Some(Tok::Delim('/'))) {
        i += 1;
        while i < n && matches!(toks[i], Tok::Ws) {
            i += 1;
        }
        match toks.get(i) {
            Some(Tok::Ident(v)) if v.eq_ignore_ascii_case("normal") => i += 1,
            Some(Tok::Num(v)) if *v >= 0.0 => i += 1,
            Some(Tok::Pct(v)) if *v >= 0.0 => i += 1,
            Some(Tok::Dim(v, u)) if is_unit(u) && *v >= 0.0 => i += 1,
            _ => {
                rv.set_null();
                return;
            }
        }
        while i < n && matches!(toks[i], Tok::Ws) {
            i += 1;
        }
    }
    if i >= n {
        rv.set_null();
        return;
    }

    // Families
    let mut fams: Vec<(String, bool)> = Vec::new();
    loop {
        match toks.get(i) {
            Some(Tok::Ident(v)) => {
                if fams.is_empty() && is_css_wide(&v.to_ascii_lowercase()) {
                    rv.set_null();
                    return;
                }
                let mut parts = vec![v.clone()];
                i += 1;
                loop {
                    let mut j = i;
                    while j < n && matches!(toks[j], Tok::Ws) {
                        j += 1;
                    }
                    if let Some(Tok::Ident(nv)) = toks.get(j) {
                        parts.push(nv.clone());
                        i = j + 1;
                    } else {
                        i = j;
                        break;
                    }
                }
                fams.push((parts.join(" "), false));
            }
            Some(Tok::Str(v)) => {
                fams.push((v.clone(), true));
                i += 1;
                let mut j = i;
                while j < n && matches!(toks[j], Tok::Ws) {
                    j += 1;
                }
                if j < n && !matches!(toks[j], Tok::Delim(',')) {
                    rv.set_null();
                    return;
                }
                i = j;
            }
            _ => {
                rv.set_null();
                return;
            }
        }
        if i >= n {
            break;
        }
        if !matches!(toks[i], Tok::Delim(',')) {
            rv.set_null();
            return;
        }
        i += 1;
        while i < n && matches!(toks[i], Tok::Ws) {
            i += 1;
        }
        if i >= n || matches!(toks[i], Tok::Delim(',')) {
            rv.set_null();
            return;
        }
    }

    let mono_unit = fams.len() == 1 && !fams[0].1 && fams[0].0.eq_ignore_ascii_case("monospace");
    let vw = get_prop(scope, global, "innerWidth")
        .and_then(|v| v.number_value(scope))
        .filter(|x| x.is_finite() && *x != 0.0)
        .unwrap_or(1920.0);
    let vh = get_prop(scope, global, "innerHeight")
        .and_then(|v| v.number_value(scope))
        .filter(|x| x.is_finite() && *x != 0.0)
        .unwrap_or(1000.0);

    let is_calc = matches!(size_tok, SizeTok::Calc(_, _));
    let mut px = match size_tok {
        SizeTok::Dim(v, ref u) | SizeTok::Calc(v, ref u) => v * unit_px(u, mono_unit, vw, vh),
        SizeTok::Pct(v) => v * 0.1,
        SizeTok::Kw(v) => v,
        SizeTok::Rel(true) => 12.0,
        SizeTok::Rel(false) => 10.0 * 10.0 / 12.0,
    };
    if !px.is_finite() {
        rv.set_null();
        return;
    }
    if px < 0.0 {
        if is_calc {
            px = 0.0;
        } else {
            rv.set_null();
            return;
        }
    }
    if px > 10000.0 {
        px = 10000.0;
    }

    let wi = weight.map(|w| w.trunc() as i32).unwrap_or(0);
    let mut serial_parts: Vec<String> = Vec::new();
    if style == Some("italic") {
        serial_parts.push("italic".to_string());
    }
    if let Some(w) = weight {
        if w == 700.0 {
            serial_parts.push("bold".to_string());
        } else if w != 400.0 {
            serial_parts.push(wi.to_string());
        }
    }
    if variant {
        serial_parts.push("small-caps".to_string());
    }
    let px_s = serial_px_js(scope, px);
    serial_parts.push(format!("{px_s}px"));
    let fam_serial = fams
        .iter()
        .map(|(n, q)| {
            if serial_quote(n, *q) {
                format!("\"{n}\"")
            } else {
                n.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(", ");
    serial_parts.push(fam_serial);

    let rpx = render_px_js(scope, px);
    let out = v8::Object::new(scope);
    let ser_v = v8_str(scope, &serial_parts.join(" "));
    let rpx_v = v8::Number::new(scope, rpx);
    let wi_v = v8::Integer::new(scope, wi);
    let wn_v = v8::Boolean::new(scope, weight_num);
    let it_v = v8::Boolean::new(scope, style == Some("italic"));
    let sc_v = v8::Boolean::new(scope, variant);
    let fams_arr = v8::Array::new(scope, fams.len() as i32);
    for (idx, (fname, q)) in fams.into_iter().enumerate() {
        let fo = v8::Object::new(scope);
        let nv = v8_str(scope, &fname);
        let qv = v8::Boolean::new(scope, q);
        set_prop(scope, fo, "n", nv.into());
        set_prop(scope, fo, "q", qv.into());
        fams_arr.set_index(scope, idx as u32, fo.into());
    }
    set_prop(scope, out, "serial", ser_v.into());
    set_prop(scope, out, "px", rpx_v.into());
    set_prop(scope, out, "weight", wi_v.into());
    set_prop(scope, out, "weightNum", wn_v.into());
    set_prop(scope, out, "italic", it_v.into());
    set_prop(scope, out, "smallCaps", sc_v.into());
    set_prop(scope, out, "fams", fams_arr.into());
    rv.set(out.into());
}

pub fn install_canvas_font(scope: &mut v8::PinScope<'_, '_>, global: Local<'_, v8::Object>) {
    let wm = new_wm(scope, global).unwrap();
    let f = make_native_fn(scope, cb_diting_parse_font, "_ditingParseFont", 1, None).unwrap();
    install_hidden_val(scope, global, "_dFontSlots", wm.into());
    install_hidden_val(scope, global, "_ditingParseFont", f.into());
}
