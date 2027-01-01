//! Lightweight GLSL ES 1.00 / 3.00 preprocessor.
//!
//! Resolves comments, line continuations, `#define` (object-like and
//! function-like macros), `#undef`, `#ifdef`/`#ifndef`/`#if`/`#elif`/`#else`/
//! `#endif` conditionals (with full integer constant expression evaluation),
//! and detects the GLSL ES version before declaration extraction and Vulkan
//! GLSL 460 rewriting.

use rustc_hash::{FxHashMap, FxHashSet};

#[derive(Clone, Debug)]
enum MacroDef {
    Object(String),
    Func { params: Vec<String>, body: String },
}

#[derive(Clone, Copy, Debug)]
struct CondFrame {
    parent_active: bool,
    branch_taken: bool,
    current_active: bool,
    seen_else: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct PreprocessedGlsl {
    pub code: String,
    #[allow(dead_code)]
    pub is_es3: bool,
}

/// Strip `//` and `/* ... */` comments (preserving line breaks) and splice
/// backslash-newline continuations.
fn strip_comments_and_continuations(src: &str) -> String {
    let bytes = src.as_bytes();
    let n = bytes.len();
    let mut no_cont = String::with_capacity(n);
    let mut i = 0;
    while i < n {
        if bytes[i] == b'\\' {
            if i + 1 < n && bytes[i + 1] == b'\n' {
                i += 2;
                continue;
            }
            if i + 2 < n && bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n' {
                i += 3;
                continue;
            }
        }
        let ch = src[i..].chars().next().unwrap();
        no_cont.push(ch);
        i += ch.len_utf8();
    }

    let b = no_cont.as_bytes();
    let len = b.len();
    let mut out = String::with_capacity(len);
    let mut j = 0;
    while j < len {
        if j + 1 < len && b[j] == b'/' && b[j + 1] == b'/' {
            j += 2;
            while j < len && b[j] != b'\n' {
                j += 1;
            }
            continue;
        }
        if j + 1 < len && b[j] == b'/' && b[j + 1] == b'*' {
            j += 2;
            out.push(' ');
            while j + 1 < len && !(b[j] == b'*' && b[j + 1] == b'/') {
                if b[j] == b'\n' {
                    out.push('\n');
                }
                j += 1;
            }
            if j + 1 < len {
                j += 2;
            } else {
                j = len;
            }
            continue;
        }
        if b[j] == b'\r' {
            j += 1;
            continue;
        }
        let ch = no_cont[j..].chars().next().unwrap();
        out.push(ch);
        j += ch.len_utf8();
    }
    out
}

#[inline]
fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

#[inline]
fn is_ident_cont(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Preprocess GLSL ES 1.00 / 3.00 source into flat, directive-free GLSL.
pub(crate) fn preprocess_glsl(src: &str) -> PreprocessedGlsl {
    let clean = strip_comments_and_continuations(src);
    let mut defines: FxHashMap<String, MacroDef> = FxHashMap::default();
    defines.insert("GL_ES".to_string(), MacroDef::Object("1".to_string()));
    defines.insert(
        "GL_FRAGMENT_PRECISION_HIGH".to_string(),
        MacroDef::Object("1".to_string()),
    );
    defines.insert(
        "__VERSION__".to_string(),
        MacroDef::Object("100".to_string()),
    );

    let mut is_es3 = false;
    let mut stack: Vec<CondFrame> = Vec::new();
    let mut active_lines: Vec<String> = Vec::new();

    // Pending buffer for multi-line function-like macro invocations.
    let mut pending_text = String::new();

    let flush_pending =
        |pending: &mut String, defines: &FxHashMap<String, MacroDef>, out: &mut Vec<String>| {
            if !pending.is_empty() {
                let expanded = expand_macros(pending, defines, &mut FxHashSet::default(), 0);
                out.push(expanded);
                pending.clear();
            }
        };

    for raw_line in clean.lines() {
        let trimmed = raw_line.trim_start();
        let is_active = stack.last().is_none_or(|f| f.current_active);

        if let Some(rest) = trimmed.strip_prefix('#') {
            flush_pending(&mut pending_text, &defines, &mut active_lines);
            let rest = rest.trim_start();
            let dir_end = rest
                .bytes()
                .position(|b| !is_ident_cont(b))
                .unwrap_or(rest.len());
            let dir = &rest[..dir_end];
            let arg = rest[dir_end..].trim();

            match dir {
                "version" => {
                    if arg.starts_with("300") || arg.starts_with("310") || arg.starts_with("320") {
                        is_es3 = true;
                        defines.insert(
                            "__VERSION__".to_string(),
                            MacroDef::Object("300".to_string()),
                        );
                    }
                }
                "extension" | "pragma" | "line" | "error" | "" => {}
                "define" if is_active => {
                    parse_define(arg, &mut defines);
                }
                "undef" if is_active => {
                    let name_end = arg
                        .bytes()
                        .position(|b| !is_ident_cont(b))
                        .unwrap_or(arg.len());
                    if name_end > 0 {
                        defines.remove(&arg[..name_end]);
                    }
                }
                "ifdef" => {
                    let name_end = arg
                        .bytes()
                        .position(|b| !is_ident_cont(b))
                        .unwrap_or(arg.len());
                    let cond = is_active && name_end > 0 && defines.contains_key(&arg[..name_end]);
                    stack.push(CondFrame {
                        parent_active: is_active,
                        branch_taken: cond,
                        current_active: cond,
                        seen_else: false,
                    });
                }
                "ifndef" => {
                    let name_end = arg
                        .bytes()
                        .position(|b| !is_ident_cont(b))
                        .unwrap_or(arg.len());
                    let cond =
                        is_active && (name_end == 0 || !defines.contains_key(&arg[..name_end]));
                    stack.push(CondFrame {
                        parent_active: is_active,
                        branch_taken: cond,
                        current_active: cond,
                        seen_else: false,
                    });
                }
                "if" => {
                    let cond = is_active && eval_if_expr(arg, &defines) != 0;
                    stack.push(CondFrame {
                        parent_active: is_active,
                        branch_taken: cond,
                        current_active: cond,
                        seen_else: false,
                    });
                }
                "elif" => {
                    if let Some(top) = stack.last_mut()
                        && !top.seen_else
                    {
                        if top.parent_active && !top.branch_taken {
                            let cond = eval_if_expr(arg, &defines) != 0;
                            top.current_active = cond;
                            if cond {
                                top.branch_taken = true;
                            }
                        } else {
                            top.current_active = false;
                        }
                    }
                }
                "else" => {
                    if let Some(top) = stack.last_mut()
                        && !top.seen_else
                    {
                        top.seen_else = true;
                        top.current_active = top.parent_active && !top.branch_taken;
                        if top.current_active {
                            top.branch_taken = true;
                        }
                    }
                }
                "endif" => {
                    stack.pop();
                }
                _ => {}
            }
            continue;
        }

        if !is_active {
            continue;
        }

        if !pending_text.is_empty() {
            pending_text.push('\n');
            pending_text.push_str(raw_line);
            if !has_unclosed_func_macro(&pending_text, &defines) {
                flush_pending(&mut pending_text, &defines, &mut active_lines);
            }
        } else if has_unclosed_func_macro(raw_line, &defines) {
            pending_text.push_str(raw_line);
        } else if !raw_line.trim().is_empty() {
            let expanded = expand_macros(raw_line, &defines, &mut FxHashSet::default(), 0);
            active_lines.push(expanded);
        }
    }

    flush_pending(&mut pending_text, &defines, &mut active_lines);

    PreprocessedGlsl {
        code: active_lines.join("\n"),
        is_es3,
    }
}

fn parse_define(arg: &str, defines: &mut FxHashMap<String, MacroDef>) {
    let bytes = arg.as_bytes();
    if bytes.is_empty() || !is_ident_start(bytes[0]) {
        return;
    }
    let name_end = bytes
        .iter()
        .position(|&b| !is_ident_cont(b))
        .unwrap_or(bytes.len());
    let name = arg[..name_end].to_string();
    let rest = &arg[name_end..];

    // Function-like macro ONLY if `(` immediately follows the name (no space).
    if let Some(after_open) = rest.strip_prefix('(')
        && let Some(close_pos) = after_open.find(')')
    {
        let params_raw = &after_open[..close_pos];
        let params: Vec<String> = params_raw
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .collect();
        let body = after_open[close_pos + 1..].trim().to_string();
        defines.insert(name, MacroDef::Func { params, body });
        return;
    }

    let body = rest.trim().to_string();
    defines.insert(name, MacroDef::Object(body));
}

fn has_unclosed_func_macro(text: &str, defines: &FxHashMap<String, MacroDef>) -> bool {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut i = 0;
    while i < n {
        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < n && is_ident_cont(bytes[i]) {
                i += 1;
            }
            let ident = &text[start..i];
            if matches!(defines.get(ident), Some(MacroDef::Func { .. })) {
                let mut k = i;
                while k < n && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                if k < n && bytes[k] == b'(' {
                    let mut depth = 0i32;
                    while k < n {
                        if bytes[k] == b'(' {
                            depth += 1;
                        } else if bytes[k] == b')' {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        k += 1;
                    }
                    if depth > 0 {
                        return true;
                    }
                }
            }
        } else {
            i += 1;
        }
    }
    false
}

fn expand_macros(
    input: &str,
    defines: &FxHashMap<String, MacroDef>,
    expanding: &mut FxHashSet<String>,
    depth: u32,
) -> String {
    if depth > 32 || defines.is_empty() {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut i = 0;

    while i < n {
        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < n && is_ident_cont(bytes[i]) {
                i += 1;
            }
            let ident = &input[start..i];
            if !expanding.contains(ident)
                && let Some(def) = defines.get(ident)
            {
                match def {
                    MacroDef::Object(body) => {
                        expanding.insert(ident.to_string());
                        let expanded = expand_macros(body, defines, expanding, depth + 1);
                        expanding.remove(ident);
                        out.push_str(&expanded);
                        continue;
                    }
                    MacroDef::Func { params, body } => {
                        let mut k = i;
                        while k < n && bytes[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        if k < n
                            && bytes[k] == b'('
                            && let Some((call_args, next_idx)) = parse_macro_call_args(input, k)
                        {
                            let expanded_args: Vec<String> = call_args
                                .iter()
                                .map(|a| expand_macros(a, defines, expanding, depth + 1))
                                .collect();
                            let substituted = substitute_params(body, params, &expanded_args);
                            expanding.insert(ident.to_string());
                            let expanded =
                                expand_macros(&substituted, defines, expanding, depth + 1);
                            expanding.remove(ident);
                            out.push_str(&expanded);
                            i = next_idx;
                            continue;
                        }
                    }
                }
            }
            out.push_str(ident);
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn parse_macro_call_args(input: &str, open_paren: usize) -> Option<(Vec<String>, usize)> {
    let bytes = input.as_bytes();
    let n = bytes.len();
    if open_paren >= n || bytes[open_paren] != b'(' {
        return None;
    }
    let mut args = Vec::new();
    let mut depth = 1i32;
    let mut arg_start = open_paren + 1;
    let mut i = open_paren + 1;
    while i < n {
        match bytes[i] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    let slice = input[arg_start..i].trim();
                    if !(args.is_empty() && slice.is_empty()) {
                        args.push(slice.to_string());
                    }
                    return Some((args, i + 1));
                }
            }
            b',' if depth == 1 => {
                args.push(input[arg_start..i].trim().to_string());
                arg_start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn substitute_params(body: &str, params: &[String], args: &[String]) -> String {
    if params.is_empty() {
        return body.to_string();
    }
    let bytes = body.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut i = 0;
    while i < n {
        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < n && is_ident_cont(bytes[i]) {
                i += 1;
            }
            let ident = &body[start..i];
            if let Some(pidx) = params.iter().position(|p| p == ident) {
                if let Some(val) = args.get(pidx) {
                    out.push_str(val);
                }
            } else {
                out.push_str(ident);
            }
        } else if i + 1 < n && bytes[i] == b'#' && bytes[i + 1] == b'#' {
            // Token pasting `a ## b`: trim trailing spaces and skip following spaces.
            while out.ends_with(' ') || out.ends_with('\t') {
                out.pop();
            }
            i += 2;
            while i < n && (bytes[i] == b' ' || bytes[i] == b'\t') {
                i += 1;
            }
        } else {
            let ch = body[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

// ---------------------------------------------------------------------------
// `#if` / `#elif` constant integer expression evaluator
// ---------------------------------------------------------------------------

fn resolve_defined_ops(expr: &str, defines: &FxHashMap<String, MacroDef>) -> String {
    let bytes = expr.as_bytes();
    let n = bytes.len();
    let mut out = String::with_capacity(n);
    let mut i = 0;
    while i < n {
        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < n && is_ident_cont(bytes[i]) {
                i += 1;
            }
            let ident = &expr[start..i];
            if ident == "defined" {
                let mut k = i;
                while k < n && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                let has_paren = k < n && bytes[k] == b'(';
                if has_paren {
                    k += 1;
                    while k < n && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                }
                let ns = k;
                while k < n && is_ident_cont(bytes[k]) {
                    k += 1;
                }
                let target = &expr[ns..k];
                if has_paren {
                    while k < n && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    if k < n && bytes[k] == b')' {
                        k += 1;
                    }
                }
                out.push(if !target.is_empty() && defines.contains_key(target) {
                    '1'
                } else {
                    '0'
                });
                i = k;
                continue;
            }
            out.push_str(ident);
        } else {
            let ch = expr[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PpTok {
    Int(i64),
    Op(&'static str),
    LParen,
    RParen,
    Question,
    Colon,
}

fn lex_pp_expr(s: &str) -> Vec<PpTok> {
    let bytes = s.as_bytes();
    let n = bytes.len();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < n {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if bytes[i].is_ascii_digit() {
            let start = i;
            if bytes[i] == b'0' && i + 1 < n && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X') {
                i += 2;
                while i < n && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
                let v = i64::from_str_radix(&s[start + 2..i], 16).unwrap_or(0);
                while i < n && matches!(bytes[i], b'u' | b'U' | b'l' | b'L') {
                    i += 1;
                }
                toks.push(PpTok::Int(v));
            } else {
                while i < n && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                let v = s[start..i].parse::<i64>().unwrap_or(0);
                while i < n && matches!(bytes[i], b'u' | b'U' | b'l' | b'L') {
                    i += 1;
                }
                toks.push(PpTok::Int(v));
            }
            continue;
        }
        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < n && is_ident_cont(bytes[i]) {
                i += 1;
            }
            let ident = &s[start..i];
            // Unexpanded identifiers evaluate to 0 in GLSL `#if` (except `true`).
            let val = if ident == "true" { 1 } else { 0 };
            toks.push(PpTok::Int(val));
            continue;
        }
        if i + 1 < n {
            let two = &s[i..i + 2];
            let matched = match two {
                "||" => Some("||"),
                "&&" => Some("&&"),
                "==" => Some("=="),
                "!=" => Some("!="),
                "<=" => Some("<="),
                ">=" => Some(">="),
                "<<" => Some("<<"),
                ">>" => Some(">>"),
                _ => None,
            };
            if let Some(op) = matched {
                toks.push(PpTok::Op(op));
                i += 2;
                continue;
            }
        }
        match bytes[i] {
            b'(' => toks.push(PpTok::LParen),
            b')' => toks.push(PpTok::RParen),
            b'?' => toks.push(PpTok::Question),
            b':' => toks.push(PpTok::Colon),
            b'+' => toks.push(PpTok::Op("+")),
            b'-' => toks.push(PpTok::Op("-")),
            b'*' => toks.push(PpTok::Op("*")),
            b'/' => toks.push(PpTok::Op("/")),
            b'%' => toks.push(PpTok::Op("%")),
            b'!' => toks.push(PpTok::Op("!")),
            b'~' => toks.push(PpTok::Op("~")),
            b'<' => toks.push(PpTok::Op("<")),
            b'>' => toks.push(PpTok::Op(">")),
            b'&' => toks.push(PpTok::Op("&")),
            b'|' => toks.push(PpTok::Op("|")),
            b'^' => toks.push(PpTok::Op("^")),
            _ => {}
        }
        i += 1;
    }
    toks
}

struct PpParser {
    toks: Vec<PpTok>,
    pos: usize,
}

impl PpParser {
    fn peek(&self) -> Option<&PpTok> {
        self.toks.get(self.pos)
    }
    fn bump(&mut self) -> Option<PpTok> {
        let t = self.toks.get(self.pos).cloned();
        if t.is_some() {
            self.pos += 1;
        }
        t
    }
    fn eat_op(&mut self, op: &str) -> bool {
        if matches!(self.peek(), Some(PpTok::Op(o)) if *o == op) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_ternary(&mut self) -> i64 {
        let c = self.parse_lor();
        if matches!(self.peek(), Some(PpTok::Question)) {
            self.pos += 1;
            let t = self.parse_ternary();
            if matches!(self.peek(), Some(PpTok::Colon)) {
                self.pos += 1;
            }
            let f = self.parse_ternary();
            if c != 0 { t } else { f }
        } else {
            c
        }
    }

    fn parse_lor(&mut self) -> i64 {
        let mut lhs = self.parse_land();
        while self.eat_op("||") {
            let rhs = self.parse_land();
            lhs = i64::from(lhs != 0 || rhs != 0);
        }
        lhs
    }

    fn parse_land(&mut self) -> i64 {
        let mut lhs = self.parse_bor();
        while self.eat_op("&&") {
            let rhs = self.parse_bor();
            lhs = i64::from(lhs != 0 && rhs != 0);
        }
        lhs
    }

    fn parse_bor(&mut self) -> i64 {
        let mut lhs = self.parse_bxor();
        while self.eat_op("|") {
            lhs |= self.parse_bxor();
        }
        lhs
    }

    fn parse_bxor(&mut self) -> i64 {
        let mut lhs = self.parse_band();
        while self.eat_op("^") {
            lhs ^= self.parse_band();
        }
        lhs
    }

    fn parse_band(&mut self) -> i64 {
        let mut lhs = self.parse_eq();
        while self.eat_op("&") {
            lhs &= self.parse_eq();
        }
        lhs
    }

    fn parse_eq(&mut self) -> i64 {
        let mut lhs = self.parse_rel();
        loop {
            if self.eat_op("==") {
                lhs = i64::from(lhs == self.parse_rel());
            } else if self.eat_op("!=") {
                lhs = i64::from(lhs != self.parse_rel());
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_rel(&mut self) -> i64 {
        let mut lhs = self.parse_shift();
        loop {
            if self.eat_op("<=") {
                lhs = i64::from(lhs <= self.parse_shift());
            } else if self.eat_op(">=") {
                lhs = i64::from(lhs >= self.parse_shift());
            } else if self.eat_op("<") {
                lhs = i64::from(lhs < self.parse_shift());
            } else if self.eat_op(">") {
                lhs = i64::from(lhs > self.parse_shift());
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_shift(&mut self) -> i64 {
        let mut lhs = self.parse_add();
        loop {
            if self.eat_op("<<") {
                let r = (self.parse_add() & 63) as u32;
                lhs = lhs.wrapping_shl(r);
            } else if self.eat_op(">>") {
                let r = (self.parse_add() & 63) as u32;
                lhs = lhs.wrapping_shr(r);
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_add(&mut self) -> i64 {
        let mut lhs = self.parse_mul();
        loop {
            if self.eat_op("+") {
                lhs = lhs.wrapping_add(self.parse_mul());
            } else if self.eat_op("-") {
                lhs = lhs.wrapping_sub(self.parse_mul());
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_mul(&mut self) -> i64 {
        let mut lhs = self.parse_unary();
        loop {
            if self.eat_op("*") {
                lhs = lhs.wrapping_mul(self.parse_unary());
            } else if self.eat_op("/") {
                let r = self.parse_unary();
                lhs = if r != 0 { lhs.wrapping_div(r) } else { 0 };
            } else if self.eat_op("%") {
                let r = self.parse_unary();
                lhs = if r != 0 { lhs.wrapping_rem(r) } else { 0 };
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_unary(&mut self) -> i64 {
        if self.eat_op("+") {
            return self.parse_unary();
        }
        if self.eat_op("-") {
            return self.parse_unary().wrapping_neg();
        }
        if self.eat_op("!") {
            return i64::from(self.parse_unary() == 0);
        }
        if self.eat_op("~") {
            return !self.parse_unary();
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> i64 {
        match self.bump() {
            Some(PpTok::Int(v)) => v,
            Some(PpTok::LParen) => {
                let v = self.parse_ternary();
                if matches!(self.peek(), Some(PpTok::RParen)) {
                    self.pos += 1;
                }
                v
            }
            _ => 0,
        }
    }
}

fn eval_if_expr(expr: &str, defines: &FxHashMap<String, MacroDef>) -> i64 {
    let resolved = resolve_defined_ops(expr, defines);
    let expanded = expand_macros(&resolved, defines, &mut FxHashSet::default(), 0);
    let toks = lex_pp_expr(&expanded);
    if toks.is_empty() {
        return 0;
    }
    let mut parser = PpParser { toks, pos: 0 };
    parser.parse_ternary()
}
