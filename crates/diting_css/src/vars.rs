//! `var()` substitution and custom-property cycle/fallback resolution
//! (CSS Custom Properties for Cascading Variables Level 1).

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

/// Cap on a fully substituted value. Exceeding it (e.g. the exponential
/// `--b: var(--a) var(--a); --c: var(--b) var(--b); …` blow-up) makes the
/// value invalid at computed-value time instead of exhausting memory.
const MAX_SUBSTITUTED_LEN: usize = 64 * 1024;

/// Maximum acyclic custom-property dependency chain depth resolved on the
/// native stack (prevents stack overflow on thousands of chained `--v{i}: var(--v{i-1})`).
const MAX_CUSTOM_CHAIN_DEPTH: usize = 128;
const MAX_CUSTOM_RESOLVE_STEPS: usize = 65_536;

/// Strip CSS `/* ... */` comments outside quoted strings and escapes.
pub(crate) fn strip_css_comments(s: &str) -> Cow<'_, str> {
    if !s.contains("/*") {
        return Cow::Borrowed(s);
    }
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0usize;
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            out.push(b as char);
            if b == b'\\' && i + 1 < bytes.len() {
                i += 1;
                out.push(bytes[i] as char);
            } else if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < bytes.len() {
                i += 2;
            } else {
                i = bytes.len();
            }
            continue;
        }
        // Preserve multi-byte UTF-8 safely by advancing by char when non-ASCII.
        if b < 0x80 {
            out.push(b as char);
            i += 1;
        } else {
            let ch = s[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    Cow::Owned(out)
}

/// Validate a CSS `<custom-property-name>` (`<dashed-ident>` other than bare `--`).
pub(crate) fn is_valid_custom_prop_name(name: &str) -> bool {
    if name.len() <= 2 || !name.starts_with("--") {
        return false;
    }
    let bytes = name.as_bytes();
    let mut i = 2;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            if i + 1 >= bytes.len() {
                return false;
            }
            i += 2;
            continue;
        }
        if b.is_ascii_whitespace()
            || matches!(
                b,
                b'{' | b'}' | b'[' | b']' | b'(' | b')' | b';' | b',' | b':' | b'!' | b'"' | b'\''
            )
        {
            return false;
        }
        i += 1;
    }
    true
}

/// ASCII case-insensitive search for `"var("` outside quoted strings and
/// identifier prefixes (e.g. `myvar(` is NOT `var(`).
fn find_var_ci(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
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
        if b == b'"' || b == b'\'' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if i + 4 <= bytes.len() && bytes[i..i + 4].eq_ignore_ascii_case(b"var(") {
            let preceded_by_ident = i > 0 && {
                let p = bytes[i - 1];
                p.is_ascii_alphanumeric() || p == b'-' || p == b'_' || p >= 0x80
            };
            if !preceded_by_ident {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Parse one `var(...)` call starting at `start` (pointing at `v` of `var(`).
/// Returns `(raw_name, optional_raw_fallback, next_byte_offset_after_call)`.
///
/// Enforces CSS Variables 1 + CSS Syntax 3 rules:
/// - Rejects any `{...}`, `[...]`, `(...)`, `;`, or `!` before the comma.
/// - Tracks balanced `()`, `[]`, `{}` and strings inside the fallback.
/// - Rejects mismatched closing delimiters (`[)`, `{)`, unmatched `}` / `]`).
/// - Auto-closes missing `)` at EOF per CSS Syntax 3 §5.4.8.
/// - Rejects bare `--` or malformed custom property names.
fn parse_var_call(rest: &str, start: usize) -> Option<(&str, Option<&str>, usize)> {
    let bytes = rest.as_bytes();
    let mut stack: Vec<u8> = Vec::with_capacity(8);
    stack.push(b'(');
    let mut quote: Option<u8> = None;
    let mut comma_idx: Option<usize> = None;
    let mut i = start + 4;
    let mut end: Option<usize> = None;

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
            b'"' | b'\'' => {
                if comma_idx.is_none() && stack.len() == 1 {
                    return None;
                }
                quote = Some(b);
            }
            b'(' => {
                if comma_idx.is_none() && stack.len() == 1 {
                    return None;
                }
                stack.push(b'(');
            }
            b'[' => {
                if comma_idx.is_none() && stack.len() == 1 {
                    return None;
                }
                stack.push(b'[');
            }
            b'{' => {
                if comma_idx.is_none() && stack.len() == 1 {
                    return None;
                }
                stack.push(b'{');
            }
            b')' => {
                if stack.last() != Some(&b'(') {
                    return None;
                }
                stack.pop();
                if stack.is_empty() {
                    end = Some(i);
                    break;
                }
            }
            b']' => {
                if stack.last() != Some(&b'[') {
                    return None;
                }
                stack.pop();
            }
            b'}' => {
                if stack.last() != Some(&b'{') {
                    return None;
                }
                stack.pop();
            }
            b',' if stack.len() == 1 && comma_idx.is_none() => {
                comma_idx = Some(i);
            }
            b';' if stack.len() == 1 => {
                // Top-level semicolon inside var() is invalid.
                return None;
            }
            b'!' if stack.len() == 1 => {
                // Top-level `!` (e.g. `!important` inside var()) is invalid.
                return None;
            }
            _ => {}
        }
        i += 1;
    }

    let (inner_end, next_offset) = match end {
        Some(pos) => (pos, pos + 1),
        None => {
            // CSS Syntax 3 §5.4.8: open parens/blocks auto-close at EOF.
            // If an inner `[` or `{` was left unclosed without matching `]`,
            // reject mismatched brackets only if they were mismatched above;
            // open `(` (or nested `var(`) auto-closes cleanly at EOF.
            if stack.iter().any(|&d| d == b'[' || d == b'{') {
                return None;
            }
            (bytes.len(), bytes.len())
        }
    };

    let (name_raw, fallback_raw) = match comma_idx {
        Some(ci) => (&rest[start + 4..ci], Some(&rest[ci + 1..inner_end])),
        None => (&rest[start + 4..inner_end], None),
    };
    let name = name_raw.trim();
    if !is_valid_custom_prop_name(name) {
        return None;
    }
    Some((name, fallback_raw, next_offset))
}

/// Normalize a `var()` fallback slice: preserve `" "` for whitespace-only
/// fallbacks (`var(--missing, )`) while trimming surrounding padding around
/// non-empty tokens (`var(--missing, red)` -> `"red"`).
fn normalize_fallback(fb: &str) -> &str {
    let trimmed = fb.trim();
    if trimmed.is_empty() && !fb.is_empty() {
        " "
    } else {
        trimmed
    }
}

/// Replace every `var(--name[, fallback])` in `value` using `custom`.
/// `None` when any reference is unresolvable (no such property AND no
/// usable fallback) or has invalid `var()` syntax — the caller then drops
/// the declaration (IACVT).
pub fn substitute_vars(
    value: &str,
    custom: &HashMap<String, String>,
    depth: usize,
) -> Option<String> {
    const MAX_DEPTH: usize = 16;
    if depth > MAX_DEPTH {
        return None;
    }
    let clean = strip_css_comments(value);
    let value = clean.as_ref();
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
        let (name, fallback, next_offset) = parse_var_call(rest, start)?;
        let replacement = match super::props::lookup(custom, name)
            .and_then(|v| substitute_vars(&v, custom, depth + 1))
        {
            Some(resolved) => resolved,
            None => {
                let f = fallback?;
                substitute_vars(normalize_fallback(f), custom, depth + 1)?
            }
        };
        out.push_str(&rest[..start]);
        out.push_str(&replacement);
        if out.len() > MAX_SUBSTITUTED_LEN {
            return None;
        }
        rest = &rest[next_offset..];
    }
    (out.len() <= MAX_SUBSTITUTED_LEN).then_some(out)
}

enum RState {
    Visiting,
    TooDeepAt(usize),
    Done {
        value: Option<String>,
        chain_depth: usize,
        in_cycle: bool,
    },
}

struct ResolveCtx<'a> {
    raw_custom: &'a HashMap<String, String>,
    base_custom: &'a HashMap<String, String>,
    fonts: &'a super::FontCtx,
    parent: Option<&'a super::ComputedStyle>,
    memo: HashMap<String, RState>,
    visiting: Vec<String>,
    cycle_members: HashSet<String>,
    steps_left: usize,
}

#[allow(clippy::too_many_arguments)]
fn substitute_vars_resolving(
    owner: &str,
    value: &str,
    ctx: &mut ResolveCtx<'_>,
    depth: usize,
    custom_depth: usize,
    depth_truncated: &mut bool,
    max_sub_chain: &mut usize,
    hit_cycle: &mut bool,
) -> Option<String> {
    const MAX_DEPTH: usize = 16;
    if depth > MAX_DEPTH || custom_depth > MAX_CUSTOM_CHAIN_DEPTH {
        if custom_depth > MAX_CUSTOM_CHAIN_DEPTH {
            *depth_truncated = true;
        }
        return None;
    }
    let clean = strip_css_comments(value);
    let value = clean.as_ref();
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
        let (name, fallback, next_offset) = parse_var_call(rest, start)?;
        let (dep_val, dep_chain, dep_trunc, dep_cycle) =
            resolve_one_custom(name, ctx, custom_depth + 1);
        if dep_cycle {
            *hit_cycle = true;
        }
        // Per CSS Variables 1 §3, if `owner` itself participates in a cycle,
        // even a fallback CANNOT break the cycle — all cycle members compute
        // to the guaranteed-invalid value.
        if ctx.cycle_members.contains(owner) {
            return None;
        }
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
                    owner,
                    normalize_fallback(f),
                    ctx,
                    depth + 1,
                    custom_depth,
                    depth_truncated,
                    max_sub_chain,
                    hit_cycle,
                )?
            }
        };
        out.push_str(&rest[..start]);
        out.push_str(&replacement);
        if out.len() > MAX_SUBSTITUTED_LEN {
            return None;
        }
        rest = &rest[next_offset..];
    }
    (out.len() <= MAX_SUBSTITUTED_LEN).then_some(out)
}

fn resolve_one_custom(
    name: &str,
    ctx: &mut ResolveCtx<'_>,
    custom_depth: usize,
) -> (Option<String>, usize, bool, bool) {
    if !is_valid_custom_prop_name(name) {
        return (None, 0, false, false);
    }
    if custom_depth > MAX_CUSTOM_CHAIN_DEPTH {
        return (None, MAX_CUSTOM_CHAIN_DEPTH + 1, true, false);
    }
    if let Some(st) = ctx.memo.get(name) {
        match st {
            RState::Visiting => {
                // Mark every node on the active cycle from `name` to top of stack.
                if let Some(pos) = ctx.visiting.iter().position(|n| n == name) {
                    for member in &ctx.visiting[pos..] {
                        ctx.cycle_members.insert(member.clone());
                    }
                } else {
                    ctx.cycle_members.insert(name.to_string());
                }
                return (None, 0, false, true);
            }
            RState::TooDeepAt(prev_depth) if custom_depth >= *prev_depth => {
                return (None, MAX_CUSTOM_CHAIN_DEPTH + 1, true, false);
            }
            RState::TooDeepAt(_) => {}
            RState::Done {
                value,
                chain_depth,
                in_cycle,
            } => {
                let out = value
                    .clone()
                    .or_else(|| super::props::lookup_with_fonts(&HashMap::new(), name, ctx.fonts));
                return (out, *chain_depth, false, *in_cycle);
            }
        }
    }
    let Some(raw) = ctx.raw_custom.get(name) else {
        return (
            super::props::lookup_with_fonts(ctx.base_custom, name, ctx.fonts),
            0,
            false,
            false,
        );
    };
    if ctx.steps_left == 0 {
        return (None, MAX_CUSTOM_CHAIN_DEPTH + 1, false, false);
    }
    ctx.steps_left -= 1;
    ctx.memo.insert(name.to_string(), RState::Visiting);
    ctx.visiting.push(name.to_string());

    let stripped = strip_css_comments(raw);
    let raw_clean = stripped.as_ref();
    let trimmed = raw_clean.trim();
    let kw = trimmed.to_ascii_lowercase();
    let is_registered_typed = super::props::compute_registered(name, "", ctx.fonts).is_some();
    let parent = ctx.parent;
    let unset_val = || -> Option<String> {
        if super::props::is_non_inherited(name) {
            None
        } else {
            parent.and_then(|p| p.custom.get(name)).cloned()
        }
    };

    let mut depth_truncated = false;
    let mut chain_depth = 0usize;
    let mut hit_cycle = false;

    let stored = if kw == "initial" {
        None
    } else if kw == "inherit" {
        ctx.parent.and_then(|p| p.custom.get(name)).cloned()
    } else if matches!(kw.as_str(), "unset" | "revert" | "revert-layer") {
        unset_val()
    } else if trimmed.is_empty() {
        // CSS Variables 1: `--x: ;` (non-empty whitespace) is a valid custom
        // property value computing to `" "`, NOT guaranteed-invalid!
        if !raw_clean.is_empty() {
            match super::props::compute_registered(name, " ", ctx.fonts) {
                None => Some(" ".to_string()),
                Some(Some(computed)) => Some(computed),
                Some(None) => unset_val(),
            }
        } else {
            None
        }
    } else {
        match substitute_vars_resolving(
            name,
            trimmed,
            ctx,
            0,
            custom_depth,
            &mut depth_truncated,
            &mut chain_depth,
            &mut hit_cycle,
        ) {
            None => {
                // Guaranteed-invalid (`None`): cyclic properties AND
                // unregistered custom properties whose var() substitution
                // failed MUST NOT inherit parent values! Registered typed
                // properties fall back to `unset` when non-cyclic.
                if ctx.cycle_members.contains(name) || hit_cycle || !is_registered_typed {
                    None
                } else {
                    unset_val()
                }
            }
            Some(sub) => {
                if ctx.cycle_members.contains(name) {
                    None
                } else {
                    match super::props::compute_registered(name, &sub, ctx.fonts) {
                        None => Some(sub),
                        Some(Some(computed)) => Some(computed),
                        Some(None) => unset_val(),
                    }
                }
            }
        }
    };

    ctx.visiting.pop();
    let in_cycle = ctx.cycle_members.contains(name);

    if depth_truncated && custom_depth > 0 && !in_cycle {
        ctx.memo
            .insert(name.to_string(), RState::TooDeepAt(custom_depth));
        return (None, MAX_CUSTOM_CHAIN_DEPTH + 1, true, false);
    }
    ctx.memo.insert(
        name.to_string(),
        RState::Done {
            value: stored.clone(),
            chain_depth,
            in_cycle,
        },
    );
    (
        stored.or_else(|| super::props::lookup_with_fonts(&HashMap::new(), name, ctx.fonts)),
        chain_depth,
        false,
        in_cycle,
    )
}

/// Resolve all winning custom-property declarations on an element (handling
/// `var()` dependencies, cycle detection, registered syntax validation,
/// computed-value normalization, and guaranteed-invalid semantics).
pub(crate) fn resolve_custom_properties(
    style: &mut super::ComputedStyle,
    raw_custom: &HashMap<String, String>,
    fonts: &super::FontCtx,
    parent: Option<&super::ComputedStyle>,
) {
    if raw_custom.is_empty() {
        return;
    }
    let base_custom = (*style.custom).clone();
    let mut ctx = ResolveCtx {
        raw_custom,
        base_custom: &base_custom,
        fonts,
        parent,
        memo: HashMap::with_capacity(raw_custom.len()),
        visiting: Vec::new(),
        cycle_members: HashSet::new(),
        steps_left: MAX_CUSTOM_RESOLVE_STEPS,
    };
    for name in raw_custom.keys() {
        let _ = resolve_one_custom(name, &mut ctx, 0);
    }
    let target = std::sync::Arc::make_mut(&mut style.custom);
    for name in raw_custom.keys() {
        if let Some(RState::Done { value: val, .. }) = ctx.memo.get(name) {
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

    #[test]
    fn rejects_bare_double_dash_and_blocks_before_comma() {
        let mut custom = HashMap::new();
        custom.insert("--a".to_string(), "red".to_string());
        assert!(substitute_vars("var(--)", &custom, 0).is_none());
        assert!(substitute_vars("var(--, blue)", &custom, 0).is_none());
        assert!(substitute_vars("var(--a {}, blue)", &custom, 0).is_none());
        assert!(substitute_vars("var(--a [], blue)", &custom, 0).is_none());
        assert_eq!(
            substitute_vars("var(--missing, {a: 1})", &custom, 0).as_deref(),
            Some("{a: 1}")
        );
        assert_eq!(
            substitute_vars("var(--a", &custom, 0).as_deref(),
            Some("red")
        );
        assert_eq!(
            substitute_vars("var(/* comment */ --a /* c */)", &custom, 0).as_deref(),
            Some("red")
        );
    }
}
