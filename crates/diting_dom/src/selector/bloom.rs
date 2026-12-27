//! Ancestor counting Bloom filter for [`DomTree::rule_match_sets`].
//!
//! `diting_selectors` already implements Servo's fast-reject ancestor filter
//! (`AncestorHashes` + `BloomFilter`), checking up to 4 hashed ancestor
//! tag/class/id/namespace/attribute tokens in O(1) before walking parent
//! pointers. Maintaining one incremental filter along the DFS probe walk means
//! runs of sibling elements (e.g. thousands of `<span>` tokens under `<code>`)
//! share the exact same parent filter with zero updates and reject non-matching
//! descendant rules without touching the DOM arena.

use diting_html5ever::LocalName;
use diting_selectors::bloom::BloomFilter;
use precomputed_hash::PrecomputedHash;

use super::djb2_hash;
use crate::tree::{DomReadView, DomTree, Node, NodeId};

/// Visit every Bloom-filter hash that `diting_selectors::parser::AncestorHashes`
/// can collect from an ancestor element (`local_name`, `namespace`, `id`,
/// `class` tokens, and attribute local names). Shared between insert and remove
/// so counter increments and decrements stay strictly symmetric.
#[inline]
pub(crate) fn for_each_node_hash(n: &Node, mut f: impl FnMut(u32)) {
    let Some(name) = n.as_element() else {
        return;
    };
    f(name.local.precomputed_hash());
    if name.local.bytes().any(|b| b.is_ascii_uppercase()) {
        f(LocalName::from(name.local.to_ascii_lowercase()).precomputed_hash());
    }
    f(name.ns.precomputed_hash());
    if let Some(attrs) = n.attrs() {
        for attr in attrs {
            f(attr.name.local.precomputed_hash());
            if attr.name.local.bytes().any(|b| b.is_ascii_uppercase()) {
                f(LocalName::from(attr.name.local.to_ascii_lowercase()).precomputed_hash());
            }
            match attr.name.local.as_ref() {
                "id" => f(djb2_hash(attr.value.as_bytes())),
                "class" => {
                    for tok in attr.value.split_ascii_whitespace() {
                        f(djb2_hash(tok.as_bytes()));
                    }
                }
                _ => {}
            }
        }
    }
}

pub(crate) fn for_each_element_hash(dom: &DomTree, nid: NodeId, f: impl FnMut(u32)) {
    dom.with_node(nid, |n| for_each_node_hash(n, f));
}

#[inline]
fn parent_element_id_view(view: &DomReadView<'_>, nid: NodeId) -> Option<NodeId> {
    let parent = view.get(nid)?.parent?;
    view.get(parent)?.is_element().then_some(parent)
}

/// Incrementally maintained ancestor `BloomFilter` for an element probe loop.
pub(crate) struct AncestorBloom {
    filter: BloomFilter,
    /// Ancestor element stack from outermost element down to the current
    /// element's `parent_element`.
    stack: Vec<NodeId>,
}

impl AncestorBloom {
    pub(crate) fn new() -> Self {
        Self {
            filter: BloomFilter::new(),
            stack: Vec::with_capacity(32),
        }
    }

    pub(crate) fn filter(&self) -> &BloomFilter {
        &self.filter
    }

    /// Seed the filter with `start_elem` and all of its element ancestors
    /// (stopping at Document / ShadowRoot) using a single borrowed `DomReadView`.
    pub(crate) fn seed_from_view(&mut self, view: &DomReadView<'_>, start_elem: Option<NodeId>) {
        self.stack.clear();
        self.filter.clear();
        let max_steps = view.node_slot_count();
        let mut cur = start_elem;
        let mut steps = 0usize;
        while let Some(id) = cur {
            steps += 1;
            if steps > max_steps {
                break;
            }
            if view.get(id).is_some_and(Node::is_element) {
                self.stack.push(id);
                cur = parent_element_id_view(view, id);
            } else {
                break;
            }
        }
        self.stack.reverse();
        for &id in &self.stack {
            if let Some(n) = view.get(id) {
                for_each_node_hash(n, |h| self.filter.insert_hash(h));
            }
        }
    }

    /// Push one ancestor element directly from an already-borrowed `&Node`.
    #[inline]
    pub(crate) fn push_node(&mut self, nid: NodeId, node: &Node) {
        self.stack.push(nid);
        for_each_node_hash(node, |h| self.filter.insert_hash(h));
    }

    /// Pop the innermost ancestor element using an already-borrowed `DomReadView`.
    #[inline]
    pub(crate) fn pop_with_view(&mut self, view: &DomReadView<'_>) {
        if let Some(popped) = self.stack.pop()
            && let Some(node) = view.get(popped)
        {
            for_each_node_hash(node, |h| self.filter.remove_hash(h));
        }
    }

    /// Synchronize the filter so it holds the exact ancestor element chain
    /// ending at `parent_elem` (`None` when the subject has no element parent).
    pub(crate) fn sync_to_parent(&mut self, dom: &DomTree, parent_elem: Option<NodeId>) {
        let Some(target) = parent_elem else {
            if !self.stack.is_empty() {
                self.stack.clear();
                self.filter.clear();
            }
            return;
        };
        // Hot path 1: sibling of the previous element (no change).
        if self.stack.last() == Some(&target) {
            return;
        }
        let view = dom.read_view();
        // Hot path 2: descending one level in DFS.
        if parent_element_id_view(&view, target) == self.stack.last().copied() {
            if let Some(n) = view.get(target) {
                self.push_node(target, n);
            }
            return;
        }
        // Hot path 3: ascending to an ancestor already on the stack.
        if let Some(pos) = self.stack.iter().rposition(|&id| id == target) {
            while self.stack.len() > pos + 1 {
                self.pop_with_view(&view);
            }
            return;
        }
        // General fallback: rebuild the ancestor chain from `target`.
        self.seed_from_view(&view, Some(target));
    }
}
