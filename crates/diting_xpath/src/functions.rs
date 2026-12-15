/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

use crate::ast::CoreFunction;
use crate::context::EvaluationCtx;
use crate::eval::try_extract_nodeset;
use crate::value::{NodeSet, parse_number_from_string};
use crate::{Attribute, Document, Dom, Element, Error, Node, Value};

/// Returns e.g. "rect" for `<svg:rect>`
fn local_name<N: Node>(node: &N) -> Option<String> {
    if let Some(attribute) = node.as_attribute() {
        return Some(attribute.local_name().to_string());
    }
    node.as_element()
        .map(|element| element.local_name().to_string())
}

/// Returns e.g. "svg:rect" for `<svg:rect>`
fn name<N: Node>(node: &N) -> Option<String> {
    let qualified = |prefix: Option<_>, local: String| match prefix {
        Some(prefix) => format!("{}:{}", prefix, local),
        None => local,
    };
    if let Some(attribute) = node.as_attribute() {
        return Some(qualified(
            attribute.prefix(),
            attribute.local_name().to_string(),
        ));
    }
    node.as_element()
        .map(|element| qualified(element.prefix(), element.local_name().to_string()))
}

/// Returns e.g. the SVG namespace URI for `<svg:rect>`
fn namespace_uri<N: Node>(node: &N) -> Option<String> {
    if let Some(attribute) = node.as_attribute() {
        return Some(attribute.namespace().to_string());
    }
    node.as_element()
        .map(|element| element.namespace().to_string())
}

/// Chrome is lenient where the spec is not: `local-name(1)`, `name("a")` and
/// `sum(1)` treat a non-node-set argument as the EMPTY node-set instead of
/// erroring (count() is the exception — it throws). Yields the empty set on
/// type mismatch.
fn lenient_nodeset<N: Node>(value: Value<N>) -> NodeSet<N> {
    match value {
        Value::NodeSet(nodes) => nodes,
        _ => NodeSet::default(),
    }
}

/// XPath round(): half-way cases go towards positive infinity, so
/// round(-1.5) is -1 and round(-2.5) is -2 (unlike f64::round, which is
/// half-away-from-zero). floor(x + 0.5) implements exactly that and passes
/// NaN/infinities through correctly.
pub(crate) fn xpath_round(number: f64) -> f64 {
    let rounded = (number + 0.5).floor();
    // XPath 1.0: arguments in [-0.5, 0] round to NEGATIVE zero — the sign of
    // a zero result follows the sign of the input (Chrome-truth: round(-0.4)
    // is -0).
    if rounded == 0.0 && number.is_sign_negative() {
        -0.0
    } else {
        rounded
    }
}

/// If s2 is found inside s1, return everything *before* s2. Return all of s1 otherwise.
fn substring_before(s1: &str, s2: &str) -> String {
    match s1.find(s2) {
        Some(pos) => s1[..pos].to_string(),
        None => String::new(),
    }
}

/// If s2 is found inside s1, return everything *after* s2. Return all of s1 otherwise.
fn substring_after(s1: &str, s2: &str) -> String {
    match s1.find(s2) {
        Some(pos) => s1[pos + s2.len()..].to_string(),
        None => String::new(),
    }
}

/// <https://www.w3.org/TR/xpath-10/#function-substring>
///
/// Spec-faithful: returns the characters at 1-based positions `p` with
/// `p >= round(start)` and `p < round(start) + round(length)`. Keeping the
/// arithmetic in f64 makes the edge cases fall out for free: a NaN start or
/// end compares false everywhere (empty result), +/-infinity span naturally,
/// and nothing overflows (Chrome-truth pins all of these).
fn substring(source: &str, start: f64, length: Option<f64>) -> String {
    let rounded_start = xpath_round(start);
    let end = match length {
        Some(length) => rounded_start + xpath_round(length),
        None => f64::INFINITY,
    };
    source
        .chars()
        .enumerate()
        .filter(|(index, _)| {
            let position = *index as f64 + 1.0;
            position >= rounded_start && position < end
        })
        .map(|(_, character)| character)
        .collect()
}

/// <https://www.w3.org/TR/1999/REC-xpath-19991116/#function-normalize-space>
pub(crate) fn normalize_space(input: &str) -> String {
    // Trim leading and trailing whitespace
    let input = input.trim_ascii();

    let mut result = String::with_capacity(input.len());
    input
        .split([' ', '\x09', '\x0D', '\x0A'])
        .filter(|segment| !segment.is_empty())
        .for_each(|segment| {
            if !result.is_empty() {
                result.push(' ');
            }

            result.push_str(segment);
        });

    result
}

/// <https://www.w3.org/TR/1999/REC-xpath-19991116/#function-lang>
fn lang_matches(context_lang: Option<&str>, target_lang: &str) -> bool {
    let Some(context_lang) = context_lang else {
        return false;
    };

    let context_lower = context_lang.to_ascii_lowercase();
    let target_lower = target_lang.to_ascii_lowercase();

    if context_lower == target_lower {
        return true;
    }

    // Check if context is target with additional suffix
    if context_lower.starts_with(&target_lower) {
        // Make sure the next character is a hyphen to avoid matching
        // e.g. "england" when target is "en" (slice at byte offset, not char index).
        return context_lower[target_lower.len()..].starts_with('-');
    }

    false
}

/// <https://www.w3.org/TR/1999/REC-xpath-19991116/#function-translate>
fn translate(input: &str, from: &str, to: &str) -> String {
    if from.is_empty() || input.is_empty() {
        return input.to_string();
    }
    let mut map: std::collections::HashMap<char, Option<char>> =
        std::collections::HashMap::with_capacity(from.chars().count());
    let mut to_chars = to.chars();
    for fc in from.chars() {
        let tc = to_chars.next();
        map.entry(fc).or_insert(tc);
    }
    let mut result = String::with_capacity(input.len());
    for character in input.chars() {
        match map.get(&character) {
            Some(Some(replace_with)) => result.push(*replace_with),
            Some(None) => {}
            None => result.push(character),
        }
    }
    result
}

impl CoreFunction {
    pub(crate) fn evaluate<D: Dom>(
        &self,
        context: &EvaluationCtx<D>,
    ) -> Result<Value<D::Node>, Error> {
        match self {
            CoreFunction::Last => {
                // Outside a predicate the context is a single node: size 1.
                let size = context.predicate_ctx.map_or(1, |ctx| ctx.size);
                Ok(Value::Number(size as f64))
            }
            CoreFunction::Position => {
                // Outside a predicate the context position is 1.
                let index = context.predicate_ctx.map_or(1, |ctx| ctx.index);
                Ok(Value::Number(index as f64))
            }
            CoreFunction::Count(expr) => {
                let nodes = expr.evaluate(context).and_then(try_extract_nodeset)?;
                Ok(Value::Number(nodes.len() as f64))
            }
            CoreFunction::String(expr_opt) => match expr_opt {
                Some(expr) => Ok(Value::String(expr.evaluate(context)?.convert_to_string())),
                None => Ok(Value::String(context.context_node.text_content())),
            },
            CoreFunction::Concat(exprs) => {
                const MAX_CONCAT_BYTES: usize = 16 * 1024 * 1024;
                let mut out = String::new();
                for e in exprs {
                    let s = e.evaluate(context)?.convert_to_string();
                    if out.len().saturating_add(s.len()) > MAX_CONCAT_BYTES {
                        let rem = MAX_CONCAT_BYTES.saturating_sub(out.len());
                        let mut end = rem.min(s.len());
                        while end > 0 && !s.is_char_boundary(end) {
                            end -= 1;
                        }
                        out.push_str(&s[..end]);
                        break;
                    }
                    out.push_str(&s);
                }
                Ok(Value::String(out))
            }
            CoreFunction::Id(expr) => {
                let argument = expr.evaluate(context)?;
                let document = context.context_node.owner_document();
                let mut result = NodeSet::default();

                // https://www.w3.org/TR/1999/REC-xpath-19991116/#function-id
                // > When the argument to id is of type node-set, then the result is the union of the result
                // > of applying id to the string-value of each of the nodes in the argument node-set.
                let mut extend_result_with_matching_nodes = |input: &str| {
                    result.extend(
                        normalize_space(input)
                            .split(' ')
                            .filter(|id| !id.is_empty())
                            .flat_map(|id| document.get_elements_with_id(id))
                            .map(|element| element.as_node()),
                    );
                };
                if let Value::NodeSet(node_set) = argument {
                    for node in node_set.iter() {
                        extend_result_with_matching_nodes(&node.text_content())
                    }
                } else {
                    extend_result_with_matching_nodes(&argument.convert_to_string())
                }

                result.deduplicate();
                result.sort();
                Ok(Value::NodeSet(result))
            }
            CoreFunction::LocalName(expr_opt) => {
                let node = match expr_opt {
                    Some(expr) => lenient_nodeset(expr.evaluate(context)?).first(),
                    None => Some(context.context_node.clone()),
                };
                let name = node.and_then(|n| local_name(&n)).unwrap_or_default();
                Ok(Value::String(name))
            }
            CoreFunction::NamespaceUri(expr_opt) => {
                let node = match expr_opt {
                    Some(expr) => lenient_nodeset(expr.evaluate(context)?).first(),
                    None => Some(context.context_node.clone()),
                };
                let ns = node.and_then(|n| namespace_uri(&n)).unwrap_or_default();
                Ok(Value::String(ns))
            }
            CoreFunction::Name(expr_opt) => {
                let node = match expr_opt {
                    Some(expr) => lenient_nodeset(expr.evaluate(context)?).first(),
                    None => Some(context.context_node.clone()),
                };
                let name = node.and_then(|n| name(&n)).unwrap_or_default();
                Ok(Value::String(name))
            }
            CoreFunction::StartsWith(str1, str2) => {
                let s1 = str1.evaluate(context)?.convert_to_string();
                let s2 = str2.evaluate(context)?.convert_to_string();
                Ok(Value::Boolean(s1.starts_with(&s2)))
            }
            CoreFunction::Contains(str1, str2) => {
                let s1 = str1.evaluate(context)?.convert_to_string();
                let s2 = str2.evaluate(context)?.convert_to_string();
                Ok(Value::Boolean(s1.contains(&s2)))
            }
            CoreFunction::SubstringBefore(str1, str2) => {
                let s1 = str1.evaluate(context)?.convert_to_string();
                let s2 = str2.evaluate(context)?.convert_to_string();
                Ok(Value::String(substring_before(&s1, &s2)))
            }
            CoreFunction::SubstringAfter(str1, str2) => {
                let s1 = str1.evaluate(context)?.convert_to_string();
                let s2 = str2.evaluate(context)?.convert_to_string();
                Ok(Value::String(substring_after(&s1, &s2)))
            }
            CoreFunction::Substring(source_expression, start, length) => {
                let source = source_expression.evaluate(context)?.convert_to_string();
                let start_num = start.evaluate(context)?.convert_to_number();
                let result = if let Some(length_expression) = length {
                    let length = length_expression.evaluate(context)?.convert_to_number();
                    substring(&source, start_num, Some(length))
                } else {
                    substring(&source, start_num, None)
                };
                Ok(Value::String(result))
            }
            CoreFunction::StringLength(expr_opt) => {
                let string = match expr_opt {
                    Some(expr) => expr.evaluate(context)?.convert_to_string(),
                    None => context.context_node.text_content(),
                };
                Ok(Value::Number(string.chars().count() as f64))
            }
            CoreFunction::NormalizeSpace(expr_opt) => {
                let string = match expr_opt {
                    Some(expr) => expr.evaluate(context)?.convert_to_string(),
                    None => context.context_node.text_content(),
                };

                Ok(Value::String(normalize_space(&string)))
            }
            CoreFunction::Translate(str1, str2, str3) => {
                let string = str1.evaluate(context)?.convert_to_string();
                let from = str2.evaluate(context)?.convert_to_string();
                let to = str3.evaluate(context)?.convert_to_string();
                Ok(Value::String(translate(&string, &from, &to)))
            }
            CoreFunction::Number(expr_opt) => {
                let val = match expr_opt {
                    Some(expr) => expr.evaluate(context)?,
                    None => Value::String(context.context_node.text_content()),
                };
                Ok(Value::Number(val.convert_to_number()))
            }
            CoreFunction::Sum(expr) => {
                // Lenient like Chrome: `sum(1)` sums the empty node-set (0).
                let nodes = lenient_nodeset(expr.evaluate(context)?);
                // Explicit fold from +0.0: Iterator::sum starts at -0.0, and
                // Chrome's sum of an empty node-set is positive zero.
                let sum = nodes
                    .iter()
                    .map(|node| parse_number_from_string(&node.text_content()))
                    .fold(0.0, |acc, value| acc + value);
                Ok(Value::Number(sum))
            }
            CoreFunction::Floor(expr) => {
                let num = expr.evaluate(context)?.convert_to_number();
                Ok(Value::Number(num.floor()))
            }
            CoreFunction::Ceiling(expr) => {
                let num = expr.evaluate(context)?.convert_to_number();
                Ok(Value::Number(num.ceil()))
            }
            CoreFunction::Round(expr) => {
                let num = expr.evaluate(context)?.convert_to_number();
                Ok(Value::Number(xpath_round(num)))
            }
            CoreFunction::Boolean(expr) => {
                Ok(Value::Boolean(expr.evaluate(context)?.convert_to_boolean()))
            }
            CoreFunction::Not(expr) => Ok(Value::Boolean(
                !expr.evaluate(context)?.convert_to_boolean(),
            )),
            CoreFunction::True => Ok(Value::Boolean(true)),
            CoreFunction::False => Ok(Value::Boolean(false)),
            CoreFunction::Lang(expr) => {
                let context_lang = context.context_node.language();
                let lang = expr.evaluate(context)?.convert_to_string();
                Ok(Value::Boolean(lang_matches(context_lang.as_deref(), &lang)))
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::{lang_matches, substring, substring_after, substring_before};
    use crate::functions::{normalize_space, translate};

    #[test]
    fn test_substring_before() {
        assert_eq!(substring_before("hello world", "world"), "hello ");
        assert_eq!(substring_before("prefix:name", ":"), "prefix");
        assert_eq!(substring_before("no-separator", "xyz"), "");
        assert_eq!(substring_before("", "anything"), "");
        assert_eq!(substring_before("multiple:colons:here", ":"), "multiple");
        assert_eq!(substring_before("start-match-test", "start"), "");
    }

    #[test]
    fn test_substring_after() {
        assert_eq!(substring_after("hello world", "hello "), "world");
        assert_eq!(substring_after("prefix:name", ":"), "name");
        assert_eq!(substring_after("no-separator", "xyz"), "");
        assert_eq!(substring_after("", "anything"), "");
        assert_eq!(substring_after("multiple:colons:here", ":"), "colons:here");
        assert_eq!(substring_after("test-end-match", "match"), "");
    }

    #[test]
    fn test_substring() {
        // XPath 1.0: positions are 1-based; character p is included when
        // round(start) <= p < round(start) + round(length).
        assert_eq!(substring("12345", 1.5, Some(2.6)), "234");
        assert_eq!(substring("12345", 0.0, Some(3.0)), "12");
        assert_eq!(substring("12345", 0.0, None), "12345");
        assert_eq!(substring("12345", 2.0, None), "2345");
        assert_eq!(substring("12345", 2.0, Some(3.0)), "234");
        assert_eq!(substring("12345", -1.0, None), "12345");
        assert_eq!(substring("12345", 5.0, Some(2.0)), "5");
        assert_eq!(substring("12345", 6.0, None), "");
        assert_eq!(substring("hello", 1.0, Some(3.0)), "hel");
        assert_eq!(substring("hello", -5.0, Some(2.0)), "");
        assert_eq!(substring("hello", 2.0, Some(10.0)), "ello");
        assert_eq!(substring("", 0.0, Some(5.0)), "");
        assert_eq!(substring("hello", 0.0, Some(0.0)), "");
        assert_eq!(substring("hello", 0.0, Some(-5.0)), "");
        // IEEE edge cases straight from the spec/Chrome-truth
        assert_eq!(substring("12345", f64::NAN, None), "");
        assert_eq!(substring("12345", 1.0, Some(f64::NAN)), "");
        assert_eq!(
            substring("12345", f64::NEG_INFINITY, Some(f64::INFINITY)),
            ""
        );
        assert_eq!(substring("12345", -42.0, Some(f64::INFINITY)), "12345");
        assert_eq!(substring("12345", f64::NEG_INFINITY, None), "12345");
    }

    #[test]
    fn test_substring_with_out_of_bounds_index() {
        assert_eq!(substring("Servo", 42.0, None), "");
    }

    #[test]
    fn test_substring_with_multi_byte_characters() {
        assert_eq!(substring("🦞🦞🦞", 2.0, None), "🦞🦞");
    }

    #[test]
    fn test_lang_matches() {
        assert!(lang_matches(Some("en"), "en"));
        assert!(lang_matches(Some("EN"), "en"));
        assert!(lang_matches(Some("en"), "EN"));
        assert!(lang_matches(Some("en-US"), "en"));
        assert!(lang_matches(Some("en-GB"), "en"));

        assert!(!lang_matches(Some("eng"), "en"));
        assert!(!lang_matches(Some("fr"), "en"));
        assert!(!lang_matches(Some("fr-en"), "en"));
        assert!(!lang_matches(None, "en"));
        // Multibyte UTF-8 target: byte len != char count.
        assert!(lang_matches(Some("中-CN"), "中"));
        assert!(!lang_matches(Some("中文"), "中"));
    }

    #[test]
    fn test_normalize_space() {
        assert_eq!(normalize_space(" "), "");
        assert_eq!(normalize_space("\n\t\r "), "");
        assert_eq!(normalize_space("no-space"), "no-space");
        assert_eq!(normalize_space("one space"), "one space");
        assert_eq!(normalize_space("more    whitespace"), "more whitespace");
        assert_eq!(
            normalize_space("  \t leading  and trailing\n"),
            "leading and trailing"
        );
    }

    #[test]
    fn test_translate() {
        assert_eq!(translate("", "", ""), "");
        assert_eq!(translate("", "abc", ""), "");
        assert_eq!(translate("abcd", "abc", ""), "d");
        assert_eq!(translate("abcd", "abc", "cba"), "cbad");
        assert_eq!(translate("abc", "", "abc"), "abc");
    }

    #[test]
    fn test_translate_with_multi_byte_characters() {
        assert_eq!(translate("a🦞b😐c🦞d", "😐c", "🤨🤖"), "a🦞b🤨🤖🦞d");
    }
}
