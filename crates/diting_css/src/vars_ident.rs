//! CSS Values 5 `ident(...)` function scanning and evaluation.
//!
//! Split from `vars.rs` so `vars.rs` stays well below the 1,500-line
//! god-file cap (ARCHITECTURE.md §6 P2).

use super::{CF_IDENT_OR_NON_ASCII, CHAR_FLAGS, find_fn_ci_quoted, tokens_would_merge};

/// ASCII case-insensitive search for `"ident("` outside quoted strings and
/// identifier prefixes.
#[inline]
pub(super) fn find_ident_ci(s: &str) -> Option<usize> {
    const IDEN_LOWER: u32 = u32::from_le_bytes(*b"iden");
    let bytes = s.as_bytes();
    if bytes.len() < 6 {
        return None;
    }
    let mut pos = 5 + bytes[5..].iter().position(|&b| b == b'(')?;
    loop {
        let cand = pos - 5;
        if (bytes[cand + 4] | 0x20) == b't' {
            let w = u32::from_le_bytes([
                bytes[cand],
                bytes[cand + 1],
                bytes[cand + 2],
                bytes[cand + 3],
            ]);
            if (w | 0x2020_2020) == IDEN_LOWER {
                let preceded_by_ident =
                    cand > 0 && (CHAR_FLAGS[bytes[cand - 1] as usize] & CF_IDENT_OR_NON_ASCII) != 0;
                if !preceded_by_ident {
                    if cand == 0 || !bytes[..cand].iter().any(|&b| b == b'"' || b == b'\'') {
                        return Some(cand);
                    }
                    return find_fn_ci_quoted(bytes, b"ident(");
                }
            }
        }
        pos += 1 + bytes[pos + 1..].iter().position(|&b| b == b'(')?;
    }
}

#[inline]
pub(super) fn substitute_ident_fns_owned(
    s: String,
    fonts: Option<&crate::FontCtx>,
) -> Option<String> {
    if !s.as_bytes().contains(&b'(') || find_ident_ci(&s).is_none() {
        return Some(s);
    }
    substitute_ident_fns(&s, fonts)
}

/// Evaluate CSS Values 5 `ident(...)` functions in `s` (joining string,
/// integer/`calc(<integer>)`, and ident components into a single `<ident>`).
pub(super) fn substitute_ident_fns(s: &str, fonts: Option<&crate::FontCtx>) -> Option<String> {
    if find_ident_ci(s).is_none() {
        return Some(s.to_string());
    }
    let default_fonts = crate::FontCtx::default();
    let fctx = fonts.unwrap_or(&default_fonts);
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = find_ident_ci(rest) {
        out.push_str(&rest[..start]);
        let bytes = rest.as_bytes();
        let mut depth = 1usize;
        let mut quote: Option<u8> = None;
        let mut i = start + 6;
        let mut close = None;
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
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(i);
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        let close_pos = close?;
        let args_str = &rest[start + 6..close_pos];
        let joined = eval_ident_args(args_str, fctx)?;
        if out.chars().last().is_some_and(|p| {
            joined
                .chars()
                .next()
                .is_some_and(|n| tokens_would_merge(p, n))
        }) {
            out.push(' ');
        }
        out.push_str(&joined);
        rest = &rest[close_pos + 1..];
        if !rest.is_empty()
            && out.chars().last().is_some_and(|p| {
                rest.chars()
                    .next()
                    .is_some_and(|n| tokens_would_merge(p, n))
            })
        {
            out.push(' ');
        }
    }
    out.push_str(rest);
    Some(out)
}

fn eval_ident_args(raw: &str, fonts: &crate::FontCtx) -> Option<String> {
    let mut parts: Vec<&str> = Vec::new();
    let bytes = raw.as_bytes();
    let n = bytes.len();
    let mut i = 0usize;
    while i < n {
        while i < n && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= n {
            break;
        }
        let start = i;
        if bytes[i] == b'"' || bytes[i] == b'\'' {
            let q = bytes[i];
            i += 1;
            while i < n {
                if bytes[i] == b'\\' && i + 1 < n {
                    i += 2;
                    continue;
                }
                if bytes[i] == q {
                    i += 1;
                    break;
                }
                i += 1;
            }
            parts.push(&raw[start..i]);
        } else {
            let mut paren = 0usize;
            let mut quote: Option<u8> = None;
            while i < n {
                let b = bytes[i];
                if let Some(q) = quote {
                    if b == b'\\' && i + 1 < n {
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
                    b'"' | b'\'' => quote = Some(b),
                    b'(' => paren += 1,
                    b')' => {
                        if paren == 0 {
                            return None;
                        }
                        paren -= 1;
                    }
                    _ if paren == 0 && b.is_ascii_whitespace() => break,
                    _ => {}
                }
                i += 1;
            }
            parts.push(&raw[start..i]);
        }
    }
    if parts.is_empty() {
        return None;
    }
    let mut out = String::new();
    for tok in parts {
        if (tok.starts_with('"') && tok.ends_with('"') && tok.len() >= 2)
            || (tok.starts_with('\'') && tok.ends_with('\'') && tok.len() >= 2)
        {
            out.push_str(&tok[1..tok.len() - 1]);
        } else if let Ok(iv) = tok.parse::<i64>() {
            out.push_str(&iv.to_string());
        } else if tok.contains('(') && tok.ends_with(')') {
            let expr = if tok.len() >= 6 && tok.as_bytes()[..5].eq_ignore_ascii_case(b"calc(") {
                &tok[5..tok.len() - 1]
            } else {
                tok
            };
            let probe = format!("1px * ({expr})");
            let crate::Length::Px(px) = crate::calc::eval_calc_with(&probe, fonts, None)? else {
                return None;
            };
            if !px.is_finite() {
                return None;
            }
            out.push_str(&(px.round() as i64).to_string());
        } else if tok
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || !c.is_ascii())
        {
            out.push_str(tok);
        } else {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}
