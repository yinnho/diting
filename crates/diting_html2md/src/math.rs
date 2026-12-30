use crate::Dom;

/// Locate a complete author-supplied TeX span before ordinary Markdown escaping.
pub(crate) fn spans(text: &str) -> Vec<(usize, usize, String)> {
    let mut steps = 0;
    spans_counted(text, &mut steps)
}

/// Format an extracted raw TeX payload as delimited inline (`$...$`) or
/// display (`$$...$$`) math, stripping redundant outer delimiters if present.
pub(crate) fn format_tex(raw: &str, display: bool) -> Option<String> {
    let mut trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut is_display = display;
    if let Some(inner) = trimmed
        .strip_prefix("$$")
        .and_then(|s| s.strip_suffix("$$"))
    {
        trimmed = inner.trim();
        is_display = true;
    } else if let Some(inner) = trimmed
        .strip_prefix("\\[")
        .and_then(|s| s.strip_suffix("\\]"))
    {
        trimmed = inner.trim();
        is_display = true;
    } else if let Some(inner) = trimmed
        .strip_prefix("\\(")
        .and_then(|s| s.strip_suffix("\\)"))
    {
        trimmed = inner.trim();
    } else if let Some(inner) = trimmed.strip_prefix('$').and_then(|s| s.strip_suffix('$'))
        && !inner.contains('$')
    {
        trimmed = inner.trim();
    }
    if trimmed.is_empty() {
        return None;
    }
    let mut cleaned = String::with_capacity(trimmed.len());
    let mut space = false;
    let mut escaped = false;
    for ch in trimmed.chars() {
        if matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{000c}') {
            if escaped {
                cleaned.push(' ');
            } else {
                space = true;
            }
            escaped = false;
            continue;
        }
        if space && !cleaned.is_empty() {
            cleaned.push(' ');
        }
        space = false;
        if ch == '$' && !escaped {
            cleaned.push_str("\\$");
        } else {
            cleaned.push(ch);
        }
        escaped = ch == '\\' && !escaped;
    }
    if cleaned.is_empty() {
        return None;
    }
    if is_display {
        Some(format!("$${cleaned}$$"))
    } else {
        if cleaned.ends_with(char::is_whitespace) {
            cleaned.push_str("{}");
        }
        Some(format!("${cleaned}$"))
    }
}

/// Extract delimited LaTeX from explicit math-renderer `<img>` elements
/// (CodeCogs `*.latex?<tex>`, WordPress `wp.com/latex.php` / `class="latex"`,
/// Wikipedia `mwe-math-fallback-image-*`).
pub(crate) fn image_tex<D: Dom + ?Sized>(dom: &D, node: D::NodeId) -> Option<String> {
    let class = dom.attribute(node, "class").unwrap_or_default();
    let alt = dom.attribute(node, "alt").unwrap_or_default().trim();
    let src = dom.attribute(node, "src").unwrap_or_default().trim();

    let mut is_display = false;
    let mut has_mwe_class = false;
    let mut has_latex_class = false;
    for tok in class.split_ascii_whitespace() {
        if tok.eq_ignore_ascii_case("mwe-math-fallback-image-display") {
            has_mwe_class = true;
            is_display = true;
        } else if tok.eq_ignore_ascii_case("mwe-math-fallback-image-inline") {
            has_mwe_class = true;
        } else if tok.eq_ignore_ascii_case("latex") || tok.eq_ignore_ascii_case("tex") {
            has_latex_class = true;
        }
    }

    if has_mwe_class && !alt.is_empty() {
        return format_tex(alt, is_display);
    }

    let src_lower = src.to_ascii_lowercase();
    if src_lower.contains("latex.codecogs.com/")
        && let Some(q_idx) = src.find(".latex?")
    {
        let encoded = &src[q_idx + ".latex?".len()..];
        let decoded = percent_decode(encoded, false);
        if !decoded.trim().is_empty() {
            return format_tex(&decoded, false);
        }
    }
    for cgi in ["mimetex.cgi?", "mathtex.cgi?"] {
        if let Some(q_idx) = src_lower.find(cgi) {
            let encoded = &src[q_idx + cgi.len()..];
            let decoded = percent_decode(encoded, false);
            if !decoded.trim().is_empty() {
                return format_tex(&decoded, false);
            }
        }
    }

    let is_wp_latex = src_lower.contains("wp.com/latex.php");
    if is_wp_latex || has_latex_class {
        if !alt.is_empty() {
            return format_tex(alt, is_display);
        }
        if is_wp_latex && let Some(query) = src.split_once('?').map(|(_, q)| q) {
            for pair in query.split('&') {
                if let Some(val) = pair.strip_prefix("latex=") {
                    let decoded = percent_decode(val, true);
                    if !decoded.trim().is_empty() {
                        return format_tex(&decoded, is_display);
                    }
                }
            }
        }
    }

    None
}

fn percent_decode(input: &str, plus_as_space: bool) -> String {
    if plus_as_space && input.contains('+') {
        let normalized = input.replace('+', " ");
        diting_dom::data_url::percent_decode_utf8(&normalized)
    } else {
        diting_dom::data_url::percent_decode_utf8(input)
    }
}

const BARE_MATH_ENVS: &[(&str, &str)] = &[
    ("align", "\\end{align}"),
    ("align*", "\\end{align*}"),
    ("equation", "\\end{equation}"),
    ("equation*", "\\end{equation*}"),
    ("eqnarray", "\\end{eqnarray}"),
    ("eqnarray*", "\\end{eqnarray*}"),
    ("gather", "\\end{gather}"),
    ("gather*", "\\end{gather*}"),
    ("multline", "\\end{multline}"),
    ("multline*", "\\end{multline*}"),
];

#[derive(Clone, Copy)]
enum EnvEndCache {
    Unknown,
    At(usize),
    Missing,
}

#[derive(Clone, Copy)]
enum NextResource {
    Unknown,
    At { pos: usize, len: usize },
    None,
}

fn match_bare_math_env(
    text: &str,
    start: usize,
    end_cache: &mut [EnvEndCache; BARE_MATH_ENVS.len()],
) -> Option<usize> {
    let rest = text.get(start..)?;
    let after_begin = rest.strip_prefix("\\begin{")?;
    // Longest name in BARE_MATH_ENVS is 9 bytes ("equation*"); bound the `}`
    // probe so unclosed `\begin{` floods stay strictly O(1) per occurrence
    // instead of scanning the entire remainder of the text (O(N^2)).
    let close = after_begin
        .as_bytes()
        .iter()
        .take(16)
        .position(|&b| b == b'}')?;
    let env = &after_begin[..close];
    let env_idx = BARE_MATH_ENVS.iter().position(|&(e, _)| e == env)?;
    let end_marker = BARE_MATH_ENVS[env_idx].1;
    let body_start = start + "\\begin{".len() + close + 1;

    match end_cache[env_idx] {
        EnvEndCache::Missing => return None,
        EnvEndCache::At(pos) if pos >= body_start => return Some(pos + end_marker.len()),
        _ => {}
    }

    let Some(rel_end) = text.get(body_start..)?.find(end_marker) else {
        end_cache[env_idx] = EnvEndCache::Missing;
        return None;
    };
    let abs_pos = body_start + rel_end;
    end_cache[env_idx] = EnvEndCache::At(abs_pos);
    Some(abs_pos + end_marker.len())
}

fn find_next_markdown_resource(bytes: &[u8], mut i: usize) -> Option<(usize, usize)> {
    while i + 1 < bytes.len() {
        match bytes[i] {
            b']' if matches!(bytes[i + 1], b'(' | b'[') => return Some((i, 2)),
            b'!' if i + 2 < bytes.len() && bytes[i + 1] == b'[' && bytes[i + 2] == b'[' => {
                return Some((i, 3));
            }
            _ => i += 1,
        }
    }
    None
}

fn contains_markdown_resource_cached(
    bytes: &[u8],
    start: usize,
    end: usize,
    cache: &mut NextResource,
) -> bool {
    match *cache {
        NextResource::None => return false,
        NextResource::At { pos, len } if pos >= start => return pos + len <= end,
        _ => {}
    }
    match find_next_markdown_resource(bytes, start) {
        Some((pos, len)) => {
            *cache = NextResource::At { pos, len };
            pos + len <= end
        }
        None => {
            *cache = NextResource::None;
            false
        }
    }
}

fn spans_counted(text: &str, steps: &mut usize) -> Vec<(usize, usize, String)> {
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut backslashes = 0;
    let mut dollar = None;
    let mut double_dollar = None;
    let mut paren = None;
    let mut bracket = None;
    let mut env_end_cache = [EnvEndCache::Unknown; BARE_MATH_ENVS.len()];
    let mut next_resource = NextResource::Unknown;
    let mut candidates = Vec::new();
    while index < bytes.len() {
        *steps += 1;
        if bytes[index] == b'$' && backslashes % 2 == 0 {
            if bytes.get(index + 1) == Some(&b'$') {
                // Adjacent inline spans (`$a$$b$`): close the active single-dollar
                // span first so the following `$` can open the next inline span.
                if double_dollar.is_none()
                    && let Some(start) = dollar
                    && accept_candidate(text, start, index + 1, 1, true, &mut candidates)
                {
                    dollar = None;
                    index += 1;
                    backslashes = 0;
                    continue;
                }
                if let Some(start) = double_dollar.take() {
                    accept_candidate(text, start, index + 2, 2, false, &mut candidates);
                } else {
                    double_dollar = Some(index);
                }
                index += 2;
                backslashes = 0;
                continue;
            }
            if let Some(start) = dollar.take() {
                if !accept_candidate(text, start, index + 1, 1, true, &mut candidates)
                    && text[index + 1..]
                        .chars()
                        .next()
                        .is_some_and(|ch| !ch.is_whitespace())
                {
                    dollar = Some(index);
                }
            } else if text[index + 1..]
                .chars()
                .next()
                .is_some_and(|ch| !ch.is_whitespace())
            {
                dollar = Some(index);
            }
            index += 1;
            backslashes = 0;
            continue;
        }
        if bytes[index] == b'\\'
            && backslashes % 2 == 0
            && dollar.is_none()
            && double_dollar.is_none()
            && paren.is_none()
            && bracket.is_none()
            && text[index..].starts_with("\\begin{")
            && let Some(end) = match_bare_math_env(text, index, &mut env_end_cache)
        {
            let raw_env = &text[index..end];
            if !contains_markdown_resource_cached(bytes, index, end, &mut next_resource)
                && let Some(formatted) = format_tex(raw_env, true)
            {
                candidates.push((index, end, Some(formatted)));
                index = end;
                backslashes = 0;
                continue;
            }
        }
        if bytes[index] == b'\\' && backslashes % 2 == 0 {
            match bytes.get(index + 1) {
                Some(b'(') => {
                    paren.get_or_insert(index);
                }
                Some(b'[') => {
                    bracket.get_or_insert(index);
                }
                Some(b')' | b']') => {
                    let start = if bytes[index + 1] == b')' {
                        paren.take()
                    } else {
                        bracket.take()
                    };
                    if let Some(start) = start {
                        accept_candidate(text, start, index + 2, 2, false, &mut candidates);
                        dollar = dollar.filter(|inner| *inner < start);
                        double_dollar = double_dollar.filter(|inner| *inner < start);
                        paren = paren.filter(|inner| *inner < start);
                        bracket = bracket.filter(|inner| *inner < start);
                    }
                }
                _ => {}
            }
            if matches!(bytes.get(index + 1), Some(b'(' | b'[' | b')' | b']')) {
                index += 2;
                backslashes = 0;
                continue;
            }
        }
        if bytes[index] == b'\\' {
            backslashes += 1;
        } else {
            backslashes = 0;
        }
        index += 1;
    }
    candidates.sort_unstable_by_key(|candidate| candidate.0);
    let mut end = 0;
    candidates.retain(|candidate| {
        let keep = candidate.0 >= end;
        if keep {
            end = candidate.1;
        }
        keep
    });
    candidates
        .into_iter()
        .filter_map(|(start, end, normalized)| normalized.map(|value| (start, end, value)))
        .collect()
}

fn accept_candidate(
    text: &str,
    start: usize,
    end: usize,
    delimiter: usize,
    single_dollar: bool,
    candidates: &mut Vec<(usize, usize, Option<String>)>,
) -> bool {
    let content_start = start + delimiter;
    let content_end = end - delimiter;
    let content = &text[content_start..content_end];
    let followed_by_digit = text.as_bytes().get(end).is_some_and(u8::is_ascii_digit);
    if content_start == content_end
        || single_dollar && (ends_with_unescaped_whitespace(content) || followed_by_digit)
    {
        return false;
    }
    let span = &text[start..end];
    let has_resource = contains_markdown_resource(content);
    if has_resource && !span.starts_with('\\') {
        return false;
    }
    let normalized = if has_resource {
        None
    } else {
        normalized_span(span)
    };
    candidates.push((start, end, normalized));
    true
}

fn ends_with_unescaped_whitespace(content: &str) -> bool {
    let Some(last) = content.chars().next_back() else {
        return false;
    };
    if !last.is_whitespace() {
        return false;
    }
    // A TeX explicit control-space (`\ `) before the closing `$` is a valid
    // math command, not stray trailing whitespace.
    let before = &content[..content.len() - last.len_utf8()];
    let trailing_backslashes = before.bytes().rev().take_while(|&b| b == b'\\').count();
    trailing_backslashes % 2 == 0
}

fn contains_markdown_resource(text: &str) -> bool {
    text.contains("](") || text.contains("][") || text.contains("![[")
}

fn normalized_span(text: &str) -> Option<String> {
    let delimiter = if text.starts_with("$$") || text.starts_with('\\') {
        2
    } else {
        1
    };
    let mut output = String::new();
    let mut chars = text[delimiter..text.len() - delimiter].chars().peekable();
    let mut escaped = false;
    let mut control_word = false;
    let mut space = false;
    let mut text_depth = 0usize;
    while let Some(ch) = chars.next() {
        if ch == '\\' && !escaped {
            let command: String = chars
                .clone()
                .take_while(char::is_ascii_alphabetic)
                .collect();
            if command == "verb" {
                for _ in 0..command.len() {
                    chars.next();
                }
                flush_space(&mut output, &mut space);
                output.push_str(r"\verb");
                if chars.peek() == Some(&'*') {
                    output.push('*');
                    chars.next();
                }
                let delimiter = chars
                    .next()
                    .filter(|c| !c.is_whitespace() && !c.is_ascii_alphabetic() && *c != '<')?;
                output.push(delimiter);
                let mut closed = false;
                while let Some(c) = chars.next() {
                    if matches!(c, '\n' | '\r') || html_start(c, chars.peek().copied()) {
                        return None;
                    }
                    output.push(c);
                    if c == delimiter {
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    return None;
                }
                control_word = false;
                continue;
            }
            const TEXT_COMMANDS: &[&str] = &[
                "text",
                "mbox",
                "textrm",
                "textbf",
                "textit",
                "texttt",
                "textsf",
                "textnormal",
                "hbox",
            ];
            if TEXT_COMMANDS.contains(&command.as_str()) {
                let mut probe = chars.clone();
                for _ in 0..command.len() {
                    probe.next();
                }
                while probe.peek().is_some_and(char::is_ascii_whitespace) {
                    probe.next();
                }
                if probe.next() == Some('{') {
                    flush_space(&mut output, &mut space);
                    output.push('\\');
                    output.push_str(&command);
                    output.push('{');
                    chars = probe;
                    text_depth += 1;
                    control_word = false;
                    continue;
                }
            }
        }
        if ch == '%' && !escaped && text_depth == 0 {
            for part in chars.by_ref() {
                if part == '\r' {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    break;
                }
                if part == '\n' {
                    break;
                }
            }
            space |= control_word && chars.peek().is_some_and(char::is_ascii_alphabetic);
            continue;
        }
        if matches!(ch, ' ' | '\t' | '\n' | '\r' | '\u{000c}') {
            if escaped {
                output.push(' ');
            } else {
                space = true;
            }
            escaped = false;
            control_word = false;
            continue;
        }
        if space {
            control_word = false;
        }
        flush_space(&mut output, &mut space);
        if html_start(ch, chars.peek().copied()) {
            if text_depth > 0 {
                return None;
            }
            output.push_str("< ");
        } else {
            output.push(ch);
        }
        if !escaped && text_depth > 0 {
            if ch == '{' {
                text_depth += 1;
            } else if ch == '}' {
                text_depth -= 1;
            }
        }
        control_word = ch.is_ascii_alphabetic() && (escaped || control_word);
        escaped = ch == '\\' && !escaped;
    }
    if output.is_empty() || text_depth > 0 || !markdown_payload_is_safe(&output) {
        return None;
    }
    let inline = text.starts_with("\\(") || delimiter == 1;
    if inline && output.ends_with(char::is_whitespace) {
        output.push_str("{}");
    }
    let marker = if inline { "$" } else { "$$" };
    Some(format!("{marker}{output}{marker}"))
}

fn markdown_payload_is_safe(text: &str) -> bool {
    let mut escaped = false;
    let mut brace_depth = 0usize;
    for ch in text.chars() {
        match (ch, escaped) {
            ('$', false) => return false,
            ('{', false) => brace_depth += 1,
            ('}', false) if brace_depth == 0 => return false,
            ('}', false) => brace_depth -= 1,
            _ => {}
        }
        escaped = ch == '\\' && !escaped;
    }
    !escaped && brace_depth == 0
}

fn flush_space(output: &mut String, pending: &mut bool) {
    if *pending && !output.is_empty() {
        output.push(' ');
    }
    *pending = false;
}

fn html_start(ch: char, next: Option<char>) -> bool {
    ch == '<'
        && next.is_some_and(|next| next.is_ascii_alphabetic() || matches!(next, '/' | '!' | '?'))
}

#[cfg(test)]
mod tests {
    use super::spans_counted;

    #[test]
    fn math_scan_work_is_linear_for_backslashes_and_unclosed_delimiters() {
        for text in ["\\\\".repeat(8_192), "\\(x ".repeat(4_096)] {
            let mut steps = 0;
            let _ = spans_counted(&text, &mut steps);
            assert!(
                steps <= text.len(),
                "{steps} steps for {} bytes",
                text.len()
            );
        }
    }

    #[test]
    fn mixed_unclosed_and_valid_math_is_scanned_once() {
        for size in [256, 512, 1024, 2048] {
            let text = r"\( $x_i$ ".repeat(size);
            let mut steps = 0;
            let spans = spans_counted(&text, &mut steps);
            assert_eq!(spans.len(), size);
            assert!(
                steps <= text.len(),
                "{steps} steps for {} bytes",
                text.len()
            );
        }
    }

    #[test]
    fn round59_unclosed_begin_env_is_linear() {
        let text = "\\begin{a".repeat(20_000);
        let mut steps = 0;
        let spans = spans_counted(&text, &mut steps);
        assert!(spans.is_empty());
        assert!(
            steps <= text.len(),
            "{steps} steps for {} bytes",
            text.len()
        );
    }

    #[test]
    fn adversarial_100kb_begin_env_with_markdown_resource_is_linear() {
        let cases = [
            (
                "many_begins_one_tail_end",
                format!("{}](x)\\end{{align}}", "\\begin{align}".repeat(8_000)),
            ),
            (
                "repeated_rejected_envs",
                "\\begin{align}](x)\\end{align}".repeat(4_000),
            ),
            (
                "interleaved_envs_and_resources",
                format!(
                    "{}][y\\end{{equation}}\\end{{align}}",
                    "\\begin{align}\\begin{equation}".repeat(3_500)
                ),
            ),
        ];

        for (name, text) in cases {
            let start = std::time::Instant::now();
            let mut steps = 0;
            let spans = spans_counted(&text, &mut steps);
            let elapsed = start.elapsed();
            assert!(spans.is_empty(), "{name}: expected rejected env spans");
            assert!(
                steps <= text.len(),
                "{name}: {steps} steps for {} bytes",
                text.len()
            );
            assert!(
                elapsed < std::time::Duration::from_millis(200),
                "{name}: took {elapsed:?} (must stay linear < 200ms)"
            );
        }

        // Valid sequential bare math environments still extract properly after cache advances.
        let valid = "a \\begin{align}x = 1\\end{align} b \\begin{align}y = 2\\end{align} c";
        let mut steps = 0;
        let spans = spans_counted(valid, &mut steps);
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].2, "$$\\begin{align}x = 1\\end{align}$$");
        assert_eq!(spans[1].2, "$$\\begin{align}y = 2\\end{align}$$");
    }
}
