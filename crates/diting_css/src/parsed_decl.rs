//! Pre-parsed CSS declaration block attached to [`crate::ParsedRule`].
//!
//! Tokenizing a rule's declaration block once at stylesheet parse time
//! eliminates repeated per-element re-splitting across the cascade's
//! font-size pre-pass, custom-property pass, normal pass, and `!important`
//! pass — and replaces the `declarations.contains("--")` heuristic (which
//! false-positives on every rule referencing `var(--token)`) with exact
//! precomputed flags.

use crate::vars::{extract_var_ref_mask, is_valid_custom_prop_name, strip_css_comments};

/// True when `s` contains an unquoted, unescaped `{` outside `()` / `[]`
/// (indicating a nested rule block rather than a braced `var(...)` argument).
fn has_top_level_open_brace(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    let mut quote: Option<u8> = None;
    let mut paren = 0usize;
    let mut bracket = 0usize;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == b'\\' && i + 1 < b.len() {
                i += 2;
                continue;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == b'\\' && i + 1 < b.len() {
            i += 2;
            continue;
        }
        match c {
            b'"' | b'\'' => quote = Some(c),
            b'(' => paren += 1,
            b')' => paren = paren.saturating_sub(1),
            b'[' => bracket += 1,
            b']' => bracket = bracket.saturating_sub(1),
            b'{' if paren == 0 && bracket == 0 => return true,
            _ => {}
        }
        i += 1;
    }
    false
}

/// CSS Syntax 3 `<declaration-value>` balance check for `--*` custom properties:
/// rejects unmatched `)`, `]`, `}`, mismatched delimiter nesting like `(])`,
/// unclosed quoted strings containing newline (bad-string), and top-level `;`.
fn has_balanced_custom_value(s: &str) -> bool {
    let clean = strip_css_comments(s);
    let b = clean.as_bytes();
    let mut stack: Vec<u8> = Vec::new();
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == b'\\' && i + 1 < b.len() {
                i += 2;
                continue;
            }
            if c == b'\n' || c == b'\r' || c == b'\x0c' {
                return false;
            }
            if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == b'\\' && i + 1 < b.len() {
            i += 2;
            continue;
        }
        match c {
            b'"' | b'\'' => quote = Some(c),
            b'(' | b'[' | b'{' => stack.push(c),
            b')' => {
                if stack.pop() != Some(b'(') {
                    return false;
                }
            }
            b']' => {
                if stack.pop() != Some(b'[') {
                    return false;
                }
            }
            b'}' => {
                if stack.pop() != Some(b'{') {
                    return false;
                }
            }
            b';' if stack.is_empty() => return false,
            _ => {}
        }
        i += 1;
    }
    true
}

/// CSS-wide keyword detected at declaration parse time (avoids per-element
/// `to_ascii_lowercase()` allocations in the apply hot loop).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CssWideKeyword {
    Initial,
    Inherit,
    Unset,
    Revert,
    RevertLayer,
}

impl CssWideKeyword {
    #[inline]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Initial => "initial",
            Self::Inherit => "inherit",
            Self::Unset => "unset",
            Self::Revert => "revert",
            Self::RevertLayer => "revert-layer",
        }
    }

    #[inline]
    pub(crate) fn from_trimmed(v: &str) -> Option<Self> {
        // Fast length reject before ASCII case-insensitive compares.
        match v.len() {
            5 if v.eq_ignore_ascii_case("unset") => Some(Self::Unset),
            6 if v.eq_ignore_ascii_case("revert") => Some(Self::Revert),
            7 if v.eq_ignore_ascii_case("initial") => Some(Self::Initial),
            7 if v.eq_ignore_ascii_case("inherit") => Some(Self::Inherit),
            12 if v.eq_ignore_ascii_case("revert-layer") => Some(Self::RevertLayer),
            _ => None,
        }
    }
}

/// One pre-parsed declaration from a rule or inline style block.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ParsedDecl {
    /// Property name: ASCII-lowercased for standard properties, case-preserved
    /// for `--*` custom properties.
    pub name: String,
    /// Declaration value with any trailing `!important` stripped and trimmed.
    /// For custom properties, empty/whitespace-only values normalize to `" "`
    /// per CSS Variables 1 (w3c/csswg-drafts#9847).
    pub value: String,
    pub important: bool,
    pub is_custom: bool,
    pub has_var: bool,
    pub has_revert: bool,
    pub css_wide: Option<CssWideKeyword>,
}

const FLAG_HAS_CUSTOM_NORMAL: u16 = 1 << 0;
const FLAG_HAS_CUSTOM_IMPORTANT: u16 = 1 << 1;
const FLAG_HAS_NORMAL_DECL: u16 = 1 << 2;
const FLAG_HAS_IMPORTANT_DECL: u16 = 1 << 3;
const FLAG_HAS_VAR_REF: u16 = 1 << 4;
const FLAG_HAS_REVERT: u16 = 1 << 5;
const FLAG_HAS_FONT_SIZE: u16 = 1 << 6;
const FLAG_HAS_ALL: u16 = 1 << 7;
const FLAG_HAS_ANIMATION_DECL: u16 = 1 << 8;
const FLAG_HAS_TRANSITION_DECL: u16 = 1 << 9;
const FLAG_HAS_LINE_HEIGHT: u16 = 1 << 10;
const FLAG_HAS_WM_OR_DIR: u16 = 1 << 11;
const FLAG_HAS_FONT_FAMILY_OR_FONT: u16 = 1 << 12;
const FLAG_HAS_FONT_SHORTHAND: u16 = 1 << 13;
const FLAG_HAS_COLOR: u16 = 1 << 14;

/// Pre-parsed declarations plus O(1) summary flags and `var(--*)` reference
/// Bloom mask for one declaration block.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct ParsedDeclBlock {
    pub(crate) decls: Box<[ParsedDecl]>,
    flags: u16,
    var_ref_mask: u64,
}

impl ParsedDeclBlock {
    #[inline]
    pub fn decls(&self) -> &[ParsedDecl] {
        &self.decls
    }

    #[inline]
    pub fn has_custom_normal(&self) -> bool {
        (self.flags & FLAG_HAS_CUSTOM_NORMAL) != 0
    }

    #[inline]
    pub fn has_custom_important(&self) -> bool {
        (self.flags & FLAG_HAS_CUSTOM_IMPORTANT) != 0
    }

    #[inline]
    pub fn has_custom_prop_decl(&self) -> bool {
        (self.flags & (FLAG_HAS_CUSTOM_NORMAL | FLAG_HAS_CUSTOM_IMPORTANT)) != 0
    }

    #[inline]
    pub fn has_normal_decl(&self) -> bool {
        (self.flags & FLAG_HAS_NORMAL_DECL) != 0
    }

    #[inline]
    pub fn has_important_decl(&self) -> bool {
        (self.flags & FLAG_HAS_IMPORTANT_DECL) != 0
    }

    #[inline]
    pub fn has_any_important(&self) -> bool {
        (self.flags & (FLAG_HAS_IMPORTANT_DECL | FLAG_HAS_CUSTOM_IMPORTANT)) != 0
    }

    #[inline]
    pub fn has_var_ref(&self) -> bool {
        (self.flags & FLAG_HAS_VAR_REF) != 0
    }

    #[inline]
    pub fn has_revert(&self) -> bool {
        (self.flags & FLAG_HAS_REVERT) != 0
    }

    #[inline]
    pub fn has_font_size(&self) -> bool {
        (self.flags & FLAG_HAS_FONT_SIZE) != 0
    }

    #[inline]
    pub fn has_font_size_or_all(&self) -> bool {
        (self.flags & (FLAG_HAS_FONT_SIZE | FLAG_HAS_ALL)) != 0
    }

    #[inline]
    pub fn has_animation_decl(&self) -> bool {
        (self.flags & FLAG_HAS_ANIMATION_DECL) != 0
    }

    #[inline]
    pub fn has_transition_decl(&self) -> bool {
        (self.flags & FLAG_HAS_TRANSITION_DECL) != 0
    }

    #[inline]
    pub fn has_line_height(&self) -> bool {
        (self.flags & FLAG_HAS_LINE_HEIGHT) != 0
    }

    #[inline]
    pub fn has_wm_or_dir(&self) -> bool {
        (self.flags & FLAG_HAS_WM_OR_DIR) != 0
    }

    #[inline]
    pub fn has_font_family_or_font(&self) -> bool {
        (self.flags & FLAG_HAS_FONT_FAMILY_OR_FONT) != 0
    }

    #[inline]
    pub fn has_font_or_all(&self) -> bool {
        (self.flags & (FLAG_HAS_FONT_SHORTHAND | FLAG_HAS_ALL)) != 0
    }

    #[inline]
    pub fn has_color(&self) -> bool {
        (self.flags & FLAG_HAS_COLOR) != 0
    }

    /// 64-bit Bloom bitmask of every custom property referenced via `var(...)`
    /// inside this block (`u64::MAX` conservatively for dynamic `var()` /
    /// `revert` / `all` / custom-property `inherit`).
    #[inline]
    pub fn var_ref_mask(&self) -> u64 {
        self.var_ref_mask
    }
}

/// Fast 64-bit Bloom mask of custom properties referenced via `var(...)` in an
/// inline `style` attribute value (zero allocation when no `var(`, `--`,
/// `revert`, or `all` is present).
///
/// Returns `u64::MAX` conservatively when the inline style declares any custom
/// property (`--*`), `all`, or `revert`, or references a dynamic `var(...)`.
#[inline]
pub fn inline_var_ref_mask(inline_css: &str) -> u64 {
    let has_var = contains_var_ci(inline_css);
    let has_dd = inline_css.contains("--");
    let has_rev = contains_revert_ci(inline_css);
    if !has_var && !has_dd && !has_rev && !contains_all_decl_ci(inline_css) {
        return 0;
    }
    if has_rev {
        return u64::MAX;
    }
    let block = parse_declaration_block(inline_css);
    if block.has_custom_prop_decl() || block.has_revert() {
        return u64::MAX;
    }
    block.var_ref_mask()
}

/// Zero-allocation ASCII case-insensitive prefilter for an `all` property
/// declaration (matches `all` not immediately preceded/followed by ASCII
/// identifier characters).
#[inline]
fn contains_all_decl_ci(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 4 {
        return false;
    }
    let is_ident = |c: u8| c.is_ascii_alphanumeric() || c == b'-' || c == b'_';
    let mut i = 0usize;
    while i + 3 <= b.len() {
        if (b[i] | 0x20) == b'a'
            && (b[i + 1] | 0x20) == b'l'
            && (b[i + 2] | 0x20) == b'l'
            && (i == 0 || !is_ident(b[i - 1]))
            && (i + 3 == b.len() || !is_ident(b[i + 3]))
        {
            return true;
        }
        i += 1;
    }
    false
}

/// Zero-allocation ASCII case-insensitive check for `"var("`.
#[inline]
pub(crate) fn contains_var_ci(s: &str) -> bool {
    s.as_bytes()
        .windows(4)
        .any(|w| w.eq_ignore_ascii_case(b"var("))
}

/// Zero-allocation ASCII case-insensitive check for `"revert"`.
#[inline]
pub(crate) fn contains_revert_ci(s: &str) -> bool {
    s.as_bytes()
        .windows(6)
        .any(|w| w.eq_ignore_ascii_case(b"revert"))
}

/// Strip a trailing `!important` (case-insensitive, allowing whitespace between
/// `!` and `important`) without allocating. UTF-8 safe.
#[inline]
pub(crate) fn strip_important_slice(value: &str) -> (&str, bool) {
    let v = value.trim_end();
    let bytes = v.as_bytes();
    if bytes.len() >= 10 && bytes[bytes.len() - 10..].eq_ignore_ascii_case(b"!important") {
        return (v[..v.len() - 10].trim_end(), true);
    }
    if bytes.len() >= 9 && bytes[bytes.len() - 9..].eq_ignore_ascii_case(b"important") {
        let before_imp = v[..v.len() - 9].trim_end();
        if let Some(before_bang) = before_imp.strip_suffix('!') {
            return (before_bang.trim_end(), true);
        }
    }
    (value, false)
}

/// Scan top-level occurrences of `needle` outside quotes, backslash escapes,
/// CSS comments, and `()` / `[]` / `{}`. Stops early when `on_hit` returns `true`.
fn scan_top_level_byte(input: &str, needle: u8, mut on_hit: impl FnMut(usize) -> bool) {
    let bytes = input.as_bytes();
    let mut quote: Option<u8> = None;
    let mut depth = 0i32;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 1;
                if i < bytes.len() {
                    i += input[i..].chars().next().map_or(1, char::len_utf8);
                }
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        if b == b'\\' {
            i += 1;
            if i < bytes.len() {
                i += input[i..].chars().next().map_or(1, char::len_utf8);
            }
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = (depth - 1).max(0),
            x if x == needle && depth == 0 && on_hit(i) => return,
            _ => {}
        }
        i += 1;
    }
}

/// Find the first top-level `:` in a single declaration chunk (outside quotes,
/// backslash escapes, comments, and `()` / `[]` / `{}`).
fn find_top_level_colon(chunk: &str) -> Option<usize> {
    let mut found = None;
    scan_top_level_byte(chunk, b':', |idx| {
        found = Some(idx);
        true
    });
    found
}

/// Parse a CSS declaration block once into a compact [`ParsedDeclBlock`].
///
/// Handles comments, quoted strings, backslash escapes, balanced `()` / `[]` /
/// `{}` blocks (including nested `var(...)` fallbacks and custom properties
/// holding `{...}`), nested-rule `{` rejection on standard properties,
/// `!important` (including `! important` with whitespace, case-insensitively),
/// and CSS Variables 1 whitespace preservation for `--x: ;` / `--x:;`.
pub fn parse_declaration_block(css: &str) -> ParsedDeclBlock {
    if css.is_empty() {
        return ParsedDeclBlock::default();
    }
    let mut decls = Vec::new();
    let mut flags = 0u16;
    let mut var_ref_mask = 0u64;

    let mut push_chunk = |chunk: &str| {
        let Some(colon) = find_top_level_colon(chunk) else {
            return;
        };
        let raw_name = strip_css_comments(&chunk[..colon]);
        let name = raw_name.trim();
        if name.is_empty() || name.starts_with('!') {
            return;
        }
        let raw_val = &chunk[colon + 1..];
        if name.starts_with("--") {
            if !is_valid_custom_prop_name(name) {
                return;
            }
            let (stripped, important) = strip_important_slice(raw_val);
            if !has_balanced_custom_value(stripped) {
                return;
            }
            // CSS Variables 1 (w3c/csswg-drafts#9847): empty `--x:;` and
            // whitespace-only `--x: ;` both produce a valid `" "` custom value.
            let trimmed = stripped.trim();
            let value = if trimmed.is_empty() {
                " ".to_string()
            } else {
                trimmed.to_string()
            };
            let has_var = contains_var_ci(&value);
            let has_revert = contains_revert_ci(&value);
            let css_wide = CssWideKeyword::from_trimmed(&value);
            if important {
                flags |= FLAG_HAS_CUSTOM_IMPORTANT;
            } else {
                flags |= FLAG_HAS_CUSTOM_NORMAL;
            }
            if has_var {
                flags |= FLAG_HAS_VAR_REF;
                var_ref_mask |= extract_var_ref_mask(&value);
            }
            if has_revert
                || matches!(
                    css_wide,
                    Some(CssWideKeyword::Inherit | CssWideKeyword::Unset)
                )
            {
                var_ref_mask = u64::MAX;
            }
            decls.push(ParsedDecl {
                name: name.to_string(),
                value,
                important,
                is_custom: true,
                has_var,
                has_revert,
                css_wide,
            });
            return;
        }

        // Standard property: drop nested-rule chunks (`&:hover { ... }`) whose
        // value contains a top-level unquoted, unescaped `{` (outside `()`),
        // while keeping quoted strings (`content: "{ }"`) and CSS Values 5
        // braced arguments inside `var({--x})` / `var(--m, {rgb(1, 2, 3)})`.
        if has_top_level_open_brace(raw_val) {
            return;
        }
        let name_lower = name.to_ascii_lowercase();
        let (stripped, important) = strip_important_slice(raw_val.trim());
        let value = stripped.trim().to_string();
        let has_var = contains_var_ci(&value);
        let has_revert = contains_revert_ci(&value);
        let css_wide = CssWideKeyword::from_trimmed(&value);
        if important {
            flags |= FLAG_HAS_IMPORTANT_DECL;
        } else {
            flags |= FLAG_HAS_NORMAL_DECL;
        }
        if has_var {
            flags |= FLAG_HAS_VAR_REF;
            var_ref_mask |= extract_var_ref_mask(&value);
        }
        if has_revert {
            flags |= FLAG_HAS_REVERT;
            var_ref_mask = u64::MAX;
        }
        match name_lower.as_str() {
            "font-size" => flags |= FLAG_HAS_FONT_SIZE,
            "all" => {
                flags |= FLAG_HAS_ALL;
                var_ref_mask = u64::MAX;
            }
            "line-height" => flags |= FLAG_HAS_LINE_HEIGHT,
            "writing-mode" | "direction" => flags |= FLAG_HAS_WM_OR_DIR,
            "font-family" => flags |= FLAG_HAS_FONT_FAMILY_OR_FONT,
            "font" => flags |= FLAG_HAS_FONT_FAMILY_OR_FONT | FLAG_HAS_FONT_SHORTHAND,
            "color" => flags |= FLAG_HAS_COLOR,
            s if s == "animation"
                || s.starts_with("animation-")
                || s == "-webkit-animation"
                || s.starts_with("-webkit-animation-") =>
            {
                flags |= FLAG_HAS_ANIMATION_DECL;
            }
            s if s == "transition"
                || s.starts_with("transition-")
                || s == "-webkit-transition"
                || s.starts_with("-webkit-transition-") =>
            {
                flags |= FLAG_HAS_TRANSITION_DECL;
            }
            _ => {}
        }
        decls.push(ParsedDecl {
            name: name_lower,
            value,
            important,
            is_custom: false,
            has_var,
            has_revert,
            css_wide,
        });
    };

    let mut start = 0usize;
    scan_top_level_byte(css, b';', |i| {
        push_chunk(&css[start..i]);
        start = i + 1;
        false
    });
    if start < css.len() {
        push_chunk(&css[start..]);
    }
    ParsedDeclBlock {
        decls: decls.into_boxed_slice(),
        flags,
        var_ref_mask,
    }
}
