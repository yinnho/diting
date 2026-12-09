//! Optional post-pass that moves fenced code blocks nested in lists or
//! blockquotes out to column 0.
//!
//! Many Markdown consumers (including fenced-code extractors that only look at
//! line starts) cannot see a fence behind `> ` or list indentation. Hoisting
//! keeps the code bytes intact and only drops the container prefix.

/// Length of an opening/closing fence run at the start of `rest`, if any.
fn fence_run(rest: &str) -> Option<(char, usize)> {
    let marker = rest.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let run = rest.chars().take_while(|&c| c == marker).count();
    (run >= 3).then_some((marker, run))
}

/// Split a container prefix (quote markers, list markers, indentation) off the
/// front of `line`, returning `(prefix, rest)`.
fn split_prefix(line: &str) -> (&str, &str) {
    let mut idx = 0;
    let bytes = line.as_bytes();
    loop {
        match bytes.get(idx) {
            Some(b' ' | b'\t' | b'>') => idx += 1,
            _ => break,
        }
    }
    // One optional list marker, then its padding.
    let rest = &line[idx..];
    let marker_len = match rest.as_bytes() {
        [b'-' | b'*' | b'+', b' ' | b'\t', ..] => 1,
        [d, ..] if d.is_ascii_digit() => {
            let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
            match rest.as_bytes().get(digits) {
                Some(b'.' | b')') if matches!(rest.as_bytes().get(digits + 1), Some(b' ')) => {
                    digits + 1
                }
                _ => 0,
            }
        }
        _ => 0,
    };
    if marker_len > 0 {
        idx += marker_len;
        while matches!(bytes.get(idx), Some(b' ' | b'\t')) {
            idx += 1;
        }
    }
    line.split_at(idx)
}

/// Remove the container prefix `prefix` from a continuation line.
fn strip_prefix<'a>(mut line: &'a str, prefix: &str) -> &'a str {
    for ch in prefix.chars() {
        if ch == '>' {
            match line.strip_prefix('>') {
                Some(rest) => line = rest.strip_prefix(' ').unwrap_or(rest),
                None => break,
            }
        } else {
            match line.strip_prefix([' ', '\t']) {
                Some(rest) => line = rest,
                None => break,
            }
        }
    }
    line
}

pub(crate) fn hoist(markdown: &str) -> String {
    if !markdown.contains("```") && !markdown.contains("~~~") {
        return markdown.to_owned();
    }
    let mut out: Vec<&str> = Vec::new();
    // (prefix, marker, run) of the fence currently being hoisted.
    let mut open: Option<(&str, char, usize)> = None;
    // A plain fence at column <= 3 that must be left untouched.
    let mut plain: Option<(char, usize, usize)> = None;
    let mut blank_after = false;
    for line in markdown.split('\n') {
        if let Some((prefix, marker, run)) = open {
            let body = strip_prefix(line, prefix);
            out.push(body);
            if fence_run(body.trim_start_matches(' '))
                .is_some_and(|(m, r)| m == marker && r >= run)
                && body.trim_matches(marker).trim().is_empty()
            {
                open = None;
                blank_after = true;
            }
            continue;
        }
        if let Some((marker, run, start)) = plain {
            let closer = line.trim_start_matches(' ');
            out.push(line);
            if fence_run(closer).is_some_and(|(m, r)| m == marker && r >= run)
                && closer.trim_matches(marker).trim().is_empty()
            {
                plain = None;
                // List/quote indentation leaks onto continuation lines when the
                // opener sits at column 0; line-start fence parsers then miss
                // the closer. Dedent the whole block by the closer's indent.
                let indent = line.len() - closer.len();
                for entry in &mut out[start..] {
                    let trimmed = entry.trim_start_matches(' ');
                    let strip = (entry.len() - trimmed.len()).min(indent);
                    *entry = &entry[strip..];
                }
                out[start] = out[start].trim_start_matches(' ');
                blank_after = indent > 0;
            }
            continue;
        }
        let (prefix, rest) = split_prefix(line);
        if let Some((marker, run)) = fence_run(rest) {
            let info_ok = marker != '`' || !rest[run..].contains('`');
            if info_ok {
                if prefix.is_empty() || (prefix.len() <= 3 && prefix.bytes().all(|b| b == b' ')) {
                    plain = Some((marker, run, out.len()));
                    out.push(line);
                } else {
                    if out.last().is_some_and(|l| !l.trim().is_empty()) {
                        out.push("");
                    }
                    out.push(rest);
                    open = Some((prefix, marker, run));
                }
                continue;
            }
        }
        if blank_after && !line.trim().is_empty() {
            out.push("");
        }
        blank_after = false;
        out.push(line);
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::hoist;

    #[test]
    fn hoists_from_quote_and_list() {
        assert_eq!(
            hoist("> intro\n>\n> ```\n> a\n>\n> b\n> ```\n> after"),
            "> intro\n>\n\n```\na\n\nb\n```\n\n> after"
        );
        assert_eq!(
            hoist("1. step\n\n   ```sh\n   ls\n   ```\n2. next"),
            "1. step\n\n```sh\nls\n```\n\n2. next"
        );
    }

    #[test]
    fn leaves_plain_fences_alone() {
        let md = "text\n\n```\n  > x\n- y\n```\n\n- item";
        assert_eq!(hoist(md), md);
    }
}
