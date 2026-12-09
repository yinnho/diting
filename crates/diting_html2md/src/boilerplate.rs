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

#[derive(Clone, Copy, Default)]
struct Stats {
    text: usize,
    link: usize,
    code: bool,
    math: bool,
}

struct Frame<'a, N> {
    node: N,
    tag: &'a str,
    in_link: bool,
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
    let mut stack: Vec<Frame<'_, D::NodeId>> = vec![Frame {
        node: root,
        tag: "",
        in_link: false,
        kids: dom.children(root).collect::<Vec<_>>().into_iter(),
        stats: Stats::default(),
    }];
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
        let in_link = frame.in_link;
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
                let in_article = stack.iter().any(|f| matches!(f.tag, "article" | "main"));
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
                let stats = Stats {
                    code: matches!(tag, "pre" | "code"),
                    math: crate::mathml::is_math_element(tag),
                    ..Stats::default()
                };
                stack.push(Frame {
                    node: child,
                    tag,
                    in_link: in_link || tag == "a",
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
    let mut work = vec![main_root.unwrap_or(root)];
    while let Some(id) = work.pop() {
        for child in dom.children(id) {
            let NodeKind::Element(tag) = dom.node_kind(child) else {
                continue;
            };
            if pruned.contains(&child) {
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
            work.push(child);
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

    pub fn is_identity(&self) -> bool {
        self.hidden.is_empty()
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

/// Convert the main-content view of `root`: landmark chrome, off-main
/// siblings and link-dense blocks are hidden. Falls back to the full tree when
/// pruning would leave under 200 characters or under 20% of the full text.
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
    let pruned = converter.convert(&Pruned::new(dom, hidden), root);
    let pruned_len = pruned.trim().chars().count();
    if pruned_len >= 200 {
        let full = converter.convert(dom, root);
        if full.trim().is_empty() || pruned_len * 5 >= full.trim().chars().count() {
            return pruned;
        }
        return full;
    }
    converter.convert(dom, root)
}
