//! Text-whitespace normalization helpers for `/fetch` plain-text reads.
//!
//! Previously also held `MARKDOWN_SPLICE_JS` before `OutputFormat::Markdown`
//! moved to `Page::export_rendered_markdown` (`diting_html2md`).

/// Drop blank lines, turn a no-break space into a normal space, and write
/// table-cell tabs as markdown pipes.
///
/// CSS 2.1's `<title>` is `CSS&nbsp;2.1`. The decoded heading contains
/// U+00A0, so a reader looking for `CSS 2.1` misses the title that is
/// already on the page. Rendered tables separate cells with a tab plus
/// the space the walk leaves between cells (`Company\t Contact\t
/// Country`); the readable row is `Company | Contact | Country`.
pub(super) fn collapse_whitespace(s: &str) -> String {
    s.lines()
        .map(|l| normalize_fetch_line(l.trim()))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn normalize_fetch_line(line: &str) -> String {
    // Installment typography: React price splits plant the amount in its own
    // element with no whitespace node (`<span>or 9 x</span><b>$1.21</b>`), so
    // innerText faithfully reads "or 9 x$1.21" — while element-joining
    // readers, and the installment wording itself, read "or 9 x $1.21".
    // Restore the boundary on this one unambiguous shape.
    let owned;
    let line = if let Some(fixed) = installment_space(line) {
        owned = fixed;
        owned.as_str()
    } else {
        line
    };
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{00a0}' | '\u{202f}' | '\u{2007}' | '\u{feff}' => out.push(' '),
            '\t' => {
                if matches!(chars.peek(), Some(' ' | '\u{00a0}')) {
                    chars.next();
                }
                out.push_str(" | ");
            }
            other => out.push(other),
        }
    }
    out
}

/// "or 9 x$1.21" → "or 9 x $1.21" — only after a literal `or <digits> x$`.
fn installment_space(line: &str) -> Option<String> {
    let rest = line.strip_prefix("or ")?;
    let digits = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let tail = &rest[digits..];
    let after = tail.strip_prefix(" x$")?;
    let next = after.as_bytes().first()?;
    if !next.is_ascii_digit() {
        return None;
    }
    let cut = 3 + digits + 2; // "or " + digits + " x"
    Some(format!("{} {}", &line[..cut], &line[cut..]))
}

#[cfg(test)]
mod tests {
    use super::collapse_whitespace;

    #[test]
    fn nbsp_in_a_title_reads_as_a_normal_space() {
        let raw = "Cascading Style Sheets Level 2 Revision 1 (CSS\u{00a0}2.1) Specification\n";
        let text = collapse_whitespace(raw);
        assert!(
            text.contains("(CSS 2.1) Specification"),
            "nbsp must fold to a space, got {text:?}"
        );
        assert!(!text.contains('\u{00a0}'));
    }

    #[test]
    fn installment_glue_gets_its_space_back_and_nothing_else_does() {
        // <span>or 9 x</span><b>$1.21</b> renders with no whitespace node, so
        // the line arrives glued; the amount keeps its own word.
        let text = collapse_whitespace("Cropped Stay Groovy off white\n$10.90\nor 9 x$1.21\n");
        assert!(text.contains("or 9 x $1.21"), "got {text:?}");
        // Anything outside "or <digits> x$" keeps its exact bytes.
        let keep = collapse_whitespace("Box 4 x$2\nor x$1\nor 9x$1.21\nTorx$6\n");
        assert!(keep.contains("4 x$2") && keep.contains("or x$1"));
        assert!(keep.contains("or 9x$1.21") && keep.contains("Torx$6"));
    }

    #[test]
    fn table_cell_tabs_become_markdown_pipes() {
        let raw = "Company\t Contact\t Country\nAlfreds Futterkiste\t Maria Anders\t Germany\n";
        let text = collapse_whitespace(raw);
        assert!(text.contains("Company | Contact | Country"), "got {text:?}");
        assert!(text.contains("Alfreds Futterkiste | Maria Anders | Germany"));
        assert!(!text.contains('\t'));
    }
}
