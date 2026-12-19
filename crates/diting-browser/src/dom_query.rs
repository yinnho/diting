//! Thin ergonomic helpers over [`diting::diting_dom::DomTree`] for the
//! product crate's static HTML query sites (search parsers, Markdown adapter,
//! media/iframe/resource collectors).

use std::collections::HashSet;

pub(crate) use diting::diting_dom::{DomTree, NodeData, NodeId};

const MAX_SELECTOR_BYTES: usize = 4096;
const MAX_SELECTOR_COMPONENTS: usize = 64;
const MAX_SELECTOR_LIST_LEN: usize = 256;

/// Parse a raw HTML document without running the declarative shadow-DOM upgrade
/// walk (matching static document scraping semantics).
pub(crate) fn parse_html(html: &str) -> DomTree {
    diting::diting_dom::parse_html_with_options(html, true, false)
}

pub(crate) fn attr(tree: &DomTree, id: NodeId, name: &str) -> Option<String> {
    tree.with_node(id, |n| n.get_attribute(name).map(str::to_string))
        .flatten()
}

#[cfg(feature = "screenshot")]
pub(crate) fn tag_name(tree: &DomTree, id: NodeId) -> Option<String> {
    tree.with_node(id, |n| n.as_element().map(|q| q.local.to_string()))
        .flatten()
}

pub(crate) fn has_any_class(tree: &DomTree, id: NodeId, targets: &[&str]) -> bool {
    tree.with_node(id, |n| {
        n.get_attribute("class")
            .is_some_and(|cls| cls.split_ascii_whitespace().any(|c| targets.contains(&c)))
    })
    .unwrap_or(false)
}

/// Concatenate descendant text nodes separated by `sep` (preserves element
/// boundaries when `sep` is `" "`, matching `el.text().collect::<Vec<_>>().join(" ")`).
pub(crate) fn text_joined(tree: &DomTree, id: NodeId, sep: &str) -> String {
    let mut out = String::new();
    let mut first = true;
    for desc in tree.descendants_iter(id) {
        let _ = tree.with_node(desc, |n| {
            if let NodeData::Text { contents } = &n.data {
                if !first {
                    out.push_str(sep);
                }
                first = false;
                out.push_str(contents);
            }
        });
    }
    out
}

fn selector_within_limits(selector: &str) -> bool {
    if selector.len() > MAX_SELECTOR_BYTES {
        return false;
    }
    let list = diting::diting_dom::split_top_level_commas(selector);
    if list.is_empty() || list.len() > MAX_SELECTOR_LIST_LEN {
        return false;
    }
    list.iter().all(|part| {
        part.split(|c: char| c.is_ascii_whitespace() || matches!(c, '>' | '+' | '~'))
            .filter(|t| !t.is_empty())
            .count()
            <= MAX_SELECTOR_COMPONENTS
    })
}

/// Extract outer HTML of elements matching `selector` with ancestor/descendant
/// deduplication and a hard cumulative byte budget (`max_bytes`), preventing
/// $O(N^2)$ serialization OOM on `*` / `div` over deeply nested documents.
pub(crate) fn extract_selector_html_bounded(
    html: &str,
    selector: &str,
    max_bytes: usize,
) -> String {
    if !selector_within_limits(selector) {
        return String::new();
    }
    let doc = parse_html(html);
    let Ok(matches) = doc.query_selector_all(selector) else {
        return String::new();
    };
    let mut out = String::new();
    let mut matched_ids: HashSet<NodeId> = HashSet::new();
    for id in matches {
        if doc.ancestors(id).iter().any(|a| matched_ids.contains(a)) {
            continue;
        }
        matched_ids.insert(id);
        let chunk = doc.outer_html(id);
        let sep_len = usize::from(!out.is_empty());
        let remaining = max_bytes.saturating_sub(out.len());
        if remaining <= sep_len {
            break;
        }
        if sep_len > 0 {
            out.push('\n');
        }
        let budget = remaining - sep_len;
        if chunk.len() <= budget {
            out.push_str(&chunk);
        } else {
            let mut cut = budget;
            while cut > 0 && !chunk.is_char_boundary(cut) {
                cut -= 1;
            }
            out.push_str(&chunk[..cut]);
            break;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_extract_deduplicates_nested_matches_and_caps_bytes() {
        let huge_sel = format!("div{}", " > div".repeat(100));
        assert!(!selector_within_limits(&huge_sel));
        let long_sel = format!("div.{}", "a".repeat(MAX_SELECTOR_BYTES + 10));
        assert!(!selector_within_limits(&long_sel));

        let nested = format!("{}leaf{}", "<div>".repeat(200), "</div>".repeat(200));
        let extracted = extract_selector_html_bounded(&nested, "div", 1_000_000);
        assert_eq!(extracted.matches("leaf").count(), 1);
        let capped = extract_selector_html_bounded(&nested, "div", 64);
        assert!(capped.len() <= 64);
    }
}
