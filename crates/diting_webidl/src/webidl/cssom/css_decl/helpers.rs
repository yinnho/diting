//! Pure-Rust CSSOM helpers for `css_decl_d1h.rs`, `css_dom_d1e.rs`, and `css_rules_d1m.rs`.

use v8::{self, Local};

use crate::webidl::core::v8_util::{prop_obj, prop_str_lossy, set_prop_str};
use crate::webidl::cssom::css_rules_keyframes::{contains_var_ci, is_css_wide_keyword};
use crate::webidl::fetch::blob_form::{call_method, get_prop, v8_str};

/// Logical property groups for CSSOM declaration ordering and shorthand merging
/// (CSSOM §6.7.2 & CSS Logical Properties 1). Returns `(group_id, is_logical)`.
pub(crate) fn logical_prop_group(prop: &str) -> Option<(u8, bool)> {
    match prop {
        "margin-top" | "margin-right" | "margin-bottom" | "margin-left" => Some((1, false)),
        "margin-block-start" | "margin-block-end" | "margin-inline-start" | "margin-inline-end" => {
            Some((1, true))
        }
        "padding-top" | "padding-right" | "padding-bottom" | "padding-left" => Some((2, false)),
        "padding-block-start"
        | "padding-block-end"
        | "padding-inline-start"
        | "padding-inline-end" => Some((2, true)),
        "top" | "right" | "bottom" | "left" => Some((3, false)),
        "inset-block-start" | "inset-block-end" | "inset-inline-start" | "inset-inline-end" => {
            Some((3, true))
        }
        "border-top-width" | "border-right-width" | "border-bottom-width" | "border-left-width" => {
            Some((4, false))
        }
        "border-block-start-width"
        | "border-block-end-width"
        | "border-inline-start-width"
        | "border-inline-end-width" => Some((4, true)),
        "border-top-style" | "border-right-style" | "border-bottom-style" | "border-left-style" => {
            Some((5, false))
        }
        "border-block-start-style"
        | "border-block-end-style"
        | "border-inline-start-style"
        | "border-inline-end-style" => Some((5, true)),
        "border-top-color" | "border-right-color" | "border-bottom-color" | "border-left-color" => {
            Some((6, false))
        }
        "border-block-start-color"
        | "border-block-end-color"
        | "border-inline-start-color"
        | "border-inline-end-color" => Some((6, true)),
        "width" | "height" => Some((7, false)),
        "inline-size" | "block-size" => Some((7, true)),
        "min-width" | "min-height" => Some((8, false)),
        "min-inline-size" | "min-block-size" => Some((8, true)),
        "max-width" | "max-height" => Some((9, false)),
        "max-inline-size" | "max-block-size" => Some((9, true)),
        _ => None,
    }
}

/// Owning shorthands whose pending-substitution (`var(...)`) value must be
/// cleared when `prop` (a longhand or sub-shorthand) is set.
pub(crate) fn owning_shorthands_for(prop: &str) -> &'static [&'static str] {
    match prop {
        "margin-top" | "margin-right" | "margin-bottom" | "margin-left" => &["margin"],
        "margin-inline-start" | "margin-inline-end" => &["margin-inline"],
        "margin-block-start" | "margin-block-end" => &["margin-block"],
        "padding-top" | "padding-right" | "padding-bottom" | "padding-left" => &["padding"],
        "padding-inline-start" | "padding-inline-end" => &["padding-inline"],
        "padding-block-start" | "padding-block-end" => &["padding-block"],
        "top" | "right" | "bottom" | "left" => &["inset"],
        "inset-inline-start" | "inset-inline-end" => &["inset-inline"],
        "inset-block-start" | "inset-block-end" => &["inset-block"],
        "overflow-x" | "overflow-y" => &["overflow"],
        "row-gap" | "column-gap" => &["gap"],
        "flex-grow" | "flex-shrink" | "flex-basis" => &["flex"],
        "border-width" | "border-style" | "border-color" => &["border"],
        "border-top-width" | "border-top-style" | "border-top-color" => &[
            "border",
            "border-top",
            "border-width",
            "border-style",
            "border-color",
        ],
        "border-right-width" | "border-right-style" | "border-right-color" => &[
            "border",
            "border-right",
            "border-width",
            "border-style",
            "border-color",
        ],
        "border-bottom-width" | "border-bottom-style" | "border-bottom-color" => &[
            "border",
            "border-bottom",
            "border-width",
            "border-style",
            "border-color",
        ],
        "border-left-width" | "border-left-style" | "border-left-color" => &[
            "border",
            "border-left",
            "border-width",
            "border-style",
            "border-color",
        ],
        "border-top" | "border-right" | "border-bottom" | "border-left" => &["border"],
        "background-color"
        | "background-image"
        | "background-position"
        | "background-position-x"
        | "background-position-y"
        | "background-size"
        | "background-repeat"
        | "background-origin"
        | "background-clip"
        | "background-attachment" => &["background"],
        "font-style" | "font-variant" | "font-weight" | "font-stretch" | "font-size"
        | "line-height" | "font-family" => &["font"],
        "outline-width" | "outline-style" | "outline-color" => &["outline"],
        _ => &[],
    }
}

/// Rule-specific property/descriptor restrictions (`rule-restrictions.html`).
pub(crate) fn prop_allowed_in_rule_kind(rule_kind: Option<&str>, prop: &str) -> bool {
    let Some(kind) = rule_kind else {
        return true;
    };
    if prop.starts_with("--") {
        return true;
    }
    match kind {
        "page" => {
            matches!(
                prop,
                "size"
                    | "page-orientation"
                    | "marks"
                    | "bleed"
                    | "color"
                    | "direction"
                    | "writing-mode"
                    | "width"
                    | "height"
                    | "min-width"
                    | "min-height"
                    | "max-width"
                    | "max-height"
                    | "orphans"
                    | "widows"
                    | "line-height"
                    | "letter-spacing"
                    | "word-spacing"
                    | "text-align"
                    | "visibility"
                    | "quotes"
                    | "content"
            ) || prop.starts_with("margin")
                || prop.starts_with("padding")
                || prop.starts_with("border")
                || prop.starts_with("background")
                || prop.starts_with("font")
                || prop.starts_with("outline")
                || prop.starts_with("counter-")
        }
        "keyframe" => !matches!(
            prop,
            "animation"
                | "animation-name"
                | "animation-duration"
                | "animation-delay"
                | "animation-iteration-count"
                | "animation-direction"
                | "animation-fill-mode"
                | "animation-play-state"
        ),
        _ => true,
    }
}

/// True when `prop` is a recognized CSS/SVG/descriptor property name (lowercased
/// kebab-case). Rejects unknown/expando names like `doesntexist`, `unknown`,
/// `expando`, `-var4` while accepting all real CSS/SVG/descriptor properties.
pub(crate) fn is_known_css_property(prop: &str, rule_kind: Option<&str>) -> bool {
    if prop.starts_with("--") {
        // CSS Custom Properties Level 1: after CSS ident unescaping, any
        // non-empty `<dashed-ident>` payload is a valid custom property name
        // (including escaped `;`, `:`, `{`, `}`, `\`, whitespace).
        return prop.len() > 2;
    }
    if prop.is_empty()
        || prop
            .bytes()
            .any(|b| !(b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
    {
        return false;
    }
    if matches!(
        rule_kind,
        Some(
            "font-face" | "property" | "counter-style" | "font-palette-values" | "view-transition"
        )
    ) {
        return matches!(
            prop,
            "src"
                | "font-family"
                | "font-style"
                | "font-weight"
                | "font-stretch"
                | "font-width"
                | "font-variant"
                | "font-feature-settings"
                | "font-variation-settings"
                | "font-display"
                | "unicode-range"
                | "ascent-override"
                | "descent-override"
                | "line-gap-override"
                | "size-adjust"
                | "syntax"
                | "inherits"
                | "initial-value"
                | "system"
                | "symbols"
                | "additive-symbols"
                | "negative"
                | "prefix"
                | "suffix"
                | "pad"
                | "range"
                | "fallback"
                | "speak-as"
                | "base-palette"
                | "override-colors"
                | "navigation"
        );
    }
    if let Some(rest) = prop.strip_prefix("-webkit-") {
        return matches!(
            rest,
            "appearance"
                | "app-region"
                | "align-content"
                | "align-items"
                | "align-self"
                | "animation"
                | "animation-delay"
                | "animation-direction"
                | "animation-duration"
                | "animation-fill-mode"
                | "animation-iteration-count"
                | "animation-name"
                | "animation-play-state"
                | "animation-timing-function"
                | "backdrop-filter"
                | "backface-visibility"
                | "background-clip"
                | "background-origin"
                | "background-size"
                | "border-radius"
                | "border-bottom-left-radius"
                | "border-bottom-right-radius"
                | "border-top-left-radius"
                | "border-top-right-radius"
                | "box-align"
                | "box-decoration-break"
                | "box-direction"
                | "box-flex"
                | "box-ordinal-group"
                | "box-orient"
                | "box-pack"
                | "box-reflect"
                | "box-shadow"
                | "box-sizing"
                | "clip-path"
                | "column-break-after"
                | "column-break-before"
                | "column-break-inside"
                | "column-count"
                | "column-gap"
                | "column-rule"
                | "column-rule-color"
                | "column-rule-style"
                | "column-rule-width"
                | "column-span"
                | "column-width"
                | "columns"
                | "filter"
                | "flex"
                | "flex-basis"
                | "flex-direction"
                | "flex-flow"
                | "flex-grow"
                | "flex-shrink"
                | "flex-wrap"
                | "font-smoothing"
                | "hyphens"
                | "justify-content"
                | "line-break"
                | "line-clamp"
                | "locale"
                | "mask"
                | "mask-box-image"
                | "mask-clip"
                | "mask-composite"
                | "mask-image"
                | "mask-origin"
                | "mask-position"
                | "mask-position-x"
                | "mask-position-y"
                | "mask-repeat"
                | "mask-size"
                | "order"
                | "overflow-scrolling"
                | "perspective"
                | "perspective-origin"
                | "print-color-adjust"
                | "rtl-ordering"
                | "ruby-position"
                | "shape-image-threshold"
                | "shape-margin"
                | "shape-outside"
                | "tap-highlight-color"
                | "text-combine"
                | "text-decorations-in-effect"
                | "text-emphasis"
                | "text-emphasis-color"
                | "text-emphasis-position"
                | "text-emphasis-style"
                | "text-fill-color"
                | "text-orientation"
                | "text-security"
                | "text-size-adjust"
                | "text-stroke"
                | "text-stroke-color"
                | "text-stroke-width"
                | "touch-callout"
                | "transform"
                | "transform-origin"
                | "transform-style"
                | "transition"
                | "transition-delay"
                | "transition-duration"
                | "transition-property"
                | "transition-timing-function"
                | "user-drag"
                | "user-modify"
                | "user-select"
                | "writing-mode"
        );
    }
    if prop.starts_with('-') {
        return false;
    }
    // Prefix families + exact CSS/SVG properties.
    if prop.starts_with("margin-")
        || prop.starts_with("padding-")
        || prop.starts_with("border-")
        || prop.starts_with("background-")
        || prop.starts_with("font-")
        || prop.starts_with("text-")
        || prop.starts_with("grid-")
        || prop.starts_with("flex-")
        || prop.starts_with("align-")
        || prop.starts_with("justify-")
        || prop.starts_with("place-")
        || prop.starts_with("inset-")
        || prop.starts_with("overflow-")
        || prop.starts_with("overscroll-")
        || prop.starts_with("scroll-")
        || prop.starts_with("animation-")
        || prop.starts_with("transition-")
        || prop.starts_with("transform-")
        || prop.starts_with("outline-")
        || prop.starts_with("column-")
        || prop.starts_with("row-")
        || prop.starts_with("corner-")
        || prop.starts_with("rule-")
        || prop.starts_with("break-")
        || prop.starts_with("page-")
        || prop.starts_with("list-style-")
        || prop.starts_with("counter-")
        || prop.starts_with("contain-")
        || prop.starts_with("container-")
        || prop.starts_with("mask-")
        || prop.starts_with("offset-")
        || prop.starts_with("position-")
        || prop.starts_with("anchor-")
        || prop.starts_with("view-transition-")
        || prop.starts_with("view-timeline-")
        || prop.starts_with("timeline-")
        || prop.starts_with("scrollbar-")
        || prop.starts_with("shape-")
        || prop.starts_with("clip-")
        || prop.starts_with("stroke-")
        || prop.starts_with("fill-")
        || prop.starts_with("marker-")
        || prop.starts_with("flood-")
        || prop.starts_with("stop-")
        || prop.starts_with("color-")
        || prop.starts_with("ruby-")
        || prop.starts_with("math-")
        || prop.starts_with("word-")
        || prop.starts_with("white-space-")
        || prop.starts_with("line-")
        || prop.starts_with("hyphenate-")
        || prop.starts_with("box-")
        || prop.starts_with("object-")
        || prop.starts_with("image-")
        || prop.starts_with("caret-")
        || prop.starts_with("perspective-")
        || prop.starts_with("min-")
        || prop.starts_with("max-")
        || prop.starts_with("reading-")
    {
        return true;
    }
    matches!(
        prop,
        "accent-color"
            | "alignment-baseline"
            | "all"
            | "animation"
            | "app-region"
            | "appearance"
            | "aspect-ratio"
            | "backdrop-filter"
            | "backface-visibility"
            | "background"
            | "baseline-shift"
            | "baseline-source"
            | "bleed"
            | "block-size"
            | "border"
            | "bottom"
            | "buffered-rendering"
            | "caption-side"
            | "clear"
            | "clip"
            | "color"
            | "columns"
            | "contain"
            | "container"
            | "content"
            | "content-visibility"
            | "cursor"
            | "cx"
            | "cy"
            | "d"
            | "direction"
            | "display"
            | "dominant-baseline"
            | "dynamic-range-limit"
            | "empty-cells"
            | "field-sizing"
            | "fill"
            | "filter"
            | "flex"
            | "float"
            | "font"
            | "forced-color-adjust"
            | "frame-sizing"
            | "gap"
            | "grid"
            | "hanging-punctuation"
            | "height"
            | "hyphens"
            | "initial-letter"
            | "inline-size"
            | "inset"
            | "interactivity"
            | "interpolate-size"
            | "isolation"
            | "left"
            | "letter-spacing"
            | "lighting-color"
            | "list-style"
            | "margin"
            | "marker"
            | "marks"
            | "mask"
            | "mix-blend-mode"
            | "offset"
            | "opacity"
            | "order"
            | "orphans"
            | "outline"
            | "overflow"
            | "overlay"
            | "padding"
            | "page"
            | "paint-order"
            | "perspective"
            | "pointer-events"
            | "position"
            | "print-color-adjust"
            | "quotes"
            | "r"
            | "resize"
            | "right"
            | "rotate"
            | "row-gap"
            | "rule"
            | "rx"
            | "ry"
            | "scale"
            | "size"
            | "speak"
            | "src"
            | "window-drag"
            | "stroke"
            | "tab-size"
            | "table-layout"
            | "top"
            | "touch-action"
            | "transform"
            | "transition"
            | "translate"
            | "unicode-bidi"
            | "unicode-range"
            | "user-select"
            | "vector-effect"
            | "vertical-align"
            | "visibility"
            | "white-space"
            | "widows"
            | "width"
            | "will-change"
            | "writing-mode"
            | "x"
            | "y"
            | "z-index"
            | "zoom"
    )
}

/// Normalize comma spacing inside CSS math & gradient functions (`functional-values-comma.html`)
/// and simplify simple `calc(a + b)` / `calc(a - b)` expressions (`style-width-calc-vh-vw.html`).
pub(crate) fn canonicalize_math_fn_commas(trimmed: &str) -> String {
    let low = trimmed.to_ascii_lowercase();
    if let Some(simplified) = simplify_simple_calc(trimmed, &low) {
        return simplified;
    }
    if !(low.contains("clamp(")
        || low.contains("min(")
        || low.contains("max(")
        || low.contains("gradient("))
    {
        return trimmed.to_string();
    }
    let mut out = String::with_capacity(trimmed.len() + 8);
    let mut chars = trimmed.chars().peekable();
    let mut quote: Option<char> = None;
    let mut depth = 0i32;
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' {
                if let Some(esc) = chars.next() {
                    out.push(esc);
                }
            } else if c == q {
                quote = None;
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                quote = Some(c);
                out.push(c);
            }
            '(' => {
                depth += 1;
                out.push(c);
            }
            ')' => {
                depth = (depth - 1).max(0);
                out.push(c);
            }
            ',' if depth > 0 => {
                while out.ends_with(' ') || out.ends_with('\t') {
                    out.pop();
                }
                out.push_str(", ");
                while matches!(chars.peek(), Some(' ' | '\t' | '\n' | '\r')) {
                    chars.next();
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// CSS Values 4 §10.9.1 simple `calc()` sum canonicalization:
/// combines identical-unit terms (`calc(10px + 20px)` -> `calc(30px)`) and
/// orders `%` before length units (`calc(10px + 20%)` -> `calc(20% + 10px)`).
fn simplify_simple_calc(trimmed: &str, low: &str) -> Option<String> {
    if !low.starts_with("calc(") || !trimmed.ends_with(')') {
        return None;
    }
    let inner = trimmed[5..trimmed.len() - 1].trim();
    if inner.is_empty() || inner.contains('(') || inner.contains('*') || inner.contains('/') {
        return None;
    }
    let tokens: Vec<&str> = inner.split_whitespace().collect();
    if tokens.is_empty() || tokens.len().is_multiple_of(2) {
        return None;
    }
    let parse_dim = |tok: &str| -> Option<(f64, String)> {
        let mut split = tok.len();
        for (idx, b) in tok.bytes().enumerate() {
            if !(b.is_ascii_digit() || b == b'.' || ((b == b'+' || b == b'-') && idx == 0)) {
                split = idx;
                break;
            }
        }
        if split == 0 {
            return None;
        }
        let num: f64 = tok[..split].parse().ok()?;
        if !num.is_finite() {
            return None;
        }
        let unit = tok[split..].to_ascii_lowercase();
        if unit.is_empty() {
            return None;
        }
        Some((num, unit))
    };
    let mut terms: Vec<(String, f64)> = Vec::new();
    let (n0, u0) = parse_dim(tokens[0])?;
    terms.push((u0, n0));
    let mut i = 1;
    while i + 1 < tokens.len() {
        let sign = match tokens[i] {
            "+" => 1.0,
            "-" => -1.0,
            _ => return None,
        };
        let (n, u) = parse_dim(tokens[i + 1])?;
        if let Some(slot) = terms.iter_mut().find(|(unit, _)| *unit == u) {
            slot.1 += sign * n;
        } else {
            terms.push((u, sign * n));
        }
        i += 2;
    }
    // CSS Values 4 canonical sort: `%` first, then unit ASCII order (px before vh/vw).
    terms.sort_by(|a, b| {
        let rank = |u: &str| if u == "%" { 0u8 } else { 1u8 };
        rank(&a.0).cmp(&rank(&b.0)).then_with(|| a.0.cmp(&b.0))
    });
    let fmt_num = |v: f64| -> String {
        let r = (v * 1000.0).round() / 1000.0;
        if r.fract() == 0.0 {
            format!("{}", r as i64)
        } else {
            format!("{r}")
        }
    };
    let mut out = String::from("calc(");
    for (idx, (u, v)) in terms.iter().enumerate() {
        if idx == 0 {
            out.push_str(&fmt_num(*v));
            out.push_str(u);
        } else if *v < 0.0 {
            out.push_str(" - ");
            out.push_str(&fmt_num(-*v));
            out.push_str(u);
        } else {
            out.push_str(" + ");
            out.push_str(&fmt_num(*v));
            out.push_str(u);
        }
    }
    out.push(')');
    Some(out)
}

/// Quote unquoted `url(...)` payloads (`cssom-fontfacerule.html`, `serialize-values.html`).
pub(crate) fn canonicalize_url_tokens(trimmed: &str) -> String {
    if !trimmed.to_ascii_lowercase().contains("url(") {
        return trimmed.to_string();
    }
    let mut out = String::with_capacity(trimmed.len() + 8);
    let mut rest = trimmed;
    while let Some(pos) = rest.to_ascii_lowercase().find("url(") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + 4..];
        let Some(close) = after.find(')') else {
            out.push_str(&rest[pos..]);
            return out;
        };
        let inner = after[..close].trim();
        if (inner.starts_with('"') && inner.ends_with('"') && inner.len() >= 2)
            || (inner.starts_with('\'') && inner.ends_with('\'') && inner.len() >= 2)
        {
            let unq = &inner[1..inner.len() - 1];
            out.push_str("url(\"");
            out.push_str(&unq.replace('"', "\\\""));
            out.push_str("\")");
        } else {
            out.push_str("url(\"");
            out.push_str(&inner.replace('"', "\\\""));
            out.push_str("\")");
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// Canonicalize `font` shorthand specified value:
/// - normalize `10px/1` -> `10px / 1` (`font-shorthand-serialization.html`)
/// - omit redundant leading `normal` keywords before font-size (`style-font-shorthand.html`).
pub(crate) fn canonicalize_font_shorthand(trimmed: &str) -> String {
    if is_css_wide_keyword(trimmed) {
        return trimmed.to_ascii_lowercase();
    }
    if contains_var_ci(trimmed) {
        return trimmed.to_string();
    }
    // Split tokens preserving quoted font-family strings and normalizing `size/lh`.
    let mut toks: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    for ch in trimmed.chars() {
        if let Some(q) = quote {
            cur.push(ch);
            if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '"' || ch == '\'' {
            quote = Some(ch);
            cur.push(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                toks.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        toks.push(cur);
    }
    if toks.len() < 2 {
        return trimmed.to_string();
    }
    // Find font-size token (first token containing a digit or size keyword) and
    // drop redundant `normal` tokens preceding it.
    let is_font_size_tok = |t: &str| -> bool {
        let head = t.split('/').next().unwrap_or(t);
        let hl = head.to_ascii_lowercase();
        head.as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_digit() || *b == b'.')
            && !matches!(
                hl.as_str(),
                "100" | "200" | "300" | "400" | "500" | "600" | "700" | "800" | "900"
            )
            || matches!(
                hl.as_str(),
                "xx-small"
                    | "x-small"
                    | "small"
                    | "medium"
                    | "large"
                    | "x-large"
                    | "xx-large"
                    | "xxx-large"
                    | "smaller"
                    | "larger"
            )
    };
    let size_idx = toks.iter().position(|t| is_font_size_tok(t));
    let mut out: Vec<String> = Vec::with_capacity(toks.len() + 2);
    for (i, tok) in toks.into_iter().enumerate() {
        if let Some(si) = size_idx {
            if i < si && tok.eq_ignore_ascii_case("normal") {
                continue;
            }
            if i == si && tok.contains('/') && !tok.starts_with('/') && !tok.ends_with('/') {
                if let Some((sz, lh)) = tok.split_once('/') {
                    out.push(sz.to_string());
                    out.push("/".to_string());
                    out.push(lh.to_string());
                    continue;
                }
            }
        }
        out.push(tok);
    }
    out.join(" ")
}

/// Extract `(bg_pos_x, bg_pos_y)` from a `background` shorthand value if it
/// contains a `<position>` component (`style-background-position-longhands.html`).
pub(crate) fn extract_bg_shorthand_position(raw: &str) -> Option<(String, String)> {
    if contains_var_ci(raw) || is_css_wide_keyword(raw) {
        return None;
    }
    // Single-layer extraction: scan top-level tokens, taking length/pct/edge tokens
    // before any `/` (the part after `/` is background-size).
    let mut toks = Vec::new();
    let mut cur = String::new();
    let mut depth = 0i32;
    for ch in raw.chars() {
        match ch {
            '(' | '[' => {
                depth += 1;
                cur.push(ch);
            }
            ')' | ']' => {
                depth = (depth - 1).max(0);
                cur.push(ch);
            }
            '/' if depth == 0 => {
                if !cur.is_empty() {
                    toks.push(std::mem::take(&mut cur));
                }
                toks.push("/".to_string());
            }
            c if c.is_whitespace() && depth == 0 => {
                if !cur.is_empty() {
                    toks.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(ch),
        }
    }
    if !cur.is_empty() {
        toks.push(cur);
    }
    let mut pos_toks: Vec<String> = Vec::new();
    let mut i = 0;
    while i < toks.len() {
        let tl = toks[i].to_ascii_lowercase();
        if tl == "/" {
            break;
        }
        let is_pos_kw = matches!(tl.as_str(), "left" | "right" | "top" | "bottom" | "center");
        let is_len_pct = tl.ends_with('%')
            || tl.ends_with("px")
            || tl.ends_with("em")
            || tl.ends_with("rem")
            || tl == "0";
        if is_pos_kw || is_len_pct {
            pos_toks.push(toks[i].clone());
        } else if !pos_toks.is_empty() {
            break;
        }
        i += 1;
    }
    if pos_toks.is_empty() {
        return None;
    }
    let joined = pos_toks.join(" ");
    crate::webidl::cssom::css_rules_keyframes::split_bg_position_xy(&joined)
}

/// Pure-Rust parse-time `var(...)` syntax validation (CSS Variables 1/2 + CSS Values 5).
/// Delegates directly to `diting_css::is_valid_var_syntax` (single canonical stack).
pub(crate) fn is_valid_var_syntax(value: &str) -> bool {
    diting_css::is_valid_var_syntax(value)
}

fn fmt_color_num(x: f64) -> String {
    let x = if x.abs() < 1e-9 { 0.0 } else { x };
    let s = format!("{x:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() {
        "0".to_string()
    } else {
        s.to_string()
    }
}

fn canonicalize_oklch(raw: &str) -> Option<String> {
    let low = raw.trim().to_ascii_lowercase();
    let inner = low.strip_prefix("oklch(")?.strip_suffix(')')?.trim();
    let (ch_part, alpha_part) = match inner.split_once('/') {
        Some((a, b)) => (a.trim(), Some(b.trim())),
        None => (inner, None),
    };
    let toks: Vec<&str> = ch_part.split_whitespace().collect();
    if toks.len() != 3 {
        return None;
    }
    let parse_chan = |tok: &str, pct_scale: f64| -> Option<String> {
        if tok == "none" {
            return Some("none".to_string());
        }
        if let Some(p) = tok.strip_suffix('%') {
            let n: f64 = p.parse().ok()?;
            Some(fmt_color_num(n / 100.0 * pct_scale))
        } else {
            let n: f64 = tok.parse().ok()?;
            Some(fmt_color_num(n))
        }
    };
    let l = parse_chan(toks[0], 1.0)?;
    let c = parse_chan(toks[1], 0.4)?;
    let h = if toks[2] == "none" {
        "none".to_string()
    } else if let Some(deg) = toks[2].strip_suffix("deg") {
        fmt_color_num(deg.parse::<f64>().ok()?)
    } else if let Some(turn) = toks[2].strip_suffix("turn") {
        fmt_color_num(turn.parse::<f64>().ok()? * 360.0)
    } else if let Some(rad) = toks[2].strip_suffix("rad") {
        fmt_color_num(rad.parse::<f64>().ok()? * (180.0 / std::f64::consts::PI))
    } else if let Some(grad) = toks[2].strip_suffix("grad") {
        fmt_color_num(grad.parse::<f64>().ok()? * 0.9)
    } else {
        fmt_color_num(toks[2].parse::<f64>().ok()?)
    };
    if let Some(a_raw) = alpha_part {
        let a = if a_raw == "none" {
            return Some(format!("oklch({l} {c} {h} / none)"));
        } else if let Some(p) = a_raw.strip_suffix('%') {
            (p.parse::<f64>().ok()? / 100.0).clamp(0.0, 1.0)
        } else {
            a_raw.parse::<f64>().ok()?.clamp(0.0, 1.0)
        };
        if (a - 1.0).abs() < 1e-6 {
            Some(format!("oklch({l} {c} {h})"))
        } else {
            Some(format!("oklch({l} {c} {h} / {})", fmt_color_num(a)))
        }
    } else {
        Some(format!("oklch({l} {c} {h})"))
    }
}

/// CSSOM specified-value canonicalization for `<color>` properties,
/// delegating core color parsing to `diting_css::color::canonicalize_specified_color`.
pub(crate) fn canonicalize_specified_color(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let low = trimmed.to_ascii_lowercase();
    if contains_var_ci(trimmed) {
        return is_valid_var_syntax(trimmed).then(|| trimmed.to_string());
    }
    // Reject mixed % and numbers in legacy comma-separated rgb()/rgba().
    if let Some(rest) = low
        .strip_prefix("rgb(")
        .or_else(|| low.strip_prefix("rgba("))
        .and_then(|r| r.strip_suffix(')'))
    {
        if rest.contains(',') {
            if rest.contains('/') {
                return None;
            }
            let toks: Vec<&str> = rest
                .split(|c: char| c == ',' || c.is_whitespace())
                .filter(|s| !s.is_empty())
                .collect();
            if toks.len() != 3 && toks.len() != 4 {
                return None;
            }
            let pct_count = toks[..3].iter().filter(|t| t.ends_with('%')).count();
            if pct_count != 0 && pct_count != 3 {
                return None;
            }
        }
    }
    if low.starts_with("oklch(") {
        return canonicalize_oklch(trimmed)
            .or_else(|| diting_css::canonicalize_specified_color(trimmed));
    }
    if let Some(c) = diting_css::canonicalize_specified_color(trimmed) {
        return Some(c);
    }
    if low.starts_with("lab(")
        || low.starts_with("oklab(")
        || low.starts_with("lch(")
        || low.starts_with("color(")
        || low.starts_with("color-mix(")
        || low.starts_with("light-dark(")
    {
        return Some(trimmed.to_string());
    }
    None
}

/// Validate and serialize a CSS Paged Media 3 `<page-selector-list>` for
/// `CSSPageRule.selectorText` (`cssom-pagerule.html`).
pub(crate) fn validate_page_selector_list(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Some(String::new());
    }
    let mut parts = Vec::new();
    for seg in trimmed.split(',') {
        let s = seg.trim();
        if s.is_empty() || s.bytes().any(|b| b.is_ascii_whitespace()) {
            return None;
        }
        let mut iter = s.split(':');
        let ident = iter.next().unwrap_or("");
        let mut out = String::new();
        if !ident.is_empty() {
            if ident.eq_ignore_ascii_case("auto") {
                return None;
            }
            let first = ident.chars().next()?;
            if !(first.is_ascii_alphabetic()
                || first == '_'
                || first == '-'
                || first as u32 >= 0x80)
            {
                return None;
            }
            if !ident
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c as u32 >= 0x80)
            {
                return None;
            }
            out.push_str(ident);
        }
        let mut had_pseudo = false;
        for pseudo in iter {
            let pl = pseudo.to_ascii_lowercase();
            if !matches!(pl.as_str(), "left" | "right" | "first" | "blank") {
                return None;
            }
            had_pseudo = true;
            out.push(':');
            out.push_str(&pl);
        }
        if ident.is_empty() && !had_pseudo {
            return None;
        }
        parts.push(out);
    }
    Some(parts.join(", "))
}

/// Unescape CSS backslash escapes in an identifier or string (`at-property-cssom.html`).
pub(crate) fn unescape_css_token(raw: &str) -> String {
    if !raw.contains('\\') {
        return raw.to_string();
    }
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        let Some(&next) = chars.peek() else {
            out.push('\u{FFFD}');
            break;
        };
        if next.is_ascii_hexdigit() {
            let mut hex = String::with_capacity(6);
            for _ in 0..6 {
                if let Some(&h) = chars.peek() {
                    if h.is_ascii_hexdigit() {
                        hex.push(h);
                        chars.next();
                        continue;
                    }
                }
                break;
            }
            // CSS Syntax 3: consume one optional trailing whitespace after hex escape.
            if matches!(chars.peek(), Some(' ' | '\t' | '\n' | '\r' | '\x0C')) {
                let ws = chars.next();
                if ws == Some('\r') && chars.peek() == Some(&'\n') {
                    chars.next();
                }
            }
            let cp = u32::from_str_radix(&hex, 16).unwrap_or(0xFFFD);
            let ch = if cp == 0 || cp > 0x10FFFF || (0xD800..=0xDFFF).contains(&cp) {
                '\u{FFFD}'
            } else {
                char::from_u32(cp).unwrap_or('\u{FFFD}')
            };
            out.push(ch);
        } else {
            out.push(chars.next().unwrap());
        }
    }
    out
}

/// Serialize a CSS identifier (custom property name) per CSSOM §2.1 (`--tab\9 tab`).
pub(crate) fn serialize_css_ident(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let code = c as u32;
        if code == 0 {
            out.push('\u{FFFD}');
        } else if (0x01..=0x1F).contains(&code) || code == 0x7F {
            out.push_str(&format!("\\{code:x} "));
        } else if c.is_ascii_alphanumeric() || c == '-' || c == '_' || code >= 0x80 {
            out.push(c);
        } else {
            out.push('\\');
            out.push(c);
        }
    }
    out
}

/// Escape a string for CSSOM string serialization (`"..."`), escaping `\` and `"`.
pub(crate) fn serialize_css_string_inner(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let code = c as u32;
        if code == 0 {
            out.push('\u{FFFD}');
        } else if (0x01..=0x1F).contains(&code) || code == 0x7F {
            out.push_str(&format!("\\{code:x} "));
        } else if c == '\\' || c == '"' {
            out.push('\\');
            out.push(c);
        } else {
            out.push(c);
        }
    }
    out
}

/// Extract the unquoted/unescaped `syntax` descriptor of an `@property` rule
/// (defaulting to `"*"` if absent or not a quoted CSS string).
pub(crate) fn extract_property_syntax(raw: &str) -> String {
    let t = raw.trim();
    t.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| t.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .map(unescape_css_token)
        .unwrap_or_else(|| "*".to_string())
}

/// Canonical CSSOM serialization of a `CSSPropertyRule`.
pub(crate) fn format_at_property_rule(
    raw_prelude: &str,
    raw_syntax: &str,
    raw_inherits: &str,
    raw_initial: &str,
) -> String {
    let name = unescape_css_token(raw_prelude.trim());
    let syn = extract_property_syntax(raw_syntax);
    let inh = !raw_inherits.trim().eq_ignore_ascii_case("false");
    let ser_name = serialize_css_ident(&name);
    let ser_syn = serialize_css_string_inner(&syn);
    let init = raw_initial.trim();
    if init.is_empty() {
        format!("@property {ser_name} {{ syntax: \"{ser_syn}\"; inherits: {inh}; }}")
    } else {
        format!(
            "@property {ser_name} {{ syntax: \"{ser_syn}\"; inherits: {inh}; initial-value: {init}; }}"
        )
    }
}

pub(crate) fn make_rule_decl<'s>(
    scope: &mut v8::PinScope<'s, '_>,
    global: Local<'s, v8::Object>,
    text: &str,
    parent_rule: Local<'s, v8::Object>,
) -> Option<Local<'s, v8::Object>> {
    let raw_obj = super::create_decl_raw(scope, global, None)?;
    if let Some(cname) = prop_obj(scope, parent_rule, "constructor")
        .and_then(|c| get_prop(scope, c, "name"))
        .map(|v| v.to_rust_string_lossy(scope))
    {
        let rk = match cname.as_str() {
            "CSSStyleRule" => {
                let is_constructed = prop_obj(scope, parent_rule, "parentStyleSheet")
                    .and_then(|s| get_prop(scope, s, "_constructed"))
                    .is_some_and(|v| v.boolean_value(scope));
                if is_constructed {
                    "style"
                } else {
                    "style-ext"
                }
            }
            "CSSPageRule" => "page",
            "CSSKeyframeRule" => "keyframe",
            "CSSFontFaceRule" => "font-face",
            "CSSPropertyRule" => "property",
            "CSSCounterStyleRule" => "counter-style",
            "CSSFontPaletteValuesRule" => "font-palette-values",
            _ => "",
        };
        if !rk.is_empty() {
            let rkv = v8_str(scope, rk);
            crate::webidl::dom::dom_shims_core::install_hidden_val(
                scope,
                raw_obj,
                "_ruleKind",
                rkv.into(),
            );
            if rk == "page" {
                crate::webidl::cssom::css_dom::apply_page_descriptors_proto(scope, global, raw_obj);
            }
            if rk == "font-face" {
                let tag = v8::Symbol::get_to_string_tag(scope);
                let tv = v8_str(scope, "CSSFontFaceDescriptors");
                let mut td = v8::PropertyDescriptor::new_from_value_writable(tv.into(), false);
                td.set_enumerable(false);
                td.set_configurable(true);
                let _ = raw_obj.define_property(scope, tag.into(), &td);
            }
        }
    }
    let obj = crate::webidl::cssom::css_dom::wrap_style_proxy_direct(scope, global, raw_obj)?;
    set_prop_str(scope, obj, "cssText", text);
    // Install `_parentRule` AFTER populating initial `cssText` so parsing a
    // stylesheet's rules does not mark the parent sheet as `_cssomEdited`.
    crate::webidl::dom::dom_shims_core::install_hidden_val(
        scope,
        raw_obj,
        "_parentRule",
        parent_rule.into(),
    );
    Some(obj)
}

pub(crate) fn serialize_at_property_rule_v8(
    scope: &mut v8::PinScope<'_, '_>,
    d: Local<'_, v8::Object>,
) -> String {
    let prelude = prop_str_lossy(scope, d, "prelude").unwrap_or_default();
    if let Some(syn) = get_prop(scope, d, "propSyntax")
        .filter(|v| v.is_string())
        .map(|v| v.to_rust_string_lossy(scope))
    {
        let inh = get_prop(scope, d, "propInherits")
            .map(|v| v.boolean_value(scope))
            .unwrap_or(true);
        let init = get_prop(scope, d, "propInitial")
            .filter(|v| v.is_string())
            .map(|v| v.to_rust_string_lossy(scope))
            .unwrap_or_default();
        let ser_name = serialize_css_ident(prelude.trim());
        let ser_syn = serialize_css_string_inner(&syn);
        let init_t = init.trim();
        return if init_t.is_empty() {
            format!("@property {ser_name} {{ syntax: \"{ser_syn}\"; inherits: {inh}; }}")
        } else {
            format!(
                "@property {ser_name} {{ syntax: \"{ser_syn}\"; inherits: {inh}; initial-value: {init_t}; }}"
            )
        };
    }
    let st_o = prop_obj(scope, d, "style");
    let gp = |scope: &mut v8::PinScope<'_, '_>, k: &str| -> String {
        st_o.and_then(|st| {
            let kv = v8_str(scope, k);
            call_method(scope, st, "getPropertyValue", &[kv.into()])
        })
        .map(|v| v.to_rust_string_lossy(scope))
        .unwrap_or_default()
    };
    let (s, inh, init) = (
        gp(scope, "syntax"),
        gp(scope, "inherits"),
        gp(scope, "initial-value"),
    );
    format_at_property_rule(&prelude, &s, &inh, &init)
}

/// Split a CSS declaration block on top-level `;` while preserving `/* ... */`
/// comments intact (still skipping `;` inside comments and quotes).
pub(crate) fn split_css_decls_preserving_comments(input: &str) -> Vec<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut i = 0usize;
    let mut depth = 0u32;
    let mut quote = 0u8;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                let ch = input[i + 1..].chars().next().unwrap();
                cur.push('\\');
                cur.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
            if b == quote {
                quote = 0;
            }
            let ch = input[i..].chars().next().unwrap();
            cur.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            let ch = input[i + 1..].chars().next().unwrap();
            cur.push('\\');
            cur.push(ch);
            i += 1 + ch.len_utf8();
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            if let Some(rel) = input[i + 2..].find("*/") {
                let end = i + 2 + rel + 2;
                cur.push_str(&input[i..end]);
                i = end;
            } else {
                cur.push_str(&input[i..]);
                break;
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = b;
            cur.push(b as char);
            i += 1;
            continue;
        }
        if b == b'(' || b == b'[' || b == b'{' {
            depth += 1;
            cur.push(b as char);
            i += 1;
            continue;
        }
        if b == b')' || b == b']' || b == b'}' {
            let prev = depth;
            depth = depth.saturating_sub(1);
            cur.push(b as char);
            i += 1;
            if b == b'}' && prev == 1 && cur.trim_start().starts_with('@') {
                out.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if b == b';' && depth == 0 {
            out.push(std::mem::take(&mut cur));
            i += 1;
            continue;
        }
        let ch = input[i..].chars().next().unwrap();
        cur.push(ch);
        i += ch.len_utf8();
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Find the first top-level `:` outside `/* ... */` comments and quotes.
pub(crate) fn find_decl_colon_skip_comments(decl: &str) -> Option<usize> {
    let bytes = decl.as_bytes();
    let mut i = 0usize;
    let mut quote = 0u8;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            if let Some(rel) = decl[i + 2..].find("*/") {
                i += 2 + rel + 2;
                continue;
            }
            return None;
        }
        if b == b'"' || b == b'\'' {
            quote = b;
        } else if b == b':' {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// Strip leading/trailing whitespace and `/* ... */` comments while keeping
/// internal comments/whitespace verbatim (`var()` serialization).
pub(crate) fn trim_outer_comments_and_ws(s: &str) -> &str {
    let mut cur = s.trim();
    while let Some(rest) = cur.strip_prefix("/*") {
        let Some(end) = rest.find("*/") else {
            return "";
        };
        cur = rest[end + 2..].trim_start();
    }
    loop {
        let t = cur.trim_end();
        if let Some(before_end) = t.strip_suffix("*/") {
            if let Some(open) = before_end.rfind("/*") {
                let prefix = &before_end[..open];
                let mut q = 0u8;
                let mut esc = false;
                for &b in prefix.as_bytes() {
                    if esc {
                        esc = false;
                    } else if q != 0 {
                        if b == b'\\' {
                            esc = true;
                        } else if b == q {
                            q = 0;
                        }
                    } else if b == b'"' || b == b'\'' {
                        q = b;
                    }
                }
                if q == 0 {
                    cur = prefix.trim_end();
                    continue;
                }
            }
        }
        return t;
    }
}

/// Strip all `/* ... */` comments outside quoted strings.
pub(crate) fn strip_css_comments_all(s: &str) -> String {
    if !s.contains("/*") {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let mut quote = 0u8;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' && i + 1 < bytes.len() {
                let ch = s[i + 1..].chars().next().unwrap();
                out.push('\\');
                out.push(ch);
                i += 1 + ch.len_utf8();
                continue;
            }
            if b == quote {
                quote = 0;
            }
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            if let Some(rel) = s[i + 2..].find("*/") {
                i += 2 + rel + 2;
                continue;
            }
            break;
        }
        if b == b'"' || b == b'\'' {
            quote = b;
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}
