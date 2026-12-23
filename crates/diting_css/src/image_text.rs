//! Computed-value serialization for CSS `<image>` / gradient text (`computed_image_text`).
//!
//! Rewrites every stop color (bare keyword, hex, or modern/legacy color
//! function) into Chrome's computed spelling while preserving `url(...)`
//! payloads verbatim and normalizing comma spacing.

use crate::color::{parse_hex_color, rgb_css};
use crate::color_modern::{lookup_named_rgb, serialize_color_fn_expr};
use crate::geom::Color;

const MAX_COLOR_DEPTH: usize = 32;

/// Rewrite an authored image value (gradients, #17) into Chrome's computed
/// spelling: every stop colour — bare keyword, hex, or colour function —
/// re-serializes (legacy → rgb()/rgba(), modern → its own space), while
/// positions/angles/functions pass through verbatim. `var()` is already
/// substituted by the time the cascade stores the string.
pub fn computed_image_text(v: &str) -> String {
    const MAX_COMPUTED_IMAGE_BYTES: usize = 256 * 1024;
    const FNS: &[&str] = &[
        "rgb",
        "rgba",
        "hsl",
        "hsla",
        "hwb",
        "lab",
        "lch",
        "oklab",
        "oklch",
        "color",
        "color-mix",
    ];
    let bytes = v.as_bytes();
    let mut out = String::with_capacity(v.len().min(MAX_COMPUTED_IMAGE_BYTES) + 16);
    let mut i = 0;
    while i < bytes.len() {
        if out.len() > MAX_COMPUTED_IMAGE_BYTES {
            return v.to_string();
        }
        let b = bytes[i];
        // Skip quoted CSS strings verbatim so color names or `#hex` tokens
        // inside string literals (e.g. `image-set("red.png" 1x)`) are never rewritten.
        if b == b'"' || b == b'\'' {
            let start = i;
            let quote = b;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push_str(&v[start..i]);
            continue;
        }
        if b == b'#' {
            // Hex literal: 3/4/6/8 digits.
            let rest = &v[i + 1..];
            let digits: usize = rest
                .chars()
                .take_while(|c| c.is_ascii_hexdigit())
                .map(|c| c.len_utf8())
                .sum();
            if matches!(digits, 3 | 4 | 6 | 8) {
                let hex = &rest[..digits];
                if let Some(c) = parse_hex_color(&format!("#{hex}")) {
                    out.push_str(&rgb_css(&c));
                    i += 1 + digits;
                    continue;
                }
            }
            out.push(b as char);
            i += 1;
            continue;
        }
        if b.is_ascii_alphabetic() {
            // Maximal identifier run; a colour function gets balanced-paren
            // parsing, a bare named colour an exact-token match.
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'-' || bytes[i] == b'_')
            {
                i += 1;
            }
            let word = &v[start..i];
            let lower = word.to_ascii_lowercase();
            // Skip `url(...)` payloads verbatim so data-URI blobs are never scanned
            // for color keywords or amplified.
            if lower == "url" && bytes.get(i) == Some(&b'(') {
                let url_start = start;
                i += 1;
                let mut uq: Option<u8> = None;
                while i < bytes.len() {
                    let c = bytes[i];
                    if let Some(q) = uq {
                        if c == b'\\' {
                            i += 2;
                            continue;
                        }
                        if c == q {
                            uq = None;
                        }
                    } else if c == b'"' || c == b'\'' {
                        uq = Some(c);
                    } else if c == b')' {
                        i += 1;
                        break;
                    }
                    i += 1;
                }
                let end = i.min(bytes.len());
                out.push_str(&v[url_start..end]);
                continue;
            }
            if FNS.contains(&lower.as_str()) && v[i..].trim_start().starts_with('(') {
                if let Some(close) = find_balanced(v, i) {
                    let expr = &v[start..=close];
                    if let Some(serialized) = serialize_color_fn_expr(expr) {
                        out.push_str(&serialized);
                        i = close + 1;
                        continue;
                    }
                }
            } else if lower == "transparent" {
                out.push_str("rgba(0, 0, 0, 0)");
                continue;
            } else if let Some(rgb) = lookup_named_rgb(&lower) {
                let c = |sh: u32| ((rgb >> sh) & 0xff) as u8;
                out.push_str(&rgb_css(&Color(c(16), c(8), c(0), 255)));
                continue;
            }
            out.push_str(word);
            continue;
        }
        // Non-ASCII (UTF-8 content) passes byte-wise.
        let ch = v[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    canonicalize_gradient_defaults(&normalize_commas(&out))
}

/// Elide CSS Images 3 default gradient parameters (`to bottom` in linear
/// gradients, `ellipse` / `farthest-corner` in radial gradients) to match
/// Blink/Gecko computed-value serialization.
fn canonicalize_gradient_defaults(v: &str) -> String {
    let lower = v.to_ascii_lowercase();
    if !lower.contains("linear-gradient(") && !lower.contains("radial-gradient(") {
        return v.to_string();
    }
    let bytes = v.as_bytes();
    let mut out = String::with_capacity(v.len());
    let mut i = 0usize;
    while i < bytes.len() {
        let rest_lc = &lower[i..];
        let kind: Option<(usize, bool)> = if rest_lc.starts_with("repeating-linear-gradient(") {
            Some(("repeating-linear-gradient(".len(), true))
        } else if rest_lc.starts_with("linear-gradient(") {
            Some(("linear-gradient(".len(), true))
        } else if rest_lc.starts_with("repeating-radial-gradient(") {
            Some(("repeating-radial-gradient(".len(), false))
        } else if rest_lc.starts_with("radial-gradient(") {
            Some(("radial-gradient(".len(), false))
        } else {
            None
        };
        if let Some((plen, is_linear)) = kind {
            let open = i + plen - 1;
            if let Some(close) = find_balanced(v, open) {
                out.push_str(&v[i..=open]);
                let inner = &v[open + 1..close];
                let canon = canonicalize_one_gradient_inner(inner, is_linear);
                out.push_str(&canon);
                out.push(')');
                i = close + 1;
                continue;
            }
        }
        let ch = v[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn canonicalize_one_gradient_inner(inner: &str, is_linear: bool) -> String {
    // Split at the FIRST top-level comma.
    let mut depth = 0i32;
    let mut first_comma = None;
    for (idx, c) in inner.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth = (depth - 1).max(0),
            ',' if depth == 0 => {
                first_comma = Some(idx);
                break;
            }
            _ => {}
        }
    }
    let Some(ci) = first_comma else {
        return inner.to_string();
    };
    let head = inner[..ci].trim();
    let tail = inner[ci + 1..].trim_start();
    if is_linear {
        let toks: Vec<&str> = head.split_whitespace().collect();
        if toks.len() == 2
            && toks[0].eq_ignore_ascii_case("to")
            && toks[1].eq_ignore_ascii_case("bottom")
        {
            return tail.to_string();
        }
        return inner.to_string();
    }
    // Radial gradient: elide default `ellipse` and `farthest-corner` in the
    // optional leading ending-shape / size / position prelude.
    let toks: Vec<&str> = head.split_whitespace().collect();
    if toks.is_empty() {
        return inner.to_string();
    }
    let is_radial_prelude = toks.iter().any(|t| {
        t.eq_ignore_ascii_case("ellipse")
            || t.eq_ignore_ascii_case("circle")
            || t.eq_ignore_ascii_case("closest-side")
            || t.eq_ignore_ascii_case("farthest-side")
            || t.eq_ignore_ascii_case("closest-corner")
            || t.eq_ignore_ascii_case("farthest-corner")
            || t.eq_ignore_ascii_case("at")
    });
    if !is_radial_prelude {
        return inner.to_string();
    }
    let at_pos = toks.iter().position(|t| t.eq_ignore_ascii_case("at"));
    let prefix = match at_pos {
        Some(p) => &toks[..p],
        None => &toks[..],
    };
    let mut kept: Vec<&str> = Vec::with_capacity(toks.len());
    for &t in prefix {
        if t.eq_ignore_ascii_case("ellipse") || t.eq_ignore_ascii_case("farthest-corner") {
            continue;
        }
        kept.push(t);
    }
    if let Some(p) = at_pos {
        kept.extend_from_slice(&toks[p..]);
    }
    if kept.is_empty() {
        tail.to_string()
    } else {
        format!("{}, {tail}", kept.join(" "))
    }
}

/// Chrome spells gradient/layer separators as ", " whatever the author
/// wrote (`conic-gradient(red,blue)` → `…, rgb(0, 0, 255))`). Commas two
/// or more parens deep (url("a,b.png") payloads) keep verbatim.
fn normalize_commas(v: &str) -> String {
    let mut out = String::with_capacity(v.len() + 4);
    let mut depth = 0i32;
    let mut chars = v.chars().peekable();
    while let Some(c) = chars.next() {
        if (c == 'u' || c == 'U') && depth == 0 && rest_is_url_paren(&mut chars) {
            out.push(c);
            for c2 in chars.by_ref() {
                out.push(c2);
                if c2 == ')' {
                    break;
                }
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                let quote = c;
                out.push(c);
                while let Some(c2) = chars.next() {
                    out.push(c2);
                    if c2 == quote {
                        break;
                    }
                    if c2 == '\\' {
                        if let Some(esc) = chars.next() {
                            out.push(esc);
                        }
                    }
                }
            }
            '(' => {
                depth += 1;
                out.push(c);
            }
            ')' => {
                depth -= 1;
                out.push(c);
            }
            ',' if depth <= 1 => {
                out.push_str(", ");
                while matches!(chars.peek(), Some(' ') | Some('\t') | Some('\n')) {
                    chars.next();
                }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Whether the chars immediately ahead are `rl(` (so the `u` we just emitted
/// opens a `url(` token); consumes them into the url run when true.
fn rest_is_url_paren(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> bool {
    let mut probe = chars.clone();
    matches!((probe.next(), probe.next()), (Some('r'), Some('l'))) && probe.next() == Some('(')
}

/// Index just past the `)` closing the paren that opens at/after `from`.
fn find_balanced(v: &str, from: usize) -> Option<usize> {
    const MAX_COLOR_EXPR_BYTES: usize = 4096;
    let mut depth = 0usize;
    for (j, c) in v[from..].char_indices() {
        if j > MAX_COLOR_EXPR_BYTES {
            return None;
        }
        match c {
            '(' => {
                depth += 1;
                if depth > MAX_COLOR_DEPTH {
                    return None;
                }
            }
            ')' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(from + j);
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::computed_image_text;

    #[test]
    fn computed_image_text_preserves_quoted_strings_in_image_set() {
        let out = computed_image_text(r#"image-set("red.png" 1x, 'blue,green.png' 2x)"#);
        assert!(
            out.contains(r#""red.png""#),
            "quoted red filename must not be color-rewritten: {out}"
        );
        assert!(
            out.contains("'blue,green.png'"),
            "quoted filename with color word and comma must be preserved verbatim: {out}"
        );
        assert!(
            !out.contains("rgb(255, 0, 0)"),
            "named color inside quotes must not become rgb(): {out}"
        );
        // Unquoted gradient colors outside strings still canonicalize.
        let grad = computed_image_text("linear-gradient(red,blue)");
        assert_eq!(grad, "linear-gradient(rgb(255, 0, 0), rgb(0, 0, 255))");
    }
}
