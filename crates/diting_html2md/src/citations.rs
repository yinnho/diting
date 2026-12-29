//! Fold inline Markdown links `[label](url)` into numbered reference-style
//! citations `[label][1]` with a deduplicated `[1]: url` block at the bottom.
//!
//! Designed for LLM / AI-agent context efficiency: link-dense pages (docs,
//! news indexes, search results) frequently spend 35–55% of their body tokens
//! on repeated long URLs. Folding them into numbered references preserves every
//! destination losslessly while keeping body prose compact and readable.

use std::collections::HashMap;

/// One deduplicated numbered reference produced by [`fold_reference_links`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkReference {
    /// 1-based reference number (`[1]`, `[2]`, …).
    pub id: usize,
    /// Destination URL (verbatim from the Markdown link).
    pub url: String,
    /// Optional link title (without surrounding quotes).
    pub title: Option<String>,
}

/// Output of [`fold_reference_links`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CitedMarkdown {
    /// Complete Markdown with `[label][N]` in the body and `[N]: url` appended.
    pub markdown: String,
    /// Body Markdown with `[label][N]` references only (no trailing link table).
    pub body: String,
    /// Deduplicated 1-based references in order of first appearance.
    pub references: Vec<LinkReference>,
}

/// Format one [`LinkReference`] as a Markdown link reference definition line
/// (`[id]: url` or `[id]: <url> "title"`, without trailing newline).
pub fn format_reference_line(r: &LinkReference) -> String {
    let mut line = String::with_capacity(r.url.len() + 16);
    line.push('[');
    line.push_str(&r.id.to_string());
    line.push_str("]: ");
    if r.url.chars().any(char::is_whitespace) {
        line.push('<');
        line.push_str(&r.url);
        line.push('>');
    } else {
        line.push_str(&r.url);
    }
    if let Some(t) = &r.title {
        line.push_str(" \"");
        for ch in t.chars() {
            if ch == '"' || ch == '\\' {
                line.push('\\');
            }
            line.push(ch);
        }
        line.push('"');
    }
    line
}

/// Collect unique 1-based reference IDs referenced as `[...][N]` in `markdown`
/// (in order of first appearance), skipping fenced code blocks, inline code
/// spans, and backslash-escaped brackets.
pub(crate) fn collect_citation_ids(markdown: &str) -> Vec<usize> {
    let mut ids = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut active_fence: Option<(char, usize)> = None;

    for segment in markdown.split_inclusive('\n') {
        let trimmed = segment.trim_start_matches([' ', '\t']);
        if let Some((fch, flen)) = active_fence {
            if is_closing_fence(trimmed, fch, flen) {
                active_fence = None;
            }
            continue;
        }
        if let Some(fence) = parse_opening_fence(trimmed) {
            active_fence = Some(fence);
            continue;
        }
        let bytes = segment.as_bytes();
        let len = bytes.len();
        let mut i = 0usize;
        while i < len {
            let b = bytes[i];
            if b == b'\\' && i + 1 < len {
                i = next_char_end(segment, i + 1);
                continue;
            }
            if b == b'`' {
                let run = count_byte(bytes, i, b'`');
                if let Some(close_end) = find_code_span_end(bytes, i + run, run) {
                    i = close_end;
                } else {
                    i += run;
                }
                continue;
            }
            if b == b']' && i + 1 < len && bytes[i + 1] == b'[' {
                let start = i + 2;
                let mut j = start;
                while j < len && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > start && j < len && bytes[j] == b']' {
                    if let Ok(id) = segment[start..j].parse::<usize>()
                        && id > 0
                        && seen.insert(id)
                    {
                        ids.push(id);
                    }
                    i = j + 1;
                    continue;
                }
            }
            i += 1;
        }
    }
    ids
}

/// Parse a single Markdown reference definition line (`[N]: url` or
/// `[N]: <url> "title"`). Returns `None` for non-numeric or malformed lines.
pub(crate) fn parse_reference_def_line(line: &str) -> Option<LinkReference> {
    let t = line.trim();
    let rest = t.strip_prefix('[')?;
    let (id_str, after) = rest.split_once("]:")?;
    if id_str.is_empty() || !id_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let id = id_str.parse::<usize>().ok().filter(|&n| n > 0)?;
    let after = after.trim();
    if after.is_empty() {
        return None;
    }
    let (url, rem) = if let Some(inner) = after.strip_prefix('<') {
        let (u, r) = inner.split_once('>')?;
        (u.to_string(), r.trim())
    } else {
        match after.find(char::is_whitespace) {
            Some(ws) => (after[..ws].to_string(), after[ws..].trim()),
            None => (after.to_string(), ""),
        }
    };
    if url.is_empty() {
        return None;
    }
    let title = if let Some(inner) = rem.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\'
                && let Some(next) = chars.next()
            {
                out.push(next);
            } else {
                out.push(c);
            }
        }
        Some(out)
    } else {
        None
    };
    Some(LinkReference { id, url, title })
}

/// Convert inline Markdown links `[label](url)` to numbered citations `[label][N]`.
///
/// Preserves fenced code blocks (` ``` ` / ` ~~~ `), inline code spans, image
/// embeds (`![alt](src)`), and pure `#fragment` jumps verbatim.
pub fn fold_reference_links(markdown: &str) -> CitedMarkdown {
    let mut body = String::with_capacity(markdown.len());
    let mut references: Vec<LinkReference> = Vec::new();
    let mut index: HashMap<(String, Option<String>), usize> = HashMap::new();

    let mut active_fence: Option<(char, usize)> = None;

    for segment in markdown.split_inclusive('\n') {
        let trimmed = segment.trim_start_matches([' ', '\t']);
        if let Some((fch, flen)) = active_fence {
            body.push_str(segment);
            if is_closing_fence(trimmed, fch, flen) {
                active_fence = None;
            }
            continue;
        }
        if let Some(fence) = parse_opening_fence(trimmed) {
            active_fence = Some(fence);
            body.push_str(segment);
            continue;
        }
        fold_line(segment, &mut body, &mut references, &mut index);
    }

    let markdown_out = if references.is_empty() {
        body.clone()
    } else {
        let mut full = String::with_capacity(body.len() + references.len() * 48);
        full.push_str(body.trim_end_matches('\n'));
        full.push_str("\n\n");
        for r in &references {
            full.push_str(&format_reference_line(r));
            full.push('\n');
        }
        full
    };

    CitedMarkdown {
        markdown: markdown_out,
        body,
        references,
    }
}

fn parse_opening_fence(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    if count < 3 {
        return None;
    }
    if first == '`' && trimmed[count..].contains('`') {
        return None;
    }
    Some((first, count))
}

fn is_closing_fence(trimmed: &str, ch: char, min_len: usize) -> bool {
    let count = trimmed.chars().take_while(|&c| c == ch).count();
    count >= min_len && trimmed[count..].trim().is_empty()
}

fn fold_line(
    line: &str,
    out: &mut String,
    refs: &mut Vec<LinkReference>,
    index: &mut HashMap<(String, Option<String>), usize>,
) {
    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        let b = bytes[i];
        // Escaped character: keep verbatim.
        if b == b'\\' && i + 1 < len {
            let next_end = next_char_end(line, i + 1);
            out.push_str(&line[i..next_end]);
            i = next_end;
            continue;
        }
        // Inline code span: preserve matching backtick run verbatim.
        if b == b'`' {
            let run = count_byte(bytes, i, b'`');
            if let Some(close_end) = find_code_span_end(bytes, i + run, run) {
                out.push_str(&line[i..close_end]);
                i = close_end;
                continue;
            }
            out.push_str(&line[i..i + run]);
            i += run;
            continue;
        }
        // Image embed `![alt](src)` — never fold standalone image URLs.
        if b == b'!' && i + 1 < len && bytes[i + 1] == b'[' {
            out.push_str("![");
            i += 2;
            continue;
        }
        // Candidate inline link `[label](dest)`.
        if b == b'['
            && let Some(parsed) = parse_inline_link(line, i)
        {
            let url_trim = parsed.url.trim();
            if !url_trim.is_empty() && !url_trim.starts_with('#') {
                let key = (url_trim.to_string(), parsed.title.clone());
                let id = *index.entry(key).or_insert_with(|| {
                    let next_id = refs.len() + 1;
                    refs.push(LinkReference {
                        id: next_id,
                        url: url_trim.to_string(),
                        title: parsed.title.clone(),
                    });
                    next_id
                });
                out.push('[');
                out.push_str(parsed.label);
                out.push_str("][");
                out.push_str(&id.to_string());
                out.push(']');
                i = parsed.end;
                continue;
            }
        }

        let end = next_char_end(line, i);
        out.push_str(&line[i..end]);
        i = end;
    }
}

struct ParsedInlineLink<'a> {
    label: &'a str,
    url: String,
    title: Option<String>,
    end: usize,
}

fn parse_inline_link(line: &str, start: usize) -> Option<ParsedInlineLink<'_>> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    debug_assert_eq!(bytes[start], b'[');

    // Find matching `]` allowing nested `[...]` (e.g. `[![img](src)](href)`) and code spans.
    let mut i = start + 1;
    let mut depth = 1usize;
    while i < len && depth > 0 {
        match bytes[i] {
            b'\\' if i + 1 < len => i = next_char_end(line, i + 1),
            b'`' => {
                let run = count_byte(bytes, i, b'`');
                i = find_code_span_end(bytes, i + run, run).unwrap_or(i + run);
            }
            b'[' => {
                depth += 1;
                i += 1;
            }
            b']' => {
                depth -= 1;
                i += 1;
            }
            _ => i = next_char_end(line, i),
        }
    }
    if depth != 0 {
        return None;
    }
    let close_bracket = i - 1;
    if i >= len || bytes[i] != b'(' {
        return None;
    }
    let label = &line[start + 1..close_bracket];

    // Parse `(destination [title])`.
    let mut pos = i + 1;
    while pos < len && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    if pos >= len || bytes[pos] == b')' {
        return None;
    }

    let (url, after_url) = if bytes[pos] == b'<' {
        let mut p = pos + 1;
        let mut u = String::new();
        while p < len && bytes[p] != b'>' {
            if bytes[p] == b'\\' && p + 1 < len {
                let ch_end = next_char_end(line, p + 1);
                u.push_str(&line[p + 1..ch_end]);
                p = ch_end;
            } else {
                let ch_end = next_char_end(line, p);
                u.push_str(&line[p..ch_end]);
                p = ch_end;
            }
        }
        if p >= len || bytes[p] != b'>' {
            return None;
        }
        (u, p + 1)
    } else {
        let mut p = pos;
        let mut paren_depth = 0usize;
        let mut u = String::new();
        while p < len {
            let b = bytes[p];
            if b == b'\\' && p + 1 < len {
                let ch_end = next_char_end(line, p + 1);
                u.push_str(&line[p + 1..ch_end]);
                p = ch_end;
            } else if b == b'(' {
                paren_depth += 1;
                u.push('(');
                p += 1;
            } else if b == b')' {
                if paren_depth == 0 {
                    break;
                }
                paren_depth -= 1;
                u.push(')');
                p += 1;
            } else if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                break;
            } else {
                let ch_end = next_char_end(line, p);
                u.push_str(&line[p..ch_end]);
                p = ch_end;
            }
        }
        if paren_depth != 0 {
            return None;
        }
        (u, p)
    };

    pos = after_url;
    while pos < len && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }

    let mut title = None;
    if pos < len && matches!(bytes[pos], b'"' | b'\'') {
        let quote = bytes[pos];
        pos += 1;
        let mut t = String::new();
        while pos < len && bytes[pos] != quote {
            if bytes[pos] == b'\\' && pos + 1 < len {
                let ch_end = next_char_end(line, pos + 1);
                t.push_str(&line[pos + 1..ch_end]);
                pos = ch_end;
            } else {
                let ch_end = next_char_end(line, pos);
                t.push_str(&line[pos..ch_end]);
                pos = ch_end;
            }
        }
        if pos >= len || bytes[pos] != quote {
            return None;
        }
        pos += 1;
        title = Some(t);
        while pos < len && matches!(bytes[pos], b' ' | b'\t') {
            pos += 1;
        }
    }

    if pos >= len || bytes[pos] != b')' {
        return None;
    }

    Some(ParsedInlineLink {
        label,
        url,
        title,
        end: pos + 1,
    })
}

fn count_byte(bytes: &[u8], start: usize, target: u8) -> usize {
    let mut n = 0usize;
    while start + n < bytes.len() && bytes[start + n] == target {
        n += 1;
    }
    n
}

fn find_code_span_end(bytes: &[u8], mut i: usize, run: usize) -> Option<usize> {
    while i < bytes.len() {
        if bytes[i] == b'`' {
            let found = count_byte(bytes, i, b'`');
            if found == run {
                return Some(i + found);
            }
            i += found;
        } else {
            i += 1;
        }
    }
    None
}

fn next_char_end(s: &str, idx: usize) -> usize {
    s[idx..]
        .chars()
        .next()
        .map_or(s.len(), |c| idx + c.len_utf8())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_and_deduplicates_links_while_preserving_code_and_images() {
        let input = concat!(
            "Read [Diting](https://diting.aginx.net/docs/getting-started) and ",
            "[again](https://diting.aginx.net/docs/getting-started) plus ",
            "[Rust](https://en.wikipedia.org/wiki/Rust_(programming_language) \"Rust Lang\").\n",
            "Keep ![logo](https://diting.aginx.net/logo.png) and [top](#top) and `[code](https://no.fold)`.\n",
            "```md\n",
            "[fenced](https://also-no.fold)\n",
            "```\n",
        );
        let cited = fold_reference_links(input);
        assert_eq!(cited.references.len(), 2);
        assert_eq!(cited.references[0].id, 1);
        assert_eq!(
            cited.references[0].url,
            "https://diting.aginx.net/docs/getting-started"
        );
        assert_eq!(cited.references[1].id, 2);
        assert_eq!(
            cited.references[1].url,
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        assert_eq!(cited.references[1].title.as_deref(), Some("Rust Lang"));

        assert!(
            cited
                .body
                .contains("Read [Diting][1] and [again][1] plus [Rust][2].")
        );
        assert!(
            cited
                .body
                .contains("![logo](https://diting.aginx.net/logo.png)")
        );
        assert!(cited.body.contains("[top](#top)"));
        assert!(cited.body.contains("`[code](https://no.fold)`"));
        assert!(cited.body.contains("[fenced](https://also-no.fold)"));

        assert!(cited
            .markdown
            .ends_with("[1]: https://diting.aginx.net/docs/getting-started\n[2]: https://en.wikipedia.org/wiki/Rust_(programming_language) \"Rust Lang\"\n"));
    }

    #[test]
    fn no_links_returns_input_unchanged_without_trailing_block() {
        let input = "# Plain\n\nJust text.\n";
        let cited = fold_reference_links(input);
        assert!(cited.references.is_empty());
        assert_eq!(cited.markdown, input);
        assert_eq!(cited.body, input);
    }

    #[test]
    fn linked_image_folds_outer_destination() {
        let input = "[![badge](https://img.example/a.svg)](https://example.com/target)\n";
        let cited = fold_reference_links(input);
        assert_eq!(cited.references.len(), 1);
        assert_eq!(cited.references[0].url, "https://example.com/target");
        assert!(
            cited
                .body
                .contains("[![badge](https://img.example/a.svg)][1]")
        );
    }
}
