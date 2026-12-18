//! Pre-parsed CSS declaration block attached to [`crate::ParsedRule`].
//!
//! Tokenizing a rule's declaration block once at stylesheet parse time
//! eliminates repeated per-element re-splitting across the cascade's
//! font-size pre-pass, custom-property pass, normal pass, and `!important`
//! pass — and replaces the `declarations.contains("--")` heuristic (which
//! false-positives on every rule referencing `var(--token)`) with exact
//! precomputed flags.

use crate::has_unquoted_unescaped_char;
use crate::vars::{is_valid_custom_prop_name, strip_css_comments};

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

/// Pre-parsed declarations plus O(1) summary flags for one declaration block.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct ParsedDeclBlock {
    pub(crate) decls: Box<[ParsedDecl]>,
    flags: u16,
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

/// Find the first top-level `:` in a single declaration chunk (outside quotes,
/// backslash escapes, comments, and `()` / `[]` / `{}`).
fn find_top_level_colon(chunk: &str) -> Option<usize> {
    let bytes = chunk.as_bytes();
    let mut quote: Option<u8> = None;
    let mut depth = 0i32;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 1;
                if i < bytes.len() {
                    i += chunk[i..].chars().next().map_or(1, char::len_utf8);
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
                i += chunk[i..].chars().next().map_or(1, char::len_utf8);
            }
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = (depth - 1).max(0),
            b':' if depth == 0 => return Some(i),
            _ => {}
        }
        i += 1;
    }
    None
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
        // value contains an unquoted, unescaped `{`, while keeping quoted
        // strings like `content: "{ }"`.
        if has_unquoted_unescaped_char(raw_val, '{') {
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
        }
        if has_revert {
            flags |= FLAG_HAS_REVERT;
        }
        if name_lower == "font-size" {
            flags |= FLAG_HAS_FONT_SIZE;
        } else if name_lower == "all" {
            flags |= FLAG_HAS_ALL;
        } else if name_lower == "animation"
            || name_lower.starts_with("animation-")
            || name_lower == "-webkit-animation"
            || name_lower.starts_with("-webkit-animation-")
        {
            flags |= FLAG_HAS_ANIMATION_DECL;
        } else if name_lower == "transition"
            || name_lower.starts_with("transition-")
            || name_lower == "-webkit-transition"
            || name_lower.starts_with("-webkit-transition-")
        {
            flags |= FLAG_HAS_TRANSITION_DECL;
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

    let bytes = css.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut start = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 1;
                if i < bytes.len() {
                    i += css[i..].chars().next().map_or(1, char::len_utf8);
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
                i += css[i..].chars().next().map_or(1, char::len_utf8);
            }
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = (depth - 1).max(0),
            b';' if depth == 0 => {
                push_chunk(&css[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < css.len() {
        push_chunk(&css[start..]);
    }
    ParsedDeclBlock {
        decls: decls.into_boxed_slice(),
        flags,
    }
}
