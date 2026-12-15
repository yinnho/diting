use crate::parser::RegexSyntax;

pub trait RegExp: Sized {
    fn syntax() -> RegexSyntax;

    /// Generates a regexp pattern for the given string. If the pattern is
    /// invalid, the parse function should return an error.
    fn parse(pattern: &str, flags: &str) -> Result<Self, ()>;

    /// Matches the given text against the regular expression and returns the list
    /// of captures. The matches are returned in the order they appear in the
    /// regular expression. It is **not** prefixed with the full match. For groups
    /// that occur in the regular expression, but did not match, the corresponding
    /// capture should be `None`.
    ///
    /// Returns `None` if the text does not match the regular expression.
    fn matches<'a>(&self, text: &'a str) -> Option<Vec<Option<&'a str>>>;
}

fn has_invalid_ecma_question_group(pattern: &str) -> bool {
    let bytes = pattern.as_bytes();
    let mut i = 0;
    let mut in_class = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' {
            i += 2;
            continue;
        }
        if b == b'[' && !in_class {
            in_class = true;
            i += 1;
            continue;
        }
        if b == b']' && in_class {
            in_class = false;
            i += 1;
            continue;
        }
        if !in_class && b == b'(' && bytes.get(i + 1) == Some(&b'?') {
            match bytes.get(i + 2).copied() {
                Some(b':') | Some(b'=') | Some(b'!') | Some(b'<') => {}
                Some(c) if matches!(c, b'i' | b'm' | b's' | b'-') => {
                    // ES2025 modifier group must end flags with ':' before ')'.
                    let mut j = i + 2;
                    while j < bytes.len()
                        && matches!(bytes[j], b'i' | b'm' | b's' | b'-')
                    {
                        j += 1;
                    }
                    if bytes.get(j) != Some(&b':') {
                        return true;
                    }
                }
                _ => return true,
            }
        }
        i += 1;
    }
    false
}

impl RegExp for regex::Regex {
    fn syntax() -> RegexSyntax {
        RegexSyntax::Rust
    }

    fn parse(pattern: &str, flags: &str) -> Result<Self, ()> {
        if has_invalid_ecma_question_group(pattern) {
            return Err(());
        }
        regex::Regex::new(&format!("(?{flags}){pattern}")).map_err(|_| ())
    }

    fn matches<'a>(&self, text: &'a str) -> Option<Vec<Option<&'a str>>> {
        let captures = self.captures(text)?;

        let captures = captures
            .iter()
            .skip(1)
            .map(|c| c.map(|m| m.as_str()))
            .collect();

        Some(captures)
    }
}
