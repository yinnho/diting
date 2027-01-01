//! Blink `CSSParserFastPaths`-style fast validation and direct mutation for
//! compile-time-known hot CSS properties (`HOT_CSS_PROPS` + `cssFloat`).
//!
//! Avoids full CSS tokenization, regex validation (`css_decl_accepted_rust`),
//! `to_ascii_lowercase` heap allocations, and shorthand dispatch for common
//! literal values while preserving bit-for-bit CSSOM serialization parity with
//! `mutate_known_standard_prop` (`css_decl.rs`).

use super::super::CssDeclState;
use super::super::fast_api::contains_ascii_ci;

pub(super) enum FastPropMutation {
    Changed,
    Unchanged,
    Fallback,
}

/// True for standard CSS properties that never directly alter Taffy box layout
/// geometry (`offsetWidth`/`offsetHeight`/`offsetLeft`/`offsetTop`), so inline
/// `el.style.<prop> = val` writes can skip stamping `DIRTY_LAYOUT_SELF` while
/// keeping `DIRTY_STYLE_SELF` active (so `StyleTree::layout_hash` still promotes
/// `transform: none <-> <fn>` containing-block transitions or `visibility: collapse`
/// to layout whenever required).
#[inline(always)]
pub(super) fn is_paint_only_css_prop(kebab: &str) -> bool {
    matches!(
        kebab,
        "transform"
            | "opacity"
            | "visibility"
            | "color"
            | "background-color"
            | "border-color"
            | "cursor"
            | "pointer-events"
            | "z-index"
    )
}

/// True when `arg` is a canonical transform translation length (`0`, `0px`,
/// `12px`, `-12.5px`, `50%`) that `canonicalize_css_numeric_tokens` leaves
/// byte-for-byte identical.
#[inline]
fn is_simple_canonical_transform_arg(arg: &str, allow_pct: bool) -> bool {
    if arg == "0" {
        return true;
    }
    let bytes = arg.as_bytes();
    let num_end = if let Some(rest) = bytes.strip_suffix(b"px") {
        rest.len()
    } else if allow_pct && let Some(rest) = bytes.strip_suffix(b"%") {
        rest.len()
    } else {
        return false;
    };
    if num_end == 0 {
        return false;
    }
    let num = &bytes[..num_end];
    let mut i = 0usize;
    let neg = if num[0] == b'-' {
        i = 1;
        true
    } else {
        false
    };
    let int_start = i;
    let mut any_nonzero = false;
    while i < num_end && num[i].is_ascii_digit() {
        if num[i] != b'0' {
            any_nonzero = true;
        }
        i += 1;
    }
    if i == int_start {
        return false;
    }
    let mut has_dot = false;
    if i < num_end {
        if num[i] != b'.' {
            return false;
        }
        has_dot = true;
        i += 1;
        let frac_start = i;
        while i < num_end && num[i].is_ascii_digit() {
            if num[i] != b'0' {
                any_nonzero = true;
            }
            i += 1;
        }
        if i == frac_start || i != num_end {
            return false;
        }
    }
    // `-0px` and `0.0px` canonicalize to `0px` via the slow path.
    any_nonzero || !(neg || has_dot)
}

/// True when `t` is a canonical simple CSS `transform` literal (`none`,
/// `translate(X, Y)`, `translate(X)`, `translateX(X)`, `translateY(Y)`,
/// `translate3d(X, Y, Z)`) that needs no slow-path canonicalization.
#[inline]
fn is_simple_canonical_transform(t: &str) -> bool {
    if t == "none" {
        return true;
    }
    let Some(inner) = t.strip_suffix(')') else {
        return false;
    };
    if let Some(args) = inner.strip_prefix("translate(") {
        if let Some((x, y)) = args.split_once(", ") {
            return !y.contains(',')
                && is_simple_canonical_transform_arg(x, true)
                && is_simple_canonical_transform_arg(y, true);
        }
        return !args.contains(',') && is_simple_canonical_transform_arg(args, true);
    }
    if let Some(arg) = inner
        .strip_prefix("translateX(")
        .or_else(|| inner.strip_prefix("translateY("))
    {
        return !arg.contains(',') && is_simple_canonical_transform_arg(arg, true);
    }
    if let Some(args) = inner.strip_prefix("translate3d(")
        && let Some((x, rest)) = args.split_once(", ")
        && let Some((y, z)) = rest.split_once(", ")
    {
        return !z.contains(',')
            && is_simple_canonical_transform_arg(x, true)
            && is_simple_canonical_transform_arg(y, true)
            && is_simple_canonical_transform_arg(z, false);
    }
    false
}

#[inline(always)]
fn is_hot_shorthand(kebab: &str) -> bool {
    matches!(
        kebab,
        "margin"
            | "padding"
            | "overflow"
            | "flex"
            | "border"
            | "border-color"
            | "background"
            | "transition"
    )
}

#[inline(always)]
fn match_css_wide_kw(t: &str) -> Option<&'static str> {
    if t.eq_ignore_ascii_case("inherit") {
        Some("inherit")
    } else if t.eq_ignore_ascii_case("initial") {
        Some("initial")
    } else if t.eq_ignore_ascii_case("unset") {
        Some("unset")
    } else if t.eq_ignore_ascii_case("revert") {
        Some("revert")
    } else if t.eq_ignore_ascii_case("revert-layer") {
        Some("revert-layer")
    } else {
        None
    }
}

#[inline]
fn match_display_kw(t: &str) -> Option<&'static str> {
    // Fast exact lowercase check for the top ~99% of JS `style.display` writes.
    match t {
        "none" => return Some("none"),
        "block" => return Some("block"),
        "inline" => return Some("inline"),
        "inline-block" => return Some("inline-block"),
        "flex" => return Some("flex"),
        "grid" => return Some("grid"),
        "contents" => return Some("contents"),
        "table" => return Some("table"),
        "inline-flex" => return Some("inline-flex"),
        "inline-grid" => return Some("inline-grid"),
        "flow-root" => return Some("flow-root"),
        "list-item" => return Some("list-item"),
        "inline-table" => return Some("inline-table"),
        "table-row" => return Some("table-row"),
        "table-cell" => return Some("table-cell"),
        "table-row-group" => return Some("table-row-group"),
        "table-header-group" => return Some("table-header-group"),
        "table-footer-group" => return Some("table-footer-group"),
        "table-column" => return Some("table-column"),
        "table-column-group" => return Some("table-column-group"),
        "table-caption" => return Some("table-caption"),
        "ruby" => return Some("ruby"),
        "ruby-base" => return Some("ruby-base"),
        "ruby-text" => return Some("ruby-text"),
        "-webkit-box" => return Some("-webkit-box"),
        "-webkit-inline-box" => return Some("-webkit-inline-box"),
        "inherit" => return Some("inherit"),
        "initial" => return Some("initial"),
        "unset" => return Some("unset"),
        "revert" => return Some("revert"),
        "revert-layer" => return Some("revert-layer"),
        _ => {}
    }
    if !t.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    const ALL: &[&str] = &[
        "none",
        "block",
        "inline",
        "inline-block",
        "flex",
        "inline-flex",
        "grid",
        "inline-grid",
        "contents",
        "flow-root",
        "list-item",
        "table",
        "inline-table",
        "table-row",
        "table-cell",
        "table-row-group",
        "table-header-group",
        "table-footer-group",
        "table-column",
        "table-column-group",
        "table-caption",
        "ruby",
        "ruby-base",
        "ruby-text",
        "-webkit-box",
        "-webkit-inline-box",
    ];
    ALL.iter()
        .copied()
        .find(|&kw| t.eq_ignore_ascii_case(kw))
        .or_else(|| match_css_wide_kw(t))
}

#[inline]
fn match_visibility_kw(t: &str) -> Option<&'static str> {
    match t {
        "visible" => return Some("visible"),
        "hidden" => return Some("hidden"),
        "collapse" => return Some("collapse"),
        "inherit" => return Some("inherit"),
        "initial" => return Some("initial"),
        "unset" => return Some("unset"),
        "revert" => return Some("revert"),
        "revert-layer" => return Some("revert-layer"),
        _ => {}
    }
    if !t.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    ["visible", "hidden", "collapse"]
        .into_iter()
        .find(|&kw| t.eq_ignore_ascii_case(kw))
        .or_else(|| match_css_wide_kw(t))
}

#[inline]
fn match_position_kw(t: &str) -> Option<&'static str> {
    match t {
        "static" => return Some("static"),
        "relative" => return Some("relative"),
        "absolute" => return Some("absolute"),
        "fixed" => return Some("fixed"),
        "sticky" => return Some("sticky"),
        "inherit" => return Some("inherit"),
        "initial" => return Some("initial"),
        "unset" => return Some("unset"),
        "revert" => return Some("revert"),
        "revert-layer" => return Some("revert-layer"),
        _ => {}
    }
    if !t.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    ["static", "relative", "absolute", "fixed", "sticky"]
        .into_iter()
        .find(|&kw| t.eq_ignore_ascii_case(kw))
        .or_else(|| match_css_wide_kw(t))
}

#[inline]
fn match_overflow_kw(t: &str) -> Option<&'static str> {
    match t {
        "visible" => return Some("visible"),
        "hidden" => return Some("hidden"),
        "auto" => return Some("auto"),
        "scroll" => return Some("scroll"),
        "clip" => return Some("clip"),
        "inherit" => return Some("inherit"),
        "initial" => return Some("initial"),
        "unset" => return Some("unset"),
        "revert" => return Some("revert"),
        "revert-layer" => return Some("revert-layer"),
        _ => {}
    }
    if !t.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    ["visible", "hidden", "clip", "scroll", "auto"]
        .into_iter()
        .find(|&kw| t.eq_ignore_ascii_case(kw))
        .or_else(|| match_css_wide_kw(t))
}

/// True when `t` is already in canonical CSSOM length/percentage form that
/// passes both `canonicalize_css_numeric_tokens` unchanged and
/// `css_decl_accepted_rust`:
/// - `"0"`
/// - `"auto"` (or `"none"` when `allow_none`)
/// - `[-]<digits>[.<digits>](px|%)` without leading `+`, without leading `.`,
///   without exponent, and without `-0` (which canonicalizes to `0`).
#[inline]
fn is_simple_canonical_length(t: &str, allow_negative: bool, allow_none: bool) -> bool {
    if t == "0" || t == "auto" || (allow_none && t == "none") {
        return true;
    }
    let bytes = t.as_bytes();
    let num_end = if let Some(rest) = bytes.strip_suffix(b"px") {
        rest.len()
    } else if let Some(rest) = bytes.strip_suffix(b"%") {
        rest.len()
    } else {
        return false;
    };
    if num_end == 0 {
        return false;
    }
    let num = &bytes[..num_end];
    let mut i = 0usize;
    let neg = if num[0] == b'-' {
        if !allow_negative {
            return false;
        }
        i = 1;
        true
    } else {
        false
    };
    let int_start = i;
    let mut any_nonzero = false;
    while i < num_end && num[i].is_ascii_digit() {
        if num[i] != b'0' {
            any_nonzero = true;
        }
        i += 1;
    }
    if i == int_start {
        return false;
    }
    if i < num_end {
        if num[i] != b'.' {
            return false;
        }
        i += 1;
        let frac_start = i;
        while i < num_end && num[i].is_ascii_digit() {
            if num[i] != b'0' {
                any_nonzero = true;
            }
            i += 1;
        }
        if i == frac_start || i != num_end {
            return false;
        }
    }
    // `-0px` / `-0.0%` canonicalize to `0px` / `0%` via the slow path.
    !neg || any_nonzero
}

/// True when `t` is already in exact `f64::to_string()` canonical form for
/// `opacity` (`"0"`, `"1"`, or `"0.<1..=6 digits ending in 1..=9>"`).
#[inline]
fn is_simple_canonical_opacity(t: &str) -> bool {
    if t == "0" || t == "1" {
        return true;
    }
    let bytes = t.as_bytes();
    if bytes.len() >= 3 && bytes.len() <= 8 && bytes[0] == b'0' && bytes[1] == b'.' {
        let frac = &bytes[2..];
        return frac.iter().all(u8::is_ascii_digit) && *frac.last().unwrap() != b'0';
    }
    false
}

/// True when `t` is already in canonical `i32::to_string()` form or `"auto"`.
#[inline]
fn is_simple_canonical_z_index(t: &str) -> bool {
    if t == "auto" || t == "0" {
        return true;
    }
    let bytes = t.as_bytes();
    let start = usize::from(bytes.first() == Some(&b'-'));
    let digits = &bytes[start..];
    !digits.is_empty()
        && digits.len() <= 9
        && digits[0] >= b'1'
        && digits[0] <= b'9'
        && digits[1..].iter().all(u8::is_ascii_digit)
}

#[inline]
fn finish_simple_slot(st: &mut CssDeclState, kebab: &str, val: &str) -> FastPropMutation {
    let ch = st.set_one_slot(kebab, val, false, false, false);
    if !st.url_bases.is_empty() {
        st.url_bases.remove(kebab);
    }
    if ch {
        FastPropMutation::Changed
    } else {
        FastPropMutation::Unchanged
    }
}

/// Blink `CSSParserFastPaths` fast mutation for a compile-time-known standard
/// hot CSS property (`HOT_CSS_PROPS` + `float`) with non-`!important` priority.
#[inline]
pub(super) fn try_mutate_hot_prop_fast(
    st: &mut CssDeclState,
    kebab: &str,
    is_empty_remove: bool,
    v_str: &str,
) -> FastPropMutation {
    if is_empty_remove {
        if !is_hot_shorthand(kebab) {
            let ch = st.remove(kebab);
            if ch && !st.url_bases.is_empty() {
                st.url_bases.remove(kebab);
            }
            return if ch {
                FastPropMutation::Changed
            } else {
                FastPropMutation::Unchanged
            };
        }
        return FastPropMutation::Fallback;
    }

    let t = v_str.trim();
    if t.is_empty() {
        return FastPropMutation::Unchanged;
    }

    match kebab {
        "display" => {
            if let Some(kw) = match_display_kw(t) {
                return finish_simple_slot(st, "display", kw);
            }
            if contains_ascii_ci(t, b"var(") {
                return FastPropMutation::Fallback;
            }
            FastPropMutation::Unchanged
        }
        "visibility" => {
            if let Some(kw) = match_visibility_kw(t) {
                return finish_simple_slot(st, "visibility", kw);
            }
            if contains_ascii_ci(t, b"var(") {
                return FastPropMutation::Fallback;
            }
            FastPropMutation::Unchanged
        }
        "position" => {
            if let Some(kw) = match_position_kw(t) {
                return finish_simple_slot(st, "position", kw);
            }
            if contains_ascii_ci(t, b"var(") {
                return FastPropMutation::Fallback;
            }
            FastPropMutation::Unchanged
        }
        "overflow-x" | "overflow-y" => {
            if let Some(kw) = match_overflow_kw(t) {
                return finish_simple_slot(st, kebab, kw);
            }
            if contains_ascii_ci(t, b"var(") {
                return FastPropMutation::Fallback;
            }
            FastPropMutation::Unchanged
        }
        "overflow" => {
            if let Some(kw) = match_overflow_kw(t) {
                st.remove("overflow");
                let mut ch = st.set_one_slot("overflow-x", kw, false, false, false);
                ch |= st.set_one_slot("overflow-y", kw, false, false, false);
                return if ch {
                    FastPropMutation::Changed
                } else {
                    FastPropMutation::Unchanged
                };
            }
            FastPropMutation::Fallback
        }
        "pointer-events" => {
            if matches!(t, "none" | "auto") {
                return finish_simple_slot(st, "pointer-events", t);
            }
            FastPropMutation::Fallback
        }
        "box-sizing" => {
            if matches!(t, "border-box" | "content-box") {
                return finish_simple_slot(st, "box-sizing", t);
            }
            FastPropMutation::Fallback
        }
        "text-align" => {
            if matches!(t, "left" | "right" | "center" | "justify" | "start" | "end") {
                return finish_simple_slot(st, "text-align", t);
            }
            FastPropMutation::Fallback
        }
        "white-space" => {
            if matches!(t, "normal" | "nowrap" | "pre" | "pre-wrap" | "pre-line") {
                return finish_simple_slot(st, "white-space", t);
            }
            FastPropMutation::Fallback
        }
        "cursor" => {
            if matches!(
                t,
                "pointer"
                    | "default"
                    | "auto"
                    | "none"
                    | "text"
                    | "move"
                    | "grab"
                    | "grabbing"
                    | "not-allowed"
            ) {
                return finish_simple_slot(st, "cursor", t);
            }
            FastPropMutation::Fallback
        }
        "float" => {
            if matches!(t, "left" | "right" | "none") {
                return finish_simple_slot(st, "float", t);
            }
            FastPropMutation::Fallback
        }
        "left" | "top" | "right" | "bottom" | "margin-top" | "margin-right" | "margin-bottom"
        | "margin-left" => {
            if is_simple_canonical_length(t, true, false) {
                return finish_simple_slot(st, kebab, t);
            }
            FastPropMutation::Fallback
        }
        "width" | "height" | "min-width" | "min-height" | "padding-top" | "padding-right"
        | "padding-bottom" | "padding-left" => {
            if is_simple_canonical_length(t, false, false) {
                return finish_simple_slot(st, kebab, t);
            }
            FastPropMutation::Fallback
        }
        "max-width" | "max-height" => {
            if is_simple_canonical_length(t, false, true) {
                return finish_simple_slot(st, kebab, t);
            }
            FastPropMutation::Fallback
        }
        "transform" => {
            if is_simple_canonical_transform(t) {
                return finish_simple_slot(st, "transform", t);
            }
            FastPropMutation::Fallback
        }
        "opacity" => {
            if is_simple_canonical_opacity(t) {
                return finish_simple_slot(st, "opacity", t);
            }
            FastPropMutation::Fallback
        }
        "z-index" => {
            if is_simple_canonical_z_index(t) {
                return finish_simple_slot(st, "z-index", t);
            }
            FastPropMutation::Fallback
        }
        _ => FastPropMutation::Fallback,
    }
}
