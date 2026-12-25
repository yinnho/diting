//! Structural (class-name free) main-content pruning over any [`Dom`].
//!
//! The pass keeps a sole `<main>` / `[role=main]` / `<article>` subtree when
//! it carries real prose, drops HTML5 / WAI-ARIA landmark chrome, and removes
//! link-dense containers (menus, tag clouds, "related" lists) whose text is
//! almost entirely anchor text. It never edits the DOM: [`Pruned`] is a view
//! that hides the selected nodes.

use std::collections::{HashMap, HashSet};
use std::hash::Hash;

use crate::{Dom, NodeKind};

/// A container is link-dense when at least this share of its visible text is
/// anchor text and it carries little prose.
const LINK_DENSE_PERCENT: usize = 40;
const LINK_DENSE_MAX_FREE_CHARS: usize = 600;
const MAIN_MIN_CHARS: usize = 200;
const MAX_BOILERPLATE_DEPTH: usize = 1024;
const MAX_BOILERPLATE_NODES: usize = 250_000;

#[derive(Clone, Copy, Default)]
struct Stats {
    text: usize,
    link: usize,
    code: bool,
    math: bool,
}

struct Frame<N> {
    node: N,
    in_link: bool,
    in_article: bool,
    kids: std::vec::IntoIter<N>,
    stats: Stats,
}

fn is_chrome_landmark<D: Dom + ?Sized>(
    dom: &D,
    node: D::NodeId,
    tag: &str,
    in_article: bool,
) -> bool {
    if matches!(tag, "nav" | "footer" | "aside") {
        return true;
    }
    if tag == "header" && !in_article {
        return true;
    }
    dom.attribute(node, "role").is_some_and(|role| {
        let role = role.trim();
        [
            "navigation",
            "banner",
            "contentinfo",
            "complementary",
            "search",
        ]
        .iter()
        .any(|r| role.eq_ignore_ascii_case(r))
    })
}

/// Select nodes to hide. `strip_chrome` additionally hides landmark chrome.
pub fn prune_boilerplate<D: Dom + ?Sized>(
    dom: &D,
    root: D::NodeId,
    strip_chrome: bool,
) -> HashSet<D::NodeId>
where
    D::NodeId: Hash + Eq,
{
    let mut pruned: HashSet<D::NodeId> = HashSet::new();
    let mut stats: HashMap<D::NodeId, Stats> = HashMap::new();
    let mut parent: HashMap<D::NodeId, D::NodeId> = HashMap::new();
    let mut mains: Vec<D::NodeId> = Vec::new();
    let mut articles: Vec<D::NodeId> = Vec::new();
    let mut stack: Vec<Frame<D::NodeId>> = vec![Frame {
        node: root,
        in_link: false,
        in_article: false,
        kids: dom.children(root).collect::<Vec<_>>().into_iter(),
        stats: Stats::default(),
    }];
    let mut visited = 0usize;
    while let Some(frame) = stack.last_mut() {
        let Some(child) = frame.kids.next() else {
            let done = stack.pop().expect("frame");
            stats.insert(done.node, done.stats);
            if let Some(up) = stack.last_mut() {
                up.stats.text += done.stats.text;
                up.stats.link += done.stats.link;
                up.stats.code |= done.stats.code;
                up.stats.math |= done.stats.math;
            }
            continue;
        };
        visited += 1;
        if visited > MAX_BOILERPLATE_NODES {
            continue;
        }
        let in_link = frame.in_link;
        let in_article = frame.in_article;
        match dom.node_kind(child) {
            NodeKind::Text(text) => {
                let n = text.chars().filter(|c| !c.is_whitespace()).count();
                frame.stats.text += n;
                if in_link {
                    frame.stats.link += n;
                }
            }
            NodeKind::Element(tag) => {
                if crate::visibility::is_hidden_aria_dialog(dom, child) {
                    pruned.insert(child);
                    continue;
                }
                if strip_chrome && is_chrome_landmark(dom, child, tag, in_article) {
                    pruned.insert(child);
                    continue;
                }
                if tag == "main"
                    || dom
                        .attribute(child, "role")
                        .is_some_and(|r| r.trim().eq_ignore_ascii_case("main"))
                {
                    mains.push(child);
                } else if tag == "article" {
                    articles.push(child);
                }
                parent.insert(child, stack.last().expect("frame").node);
                if stack.len() >= MAX_BOILERPLATE_DEPTH {
                    continue;
                }
                let stats = Stats {
                    code: matches!(tag, "pre" | "code"),
                    math: crate::mathml::is_math_element(tag),
                    ..Stats::default()
                };
                stack.push(Frame {
                    node: child,
                    in_link: in_link || tag == "a",
                    in_article: in_article || matches!(tag, "article" | "main"),
                    kids: dom.children(child).collect::<Vec<_>>().into_iter(),
                    stats,
                });
            }
            NodeKind::Document | NodeKind::Other => {}
        }
    }
    let root_text = stats.get(&root).map_or(0, |s| s.text);
    let candidate = if mains.len() == 1 {
        mains.first().copied()
    } else if mains.is_empty() && articles.len() == 1 {
        articles.first().copied()
    } else {
        None
    };
    let main_root = candidate.filter(|id| {
        let s = stats.get(id).copied().unwrap_or_default();
        s.text >= MAIN_MIN_CHARS && s.text * 10 >= root_text
    });
    if let Some(main_id) = main_root {
        // Hide every sibling along the ancestor chain of the main root.
        let mut cur = main_id;
        while let Some(&up) = parent.get(&cur) {
            for sib in dom.children(up) {
                if sib != cur && !matches!(dom.node_kind(sib), NodeKind::Other | NodeKind::Document)
                {
                    pruned.insert(sib);
                }
            }
            cur = up;
        }
    }
    if root_text >= MAIN_MIN_CHARS {
        let mut work = vec![(main_root.unwrap_or(root), 0usize)];
        let mut work_steps = 0usize;
        while let Some((id, depth)) = work.pop() {
            if depth >= MAX_BOILERPLATE_DEPTH {
                continue;
            }
            for child in dom.children(id) {
                work_steps += 1;
                if work_steps > MAX_BOILERPLATE_NODES {
                    break;
                }
                let NodeKind::Element(tag) = dom.node_kind(child) else {
                    continue;
                };
                if pruned.contains(&child) || tag == "a" {
                    continue;
                }
                let s = stats.get(&child).copied().unwrap_or_default();
                let candidate = matches!(
                    tag,
                    "div"
                        | "ul"
                        | "ol"
                        | "section"
                        | "dl"
                        | "p"
                        | "span"
                        | "table"
                        | "center"
                        | "form"
                        | "li"
                );
                if candidate && s.text > 0 && !s.code && !s.math {
                    let free = s.text - s.link;
                    let dense = s.link * 100 >= s.text * LINK_DENSE_PERCENT;
                    let list_like = matches!(tag, "ul" | "ol") && dense && s.text >= 20;
                    // Large link-directory / navbox tables (>= 60% anchor text) are
                    // navigation indexes rather than prose data tables.
                    let link_table = tag == "table" && s.link * 100 >= s.text * 60 && s.text >= 100;
                    if (dense && free < LINK_DENSE_MAX_FREE_CHARS && s.text >= 12)
                        || list_like
                        || link_table
                    {
                        pruned.insert(child);
                        continue;
                    }
                }
                work.push((child, depth + 1));
            }
        }
    }
    pruned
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
        return pruned_len >= 40 && (pruned_len * 10 >= full_len || full_len <= 1000);
    }
    (pruned_len >= 200 && pruned_len * 5 >= full_len)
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
                // Text characters plus worst-case backslash escaping.
                upper = upper.saturating_add(text.chars().count().saturating_mul(2));
            }
            NodeKind::Element(tag) => {
                if matches!(tag, "script" | "style" | "noscript" | "template" | "head") {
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
                        upper = upper.saturating_add(v.chars().count().saturating_mul(2));
                    }
                }
                if let Some(cv) = dom.control_value(node) {
                    upper = upper.saturating_add(cv.chars().count().saturating_mul(2));
                }
                if matches!(tag, "td" | "th") {
                    for span_attr in ["colspan", "rowspan"] {
                        if let Some(sv) = dom.attribute(node, span_attr) {
                            if let Ok(n) = sv.trim().parse::<usize>() {
                                if n > 2 {
                                    upper = upper.saturating_add(n.min(1000).saturating_mul(4));
                                }
                            }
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
    let hidden = prune_boilerplate(dom, root, true);
    if hidden.is_empty() {
        return converter.convert(dom, root);
    }
    let pruned_dom = Pruned::new(dom, hidden);
    let pruned = converter.convert(&pruned_dom, root);
    let pruned_len = pruned.trim().chars().count();
    if pruned_len == 0 {
        return converter.convert(dom, root);
    }
    let has_landmark = has_main_landmark(&pruned_dom, root);
    let full_upper = full_markdown_len_upper_bound(dom, root);
    if should_keep_pruned(pruned_len, full_upper, has_landmark) {
        return pruned;
    }
    let full = converter.convert(dom, root);
    let full_len = full.trim().chars().count();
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
