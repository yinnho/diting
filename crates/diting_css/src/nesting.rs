//! CSS nesting (CSS Nesting 1): flatten a style rule whose block holds nested
//! rules into equivalent top-level CSS text, which then goes through the
//! ordinary parser. `&` becomes `:is(<parent>)` (so specificity is the
//! parent's, as in the spec), a nested selector without `&` is a descendant of
//! the parent (a leading `> + ~` combinator is kept), and conditional group
//! rules (`@media`, `@supports`, `@layer`, `@container`, `@scope`) nested in a
//! style rule wrap a copy of the parent rule around their declarations.

/// Split `body` into its top-level pieces: `(declaration, None)` for a
/// `;`-terminated or trailing declaration, `(prelude, Some(inner))` for a
/// `prelude { inner }` block. Quotes and parentheses (url(), calc()) are
/// opaque. `None` when `body` has no nested block.
fn pieces(body: &str) -> Option<Vec<(String, Option<String>)>> {
    let b: Vec<char> = body.chars().collect();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut paren = 0i32;
    let mut quote: Option<char> = None;
    let mut nested = false;
    while i < b.len() {
        let c = b[i];
        if let Some(q) = quote {
            if c == '\\' {
                i += 1;
            } else if c == q {
                quote = None;
            }
        } else if c == '\\' {
            i += 1;
        } else {
            match c {
                '"' | '\'' => quote = Some(c),
                '(' => paren += 1,
                ')' => paren -= 1,
                ';' if paren <= 0 => {
                    out.push((b[start..i].iter().collect::<String>(), None));
                    start = i + 1;
                }
                '{' if paren <= 0 => {
                    let mut depth = 1;
                    let mut j = i + 1;
                    let mut q2: Option<char> = None;
                    while j < b.len() && depth > 0 {
                        let d = b[j];
                        if let Some(q) = q2 {
                            if d == '\\' {
                                j += 1;
                            } else if d == q {
                                q2 = None;
                            }
                        } else if d == '\\' {
                            j += 1;
                        } else if d == '"' || d == '\'' {
                            q2 = Some(d);
                        } else if d == '{' {
                            depth += 1;
                        } else if d == '}' {
                            depth -= 1;
                        }
                        j += 1;
                    }
                    let prelude: String = b[start..i].iter().collect();
                    let inner: String = b[i + 1..j.saturating_sub(1).max(i + 1)].iter().collect();
                    out.push((prelude, Some(inner)));
                    nested = true;
                    start = j;
                    i = j;
                    continue;
                }
                _ => {}
            }
        }
        i += 1;
    }
    if start < b.len() {
        let rest: String = b[start..].iter().collect();
        if !rest.trim().is_empty() {
            out.push((rest, None));
        }
    }
    nested.then_some(out)
}

pub(crate) fn split_top_commas(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut cur = String::new();
    let (mut paren, mut bracket) = (0i32, 0i32);
    let mut quote: Option<char> = None;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            cur.push(c);
            if c == '\\' {
                if let Some(esc) = chars.next() {
                    cur.push(esc);
                }
            } else if c == q {
                quote = None;
            }
            continue;
        }
        if c == '\\' {
            cur.push(c);
            if let Some(esc) = chars.next() {
                cur.push(esc);
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                quote = Some(c);
                cur.push(c);
            }
            '(' => {
                paren += 1;
                cur.push(c);
            }
            ')' => {
                paren -= 1;
                cur.push(c);
            }
            '[' => {
                bracket += 1;
                cur.push(c);
            }
            ']' => {
                bracket -= 1;
                cur.push(c);
            }
            ',' if paren == 0 && bracket == 0 => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    parts.push(cur);
    parts
}

/// Cap a single resolved nested selector so exponential `& & { & & { ... } }`
/// nesting cannot blow memory up from a tiny stylesheet.
const MAX_RESOLVED_SELECTOR_BYTES: usize = 16_384;

/// Resolve a nested selector list against its parent. Returns `None` if the
/// expanded selector would exceed `MAX_RESOLVED_SELECTOR_BYTES`.
fn resolve(parent: &str, nested: &str) -> Option<String> {
    if parent.len() > MAX_RESOLVED_SELECTOR_BYTES {
        return None;
    }
    let wrapped = format!(":is({parent})");
    let parts = split_top_commas(nested);
    let mut resolved = Vec::new();
    let mut total_bytes = 0usize;
    for raw in &parts {
        let p = raw.trim();
        if p.is_empty() {
            continue;
        }
        let amp_count = p.bytes().filter(|&b| b == b'&').count();
        let piece_len = if amp_count > 0 {
            p.len()
                .saturating_sub(amp_count)
                .saturating_add(amp_count.saturating_mul(wrapped.len()))
        } else {
            wrapped.len().saturating_add(1).saturating_add(p.len())
        };
        let sep = if resolved.is_empty() { 0 } else { 2 };
        total_bytes = total_bytes.saturating_add(sep).saturating_add(piece_len);
        if total_bytes > MAX_RESOLVED_SELECTOR_BYTES {
            return None;
        }
        if amp_count > 0 {
            resolved.push(p.replace('&', &wrapped));
        } else {
            // Bare selector = descendant; a leading `> + ~` combinator
            // reads the same way once the parent is prefixed.
            resolved.push(format!("{wrapped} {p}"));
        }
    }
    Some(resolved.join(", "))
}

const GROUP_AT_RULES: &[&str] = &["media", "supports", "layer", "container", "scope"];

/// Real stylesheets nest a handful of levels; a hostile or malformed sheet
/// with thousands of nested blocks would otherwise walk the native stack
/// one `flatten_at` frame per level. Past the cap the caller keeps the raw
/// text instead of a desugared copy.
const MAX_NESTING_DEPTH: usize = 128;

/// Flatten `sel { body }` when `body` nests rules; `None` otherwise.
pub(crate) fn flatten(sel: &str, body: &str) -> Option<String> {
    let mut budget = body
        .len()
        .saturating_mul(16)
        .clamp(256 * 1024, 16 * 1024 * 1024);
    flatten_at(sel, body, 0, &mut budget)
}

fn flatten_at(sel: &str, body: &str, depth: usize, budget: &mut usize) -> Option<String> {
    if depth > MAX_NESTING_DEPTH || sel.len() > MAX_RESOLVED_SELECTOR_BYTES || *budget == 0 {
        return None;
    }
    let parts = pieces(body)?;
    let mut own = String::new();
    let mut rest = String::new();
    for (head, inner) in parts {
        match inner {
            None => {
                let d = head.trim();
                if !d.is_empty() {
                    if d.len() + 1 > *budget {
                        *budget = 0;
                        return None;
                    }
                    *budget -= d.len() + 1;
                    own.push_str(d);
                    own.push(';');
                }
            }
            Some(inner) => {
                let head = head.trim();
                if let Some(at) = head.strip_prefix('@') {
                    let name: String = at.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
                    if GROUP_AT_RULES.contains(&name.to_ascii_lowercase().as_str()) {
                        let body_css = flatten_at(sel, &inner, depth + 1, budget)
                            .unwrap_or_else(|| format!("{sel}{{{inner}}}"));
                        let piece = format!("{head}{{{body_css}}}");
                        if piece.len() > *budget {
                            *budget = 0;
                            return None;
                        }
                        *budget -= piece.len();
                        rest.push_str(&piece);
                    }
                } else if head.starts_with("--") {
                    // A custom-property value that happens to hold braces.
                    let piece = format!("{head}{{{inner}}};");
                    if piece.len() > *budget {
                        *budget = 0;
                        return None;
                    }
                    *budget -= piece.len();
                    own.push_str(&piece);
                } else {
                    let Some(resolved) = resolve(sel, head) else {
                        continue;
                    };
                    let css = flatten_at(&resolved, &inner, depth + 1, budget)
                        .unwrap_or_else(|| format!("{resolved}{{{inner}}}"));
                    if css.len() > *budget {
                        *budget = 0;
                        return None;
                    }
                    *budget -= css.len();
                    rest.push_str(&css);
                }
            }
        }
    }
    let mut css = String::new();
    if !own.is_empty() {
        css.push_str(&format!("{sel}{{{own}}}"));
    }
    css.push_str(&rest);
    Some(css)
}
