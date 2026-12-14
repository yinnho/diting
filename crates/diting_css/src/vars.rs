//! `var()` substitution (god-file ratchet split from mod.rs, pure move).

/// ASCII case-insensitive search for `"var("` without allocating a lowercased copy.
fn find_var_ci(s: &str) -> Option<usize> {
    s.as_bytes()
        .windows(4)
        .position(|w| w.eq_ignore_ascii_case(b"var("))
}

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
    if find_var_ci(value).is_none() {
        return Some(value.to_string());
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    loop {
        let Some(start) = find_var_ci(rest) else {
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

enum RState {
    Visiting,
    TooDeepAt(usize),
    Done {
        value: Option<String>,
        chain_depth: usize,
    },
}

/// Maximum acyclic custom-property dependency chain depth resolved on the
/// native stack (prevents stack overflow on thousands of chained `--v{i}: var(--v{i-1})`).
const MAX_CUSTOM_CHAIN_DEPTH: usize = 128;
const MAX_CUSTOM_RESOLVE_STEPS: usize = 65_536;

#[allow(clippy::too_many_arguments)]
fn substitute_vars_resolving(
    value: &str,
    raw_custom: &std::collections::HashMap<String, String>,
    base_custom: &std::collections::HashMap<String, String>,
    fonts: &super::FontCtx,
    parent: Option<&super::ComputedStyle>,
    memo: &mut std::collections::HashMap<String, RState>,
    depth: usize,
    custom_depth: usize,
    steps_left: &mut usize,
    depth_truncated: &mut bool,
    max_sub_chain: &mut usize,
) -> Option<String> {
    const MAX_DEPTH: usize = 8;
    if depth > MAX_DEPTH || custom_depth > MAX_CUSTOM_CHAIN_DEPTH {
        if custom_depth > MAX_CUSTOM_CHAIN_DEPTH {
            *depth_truncated = true;
        }
        return None;
    }
    if find_var_ci(value).is_none() {
        return Some(value.to_string());
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    loop {
        let Some(start) = find_var_ci(rest) else {
            out.push_str(rest);
            break;
        };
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
        let inner = &rest[start + 4..end];
        let (name, fallback) = match split_top_comma(inner) {
            Some((n, f)) => (n.trim(), Some(f)),
            None => (inner.trim(), None),
        };
        let (dep_val, dep_chain, dep_trunc) = resolve_one_custom(
            name,
            raw_custom,
            base_custom,
            fonts,
            parent,
            memo,
            custom_depth + 1,
            steps_left,
        );
        let eff_dep_chain = dep_chain.saturating_add(1);
        let usable_dep = if dep_trunc || eff_dep_chain > MAX_CUSTOM_CHAIN_DEPTH {
            if dep_trunc {
                *depth_truncated = true;
            }
            *max_sub_chain = (*max_sub_chain).max(MAX_CUSTOM_CHAIN_DEPTH + 1);
            None
        } else {
            *max_sub_chain = (*max_sub_chain).max(eff_dep_chain);
            dep_val
        };
        let replacement = match usable_dep {
            Some(resolved) => resolved,
            None => {
                let f = fallback?;
                substitute_vars_resolving(
                    f.trim(),
                    raw_custom,
                    base_custom,
                    fonts,
                    parent,
                    memo,
                    depth + 1,
                    custom_depth,
                    steps_left,
                    depth_truncated,
                    max_sub_chain,
                )?
            }
        };
        out.push_str(&rest[..start]);
        out.push_str(&replacement);
        if out.len() > MAX_SUBSTITUTED_LEN {
            return None;
        }
        rest = &rest[end + 1..];
    }
    (out.len() <= MAX_SUBSTITUTED_LEN).then_some(out)
}

#[allow(clippy::too_many_arguments)]
fn resolve_one_custom(
    name: &str,
    raw_custom: &std::collections::HashMap<String, String>,
    base_custom: &std::collections::HashMap<String, String>,
    fonts: &super::FontCtx,
    parent: Option<&super::ComputedStyle>,
    memo: &mut std::collections::HashMap<String, RState>,
    custom_depth: usize,
    steps_left: &mut usize,
) -> (Option<String>, usize, bool) {
    if custom_depth > MAX_CUSTOM_CHAIN_DEPTH {
        return (None, MAX_CUSTOM_CHAIN_DEPTH + 1, true);
    }
    if let Some(st) = memo.get(name) {
        match st {
            RState::Visiting => return (None, 0, false),
            RState::TooDeepAt(prev_depth) if custom_depth >= *prev_depth => {
                return (None, MAX_CUSTOM_CHAIN_DEPTH + 1, true);
            }
            RState::TooDeepAt(_) => {}
            RState::Done { value, chain_depth } => {
                let out = value
                    .clone()
                    .or_else(|| super::props::lookup(&std::collections::HashMap::new(), name));
                return (out, *chain_depth, false);
            }
        }
    }
    let Some(raw) = raw_custom.get(name) else {
        return (super::props::lookup(base_custom, name), 0, false);
    };
    if *steps_left == 0 {
        return (None, MAX_CUSTOM_CHAIN_DEPTH + 1, false);
    }
    *steps_left -= 1;
    memo.insert(name.to_string(), RState::Visiting);
    let v = raw.trim();
    let kw = v.to_ascii_lowercase();
    let unset_val = || -> Option<String> {
        if super::props::is_non_inherited(name) {
            None
        } else {
            parent.and_then(|p| p.custom.get(name)).cloned()
        }
    };
    let mut depth_truncated = false;
    let mut chain_depth = 0usize;
    let stored = if kw == "initial" {
        None
    } else if kw == "inherit" {
        parent.and_then(|p| p.custom.get(name)).cloned()
    } else if matches!(kw.as_str(), "unset" | "revert" | "revert-layer") {
        unset_val()
    } else if v.is_empty() {
        None
    } else {
        match substitute_vars_resolving(
            v,
            raw_custom,
            base_custom,
            fonts,
            parent,
            memo,
            0,
            custom_depth,
            steps_left,
            &mut depth_truncated,
            &mut chain_depth,
        ) {
            None => unset_val(),
            Some(sub) => match super::props::compute_registered(name, &sub, fonts) {
                None => Some(sub),
                Some(Some(computed)) => Some(computed),
                Some(None) => unset_val(),
            },
        }
    };
    if depth_truncated && custom_depth > 0 {
        memo.insert(name.to_string(), RState::TooDeepAt(custom_depth));
        return (None, MAX_CUSTOM_CHAIN_DEPTH + 1, true);
    }
    memo.insert(
        name.to_string(),
        RState::Done {
            value: stored.clone(),
            chain_depth,
        },
    );
    (
        stored.or_else(|| super::props::lookup(&std::collections::HashMap::new(), name)),
        chain_depth,
        false,
    )
}

/// Resolve all winning custom-property declarations on an element (handling
/// `var()` dependencies, cycle detection, registered syntax validation,
/// computed-value normalization, and IACVT → `unset` fallback).
pub(crate) fn resolve_custom_properties(
    style: &mut super::ComputedStyle,
    raw_custom: &std::collections::HashMap<String, String>,
    fonts: &super::FontCtx,
    parent: Option<&super::ComputedStyle>,
) {
    if raw_custom.is_empty() {
        return;
    }
    let base_custom = (*style.custom).clone();
    let mut memo = std::collections::HashMap::with_capacity(raw_custom.len());
    let mut steps_left = MAX_CUSTOM_RESOLVE_STEPS;
    for name in raw_custom.keys() {
        let _ = resolve_one_custom(
            name,
            raw_custom,
            &base_custom,
            fonts,
            parent,
            &mut memo,
            0,
            &mut steps_left,
        );
    }
    let target = std::sync::Arc::make_mut(&mut style.custom);
    for name in raw_custom.keys() {
        if let Some(RState::Done { value: val, .. }) = memo.get(name) {
            match val {
                Some(v) => {
                    target.insert(name.clone(), v.clone());
                }
                None => {
                    target.remove(name);
                }
            }
        }
    }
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
