//! Structural (class-name free) main-content pruning over any [`Dom`].
//!
//! The pass keeps a sole `<main>` / `[role=main]` / `<article>` subtree when
//! it carries real prose, drops HTML5 / WAI-ARIA landmark chrome, and removes
//! link-dense containers (menus, tag clouds, "related" lists) whose text is
//! almost entirely anchor text. It never edits the DOM: [`Pruned`] is a view
//! that hides the selected nodes.

use std::collections::HashSet;
use std::hash::Hash;

use crate::main_content::{MAX_BOILERPLATE_DEPTH, MAX_BOILERPLATE_NODES};
use crate::{Dom, NodeKind};

/// Select nodes to hide. `strip_chrome` additionally hides landmark chrome.
pub fn prune_boilerplate<D: Dom + ?Sized>(
    dom: &D,
    root: D::NodeId,
    strip_chrome: bool,
) -> HashSet<D::NodeId>
where
    D::NodeId: Hash + Eq,
{
    crate::main_content::prune_structural(dom, root, strip_chrome)
}

/// A [`Dom`] view that hides a precomputed set of nodes.
pub struct Pruned<'a, D: Dom + ?Sized>
where
    D::NodeId: Hash + Eq,
{
    inner: &'a D,
    hidden: HashSet<D::NodeId>,
}

impl<'a, D: Dom + ?Sized> Pruned<'a, D>
where
    D::NodeId: Hash + Eq,
{
    pub fn new(inner: &'a D, hidden: HashSet<D::NodeId>) -> Self {
        Self { inner, hidden }
    }
}

impl<D: Dom + ?Sized> Dom for Pruned<'_, D>
where
    D::NodeId: Hash + Eq,
{
    type NodeId = D::NodeId;

    fn node_kind(&self, node: Self::NodeId) -> NodeKind<'_> {
        if self.hidden.contains(&node) {
            NodeKind::Other
        } else {
            self.inner.node_kind(node)
        }
    }

    fn first_child(&self, node: Self::NodeId) -> Option<Self::NodeId> {
        self.children(node).next()
    }

    fn next_sibling(&self, node: Self::NodeId) -> Option<Self::NodeId> {
        let mut next = self.inner.next_sibling(node);
        while let Some(n) = next {
            if !self.hidden.contains(&n) {
                return Some(n);
            }
            next = self.inner.next_sibling(n);
        }
        None
    }

    fn children(&self, node: Self::NodeId) -> impl Iterator<Item = Self::NodeId> {
        self.inner
            .children(node)
            .filter(|child| !self.hidden.contains(child))
    }

    fn attribute(&self, node: Self::NodeId, name: &str) -> Option<&str> {
        self.inner.attribute(node, name)
    }

    fn control_value(&self, node: Self::NodeId) -> Option<&str> {
        self.inner.control_value(node)
    }

    fn has_block_layout(&self, node: Self::NodeId) -> bool {
        self.inner.has_block_layout(node)
    }

    fn has_text_boundary(&self, node: Self::NodeId) -> bool {
        self.inner.has_text_boundary(node)
    }

    fn has_leading_text_boundary(&self, node: Self::NodeId) -> bool {
        self.inner.has_leading_text_boundary(node)
    }

    fn has_trailing_text_boundary(&self, node: Self::NodeId) -> bool {
        self.inner.has_trailing_text_boundary(node)
    }

    fn may_have_fragment_links(&self) -> bool {
        self.inner.may_have_fragment_links()
    }
}

const SUBSTANTIVE_LANDMARK_MIN_CHARS: usize = 60;

/// Whether `root` contains an explicit HTML5/WAI-ARIA primary content landmark
/// (`<main>`, `<article>`, or `[role="main"]`) outside boilerplate containers
/// (`<aside>`, `<footer>`, `<nav>`, `<header>`) carrying substantive text
/// (`>= 60` non-whitespace chars — excluding empty or search-form-only `<main>`).
/// Single-pass `O(N)` iterative post-order DFS.
pub fn has_main_landmark<D: Dom + ?Sized>(dom: &D, root: D::NodeId) -> bool {
    // Frame: `(node, is_landmark, exited)` — post-order accumulation avoids
    // quadratic re-traversal when pages contain many `<article>` cards.
    let mut stack: Vec<(D::NodeId, bool, bool)> = vec![(root, false, false)];
    let mut text_counts: Vec<usize> = vec![0];
    let mut visited = 0usize;
    while let Some((node, is_landmark, exited)) = stack.pop() {
        if exited {
            let sub = text_counts.pop().unwrap_or(0);
            if is_landmark && sub >= SUBSTANTIVE_LANDMARK_MIN_CHARS {
                return true;
            }
            if let Some(parent_cnt) = text_counts.last_mut() {
                *parent_cnt = parent_cnt.saturating_add(sub);
            }
            continue;
        }
        visited += 1;
        if visited > MAX_BOILERPLATE_NODES {
            break;
        }
        match dom.node_kind(node) {
            NodeKind::Text(t) => {
                if let Some(cur) = text_counts.last_mut() {
                    *cur = cur.saturating_add(t.chars().filter(|c| !c.is_whitespace()).count());
                }
            }
            NodeKind::Element(tag) => {
                // Never treat sidebar/footer/nav/header cards as primary main landmarks.
                if matches!(tag, "aside" | "footer" | "nav" | "header") {
                    continue;
                }
                let lm = matches!(tag, "main" | "article")
                    || dom
                        .attribute(node, "role")
                        .is_some_and(|r| r.trim().eq_ignore_ascii_case("main"));
                stack.push((node, lm, true));
                text_counts.push(0);
                for child in dom.children(node) {
                    stack.push((child, false, false));
                }
            }
            NodeKind::Document => {
                stack.push((node, false, true));
                text_counts.push(0);
                for child in dom.children(node) {
                    stack.push((child, false, false));
                }
            }
            NodeKind::Other => {}
        }
    }
    false
}

/// Decide whether pruned main-content output should be kept over the full
/// unpruned tree. Strictly monotonic in `pruned_len` for every `(full_len,
/// has_landmark)` so shrinking pruned output can never flip `false -> true`.
///
/// Keeps pruned output when:
/// - with a substantive pruned `<main>`/`<article>`/`[role="main"]` landmark:
///   `pruned_len >= 40` and either `pruned_len >= 10%` of `full_len` or the
///   page is short (`full_len <= 1000`);
/// - without a landmark: `pruned_len >= 200 && pruned_len >= 20%` of `full_len`,
///   or on a short page `pruned_len >= 40 && pruned_len >= 50%` of `full_len`.
pub fn should_keep_pruned(pruned_len: usize, full_len: usize, has_landmark: bool) -> bool {
    if pruned_len == 0 {
        return false;
    }
    if full_len == 0 {
        return true;
    }
    if has_landmark {
        return pruned_len >= 40
            && (pruned_len >= 400 || pruned_len * 10 >= full_len || full_len <= 1000);
    }
    pruned_len >= 600
        || (pruned_len >= 200 && pruned_len * 5 >= full_len)
        || (pruned_len >= 40 && pruned_len * 2 >= full_len)
}

/// Cheap, conservative upper bound on the character count of full-tree
/// Markdown conversion. Because [`should_keep_pruned`] is monotonically
/// non-increasing in `full_len`, if `should_keep_pruned(pruned_len, upper,
/// has_landmark)` is already `true` we are guaranteed the full conversion
/// would keep `pruned` and can skip running `converter.convert` a second time.
pub fn full_markdown_len_upper_bound<D: Dom + ?Sized>(dom: &D, root: D::NodeId) -> usize {
    let mut stack: Vec<(D::NodeId, usize)> = vec![(root, 0)];
    let mut visited = 0usize;
    let mut upper = 0usize;
    while let Some((node, depth)) = stack.pop() {
        visited += 1;
        if visited > MAX_BOILERPLATE_NODES {
            return usize::MAX / 16;
        }
        match dom.node_kind(node) {
            NodeKind::Text(text) => {
                // Text characters (2.5× weighted for CJK) plus worst-case backslash escaping.
                upper = upper
                    .saturating_add(crate::main_content::weighted_char_len(text).saturating_mul(2));
            }
            NodeKind::Element(tag) => {
                if matches!(
                    tag,
                    "script" | "style" | "noscript" | "noframes" | "template" | "head"
                ) {
                    continue;
                }
                // Generous syntax overhead per element (brackets, pipes, headings,
                // fences, list markers) + any link/media/form/ARIA attributes.
                upper = upper.saturating_add(24);
                for attr in [
                    "href",
                    "src",
                    "alt",
                    "title",
                    "srcset",
                    "data-srcset",
                    "data-src",
                    "data-lazy-src",
                    "data-original",
                    "poster",
                    "aria-label",
                    "value",
                ] {
                    if let Some(v) = dom.attribute(node, attr) {
                        upper = upper.saturating_add(
                            crate::main_content::weighted_char_len(v).saturating_mul(2),
                        );
                    }
                }
                if let Some(cv) = dom.control_value(node) {
                    upper = upper.saturating_add(
                        crate::main_content::weighted_char_len(cv).saturating_mul(2),
                    );
                }
                if matches!(tag, "td" | "th") {
                    for span_attr in ["colspan", "rowspan"] {
                        if let Some(sv) = dom.attribute(node, span_attr)
                            && let Ok(n) = sv.trim().parse::<usize>()
                            && n > 2
                        {
                            upper = upper.saturating_add(n.min(1000).saturating_mul(4));
                        }
                    }
                }
                if depth >= MAX_BOILERPLATE_DEPTH {
                    if dom.children(node).next().is_some() {
                        return usize::MAX / 16;
                    }
                } else {
                    for child in dom.children(node) {
                        stack.push((child, depth + 1));
                    }
                }
            }
            NodeKind::Document => {
                if depth >= MAX_BOILERPLATE_DEPTH {
                    if dom.children(node).next().is_some() {
                        return usize::MAX / 16;
                    }
                } else {
                    for child in dom.children(node) {
                        stack.push((child, depth + 1));
                    }
                }
            }
            NodeKind::Other => {}
        }
    }
    upper
}

/// Convert the main-content view of `root`: landmark chrome, off-main
/// siblings and link-dense blocks are hidden. Falls back to the full tree when
/// pruning would drop too much of the document (see [`should_keep_pruned`]).
pub fn convert_main_content<D: Dom + ?Sized>(
    converter: &crate::Converter,
    dom: &D,
    root: D::NodeId,
) -> String
where
    D::NodeId: Hash + Eq,
{
    let (hidden, summary) = crate::main_content::prune_structural_with_summary(dom, root, true);
    if hidden.is_empty() {
        return converter.convert_reader(dom, root);
    }
    let pruned_dom = Pruned::new(dom, hidden);
    let pruned = converter.convert_reader(&pruned_dom, root);
    let pruned_len = crate::main_content::weighted_char_len(pruned.trim());
    if pruned_len == 0 {
        return converter.convert_reader(dom, root);
    }
    if summary.has_substantive_retention(pruned_len) {
        return pruned;
    }
    let has_landmark = has_main_landmark(&pruned_dom, root);
    let full_upper = full_markdown_len_upper_bound(dom, root);
    if should_keep_pruned(pruned_len, full_upper, has_landmark) {
        return pruned;
    }
    let full = converter.convert_reader(dom, root);
    let full_len = crate::main_content::weighted_char_len(full.trim());
    if should_keep_pruned(pruned_len, full_len, has_landmark) {
        pruned
    } else {
        full
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DeepChainDom {
        depth: usize,
    }

    impl Dom for DeepChainDom {
        type NodeId = usize;

        fn node_kind(&self, node: usize) -> NodeKind<'_> {
            if node == 0 {
                NodeKind::Document
            } else if node == 1 {
                NodeKind::Element("article")
            } else if node == 2 {
                NodeKind::Element("header")
            } else if node <= self.depth {
                NodeKind::Element("div")
            } else {
                NodeKind::Text("hello")
            }
        }

        fn first_child(&self, node: usize) -> Option<usize> {
            if node <= self.depth {
                Some(node + 1)
            } else {
                None
            }
        }

        fn next_sibling(&self, _node: usize) -> Option<usize> {
            None
        }

        fn attribute(&self, _node: usize, _name: &str) -> Option<&str> {
            None
        }
    }

    #[test]
    fn round59_deep_nesting_stays_bounded_and_preserves_article_headers() {
        let dom = DeepChainDom { depth: 2000 };
        let pruned = prune_boilerplate(&dom, 0, true);
        // Header inside <article> must NOT be pruned as top-level site chrome.
        assert!(!pruned.contains(&2));
    }

    #[test]
    fn wave_s_p1_21_should_keep_pruned_is_strictly_monotonic() {
        for has_landmark in [false, true] {
            for full_len in [0usize, 50, 100, 500, 1000, 1500, 5000, 10_000] {
                let mut seen_true = false;
                for pruned_len in 0..=full_len.min(3000) {
                    let keep = should_keep_pruned(pruned_len, full_len, has_landmark);
                    if seen_true {
                        assert!(
                            keep,
                            "non-monotonic cliff: full={full_len} landmark={has_landmark} flipped true->false at pruned={pruned_len}"
                        );
                    }
                    if keep {
                        seen_true = true;
                    }
                }
            }
        }
        // Specific regression: 199 chars out of 10,000 must NOT be kept even with landmark.
        assert!(!should_keep_pruned(199, 10_000, true));
        assert!(!should_keep_pruned(45, 10_000, true));
        assert!(should_keep_pruned(1500, 10_000, true));
    }
}
