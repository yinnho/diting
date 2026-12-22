//! CSS Selectors Level 4 `:lang()` parsing, HTML §3.2.6.2 element language
//! resolution (shadow-including ancestor walk + `<meta http-equiv="Content-Language">`),
//! and RFC 4647 §3.3.2 extended language range filtering.

use diting_html5ever::ns;
use diting_selectors::parser::SelectorParseErrorKind;

use crate::tree::{DomTree, NodeData, NodeId};

/// Parse the argument list inside `:lang( <ident> | <string> )#`.
pub(crate) fn parse_lang_ranges(
    parser: &mut diting_cssparser::Parser<'_>,
) -> Result<Vec<String>, diting_cssparser::ParseError<SelectorParseErrorKind>> {
    let ranges = parser.parse_comma_separated(|p| {
        let tok = p.expect_ident_or_string().map_err(|_| {
            diting_cssparser::ParseError::custom(
                SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
            )
        })?;
        Ok(tok.as_ref().to_string())
    })?;
    if ranges.is_empty() {
        return Err(diting_cssparser::ParseError::custom(
            SelectorParseErrorKind::UnsupportedPseudoClassOrElement,
        ));
    }
    Ok(ranges)
}

pub(crate) fn write_lang_css<W: std::fmt::Write>(
    ranges: &[String],
    dest: &mut W,
) -> std::fmt::Result {
    dest.write_str(":lang(")?;
    for (idx, r) in ranges.iter().enumerate() {
        if idx > 0 {
            dest.write_str(", ")?;
        }
        diting_cssparser::serialize_identifier(r, dest)?;
    }
    dest.write_str(")")
}

/// Extract an element's own language attribute value per HTML §3.2.6.2:
/// - `xml:lang` in the XML namespace applies to ALL elements and takes
///   precedence over unnamespaced `lang`.
/// - Unnamespaced `lang` applies ONLY to elements in the HTML namespace.
///
/// Returns `Some("")` when explicitly empty (which resets language to unknown
/// and stops ancestor / `<meta>` fallback), or `None` when absent.
fn own_lang_attr(tree: &DomTree, nid: NodeId) -> Option<String> {
    tree.with_node(nid, |node| {
        let NodeData::Element { name, attrs, .. } = &node.data else {
            return None;
        };
        if let Some(a) = attrs
            .iter()
            .find(|a| a.name.ns == ns!(xml) && &*a.name.local == "lang")
        {
            return Some(a.value.clone());
        }
        if name.ns == ns!(html) {
            if let Some(a) = attrs
                .iter()
                .find(|a| a.name.ns == ns!() && &*a.name.local == "lang")
            {
                return Some(a.value.clone());
            }
        }
        None
    })
    .flatten()
}

/// HTML §4.2.5.3 pragma-set default language from the first valid
/// `<meta http-equiv="Content-Language" content="...">` in tree order.
/// Comma-containing values are ignored per spec; leading/trailing ASCII
/// whitespace is stripped and only the first non-whitespace token is taken.
fn meta_content_language(tree: &DomTree) -> Option<String> {
    let doc = tree.document();
    let mut found: Option<String> = None;
    for nid in tree.descendants(doc) {
        let hit = tree
            .with_node(nid, |node| {
                let NodeData::Element { name, attrs, .. } = &node.data else {
                    return None;
                };
                if name.ns != ns!(html) || &*name.local != "meta" {
                    return None;
                }
                let is_cl = attrs.iter().any(|a| {
                    a.name.ns == ns!()
                        && &*a.name.local == "http-equiv"
                        && a.value.eq_ignore_ascii_case("content-language")
                });
                if !is_cl {
                    return None;
                }
                let content = attrs
                    .iter()
                    .find(|a| a.name.ns == ns!() && &*a.name.local == "content")?
                    .value
                    .as_str();
                if content.contains(',') {
                    return None;
                }
                let trimmed = content.trim_start_matches(['\t', '\n', '\x0C', '\r', ' ']);
                let token: String = trimmed
                    .chars()
                    .take_while(|c| !matches!(c, '\t' | '\n' | '\x0C' | '\r' | ' '))
                    .collect();
                if token.is_empty() {
                    None
                } else {
                    Some(token)
                }
            })
            .flatten();
        if hit.is_some() {
            found = hit;
            break;
        }
    }
    found
}

/// Resolve an element's language per HTML §3.2.6.2 by walking shadow-including
/// ancestors (parent -> if ShadowRoot, its host -> parent ...), stopping on
/// explicit empty `lang=""`, and falling back to `<meta http-equiv="Content-Language">`
/// only when connected to the document.
pub(crate) fn resolve_element_language(tree: &DomTree, node_id: NodeId) -> Option<String> {
    let doc = tree.document();
    let mut cur = Some(node_id);
    let mut reached_doc = false;
    let mut hops = 0usize;
    while let Some(id) = cur {
        if hops > 4096 {
            break;
        }
        hops += 1;
        if id == doc {
            reached_doc = true;
            break;
        }
        if let Some(val) = own_lang_attr(tree, id) {
            if val.is_empty() {
                return None;
            }
            return Some(val);
        }
        cur = tree
            .with_node(id, |n| n.parent)
            .flatten()
            .or_else(|| tree.shadow_host(id));
    }
    if reached_doc {
        meta_content_language(tree)
    } else {
        None
    }
}

/// RFC 4647 §3.3.2 extended language range matching (case-insensitive, `*`
/// wildcards, `-` subtag boundaries, singleton subtag barrier).
pub(crate) fn rfc4647_extended_match(elem_lang: &str, range: &str) -> bool {
    if elem_lang.is_empty() || range.is_empty() {
        return false;
    }
    let r_subs: Vec<String> = range.split('-').map(|s| s.to_ascii_lowercase()).collect();
    let l_subs: Vec<String> = elem_lang
        .split('-')
        .map(|s| s.to_ascii_lowercase())
        .collect();
    if r_subs.iter().any(|s| s.is_empty()) || l_subs.iter().any(|s| s.is_empty() || s.len() > 8) {
        return false;
    }
    if r_subs[0] != "*" && r_subs[0] != l_subs[0] {
        return false;
    }
    let mut ri = 1usize;
    let mut li = 1usize;
    while ri < r_subs.len() {
        if r_subs[ri] == "*" {
            ri += 1;
            continue;
        }
        if li >= l_subs.len() {
            return false;
        }
        if r_subs[ri] == l_subs[li] {
            ri += 1;
            li += 1;
            continue;
        }
        if l_subs[li].len() == 1 {
            return false;
        }
        li += 1;
    }
    true
}

/// Match `:lang(r1, r2, ...)` against `node_id`.
pub(crate) fn matches_lang_pseudo(tree: &DomTree, node_id: NodeId, ranges: &[String]) -> bool {
    let Some(elem_lang) = resolve_element_language(tree, node_id) else {
        return false;
    };
    ranges.iter().any(|r| rfc4647_extended_match(&elem_lang, r))
}
