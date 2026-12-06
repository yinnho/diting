//! `var()` substitution (god-file ratchet split from mod.rs, pure move).

/// Replace every `var(--name[, fallback])` in `value` using `custom`.
/// `None` when any reference is unresolvable (no such property AND no
/// usable fallback) — the caller then drops the declaration (IACVT).
/// Depth-capped to break `--a: var(--b); --b: var(--a)` cycles.
pub(crate) fn substitute_vars(
    value: &str,
    custom: &std::collections::HashMap<String, String>,
    depth: usize,
) -> Option<String> {
    const MAX_DEPTH: usize = 8;
    if depth > MAX_DEPTH {
        return None;
    }
    // Fast path: no reference at all.
    if !value.to_ascii_lowercase().contains("var(") {
        return Some(value.to_string());
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(start) = lower.find("var(") else {
            out.push_str(rest);
            break;
        };
        // Walk to the matching close paren. `start`/`end` are byte offsets
        // of ASCII chars, so slicing between them is char-boundary safe;
        // interior UTF-8 bytes (>= 0x80) never match the ASCII delimiters.
        let bytes = rest.as_bytes();
        let mut level = 0usize;
        let mut end = None;
        let mut i = start;
        while i < bytes.len() {
            match bytes[i] {
                b'(' => level += 1,
                b')' => {
                    level -= 1;
                    if level == 0 {
                        end = Some(i);
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        let end = end?;
        // Inside the parens: `--name` + optional `, fallback`.
        let inner = &rest[start + 4..end];
        let (name, fallback) = match split_top_comma(inner) {
            Some((n, f)) => (n.trim(), Some(f)),
            None => (inner.trim(), None),
        };
        let replacement = match super::props::lookup(custom, name)
            .and_then(|v| substitute_vars(&v, custom, depth + 1))
        {
            Some(resolved) => resolved,
            None => {
                let f = fallback?;
                substitute_vars(f.trim(), custom, depth + 1)?
            }
        };
        out.push_str(&rest[..start]);
        out.push_str(&replacement);
        if out.len() > MAX_SUBSTITUTED_LEN {
            return None;
        }
        // The tail may contain further var() references.
        rest = &rest[end + 1..];
    }
    (out.len() <= MAX_SUBSTITUTED_LEN).then_some(out)
}

/// Cap on a fully substituted value. Exceeding it (e.g. the exponential
/// `--b: var(--a) var(--a); --c: var(--b) var(--b); …` blow-up) makes the
/// value invalid at computed-value time instead of exhausting memory.
const MAX_SUBSTITUTED_LEN: usize = 64 * 1024;

/// Split at the first top-level comma (outside parens/quotes) — used to
/// separate a var() fallback, which may itself contain commas and nested
/// functions like `var(--x, 1px, 2px)` / `var(--y, rgb(0, 0, 0))`.
fn split_top_comma(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut paren = 0i32;
    let mut quote: Option<u8> = None;
    for (i, &b) in bytes.iter().enumerate() {
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'"' | b'\'' => quote = Some(b),
            b'(' => paren += 1,
            b')' => paren -= 1,
            b',' if paren == 0 => return Some((&s[..i], &s[i + 1..])),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::substitute_vars;
    use std::collections::HashMap;

    #[test]
    fn many_refs_substitute_iteratively() {
        let mut custom = HashMap::new();
        custom.insert("--a".to_string(), "1px".to_string());
        let value = "var(--a) ".repeat(5000);
        let out = substitute_vars(&value, &custom, 0).expect("resolves");
        assert_eq!(out, "1px ".repeat(5000));
    }

    #[test]
    fn exponential_expansion_is_invalid() {
        let mut custom = HashMap::new();
        custom.insert("--v0".to_string(), "x".repeat(64));
        for i in 1..=8 {
            custom.insert(
                format!("--v{i}"),
                format!("var(--v{p}) var(--v{p}) var(--v{p}) var(--v{p})", p = i - 1),
            );
        }
        assert!(substitute_vars("var(--v8)", &custom, 0).is_none());
        assert_eq!(
            substitute_vars("a var(--v0) b", &custom, 0).as_deref(),
            Some(format!("a {} b", "x".repeat(64)).as_str())
        );
    }
}
