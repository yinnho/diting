//! Ancestor counting Bloom filter for [`DomTree::rule_match_sets`].
//!
//! `diting_selectors` already implements Servo's fast-reject ancestor filter
//! (`AncestorHashes` + `BloomFilter`), checking up to 4 hashed ancestor
//! tag/class/id/namespace/attribute tokens in O(1) before walking parent
//! pointers. Maintaining one incremental filter along the DFS probe walk means
//! runs of sibling elements (e.g. thousands of `<span>` tokens under `<code>`)
//! share the exact same parent filter with zero updates and reject non-matching
//! descendant rules without touching the DOM arena.

use diting_html5ever::{LocalName, local_name};
use diting_selectors::bloom::BloomFilter;
use precomputed_hash::PrecomputedHash;

use super::djb2_hash;
use crate::tree::{DomReadView, DomTree, DomTreeInner, Node, NodeId};

#[inline(always)]
fn is_html_ascii_ws(b: u8) -> bool {
    b <= b' ' && matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C)
}

/// Visit every Bloom-filter hash that `diting_selectors::parser::AncestorHashes`
/// can collect from an ancestor element (`local_name`, `namespace`, `id`,
/// `class` tokens, and attribute local names). Shared between insert and remove
/// so counter increments and decrements stay strictly symmetric.
#[inline]
pub(crate) fn for_each_node_hash(n: &Node, mut f: impl FnMut(u32)) {
    let crate::tree::NodeData::Element { name, attrs, .. } = &n.data else {
        return;
    };
    f(name.local.precomputed_hash());
    if name.local.as_bytes().iter().any(u8::is_ascii_uppercase) {
        f(LocalName::from(name.local.to_ascii_lowercase()).precomputed_hash());
    }
    f(name.ns.precomputed_hash());
    for attr in attrs {
        f(attr.name.local.precomputed_hash());
        if attr.name.local == local_name!("class") {
            let vb = attr.value.as_bytes();
            let vlen = vb.len();
            let mut i = 0usize;
            while i < vlen {
                while i < vlen && is_html_ascii_ws(vb[i]) {
                    i += 1;
                }
                let start = i;
                while i < vlen && !is_html_ascii_ws(vb[i]) {
                    i += 1;
                }
                if start < i {
                    f(djb2_hash(&vb[start..i]));
                }
            }
        } else if attr.name.local == local_name!("id") {
            f(djb2_hash(attr.value.as_bytes()));
        } else if attr
            .name
            .local
            .as_bytes()
            .iter()
            .any(u8::is_ascii_uppercase)
        {
            f(LocalName::from(attr.name.local.to_ascii_lowercase()).precomputed_hash());
        }
    }
}

pub(crate) fn for_each_element_hash(dom: &DomTree, nid: NodeId, f: impl FnMut(u32)) {
    dom.with_node(nid, |n| for_each_node_hash(n, f));
}

#[inline]
fn parent_element_inner(inner: &DomTreeInner, node: &Node) -> Option<NodeId> {
    let p = node.parent?;
    if inner.generations.get(p.index()).copied() != Some(p.generation()) {
        return None;
    }
    inner
        .nodes
        .get(p.index())
        .and_then(Option::as_ref)
        .is_some_and(Node::is_element)
        .then_some(p)
}

/// Incrementally maintained ancestor `BloomFilter` for an element probe loop.
///
/// Tracks the exact `u32` hashes inserted at each ancestor stack level so
/// popping, LCA diffing across sibling subtrees, and clearing between probe
/// passes all run in O(hashes) with zero DOM re-reads, zero re-hashing, and
/// zero 4 KB `memset` (unless >126 concurrent hashes risked 8-bit counter
/// saturation).
pub(crate) struct AncestorBloom {
    filter: BloomFilter,
    /// `(ancestor_elem_id, start_offset_in_hashes)` from outermost element
    /// down to the current element's `parent_element`.
    stack: Vec<(NodeId, usize)>,
    hashes: Vec<u32>,
    scratch_chain: Vec<NodeId>,
    may_have_saturated: bool,
}

impl AncestorBloom {
    pub(crate) fn new() -> Self {
        Self {
            filter: BloomFilter::new(),
            stack: Vec::with_capacity(32),
            hashes: Vec::with_capacity(128),
            scratch_chain: Vec::with_capacity(32),
            may_have_saturated: false,
        }
    }

    pub(crate) fn filter(&self) -> &BloomFilter {
        &self.filter
    }

    #[inline]
    fn pop_level(&mut self) {
        if let Some((_, start)) = self.stack.pop() {
            for h in self.hashes.drain(start..) {
                self.filter.remove_hash(h);
            }
        }
    }

    #[inline]
    fn truncate_to(&mut self, new_len: usize) {
        if new_len >= self.stack.len() {
            return;
        }
        let start = self.stack[new_len].1;
        self.stack.truncate(new_len);
        if new_len == 0 && (self.may_have_saturated || self.hashes.len() > 256) {
            self.hashes.clear();
            self.filter.clear();
            self.may_have_saturated = false;
        } else {
            for h in self.hashes.drain(start..) {
                self.filter.remove_hash(h);
            }
        }
    }

    /// Reset to an empty ancestor chain without a 4 KB zero-fill whenever
    /// counters stayed strictly below the 8-bit saturation ceiling (`255`).
    #[inline]
    pub(crate) fn clear(&mut self) {
        if self.stack.is_empty() && !self.may_have_saturated {
            return;
        }
        self.stack.clear();
        if self.may_have_saturated || self.hashes.len() > 256 {
            self.hashes.clear();
            self.filter.clear();
            self.may_have_saturated = false;
        } else {
            for h in self.hashes.drain(..) {
                self.filter.remove_hash(h);
            }
        }
    }

    /// Seed the filter with `start_elem` and all of its element ancestors
    /// (stopping at Document / ShadowRoot) using a single borrowed `DomReadView`.
    pub(crate) fn seed_from_view(&mut self, view: &DomReadView<'_>, start_elem: Option<NodeId>) {
        self.clear();
        let Some(first) = start_elem else {
            return;
        };
        self.scratch_chain.clear();
        let max_steps = view.node_slot_count();
        let mut cur = Some(first);
        let mut steps = 0usize;
        while let Some(id) = cur {
            steps += 1;
            if steps > max_steps {
                break;
            }
            let Some(node) = view.get(id) else {
                break;
            };
            if !node.is_element() {
                break;
            }
            self.scratch_chain.push(id);
            cur = node.parent;
        }
        while let Some(id) = self.scratch_chain.pop() {
            if let Some(n) = view.get(id) {
                self.push_node(id, n);
            }
        }
    }

    /// Push one ancestor element directly from an already-borrowed `&Node`.
    #[inline]
    pub(crate) fn push_node(&mut self, nid: NodeId, node: &Node) {
        let start = self.hashes.len();
        self.stack.push((nid, start));
        for_each_node_hash(node, |h| {
            self.hashes.push(h);
            self.filter.insert_hash(h);
        });
        // Each hash increments at most 2 counters; <127 concurrent hashes
        // guarantees every 8-bit counter stays <= 254 (never saturates at 255).
        if self.hashes.len() >= 127 {
            self.may_have_saturated = true;
        }
    }

    /// Synchronize the filter against an already-borrowed `&DomTreeInner` using
    /// LCA diffing so sibling-subtree jumps (e.g. `li#1/div` -> `li#2/div`) pop
    /// and push only the differing suffix with zero 4 KB filter clears.
    pub(crate) fn sync_to_parent_inner(
        &mut self,
        inner: &DomTreeInner,
        parent_elem: Option<NodeId>,
    ) {
        let Some(target) = parent_elem else {
            self.clear();
            return;
        };
        // Hot path 1: sibling of the previous element (no change).
        if let Some(&(top, _)) = self.stack.last()
            && top == target
        {
            return;
        }
        // Hot path 2: ascended 1 level in DFS.
        let slen = self.stack.len();
        if slen >= 2 && self.stack[slen - 2].0 == target {
            self.pop_level();
            return;
        }
        // Hot path 3: descended 1 level in DFS (`parent(target) == top`).
        if inner.generations.get(target.index()).copied() == Some(target.generation())
            && let Some(tn) = inner.nodes.get(target.index()).and_then(Option::as_ref)
            && tn.is_element()
            && parent_element_inner(inner, tn) == self.stack.last().map(|&(top, _)| top)
        {
            self.push_node(target, tn);
            return;
        }
        // General LCA path: walk up `target`'s ancestor chain until hitting a
        // node already on `self.stack`, truncate to that LCA, and push suffix.
        self.scratch_chain.clear();
        let max_steps = inner.nodes.len();
        let mut cur = Some(target);
        let mut steps = 0usize;
        let mut lca_len = 0usize;
        while let Some(cid) = cur {
            steps += 1;
            if steps > max_steps {
                break;
            }
            if let Some(pos) = self.stack.iter().rposition(|&(n, _)| n == cid) {
                lca_len = pos + 1;
                break;
            }
            if inner.generations.get(cid.index()).copied() != Some(cid.generation()) {
                break;
            }
            let Some(n) = inner.nodes.get(cid.index()).and_then(Option::as_ref) else {
                break;
            };
            if !n.is_element() {
                break;
            }
            self.scratch_chain.push(cid);
            cur = parent_element_inner(inner, n);
        }
        self.truncate_to(lca_len);
        while let Some(nid) = self.scratch_chain.pop() {
            if let Some(n) = inner.nodes.get(nid.index()).and_then(Option::as_ref) {
                self.push_node(nid, n);
            }
        }
    }

    /// Synchronize the filter so it holds the exact ancestor element chain
    /// ending at `parent_elem` (`None` when the subject has no element parent).
    pub(crate) fn sync_to_parent(&mut self, dom: &DomTree, parent_elem: Option<NodeId>) {
        let Some(target) = parent_elem else {
            self.clear();
            return;
        };
        if let Some(&(top, _)) = self.stack.last()
            && top == target
        {
            return;
        }
        let inner = dom.borrow_inner();
        self.sync_to_parent_inner(&inner, Some(target));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_html;

    #[test]
    fn lca_sync_and_exact_clear_match_cold_seed() {
        let tree = parse_html(
            "<html><body><ul id='list'>\
             <li class='a'><div class='view-one'><input class='t1'></div></li>\
             <li class='b'><div class='view-two'><input class='t2'></div></li>\
             </ul></body></html>",
        );
        let view1 = tree.query_selector(".view-one").unwrap().unwrap();
        let view2 = tree.query_selector(".view-two").unwrap().unwrap();
        let inner = tree.borrow_inner();

        let mut bloom = AncestorBloom::new();
        bloom.sync_to_parent_inner(&inner, Some(view1));
        assert!(bloom.filter().might_contain_hash(djb2_hash(b"view-one")));
        assert!(bloom.filter().might_contain_hash(djb2_hash(b"list")));

        // Sibling-subtree jump `li.a > .view-one` -> `li.b > .view-two` must
        // diff cleanly via LCA `ul#list` without leaving `.view-one` / `.a`.
        bloom.sync_to_parent_inner(&inner, Some(view2));
        assert!(bloom.filter().might_contain_hash(djb2_hash(b"view-two")));
        assert!(bloom.filter().might_contain_hash(djb2_hash(b"b")));
        assert!(bloom.filter().might_contain_hash(djb2_hash(b"list")));
        assert!(!bloom.filter().might_contain_hash(djb2_hash(b"view-one")));
        assert!(!bloom.filter().might_contain_hash(djb2_hash(b"a")));

        // Exact O(hashes) clear must zero all counters cleanly.
        bloom.clear();
        assert!(!bloom.filter().might_contain_hash(djb2_hash(b"view-two")));
        assert!(!bloom.filter().might_contain_hash(djb2_hash(b"list")));
    }
}
