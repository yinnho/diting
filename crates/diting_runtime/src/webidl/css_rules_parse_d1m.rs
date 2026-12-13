//! Pure-Rust CSSOM scanner, normalizers, and `@counter-style` grammar validator
//! for `css_rules_d1m.rs` (Phase D1m-2).

#[derive(Debug, Clone)]
pub(crate) struct CssItem {
    pub(crate) block: bool,
    pub(crate) head: String,
    pub(crate) body: String,
}

pub(crate) const CS_ORDER: &[&str] = &[
    "system",
    "symbols",
    "additive-symbols",
    "negative",
    "prefix",
    "suffix",
    "pad",
    "range",
    "fallback",
    "speak-as",
];

/// Strip `/* ... */` comments outside quotes and scan top-level `;`-statements
/// and `head { body }` blocks. Matches `scan()` in the legacy `css_rules.js`.
pub(crate) fn scan_css(input: &str) -> Vec<CssItem> {
    let mut text = input.to_string();
    let mut items = Vec::new();
    let mut i = 0usize;
    let mut start = 0usize;
    let mut paren = 0i32;
    let mut quote = 0u8;

    while i < text.len() {
        let bytes = text.as_bytes();
        let b = bytes[i];
        if quote != 0 {
            if b == b'\\' {
                i = (i + 2).min(bytes.len());
                continue;
            } else if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        if b == b'/' && paren == 0 && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            let tail = &text[i + 2..];
            if let Some(rel) = tail.find("*/") {
                let end = i + 2 + rel + 2;
                text.replace_range(i..end, "");
            } else {
                text.truncate(i);
            }
            continue;
        }
        if b == b'"' || b == b'\'' {
            quote = b;
            i += 1;
            continue;
        }
        if b == b'(' || b == b'[' {
            paren += 1;
            i += 1;
            continue;
        }
        if b == b')' || b == b']' {
            paren = (paren - 1).max(0);
            i += 1;
            continue;
        }
        if b == b';' && paren <= 0 {
            let h = text[start..i].trim();
            if !h.is_empty() {
                items.push(CssItem {
                    block: false,
                    head: h.to_string(),
                    body: String::new(),
                });
            }
            start = i + 1;
            i += 1;
            continue;
        }
        if b == b'{' && paren <= 0 {
            let mut depth = 1i32;
            let mut j = i + 1;
            let mut q = 0u8;
            while j < bytes.len() && depth > 0 {
                let d = bytes[j];
                if q != 0 {
                    if d == b'\\' {
                        j = (j + 2).min(bytes.len());
                        continue;
                    } else if d == q {
                        q = 0;
                    }
                } else if d == b'"' || d == b'\'' {
                    q = d;
                } else if d == b'{' {
                    depth += 1;
                } else if d == b'}' {
                    depth -= 1;
                }
                j += 1;
            }
            let head = text[start..i].trim().to_string();
            let body_end = if depth > 0 {
                bytes.len()
            } else {
                j.saturating_sub(1)
            };
            let body = text[i + 1..body_end].to_string();
            items.push(CssItem {
                block: true,
                head,
                body,
            });
            start = j;
            i = j;
            continue;
        }
        i += 1;
    }

    if start <= text.len() {
        let h = text[start..].trim();
        if !h.is_empty() {
            items.push(CssItem {
                block: false,
                head: h.to_string(),
                body: String::new(),
            });
        }
    }
    items
}

/// Split a CSS declaration block on top-level `;` tokens while preserving
/// quoted strings (with `\` escapes), parenthesized/bracketed/braced groups
/// (such as `url(data:image/png;base64,...)` and `calc(...)`), and stripping
/// top-level `/* ... */` comments outside quotes and unquoted `url(...)`.
pub fn split_css_decls(input: &str) -> Vec<String> {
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
        if depth == 0 && b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            if let Some(rel) = input[i + 2..].find("*/") {
                i += 2 + rel + 2;
            } else {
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
            depth = depth.saturating_sub(1);
            cur.push(b as char);
            i += 1;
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

pub(crate) fn split_top(s: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut p = 0i32;
    let mut q = '\0';
    let mut esc = false;
    for c in s.chars() {
        if q != '\0' {
            cur.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == q {
                q = '\0';
            }
            continue;
        }
        if c == '"' || c == '\'' {
            q = c;
            cur.push(c);
            continue;
        }
        if c == '(' || c == '[' || c == '{' {
            p += 1;
        } else if c == ')' || c == ']' || c == '}' {
            p = (p - 1).max(0);
        }
        if c == sep && p == 0 {
            out.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    out.push(cur);
    out
}

pub(crate) fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(c);
            in_ws = false;
        }
    }
    out
}

pub(crate) fn norm_selector(s: &str) -> String {
    split_top(s, ',')
        .into_iter()
        .map(|x| collapse_ws(x.trim()))
        .collect::<Vec<_>>()
        .join(", ")
}

pub(crate) fn is_valid_selector_text(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return false;
    }
    let arms = split_top(trimmed, ',');
    for arm in arms {
        let a = arm.trim();
        if a.is_empty() {
            return false;
        }
        let mut brack = 0i32;
        let mut paren = 0i32;
        let mut q = '\0';
        let mut esc = false;
        let mut last_non_ws = '\0';
        for ch in a.chars() {
            if q != '\0' {
                if esc {
                    esc = false;
                } else if ch == '\\' {
                    esc = true;
                } else if ch == q {
                    q = '\0';
                }
                last_non_ws = ch;
                continue;
            }
            if ch == '"' || ch == '\'' {
                q = ch;
            } else if ch == '[' {
                brack += 1;
            } else if ch == ']' {
                if brack == 0 || last_non_ws == '=' || last_non_ws == '[' {
                    return false;
                }
                brack -= 1;
            } else if ch == '(' {
                paren += 1;
            } else if ch == ')' {
                if paren == 0 {
                    return false;
                }
                paren -= 1;
            }
            if !ch.is_whitespace() {
                last_non_ws = ch;
            }
        }
        if q != '\0' || esc || brack != 0 || paren != 0 {
            return false;
        }
        if matches!(last_non_ws, '>' | '+' | '~' | ':' | '.' | '#') {
            return false;
        }
    }
    true
}

pub(crate) fn norm_condition(s: &str) -> String {
    let base = collapse_ws(s.trim());
    // Replace `(\s*([\w-]+)\s*:\s*` -> `($1: `
    let mut step1 = String::with_capacity(base.len());
    let chars: Vec<char> = base.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '(' {
            let mut j = i + 1;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            let id_start = j;
            while j < chars.len()
                && (chars[j].is_ascii_alphanumeric() || chars[j] == '_' || chars[j] == '-')
            {
                j += 1;
            }
            let id_end = j;
            while j < chars.len() && chars[j].is_whitespace() {
                j += 1;
            }
            if id_end > id_start && j < chars.len() && chars[j] == ':' {
                j += 1;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                step1.push('(');
                for &ch in &chars[id_start..id_end] {
                    step1.push(ch);
                }
                step1.push_str(": ");
                i = j;
                continue;
            }
        }
        step1.push(chars[i]);
        i += 1;
    }

    // Replace `\s*\)` -> `)`
    let mut step2 = String::with_capacity(step1.len());
    let mut pending_ws = String::new();
    for c in step1.chars() {
        if c.is_whitespace() {
            pending_ws.push(c);
        } else if c == ')' {
            pending_ws.clear();
            step2.push(')');
        } else {
            step2.push_str(&pending_ws);
            pending_ws.clear();
            step2.push(c);
        }
    }
    step2.push_str(&pending_ws);

    // Replace `\bAND\b` -> `and`
    let mut out = String::with_capacity(step2.len());
    let bytes = step2.as_bytes();
    let mut k = 0;
    while k < bytes.len() {
        if k + 3 <= bytes.len() && &bytes[k..k + 3] == b"AND" {
            let prev_word = k > 0 && is_word_byte(bytes[k - 1]);
            let next_word = k + 3 < bytes.len() && is_word_byte(bytes[k + 3]);
            if !prev_word && !next_word {
                out.push_str("and");
                k += 3;
                continue;
            }
        }
        let ch = step2[k..].chars().next().unwrap();
        out.push(ch);
        k += ch.len_utf8();
    }
    out
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

pub(crate) fn norm_key_text(s: &str) -> String {
    split_top(s, ',')
        .into_iter()
        .map(|x| {
            let t = x.trim().to_ascii_lowercase();
            if t == "from" {
                "0%".to_string()
            } else if t == "to" {
                "100%".to_string()
            } else {
                t
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Quote unquoted `url(...)` arguments: `url( foo )` -> `url("foo")`.
pub(crate) fn quote_urls(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find("url(") {
        out.push_str(&rest[..pos + 4]);
        let after = &rest[pos + 4..];
        let Some(close) = after.find(')') else {
            out.push_str(after);
            return out;
        };
        let inner = after[..close].trim();
        if !inner.is_empty() && !inner.starts_with('"') && !inner.starts_with('\'') {
            out.push('"');
            out.push_str(inner);
            out.push('"');
        } else {
            out.push_str(&after[..close]);
        }
        out.push(')');
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

/// Parse `@name rest` header. Returns `(normalized_name, trimmed_rest)`.
pub(crate) fn parse_at_head(head: &str) -> Option<(String, String)> {
    let after_at = head.strip_prefix('@')?;
    let mut end = 0;
    for (i, c) in after_at.char_indices() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            end = i + c.len_utf8();
        } else {
            break;
        }
    }
    if end == 0 {
        return None;
    }
    let raw_name = after_at[..end].to_ascii_lowercase();
    let name = raw_name
        .strip_prefix("-webkit-")
        .or_else(|| raw_name.strip_prefix("-moz-"))
        .unwrap_or(&raw_name)
        .to_string();
    let rest = after_at[end..].trim().to_string();
    Some((name, rest))
}

pub(crate) fn parse_import_href(rest: &str) -> String {
    if let Some(pos) = rest.find("url(") {
        let after = &rest[pos + 4..];
        if let Some(close) = after.find(')') {
            let inner = after[..close].trim();
            return inner.trim_matches(|c| c == '"' || c == '\'').to_string();
        }
    }
    if let Some(s) = extract_first_quoted(rest) {
        return s;
    }
    String::new()
}

fn extract_first_quoted(s: &str) -> Option<String> {
    let mut chars = s.char_indices();
    while let Some((i, c)) = chars.next() {
        if c == '"' || c == '\'' {
            let start = i + 1;
            for (j, d) in chars.by_ref() {
                if d == c {
                    return Some(s[start..j].to_string());
                }
            }
            return None;
        }
    }
    None
}

pub(crate) fn parse_namespace(rest: &str) -> (String, String) {
    let trimmed = rest.trim();
    // Optional prefix ident followed by whitespace, then url(...) or quoted string
    let mut prefix = String::new();
    let mut tail = trimmed;
    if !trimmed.starts_with("url(") && !trimmed.starts_with('"') && !trimmed.starts_with('\'') {
        let mut end = 0;
        for (i, c) in trimmed.char_indices() {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                end = i + c.len_utf8();
            } else {
                break;
            }
        }
        if end > 0 && trimmed[end..].starts_with(char::is_whitespace) {
            prefix = trimmed[..end].to_string();
            tail = trimmed[end..].trim_start();
        }
    }
    let uri = parse_import_href(tail);
    (prefix, uri)
}

pub(crate) fn parse_import_layer_name(rest: &str) -> Option<String> {
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i + 5 <= bytes.len() {
        if &bytes[i..i + 5] == b"layer" {
            let prev_ok = i == 0 || !is_word_byte(bytes[i - 1]);
            let after_i = i + 5;
            let next_ok = after_i == bytes.len() || !is_word_byte(bytes[after_i]);
            if prev_ok && next_ok {
                if after_i < bytes.len() && bytes[after_i] == b'(' {
                    if let Some(close) = rest[after_i + 1..].find(')') {
                        return Some(rest[after_i + 1..after_i + 1 + close].trim().to_string());
                    }
                    return Some(String::new());
                }
                return Some(String::new());
            }
        }
        i += 1;
    }
    None
}

pub(crate) fn parse_import_media_text(rest: &str) -> String {
    // Strip leading url(...)/"..."/'...', optional layer(...)/layer, optional supports(...)
    let mut s = rest.to_string();
    // Strip first url(...) or quoted string
    if let Some(pos) = s.find("url(") {
        if let Some(close) = s[pos + 4..].find(')') {
            s.replace_range(pos..pos + 4 + close + 1, "");
        }
    } else if let Some(qpos) = s.find(['"', '\'']) {
        let q = s.as_bytes()[qpos] as char;
        if let Some(close) = s[qpos + 1..].find(q) {
            s.replace_range(qpos..qpos + 1 + close + 1, "");
        }
    }
    // Strip \blayer(\([^)]*\))?
    let bytes = s.as_bytes().to_vec();
    let mut i = 0;
    while i + 5 <= bytes.len() {
        if &bytes[i..i + 5] == b"layer"
            && (i == 0 || !is_word_byte(bytes[i - 1]))
            && (i + 5 == bytes.len() || !is_word_byte(bytes[i + 5]))
        {
            let end = if i + 5 < bytes.len() && bytes[i + 5] == b'(' {
                s[i + 6..].find(')').map(|c| i + 6 + c + 1).unwrap_or(i + 5)
            } else {
                i + 5
            };
            s.replace_range(i..end, "");
            break;
        }
        i += 1;
    }
    // Strip \bsupports(...) with 1 level nested parens
    if let Some(pos) = s.find("supports(") {
        let prev_ok = pos == 0 || !is_word_byte(s.as_bytes()[pos - 1]);
        if prev_ok {
            let mut depth = 0i32;
            let mut end = pos + 8;
            for (rel, ch) in s[pos + 8..].char_indices() {
                if ch == '(' {
                    depth += 1;
                } else if ch == ')' {
                    depth -= 1;
                    if depth == 0 {
                        end = pos + 8 + rel + 1;
                        break;
                    }
                }
            }
            if end > pos + 8 {
                s.replace_range(pos..end, "");
            }
        }
    }
    s.trim().to_string()
}

pub(crate) fn parse_container_conditions(cond: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for part in split_top(cond, ',') {
        let s = part.trim();
        if s.is_empty() {
            continue;
        }
        let mut chars = s.char_indices();
        let mut ident_end = 0;
        if let Some((_, first)) = chars.next() {
            if first.is_ascii_alphabetic() || first == '_' {
                ident_end = first.len_utf8();
                for (idx, c) in chars {
                    if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                        ident_end = idx + c.len_utf8();
                    } else {
                        break;
                    }
                }
            }
        }
        let mut named = false;
        let mut query_start = 0;
        if ident_end > 0 {
            let ident = &s[..ident_end];
            let rest = &s[ident_end..];
            let trimmed_rest = rest.trim_start();
            if rest.len() > trimmed_rest.len()
                && trimmed_rest.starts_with('(')
                && !ident.eq_ignore_ascii_case("not")
                && !ident.eq_ignore_ascii_case("and")
                && !ident.eq_ignore_ascii_case("or")
            {
                named = true;
                query_start = s.len() - trimmed_rest.len();
            }
        }
        let (name, query) = if named {
            (s[..ident_end].to_string(), s[query_start..].to_string())
        } else {
            (String::new(), s.to_string())
        };
        if !name.is_empty() || !query.is_empty() {
            out.push((name, query));
        }
    }
    out
}

// ---- @counter-style grammar validators (刀66) ----

pub(crate) fn is_cs_wide(s: &str) -> bool {
    let t = s.trim();
    t.eq_ignore_ascii_case("initial")
        || t.eq_ignore_ascii_case("inherit")
        || t.eq_ignore_ascii_case("unset")
        || t.eq_ignore_ascii_case("revert")
        || t.eq_ignore_ascii_case("revert-layer")
}

pub(crate) fn is_cs_ident(s: &str) -> bool {
    let mut chars = s.chars();
    let Some(mut c) = chars.next() else {
        return false;
    };
    if c == '-' {
        let Some(next) = chars.next() else {
            return false;
        };
        c = next;
    }
    let start_ok = c.is_ascii_alphabetic() || c == '_' || (c as u32) >= 0x80;
    if !start_ok {
        return false;
    }
    chars.all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || (ch as u32) >= 0x80)
}

fn is_cs_quoted(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 2 {
        return false;
    }
    let q = bytes[0];
    if (q == b'"' || q == b'\'') && bytes[bytes.len() - 1] == q {
        return !bytes[1..bytes.len() - 1].contains(&q);
    }
    false
}

fn is_cs_sym(s: &str) -> bool {
    (is_cs_ident(s) && s != "none") || is_cs_quoted(s)
}

fn is_int_str(s: &str) -> bool {
    let rest = s.strip_prefix('-').unwrap_or(s);
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

fn cs_tokens(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut q = '\0';
    for ch in s.trim().chars() {
        if q != '\0' {
            cur.push(ch);
            if ch == q {
                q = '\0';
            }
        } else if ch == '"' || ch == '\'' {
            q = ch;
            cur.push(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn cs_list(s: &str) -> Vec<String> {
    split_top(s, ',')
        .into_iter()
        .map(|x| x.trim().to_string())
        .filter(|x| !x.is_empty())
        .collect()
}

pub(crate) fn cs_validate_descriptor(kebab: &str, value: &str) -> bool {
    let trimmed = value.trim();
    if is_cs_wide(trimmed) {
        return false;
    }
    match kebab {
        "system" => {
            let low = trimmed.to_ascii_lowercase();
            if matches!(
                low.as_str(),
                "cyclic" | "numeric" | "alphabetic" | "symbolic" | "additive" | "fixed"
            ) {
                return true;
            }
            let parts: Vec<&str> = trimmed.split_whitespace().collect();
            if parts.len() == 2 {
                if parts[0].eq_ignore_ascii_case("fixed") {
                    return is_int_str(parts[1]);
                }
                if parts[0].eq_ignore_ascii_case("extends") {
                    return is_cs_ident(parts[1]);
                }
            }
            false
        }
        "symbols" => {
            let toks = cs_tokens(value);
            !toks.is_empty() && toks.iter().all(|t| is_cs_sym(t))
        }
        "additive-symbols" => {
            let items = cs_list(value);
            !items.is_empty()
                && items.iter().all(|p| {
                    let Some(ws) = p.find(char::is_whitespace) else {
                        return false;
                    };
                    let num = &p[..ws];
                    let rest = p[ws..].trim();
                    let toks = cs_tokens(rest);
                    is_int_str(num) && toks.len() == 1 && is_cs_sym(&toks[0])
                })
        }
        "negative" => {
            let toks = cs_tokens(value);
            !toks.is_empty() && toks.len() <= 2 && toks.iter().all(|t| is_cs_sym(t))
        }
        "prefix" | "suffix" | "fallback" => is_cs_sym(value),
        "range" => {
            if trimmed == "auto" {
                return true;
            }
            let segs = cs_list(trimmed);
            !segs.is_empty()
                && segs.iter().all(|seg| {
                    let b: Vec<&str> = seg.split_whitespace().collect();
                    b.len() == 2
                        && (is_int_str(b[0]) || b[0] == "infinite")
                        && (is_int_str(b[1]) || b[1] == "infinite")
                        && !(b[0] == "infinite" && b[1] == "infinite")
                })
        }
        "pad" => {
            let Some(ws) = trimmed.find(char::is_whitespace) else {
                return false;
            };
            let num = &trimmed[..ws];
            let rest = trimmed[ws..].trim();
            let toks = cs_tokens(rest);
            is_int_str(num) && toks.len() == 1 && is_cs_sym(&toks[0])
        }
        "speak-as" => {
            matches!(
                trimmed,
                "auto" | "bullets" | "numbers" | "words" | "spell-out"
            ) || (is_cs_ident(trimmed) && trimmed != "none")
        }
        _ => false,
    }
}

pub(crate) fn cs_valid_decl_head(head: &str) -> bool {
    let Some((k, v)) = head.split_once(':') else {
        return false;
    };
    let kebab = k.trim().to_ascii_lowercase();
    cs_validate_descriptor(&kebab, v.trim())
}
