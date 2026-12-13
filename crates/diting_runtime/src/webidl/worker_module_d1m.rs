//! ES Module Worker & iframe module helpers: MIME check, lexer helpers, and
//! strict-mode lexical ES module transformer.

pub(super) fn is_worker_js_mime(raw: &str) -> bool {
    let essence = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        essence.as_str(),
        "application/ecmascript"
            | "application/javascript"
            | "application/x-ecmascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "text/javascript"
            | "text/javascript1.0"
            | "text/javascript1.1"
            | "text/javascript1.2"
            | "text/javascript1.3"
            | "text/javascript1.4"
            | "text/javascript1.5"
            | "text/jscript"
            | "text/livescript"
            | "text/x-ecmascript"
            | "text/x-javascript"
    )
}

pub(super) fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

pub(super) fn skip_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else {
            break;
        }
    }
    i
}

fn parse_string_lit(src: &str, i: usize) -> Option<(String, usize)> {
    let bytes = src.as_bytes();
    if i >= bytes.len() || (bytes[i] != b'\'' && bytes[i] != b'"') {
        return None;
    }
    let q = bytes[i];
    let mut j = i + 1;
    let mut out = String::new();
    while j < bytes.len() {
        let ch = src[j..].chars().next()?;
        j += ch.len_utf8();
        if ch as u8 == q && ch.len_utf8() == 1 {
            return Some((out, j));
        }
        if ch == '\\' && j < bytes.len() {
            let esc = src[j..].chars().next()?;
            j += esc.len_utf8();
            match esc {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '\\' => out.push('\\'),
                '\'' => out.push('\''),
                '"' => out.push('"'),
                other => out.push(other),
            }
        } else {
            out.push(ch);
        }
    }
    None
}

pub(super) fn match_kw(bytes: &[u8], i: usize, kw: &[u8]) -> Option<usize> {
    if i + kw.len() > bytes.len() || &bytes[i..i + kw.len()] != kw {
        return None;
    }
    if i > 0 && (is_ident_char(bytes[i - 1]) || bytes[i - 1] == b'.') {
        return None;
    }
    let end = i + kw.len();
    if end < bytes.len() && is_ident_char(bytes[end]) {
        return None;
    }
    Some(end)
}

fn consume_stmt_end(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && (bytes[i] == b' ' || bytes[i] == b'\t') {
        i += 1;
    }
    if i < bytes.len() && bytes[i] == b';' {
        i + 1
    } else {
        i
    }
}

pub(super) fn parse_ident(src: &str, i: usize) -> Option<(&str, usize)> {
    let bytes = src.as_bytes();
    if i >= bytes.len() || !(bytes[i].is_ascii_alphabetic() || bytes[i] == b'_' || bytes[i] == b'$')
    {
        return None;
    }
    let mut j = i + 1;
    while j < bytes.len() && is_ident_char(bytes[j]) {
        j += 1;
    }
    Some((&src[i..j], j))
}

fn parse_named_clause(clause: &str) -> Vec<(String, String)> {
    // Parses `a, b as c, default as d` into Vec<(imported_or_local, target_binding)>.
    let mut out = Vec::new();
    for raw_part in clause.split(',') {
        let part = raw_part.trim();
        if part.is_empty() {
            continue;
        }
        let tokens: Vec<&str> = part.split_ascii_whitespace().collect();
        if tokens.len() == 3 && tokens[1] == "as" {
            out.push((tokens[0].to_string(), tokens[2].to_string()));
        } else if tokens.len() == 1 {
            out.push((tokens[0].to_string(), tokens[0].to_string()));
        }
    }
    out
}

fn format_destructure_bindings(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(imp, loc)| {
            if imp == loc {
                imp.clone()
            } else {
                format!("{imp}: {loc}")
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn js_quote_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{2028}' => out.push_str("\\u2028"),
            '\u{2029}' => out.push_str("\\u2029"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn try_parse_static_import(src: &str, start: usize) -> Option<(String, String, usize)> {
    let bytes = src.as_bytes();
    let after_imp = match_kw(bytes, start, b"import")?;
    let mut i = skip_ws_and_comments(bytes, after_imp);
    if i >= bytes.len() || bytes[i] == b'(' || bytes[i] == b'.' {
        return None;
    }
    // Side-effect import: `import "spec"`
    if bytes[i] == b'\'' || bytes[i] == b'"' {
        let (spec, end_s) = parse_string_lit(src, i)?;
        let spec_json = js_quote_str(&spec);
        let end = consume_stmt_end(bytes, skip_import_attributes(bytes, end_s));
        return Some((spec, format!("await __worker_import({spec_json});"), end));
    }
    // Scan until `from "..."` at top brace depth 0 before newline/; without `from`
    let clause_start = i;
    let mut brace_depth = 0i32;
    let mut from_pos = None;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'{' {
            brace_depth += 1;
            i += 1;
            continue;
        }
        if b == b'}' {
            brace_depth = (brace_depth - 1).max(0);
            i += 1;
            continue;
        }
        if brace_depth == 0 {
            if b == b';' {
                return None;
            }
            if let Some(af) = match_kw(bytes, i, b"from") {
                let sp_i = skip_ws_and_comments(bytes, af);
                if sp_i < bytes.len() && (bytes[sp_i] == b'\'' || bytes[sp_i] == b'"') {
                    from_pos = Some((i, sp_i));
                    break;
                }
            }
        }
        i += 1;
    }
    let (clause_end, spec_pos) = from_pos?;
    let (spec, after_spec) = parse_string_lit(src, spec_pos)?;
    let spec_json = js_quote_str(&spec);
    let end = consume_stmt_end(bytes, skip_import_attributes(bytes, after_spec));
    let clause = src[clause_start..clause_end].trim();

    if let Some(rest) = clause.strip_prefix('*') {
        let rest = rest.trim_start();
        if let Some(ns) = rest.strip_prefix("as") {
            let ns = ns.trim();
            return Some((
                spec,
                format!("const {ns} = await __worker_import({spec_json});"),
                end,
            ));
        }
    }
    if clause.starts_with('{') && clause.ends_with('}') {
        let inner = &clause[1..clause.len() - 1];
        let bindings = format_destructure_bindings(&parse_named_clause(inner));
        return Some((
            spec,
            format!("const {{ {bindings} }} = await __worker_import({spec_json});"),
            end,
        ));
    }
    if let Some(comma) = clause.find(',') {
        let def_name = clause[..comma].trim();
        let right = clause[comma + 1..].trim();
        if let Some(rest) = right.strip_prefix('*') {
            let ns = rest.trim_start().strip_prefix("as")?.trim();
            return Some((
                spec,
                format!(
                    "const {ns} = await __worker_import({spec_json}); const {def_name} = {ns}.default;"
                ),
                end,
            ));
        }
        if right.starts_with('{') && right.ends_with('}') {
            let mut pairs = vec![("default".to_string(), def_name.to_string())];
            pairs.extend(parse_named_clause(&right[1..right.len() - 1]));
            let bindings = format_destructure_bindings(&pairs);
            return Some((
                spec,
                format!("const {{ {bindings} }} = await __worker_import({spec_json});"),
                end,
            ));
        }
    }
    // Default import: `import def from "spec"`
    Some((
        spec,
        format!("const {{ default: {clause} }} = await __worker_import({spec_json});"),
        end,
    ))
}

const MAX_PATTERN_DEPTH: usize = 128;

fn extract_pattern_names(pat: &str, names: &mut Vec<String>) {
    extract_pattern_names_rec(pat, names, 0);
}

fn extract_pattern_names_rec(pat: &str, names: &mut Vec<String>, depth: usize) {
    if depth >= MAX_PATTERN_DEPTH {
        return;
    }
    let trimmed = pat.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some((id, end_id)) = parse_ident(trimmed, 0) {
        if end_id == trimmed.len() {
            names.push(id.to_string());
            return;
        }
    }
    let bytes = trimmed.as_bytes();
    if bytes.first() == Some(&b'{') && bytes.last() == Some(&b'}') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut depth_b = 0i32;
        let mut start = 0usize;
        let ib = inner.as_bytes();
        let mut i = 0usize;
        while i <= ib.len() {
            let at_end = i == ib.len();
            if !at_end {
                match ib[i] {
                    b'(' | b'[' | b'{' => depth_b += 1,
                    b')' | b']' | b'}' => depth_b = (depth_b - 1).max(0),
                    b'\'' | b'"' => {
                        if let Some((_, next)) = parse_string_lit(inner, i) {
                            i = next;
                            continue;
                        }
                    }
                    _ => {}
                }
            }
            if (at_end || ib[i] == b',') && depth_b == 0 {
                let mut seg = inner[start..i].trim();
                if let Some(rest) = seg.strip_prefix("...") {
                    seg = rest.trim();
                }
                // Drop default initializer `= expr` at depth 0
                let seg = split_top_level_char(seg, b'=').0.trim();
                let target = if let Some((_, rhs)) = split_top_level_char_opt(seg, b':') {
                    rhs.trim()
                } else {
                    seg
                };
                extract_pattern_names_rec(target, names, depth + 1);
                start = i + 1;
            }
            i += 1;
        }
    } else if bytes.first() == Some(&b'[') && bytes.last() == Some(&b']') {
        let inner = &trimmed[1..trimmed.len() - 1];
        let mut depth_b = 0i32;
        let mut start = 0usize;
        let ib = inner.as_bytes();
        let mut i = 0usize;
        while i <= ib.len() {
            let at_end = i == ib.len();
            if !at_end {
                match ib[i] {
                    b'(' | b'[' | b'{' => depth_b += 1,
                    b')' | b']' | b'}' => depth_b = (depth_b - 1).max(0),
                    b'\'' | b'"' => {
                        if let Some((_, next)) = parse_string_lit(inner, i) {
                            i = next;
                            continue;
                        }
                    }
                    _ => {}
                }
            }
            if (at_end || ib[i] == b',') && depth_b == 0 {
                let mut seg = inner[start..i].trim();
                if let Some(rest) = seg.strip_prefix("...") {
                    seg = rest.trim();
                }
                let target = split_top_level_char(seg, b'=').0.trim();
                extract_pattern_names_rec(target, names, depth + 1);
                start = i + 1;
            }
            i += 1;
        }
    }
}

fn split_top_level_char_opt(s: &str, needle: u8) -> Option<(&str, &str)> {
    let b = s.as_bytes();
    let mut depth = 0i32;
    let mut i = 0usize;
    while i < b.len() {
        match b[i] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = (depth - 1).max(0),
            b'\'' | b'"' => {
                if let Some((_, next)) = parse_string_lit(s, i) {
                    i = next;
                    continue;
                }
            }
            c if c == needle && depth == 0 => return Some((&s[..i], &s[i + 1..])),
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_top_level_char(s: &str, needle: u8) -> (&str, &str) {
    split_top_level_char_opt(s, needle).unwrap_or((s, ""))
}

pub(super) fn extract_var_declarator_names(decl_list: &str) -> Vec<String> {
    let mut names = Vec::new();
    let bytes = decl_list.as_bytes();
    let mut depth = 0i32;
    let mut seg_start = 0usize;
    let mut i = 0usize;
    while i <= bytes.len() {
        let at_end = i == bytes.len();
        let ch = if at_end { b',' } else { bytes[i] };
        if !at_end {
            match ch {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth = (depth - 1).max(0),
                b'\'' | b'"' => {
                    if let Some((_, next)) = parse_string_lit(decl_list, i) {
                        i = next;
                        continue;
                    }
                }
                _ => {}
            }
        }
        if (at_end || ch == b',') && depth == 0 {
            let seg = decl_list[seg_start..i].trim();
            let lhs = split_top_level_char(seg, b'=').0.trim();
            extract_pattern_names(lhs, &mut names);
            seg_start = i + 1;
        }
        i += 1;
    }
    names
}

fn skip_import_attributes(bytes: &[u8], i: usize) -> usize {
    let ws = skip_ws_and_comments(bytes, i);
    let after_kw = match_kw(bytes, ws, b"with").or_else(|| match_kw(bytes, ws, b"assert"));
    let Some(ak) = after_kw else {
        return i;
    };
    let ob = skip_ws_and_comments(bytes, ak);
    if ob >= bytes.len() || bytes[ob] != b'{' {
        return i;
    }
    let mut depth = 0i32;
    let mut cur = ob;
    while cur < bytes.len() {
        match bytes[cur] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return cur + 1;
                }
            }
            b'\'' | b'"' => {
                let q = bytes[cur];
                cur += 1;
                while cur < bytes.len() {
                    if bytes[cur] == b'\\' {
                        cur = (cur + 2).min(bytes.len());
                    } else if bytes[cur] == q {
                        break;
                    } else {
                        cur += 1;
                    }
                }
            }
            _ => {}
        }
        cur += 1;
    }
    i
}

pub(super) fn can_precede_regex(prev_sig: u8, prev_ident: &str) -> bool {
    if !prev_ident.is_empty() {
        return matches!(
            prev_ident,
            "return"
                | "throw"
                | "case"
                | "in"
                | "of"
                | "typeof"
                | "void"
                | "delete"
                | "new"
                | "yield"
                | "await"
                | "else"
                | "do"
                | "instanceof"
        );
    }
    matches!(
        prev_sig,
        0 | b'('
            | b'['
            | b'{'
            | b';'
            | b','
            | b':'
            | b'='
            | b'!'
            | b'&'
            | b'|'
            | b'?'
            | b'+'
            | b'-'
            | b'*'
            | b'/'
            | b'%'
            | b'^'
            | b'~'
            | b'<'
            | b'>'
            | b'\n'
            | b'\r'
    )
}

pub(super) fn try_skip_regex_literal(bytes: &[u8], start: usize) -> Option<usize> {
    if start >= bytes.len() || bytes[start] != b'/' {
        return None;
    }
    if start + 1 < bytes.len() && (bytes[start + 1] == b'/' || bytes[start + 1] == b'*') {
        return None;
    }
    let mut i = start + 1;
    let mut in_class = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' || b == b'\r' {
            return None;
        }
        if b == b'\\' {
            i = (i + 2).min(bytes.len());
            continue;
        }
        if b == b'[' {
            in_class = true;
            i += 1;
            continue;
        }
        if b == b']' && in_class {
            in_class = false;
            i += 1;
            continue;
        }
        if b == b'/' && !in_class {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            return Some(i);
        }
        i += 1;
    }
    None
}

pub(super) fn find_stmt_terminator(src: &str, mut i: usize) -> usize {
    let bytes = src.as_bytes();
    let mut depth = 0i32;
    while i < bytes.len() {
        match bytes[i] {
            b'\'' | b'"' => {
                if let Some((_, next)) = parse_string_lit(src, i) {
                    i = next;
                    continue;
                }
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth = (depth - 1).max(0),
            b';' if depth == 0 => return i + 1,
            b'\n' if depth == 0 => return i,
            _ => {}
        }
        i += 1;
    }
    bytes.len()
}

/// Transforms ES module source into strict async function body + collected static import specifiers.
pub(super) fn transform_worker_module_source(src: &str) -> (String, Vec<String>) {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len() + 256);
    let mut specs: Vec<String> = Vec::new();
    let mut deferred_exports: Vec<(String, String)> = Vec::new();
    let mut i = 0usize;
    let mut at_stmt_start = true;
    let mut brace_depth = 0i32;
    let mut paren_depth = 0i32;
    let mut prev_sig: u8 = 0;
    let mut prev_ident = String::new();
    let mut template_braces: Vec<i32> = Vec::new();
    let mut in_template_text = false;

    while i < bytes.len() {
        if in_template_text {
            let start = i;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                } else if bytes[i] == b'`' {
                    i += 1;
                    in_template_text = false;
                    prev_sig = b'`';
                    prev_ident.clear();
                    at_stmt_start = false;
                    break;
                } else if i + 1 < bytes.len() && bytes[i] == b'$' && bytes[i + 1] == b'{' {
                    i += 2;
                    template_braces.push(brace_depth);
                    brace_depth += 1;
                    in_template_text = false;
                    prev_sig = b'{';
                    prev_ident.clear();
                    at_stmt_start = false;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push_str(&src[start..i]);
            continue;
        }

        let b = bytes[i];
        // Line comment
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'/' {
            let start = i;
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            out.push_str(&src[start..i]);
            continue;
        }
        // Block comment
        if i + 1 < bytes.len() && b == b'/' && bytes[i + 1] == b'*' {
            let start = i;
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            out.push_str(&src[start..i]);
            continue;
        }
        // Regex literal (must run before strings/keywords so `/['"]/` or `/export/` never desyncs).
        if b == b'/' && can_precede_regex(prev_sig, &prev_ident) {
            if let Some(end_re) = try_skip_regex_literal(bytes, i) {
                out.push_str(&src[i..end_re]);
                i = end_re;
                prev_sig = b')';
                prev_ident.clear();
                at_stmt_start = false;
                continue;
            }
        }
        // Single/double string literal
        if b == b'\'' || b == b'"' {
            let q = b;
            let start = i;
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(bytes.len());
                } else if bytes[i] == q {
                    i += 1;
                    break;
                } else {
                    i += 1;
                }
            }
            out.push_str(&src[start..i]);
            prev_sig = q;
            prev_ident.clear();
            at_stmt_start = false;
            continue;
        }
        // Template literal (descends into `${...}` so `import.meta` / `import()` inside
        // interpolations transform properly).
        if b == b'`' {
            out.push('`');
            i += 1;
            in_template_text = true;
            at_stmt_start = false;
            continue;
        }

        if b.is_ascii_whitespace() {
            if (b == b'\n' || b == b'\r') && brace_depth == 0 && paren_depth == 0 {
                at_stmt_start = true;
            }
            out.push(b as char);
            i += 1;
            continue;
        }
        if b == b';' {
            if brace_depth == 0 && paren_depth == 0 {
                at_stmt_start = true;
            }
            out.push(';');
            prev_sig = b';';
            prev_ident.clear();
            i += 1;
            continue;
        }
        if b == b'{' {
            brace_depth += 1;
            out.push('{');
            prev_sig = b'{';
            prev_ident.clear();
            at_stmt_start = false;
            i += 1;
            continue;
        }
        if b == b'}' {
            brace_depth = (brace_depth - 1).max(0);
            out.push('}');
            i += 1;
            if template_braces.last().copied() == Some(brace_depth) {
                template_braces.pop();
                in_template_text = true;
                continue;
            }
            prev_sig = b'}';
            prev_ident.clear();
            // In minified bundles (`function f(){}export{f}`), a closing top-level
            // brace immediately begins a new statement without `;` or `\n`.
            at_stmt_start = brace_depth == 0 && paren_depth == 0;
            continue;
        }
        if b == b'(' {
            paren_depth += 1;
            out.push('(');
            prev_sig = b'(';
            prev_ident.clear();
            at_stmt_start = false;
            i += 1;
            continue;
        }
        if b == b')' {
            paren_depth = (paren_depth - 1).max(0);
            out.push(')');
            prev_sig = b')';
            prev_ident.clear();
            at_stmt_start = false;
            i += 1;
            continue;
        }

        // `import.meta` or dynamic `import(...)` or static `import ...`
        if let Some(after_imp) = match_kw(bytes, i, b"import") {
            let ws = skip_ws_and_comments(bytes, after_imp);
            if ws < bytes.len() && bytes[ws] == b'.' {
                let after_dot = skip_ws_and_comments(bytes, ws + 1);
                if let Some(("meta", after_meta)) = parse_ident(src, after_dot) {
                    out.push_str("__import_meta");
                    i = after_meta;
                    prev_sig = b'a';
                    prev_ident.clear();
                    at_stmt_start = false;
                    continue;
                }
            }
            if ws < bytes.len() && bytes[ws] == b'(' {
                out.push_str("__worker_import");
                i = after_imp;
                prev_sig = b'a';
                prev_ident.clear();
                at_stmt_start = false;
                continue;
            }
            if at_stmt_start && brace_depth == 0 && paren_depth == 0 {
                if let Some((spec, rep, next_i)) = try_parse_static_import(src, i) {
                    specs.push(spec);
                    out.push_str(&rep);
                    i = next_i;
                    prev_sig = b';';
                    prev_ident.clear();
                    at_stmt_start = true;
                    continue;
                }
            }
        }

        // Top-level `export ...`
        if at_stmt_start && brace_depth == 0 && paren_depth == 0 {
            if let Some(after_exp) = match_kw(bytes, i, b"export") {
                let ws = skip_ws_and_comments(bytes, after_exp);
                // `export default ...`
                if let Some(after_def) = match_kw(bytes, ws, b"default") {
                    let ws2 = skip_ws_and_comments(bytes, after_def);
                    // Check named `export default [async] function Name` or `export default class Name`
                    let mut fn_or_cls = ws2;
                    if let Some(after_async) = match_kw(bytes, ws2, b"async") {
                        fn_or_cls = skip_ws_and_comments(bytes, after_async);
                    }
                    if let Some(after_fn) = match_kw(bytes, fn_or_cls, b"function")
                        .or_else(|| match_kw(bytes, ws2, b"class"))
                    {
                        let mut name_pos = skip_ws_and_comments(bytes, after_fn);
                        if name_pos < bytes.len() && bytes[name_pos] == b'*' {
                            name_pos = skip_ws_and_comments(bytes, name_pos + 1);
                        }
                        if let Some((id, _)) = parse_ident(src, name_pos) {
                            deferred_exports.push((id.to_string(), "default".to_string()));
                            i = ws2;
                            prev_sig = b';';
                            prev_ident.clear();
                            at_stmt_start = false;
                            continue;
                        }
                    }
                    out.push_str("__exports[\"default\"] = ");
                    i = ws2;
                    prev_sig = b'=';
                    prev_ident.clear();
                    at_stmt_start = false;
                    continue;
                }
                // `export * from "spec"` or `export * as ns from "spec"`
                if ws < bytes.len() && bytes[ws] == b'*' {
                    let mut cur = skip_ws_and_comments(bytes, ws + 1);
                    let mut ns_opt = None;
                    if let Some(after_as) = match_kw(bytes, cur, b"as") {
                        let ns_pos = skip_ws_and_comments(bytes, after_as);
                        if let Some((ns, after_ns)) = parse_ident(src, ns_pos) {
                            ns_opt = Some(ns.to_string());
                            cur = skip_ws_and_comments(bytes, after_ns);
                        }
                    }
                    if let Some(after_from) = match_kw(bytes, cur, b"from") {
                        let sp_pos = skip_ws_and_comments(bytes, after_from);
                        if let Some((spec, after_sp)) = parse_string_lit(src, sp_pos) {
                            let spec_json = js_quote_str(&spec);
                            specs.push(spec);
                            if let Some(ns) = ns_opt {
                                let ns_j = js_quote_str(&ns);
                                out.push_str(&format!(
                                    "__exports[{ns_j}] = await __worker_import({spec_json});"
                                ));
                            } else {
                                out.push_str(&format!(
                                    "{{ const __m = await __worker_import({spec_json}); for (const __k of Object.keys(__m)) {{ if (__k !== \"default\") __exports[__k] = __m[__k]; }} }}"
                                ));
                            }
                            i = consume_stmt_end(bytes, skip_import_attributes(bytes, after_sp));
                            prev_sig = b';';
                            prev_ident.clear();
                            at_stmt_start = true;
                            continue;
                        }
                    }
                }
                // `export { ... } [from "spec"]`
                if ws < bytes.len() && bytes[ws] == b'{' {
                    if let Some(rel_close) = src[ws + 1..].find('}') {
                        let close = ws + 1 + rel_close;
                        let pairs = parse_named_clause(&src[ws + 1..close]);
                        let after_brace = skip_ws_and_comments(bytes, close + 1);
                        if let Some(after_from) = match_kw(bytes, after_brace, b"from") {
                            let sp_pos = skip_ws_and_comments(bytes, after_from);
                            if let Some((spec, after_sp)) = parse_string_lit(src, sp_pos) {
                                let spec_json = js_quote_str(&spec);
                                specs.push(spec);
                                out.push_str(&format!(
                                    "{{ const __m = await __worker_import({spec_json});"
                                ));
                                for (src_n, dst_n) in pairs {
                                    let sj = js_quote_str(&src_n);
                                    let dj = js_quote_str(&dst_n);
                                    out.push_str(&format!(" __exports[{dj}] = __m[{sj}];"));
                                }
                                out.push_str(" }");
                                i = consume_stmt_end(
                                    bytes,
                                    skip_import_attributes(bytes, after_sp),
                                );
                                prev_sig = b';';
                                prev_ident.clear();
                                at_stmt_start = true;
                                continue;
                            }
                        }
                        for (loc_n, exp_n) in pairs {
                            deferred_exports.push((loc_n, exp_n));
                        }
                        i = consume_stmt_end(bytes, close + 1);
                        prev_sig = b';';
                        prev_ident.clear();
                        at_stmt_start = true;
                        continue;
                    }
                }
                // `export const/let/var ...`
                for kw in [b"const".as_slice(), b"let".as_slice(), b"var".as_slice()] {
                    if let Some(after_kw) = match_kw(bytes, ws, kw) {
                        let stmt_end = find_stmt_terminator(src, after_kw);
                        for nm in extract_var_declarator_names(&src[after_kw..stmt_end]) {
                            deferred_exports.push((nm.clone(), nm));
                        }
                        break;
                    }
                }
                // `export [async] function Name` / `export class Name`
                let mut fn_pos = ws;
                if let Some(after_async) = match_kw(bytes, ws, b"async") {
                    fn_pos = skip_ws_and_comments(bytes, after_async);
                }
                if let Some(after_fn) =
                    match_kw(bytes, fn_pos, b"function").or_else(|| match_kw(bytes, ws, b"class"))
                {
                    let mut name_pos = skip_ws_and_comments(bytes, after_fn);
                    if name_pos < bytes.len() && bytes[name_pos] == b'*' {
                        name_pos = skip_ws_and_comments(bytes, name_pos + 1);
                    }
                    if let Some((id, _)) = parse_ident(src, name_pos) {
                        deferred_exports.push((id.to_string(), id.to_string()));
                    }
                }
                i = ws;
                prev_sig = b';';
                prev_ident.clear();
                at_stmt_start = false;
                continue;
            }
        }

        // Identifiers (track keyword for regex vs division disambiguation).
        if b.is_ascii_alphabetic() || b == b'_' || b == b'$' {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_char(bytes[i]) {
                i += 1;
            }
            let ident = &src[start..i];
            out.push_str(ident);
            prev_sig = b'a';
            prev_ident.clear();
            prev_ident.push_str(ident);
            at_stmt_start = false;
            continue;
        }

        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
        prev_sig = b;
        prev_ident.clear();
        at_stmt_start = false;
    }

    if !deferred_exports.is_empty() {
        out.push('\n');
        for (loc_n, exp_n) in deferred_exports {
            let ej = js_quote_str(&exp_n);
            out.push_str(&format!("__exports[{ej}] = {loc_n};\n"));
        }
    }
    (out, specs)
}
