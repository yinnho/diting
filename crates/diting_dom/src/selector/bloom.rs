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
use crate::tree::{DomTree, NodeId};

/// Visit every Bloom-filter hash that `diting_selectors::parser::AncestorHashes`
/// can collect from an ancestor element (`local_name`, `namespace`, `id`,
/// `class` tokens, and attribute local names). Shared between insert and remove
/// so counter increments and decrements stay strictly symmetric.
pub(crate) fn for_each_element_hash(dom: &DomTree, nid: NodeId, mut f: impl FnMut(u32)) {
    dom.with_node(nid, |n| {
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
    });
}

/// Nearest element ancestor of `nid`, stopping at `Document` / `ShadowRoot`
/// (matching [`super::DomElement::parent_element`]).
pub(crate) fn parent_element_id(dom: &DomTree, nid: NodeId) -> Option<NodeId> {
    let parent = dom.with_node(nid, |n| n.parent).flatten()?;
    let is_el = dom.with_node(parent, |p| p.is_element()).unwrap_or(false);
    is_el.then_some(parent)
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
        // Hot path 2: descending one level in DFS.
        if parent_element_id(dom, target) == self.stack.last().copied() {
            self.push(dom, target);
            return;
        }
        // Hot path 3: ascending to an ancestor already on the stack.
        if let Some(pos) = self.stack.iter().rposition(|&id| id == target) {
            while self.stack.len() > pos + 1 {
                if let Some(popped) = self.stack.pop() {
                    for_each_element_hash(dom, popped, |h| self.filter.remove_hash(h));
                }
            }
            return;
        }
        // General fallback: rebuild the ancestor chain from `target`.
        self.stack.clear();
        self.filter.clear();
        let mut cur = Some(target);
        while let Some(id) = cur {
            self.stack.push(id);
            cur = parent_element_id(dom, id);
        }
        self.stack.reverse();
        for &id in &self.stack {
            for_each_element_hash(dom, id, |h| self.filter.insert_hash(h));
        }
    }

    fn push(&mut self, dom: &DomTree, nid: NodeId) {
        self.stack.push(nid);
        for_each_element_hash(dom, nid, |h| self.filter.insert_hash(h));
    }
}
