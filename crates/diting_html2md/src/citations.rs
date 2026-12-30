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
        let code_spans = bytes.contains(&b'`').then(|| CodeSpanIndex::new(bytes));
        let mut i = 0usize;
        while i < len {
            let b = bytes[i];
            if b == b'\\' && i + 1 < len {
                i = next_char_end(segment, i + 1);
                continue;
            }
            if b == b'`' {
                let run = count_byte(bytes, i, b'`');
                if let Some(close_end) =
                    code_spans.as_ref().and_then(|cs| cs.find_end(i + run, run))
                {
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
/// `[N]: <url> "title"`). Returns `None` for non-numeric, malformed, or
/// plain-prose lines such as `[1]: see section 2`.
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
        let mut url_out = String::new();
        let bytes = inner.as_bytes();
        let mut p = 0usize;
        let mut closed = false;
        while p < bytes.len() {
            let b = bytes[p];
            if b == b'<' || b == b'\r' || b == b'\n' {
                return None;
            }
            if b == b'\\' && p + 1 < bytes.len() {
                let end = next_char_end(inner, p + 1);
                url_out.push_str(&inner[p + 1..end]);
                p = end;
            } else if b == b'>' {
                p += 1;
                closed = true;
                break;
            } else {
                let end = next_char_end(inner, p);
                url_out.push_str(&inner[p..end]);
                p = end;
            }
        }
        if !closed {
            return None;
        }
        let tail = &inner[p..];
        if !tail.is_empty() && !tail.starts_with([' ', '\t']) {
            return None;
        }
        (url_out, tail.trim())
    } else {
        let (dest_raw, tail) = match after.find(char::is_whitespace) {
            Some(ws) => (&after[..ws], after[ws..].trim()),
            None => (after, ""),
        };
        if !is_valid_bare_link_destination(dest_raw) {
            return None;
        }
        (dest_raw.to_string(), tail)
    };
    if url.is_empty() {
        return None;
    }
    let title = if rem.is_empty() {
        None
    } else {
        Some(parse_reference_title(rem)?)
    };
    Some(LinkReference { id, url, title })
}

fn is_valid_bare_link_destination(dest: &str) -> bool {
    let bytes = dest.as_bytes();
    if bytes.is_empty() {
        return false;
    }
    let mut paren_depth = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b < 0x20 || b == 0x7f {
            return false;
        }
        if b == b'\\' && i + 1 < bytes.len() {
            i = next_char_end(dest, i + 1);
            continue;
        }
        if b == b'(' {
            paren_depth += 1;
        } else if b == b')' {
            if paren_depth == 0 {
                return false;
            }
            paren_depth -= 1;
        }
        i += 1;
    }
    paren_depth == 0
}

fn parse_reference_title(rem: &str) -> Option<String> {
    let (open, close, inner) = match rem.as_bytes().first()? {
        b'"' => ('"', '"', &rem[1..]),
        b'\'' => ('\'', '\'', &rem[1..]),
        b'(' => ('(', ')', &rem[1..]),
        _ => return None,
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    let mut closed = false;
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(next) = chars.next()
        {
            out.push(next);
            continue;
        }
        if c == close {
            closed = true;
            break;
        }
        if open == '(' && c == '(' {
            return None;
        }
        out.push(c);
    }
    if !closed || chars.next().is_some() {
        return None;
    }
    Some(out)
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
    if !line.contains("](") {
        out.push_str(line);
        return;
    }

    let bytes = line.as_bytes();
    let len = bytes.len();
    let mut line_idx = LineIndex::new(line);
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
            if let Some(close_end) = line_idx.code_spans.find_end(i + run, run) {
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
            && let Some(parsed) = parse_inline_link(line, i, &mut line_idx)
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

struct CodeSpanIndex {
    runs_by_len: HashMap<usize, Vec<usize>>,
}

impl CodeSpanIndex {
    fn new(bytes: &[u8]) -> Self {
        let mut runs_by_len: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'`' {
                let run = count_byte(bytes, i, b'`');
                runs_by_len.entry(run).or_default().push(i);
                i += run;
            } else {
                i += 1;
            }
        }
        Self { runs_by_len }
    }

    fn find_end(&self, after_open: usize, run: usize) -> Option<usize> {
        let positions = self.runs_by_len.get(&run)?;
        let idx = positions.partition_point(|&pos| pos < after_open);
        positions.get(idx).map(|&pos| pos + run)
    }
}

struct LineIndex {
    code_spans: CodeSpanIndex,
    close_brackets: HashMap<usize, usize>,
    bare_url_ends: HashMap<usize, usize>,
    no_gt_from: usize,
    no_dquote_from: usize,
    no_squote_from: usize,
}

impl LineIndex {
    fn new(line: &str) -> Self {
        let bytes = line.as_bytes();
        let len = bytes.len();
        let code_spans = if bytes.contains(&b'`') {
            CodeSpanIndex::new(bytes)
        } else {
            CodeSpanIndex {
                runs_by_len: HashMap::new(),
            }
        };

        // Pass 1: match `[` to `]` in O(N) skipping escapes and inline code spans.
        let mut close_brackets = HashMap::new();
        let mut bracket_stack: Vec<usize> = Vec::new();
        let mut i = 0usize;
        while i < len {
            match bytes[i] {
                b'\\' if i + 1 < len => i = next_char_end(line, i + 1),
                b'`' => {
                    let run = count_byte(bytes, i, b'`');
                    i = code_spans.find_end(i + run, run).unwrap_or(i + run);
                }
                b'[' => {
                    bracket_stack.push(i);
                    i += 1;
                }
                b']' => {
                    if let Some(open) = bracket_stack.pop() {
                        close_brackets.insert(open, i);
                    }
                    i += 1;
                }
                _ => i += 1,
            }
        }

        // Pass 2: precompute balanced `(` / `)` bare-URL end offsets per
        // unescaped-whitespace-delimited token in O(N).
        let mut bare_url_ends = HashMap::new();
        let mut paren_stack: Vec<usize> = Vec::new();
        let mut p = 0usize;
        while p < len {
            while p < len && matches!(bytes[p], b' ' | b'\t' | b'\r' | b'\n') {
                p += 1;
            }
            if p >= len {
                break;
            }
            paren_stack.clear();
            paren_stack.push(p);
            while p < len {
                let b = bytes[p];
                if b == b'\\' && p + 1 < len {
                    p = next_char_end(line, p + 1);
                    continue;
                }
                if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                    break;
                }
                if b == b'(' {
                    paren_stack.push(p + 1);
                } else if b == b')'
                    && let Some(start_pos) = paren_stack.pop()
                {
                    bare_url_ends.insert(start_pos, p);
                }
                p += 1;
            }
            if let Some(start_pos) = paren_stack.pop() {
                bare_url_ends.insert(start_pos, p);
            }
        }

        Self {
            code_spans,
            close_brackets,
            bare_url_ends,
            no_gt_from: len + 1,
            no_dquote_from: len + 1,
            no_squote_from: len + 1,
        }
    }
}

fn parse_inline_link<'a>(
    line: &'a str,
    start: usize,
    idx: &mut LineIndex,
) -> Option<ParsedInlineLink<'a>> {
    let bytes = line.as_bytes();
    let len = bytes.len();
    debug_assert_eq!(bytes[start], b'[');

    let close_bracket = *idx.close_brackets.get(&start)?;
    let open_paren = close_bracket + 1;
    if open_paren >= len || bytes[open_paren] != b'(' {
        return None;
    }
    let label = &line[start + 1..close_bracket];

    // Parse `(destination [title])`.
    let mut pos = open_paren + 1;
    while pos < len && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }
    if pos >= len || bytes[pos] == b')' {
        return None;
    }

    let (url_start, url_end, after_url) = if bytes[pos] == b'<' {
        let scan_start = pos + 1;
        if scan_start >= idx.no_gt_from {
            return None;
        }
        let mut p = scan_start;
        while p < len && bytes[p] != b'>' {
            if bytes[p] == b'\\' && p + 1 < len {
                p = next_char_end(line, p + 1);
            } else {
                p = next_char_end(line, p);
            }
        }
        if p >= len || bytes[p] != b'>' {
            idx.no_gt_from = idx.no_gt_from.min(scan_start);
            return None;
        }
        (scan_start, p, p + 1)
    } else {
        let end = *idx.bare_url_ends.get(&pos)?;
        (pos, end, end)
    };

    pos = after_url;
    while pos < len && matches!(bytes[pos], b' ' | b'\t') {
        pos += 1;
    }

    let mut title_span: Option<(usize, usize)> = None;
    if pos < len && matches!(bytes[pos], b'"' | b'\'') {
        let quote = bytes[pos];
        let frontier = if quote == b'"' {
            &mut idx.no_dquote_from
        } else {
            &mut idx.no_squote_from
        };
        let t_start = pos + 1;
        if t_start >= *frontier {
            return None;
        }
        let mut p = t_start;
        while p < len && bytes[p] != quote {
            if bytes[p] == b'\\' && p + 1 < len {
                p = next_char_end(line, p + 1);
            } else {
                p = next_char_end(line, p);
            }
        }
        if p >= len || bytes[p] != quote {
            *frontier = (*frontier).min(t_start);
            return None;
        }
        title_span = Some((t_start, p));
        pos = p + 1;
        while pos < len && matches!(bytes[pos], b' ' | b'\t') {
            pos += 1;
        }
    }

    if pos >= len || bytes[pos] != b')' {
        return None;
    }

    // Skip empty or `#fragment` links before allocating unescaped buffers so
    // deeply nested `#` links never cause quadratic re-allocations.
    if url_slice_is_empty_or_fragment(&line[url_start..url_end]) {
        return None;
    }

    let url = unescape_slice(&line[url_start..url_end]);
    let title = title_span.map(|(s, e)| unescape_slice(&line[s..e]));

    Some(ParsedInlineLink {
        label,
        url,
        title,
        end: pos + 1,
    })
}

fn url_slice_is_empty_or_fragment(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let mut p = 0usize;
    while p < bytes.len() {
        let ch_start = if bytes[p] == b'\\' && p + 1 < bytes.len() {
            p + 1
        } else {
            p
        };
        let Some(ch) = raw[ch_start..].chars().next() else {
            return true;
        };
        if !ch.is_whitespace() {
            return ch == '#';
        }
        p = ch_start + ch.len_utf8();
    }
    true
}

fn unescape_slice(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut p = 0usize;
    while p < bytes.len() {
        if bytes[p] == b'\\' && p + 1 < bytes.len() {
            let ch_end = next_char_end(raw, p + 1);
            out.push_str(&raw[p + 1..ch_end]);
            p = ch_end;
        } else {
            let ch_end = next_char_end(raw, p);
            out.push_str(&raw[p..ch_end]);
            p = ch_end;
        }
    }
    out
}

fn count_byte(bytes: &[u8], start: usize, target: u8) -> usize {
    let mut n = 0usize;
    while start + n < bytes.len() && bytes[start + n] == target {
        n += 1;
    }
    n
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

    #[test]
    fn adversarial_100kb_unclosed_brackets_and_parens_finish_linearly() {
        let cases: Vec<(&str, String, usize)> = vec![
            ("unclosed_brackets", "[".repeat(100_000), 0),
            (
                "unclosed_brackets_plus_link",
                format!("{}a](https://example.com)", "[".repeat(50_000)),
                1,
            ),
            (
                "nested_matched_brackets_no_paren",
                format!(
                    "{}{}[x](https://example.com)",
                    "[".repeat(50_000),
                    "]".repeat(50_000)
                ),
                1,
            ),
            ("unclosed_angle_dest", "[a](<".repeat(20_000), 0),
            ("unclosed_bare_dest", "[a](foo".repeat(20_000), 0),
            (
                "unclosed_paren_dest",
                format!("{}{}", "[a]((".repeat(20_000), "))"),
                1,
            ),
            (
                "nested_fragment_links",
                format!("{}{}", "[a](#".repeat(10_000), ")".repeat(10_000)),
                0,
            ),
        ];

        for (name, input, expected_refs) in cases {
            let start = std::time::Instant::now();
            let cited = fold_reference_links(&input);
            let elapsed = start.elapsed();
            assert_eq!(
                cited.references.len(),
                expected_refs,
                "{name}: unexpected reference count"
            );
            assert!(
                elapsed < std::time::Duration::from_millis(200),
                "{name}: took {elapsed:?} (must stay linear < 200ms)"
            );
        }
    }

    #[test]
    fn parse_reference_def_line_rejects_trailing_prose_and_accepts_commonmark_titles() {
        // Plain prose must never be misclassified as a link reference definition.
        assert_eq!(parse_reference_def_line("[1]: see section 2"), None);
        assert_eq!(
            parse_reference_def_line("[1]: see \"section 2\" for details"),
            None
        );
        assert_eq!(
            parse_reference_def_line("[1]: https://example.com \"a\" \"b\""),
            None
        );
        assert_eq!(
            parse_reference_def_line("[1]: <https://example.com>\"NoSpace\""),
            None
        );
        assert_eq!(
            parse_reference_def_line("[1]: https://example.com/unbalanced(paren"),
            None
        );
        assert_eq!(
            parse_reference_def_line("[1]: https://example.com (nested (paren))"),
            None
        );

        // Valid CommonMark definitions still parse cleanly.
        assert_eq!(
            parse_reference_def_line("[1]: https://example.com"),
            Some(LinkReference {
                id: 1,
                url: "https://example.com".to_string(),
                title: None,
            })
        );
        assert_eq!(
            parse_reference_def_line("[2]: https://example.com \"Rust \\\"Lang\\\"\""),
            Some(LinkReference {
                id: 2,
                url: "https://example.com".to_string(),
                title: Some("Rust \"Lang\"".to_string()),
            })
        );
        assert_eq!(
            parse_reference_def_line("[3]: https://example.com 'Single Title'"),
            Some(LinkReference {
                id: 3,
                url: "https://example.com".to_string(),
                title: Some("Single Title".to_string()),
            })
        );
        assert_eq!(
            parse_reference_def_line("[4]: <https://example.com/a b> (Paren Title)"),
            Some(LinkReference {
                id: 4,
                url: "https://example.com/a b".to_string(),
                title: Some("Paren Title".to_string()),
            })
        );

        // End-to-end: chunk_markdown preserves `[1]: see section 2` verbatim.
        let md = "# Notes\n\nBody paragraph.\n\n[1]: see section 2\n";
        let chunks = crate::chunks::chunk_markdown(md, 1000);
        assert_eq!(chunks.len(), 1);
        assert!(
            chunks[0].text.contains("[1]: see section 2"),
            "trailing prose must not be stripped: {}",
            chunks[0].text
        );
    }
}
