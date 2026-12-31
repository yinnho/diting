//! Parent, child, and ancestor walks.
//!
//! Every walk is iterative and capped at the node-slot count. A cycle in
//! the parent or sibling links stops the walk instead of hanging the engine.

use super::{DomTree, NodeId};

#[cold]
#[inline(never)]
fn log_children_cycle(node_id: NodeId) {
    let _ = std::io::Write::write_fmt(
        &mut std::io::stderr(),
        format_args!(
            "diting: children() cap hit at node {} - cycle\n",
            node_id.index()
        ),
    );
}

#[cold]
#[inline(never)]
fn log_descendants_cycle(node_id: NodeId, max_nodes: usize) {
    let _ = std::io::Write::write_fmt(
        &mut std::io::stderr(),
        format_args!(
            "diting: descendants() cap hit at node {} ({} nodes) - tree has a cycle\n",
            node_id.index(),
            max_nodes
        ),
    );
}

#[cold]
#[inline(never)]
fn log_ancestors_cycle(node_id: NodeId) {
    let _ = std::io::Write::write_fmt(
        &mut std::io::stderr(),
        format_args!(
            "diting: ancestors() cap hit at node {} - cycle\n",
            node_id.index()
        ),
    );
}

impl DomTree {
    pub fn children(&self, node_id: NodeId) -> Vec<NodeId> {
        let inner = self.inner.borrow();
        let nodes = inner.nodes.as_slice();
        let Some(parent) = nodes.get(node_id.index()).and_then(Option::as_ref) else {
            return Vec::new();
        };
        let Some(mut child_id) = parent.first_child else {
            return Vec::new();
        };
        let cap = nodes.len();
        let hint = (parent.child_count as usize).min(cap).max(1);
        let mut result = Vec::with_capacity(hint);
        loop {
            result.push(child_id);
            // Defense in depth, same bound as descendants(): a valid sibling
            // chain is at most nodes.len() long. Exceeding it means
            // next_sibling forms a cycle; stop rather than loop forever.
            if result.len() > cap {
                log_children_cycle(node_id);
                break;
            }
            let Some(next) = nodes
                .get(child_id.index())
                .and_then(Option::as_ref)
                .and_then(|n| n.next_sibling)
            else {
                break;
            };
            child_id = next;
        }
        result
    }

    /// Count direct element children without allocating a `Vec<NodeId>`.
    pub fn child_element_count(&self, node_id: NodeId) -> usize {
        let inner = self.inner.borrow();
        let cap = inner.nodes.len();
        let mut count = 0usize;
        let mut steps = 0usize;
        let mut current = inner
            .nodes
            .get(node_id.index())
            .and_then(|n| n.as_ref())
            .and_then(|n| n.first_child);
        while let Some(child_id) = current {
            steps += 1;
            if steps > cap {
                break;
            }
            let Some(node) = inner.nodes.get(child_id.index()).and_then(|n| n.as_ref()) else {
                break;
            };
            if node.is_element() {
                count += 1;
            }
            current = node.next_sibling;
        }
        count
    }

    /// O(1) first direct element child (skips non-element children without allocating).
    pub fn first_element_child(&self, node_id: NodeId) -> Option<NodeId> {
        let inner = self.inner.borrow();
        let cap = inner.nodes.len();
        let mut steps = 0usize;
        let mut current = inner
            .nodes
            .get(node_id.index())
            .and_then(|n| n.as_ref())
            .and_then(|n| n.first_child);
        while let Some(child_id) = current {
            steps += 1;
            if steps > cap {
                break;
            }
            let node = inner.nodes.get(child_id.index()).and_then(|n| n.as_ref())?;
            if node.is_element() {
                return Some(child_id);
            }
            current = node.next_sibling;
        }
        None
    }

    /// O(1) last direct element child (walks `last_child`/`prev_sibling` without allocating).
    pub fn last_element_child(&self, node_id: NodeId) -> Option<NodeId> {
        let inner = self.inner.borrow();
        let cap = inner.nodes.len();
        let mut steps = 0usize;
        let mut current = inner
            .nodes
            .get(node_id.index())
            .and_then(|n| n.as_ref())
            .and_then(|n| n.last_child);
        while let Some(child_id) = current {
            steps += 1;
            if steps > cap {
                break;
            }
            let node = inner.nodes.get(child_id.index()).and_then(|n| n.as_ref())?;
            if node.is_element() {
                return Some(child_id);
            }
            current = node.prev_sibling;
        }
        None
    }

    /// True if `node_id` has at least one direct element child.
    pub fn has_element_child(&self, node_id: NodeId) -> bool {
        self.first_element_child(node_id).is_some()
    }

    /// Next element sibling (skips text/comment siblings in Rust without allocating).
    pub fn next_element_sibling(&self, node_id: NodeId) -> Option<NodeId> {
        let inner = self.inner.borrow();
        let cap = inner.nodes.len();
        let mut steps = 0usize;
        let mut current = inner
            .nodes
            .get(node_id.index())
            .and_then(|n| n.as_ref())
            .and_then(|n| n.next_sibling);
        while let Some(sib_id) = current {
            steps += 1;
            if steps > cap {
                break;
            }
            let node = inner.nodes.get(sib_id.index()).and_then(|n| n.as_ref())?;
            if node.is_element() {
                return Some(sib_id);
            }
            current = node.next_sibling;
        }
        None
    }

    /// Previous element sibling (skips text/comment siblings in Rust without allocating).
    pub fn prev_element_sibling(&self, node_id: NodeId) -> Option<NodeId> {
        let inner = self.inner.borrow();
        let cap = inner.nodes.len();
        let mut steps = 0usize;
        let mut current = inner
            .nodes
            .get(node_id.index())
            .and_then(|n| n.as_ref())
            .and_then(|n| n.prev_sibling);
        while let Some(sib_id) = current {
            steps += 1;
            if steps > cap {
                break;
            }
            let node = inner.nodes.get(sib_id.index()).and_then(|n| n.as_ref())?;
            if node.is_element() {
                return Some(sib_id);
            }
            current = node.prev_sibling;
        }
        None
    }

    pub fn descendants(&self, node_id: NodeId) -> Vec<NodeId> {
        let inner = self.inner.borrow();
        let nodes = inner.nodes.as_slice();
        let Some(root_node) = nodes.get(node_id.index()).and_then(Option::as_ref) else {
            return Vec::new();
        };
        let Some(first) = root_node.first_child else {
            return Vec::new();
        };
        // Fast path for the common single-leaf-child element (e.g. `<span>text</span>`).
        let Some(first_node) = nodes.get(first.index()).and_then(Option::as_ref) else {
            return vec![first];
        };
        if first_node.first_child.is_none() && first_node.next_sibling.is_none() {
            return vec![first];
        }
        let max_nodes = nodes.len();
        let hint = if node_id == inner.document {
            max_nodes.clamp(8, 2048)
        } else {
            (root_node.child_count as usize)
                .saturating_mul(2)
                .min(max_nodes)
                .max(8)
        };
        let mut result = Vec::with_capacity(hint);
        // Single-visit pre-order walk: load each node once, follow `first_child`
        // / `next_sibling` directly, and push `next_sibling` onto an uninitialized
        // inline stack ONLY when a node has both a child and a next sibling.
        let mut stack_buf = [const { std::mem::MaybeUninit::<NodeId>::uninit() }; 64];
        let mut sp = 0usize;
        let mut spill: Vec<NodeId> = Vec::new();
        result.push(first);
        let mut cur = if let Some(child) = first_node.first_child {
            if let Some(sib) = first_node.next_sibling {
                stack_buf[0].write(sib);
                sp = 1;
            }
            child
        } else {
            // `first_node.next_sibling` is guaranteed `Some` by the fast path above.
            first_node.next_sibling.expect("checked above")
        };
        loop {
            result.push(cur);
            if result.len() > max_nodes {
                log_descendants_cycle(node_id, max_nodes);
                break;
            }
            if let Some(node) = nodes.get(cur.index()).and_then(Option::as_ref) {
                let fc = node.first_child;
                let ns = node.next_sibling;
                if let Some(child) = fc {
                    if let Some(sib) = ns {
                        if sp < stack_buf.len() {
                            stack_buf[sp].write(sib);
                            sp += 1;
                        } else {
                            spill.push(sib);
                        }
                    }
                    cur = child;
                    continue;
                }
                if let Some(sib) = ns {
                    cur = sib;
                    continue;
                }
            }
            if sp == stack_buf.len() && !spill.is_empty() {
                cur = spill.pop().unwrap();
            } else if sp > 0 {
                sp -= 1;
                // SAFETY: `sp` only increments after `stack_buf[sp].write(sib)`.
                cur = unsafe { stack_buf[sp].assume_init() };
            } else {
                break;
            }
        }
        result
    }

    /// Lazy pre-order descendant walk (document order, root excluded).
    ///
    /// `descendants()` collects the whole subtree into a Vec up front —
    /// right for consumers that need the full list, but a first-match
    /// consumer (querySelector) paid the entire O(subtree) collection plus
    /// one scratch Vec allocation per node even when the first node hit.
    /// The cursor walks first_child/next_sibling/parent links with O(1)
    /// memory and holds the tree borrow only for the single step being
    /// computed, so callers can run selector matching between steps with
    /// no borrow held across the match.
    pub fn descendants_iter(&self, node_id: NodeId) -> DescendantsIter<'_> {
        let (first, slots) = {
            let inner = self.inner.borrow();
            let first = inner
                .nodes
                .get(node_id.index())
                .and_then(|n| n.as_ref())
                .and_then(|n| n.first_child);
            // Slot count, not len(): len() filters the whole table per call,
            // which would re-impose the O(n) cost this cursor exists to avoid.
            (first, inner.nodes.len())
        };
        DescendantsIter {
            tree: self,
            root: node_id,
            next: first,
            remaining: slots + 1,
        }
    }

    pub fn ancestors(&self, node_id: NodeId) -> Vec<NodeId> {
        let inner = self.inner.borrow();
        let nodes = inner.nodes.as_slice();
        let cap = nodes.len();
        let mut result = Vec::new();
        let mut current = nodes
            .get(node_id.index())
            .and_then(Option::as_ref)
            .and_then(|n| n.parent);
        while let Some(parent_id) = current {
            result.push(parent_id);
            if result.len() > cap {
                log_ancestors_cycle(node_id);
                break;
            }
            current = nodes
                .get(parent_id.index())
                .and_then(Option::as_ref)
                .and_then(|n| n.parent);
        }
        result
    }

    /// True when walking the parent chain from `node_id` reaches the document node (light tree only).
    pub fn is_in_document(&self, node_id: NodeId) -> bool {
        let inner = self.inner.borrow();
        let mut current = node_id;
        for _ in 0..=inner.nodes.len() {
            if current == inner.document {
                return true;
            }
            match inner
                .nodes
                .get(current.index())
                .and_then(|n| n.as_ref())
                .and_then(|n| n.parent)
            {
                Some(parent) => current = parent,
                None => return false,
            }
        }
        false
    }
}

/// Lazy pre-order descendant cursor — see `DomTree::descendants_iter`.
pub struct DescendantsIter<'a> {
    tree: &'a DomTree,
    root: NodeId,
    next: Option<NodeId>,
    remaining: usize,
}

impl Iterator for DescendantsIter<'_> {
    type Item = NodeId;

    fn next(&mut self) -> Option<NodeId> {
        let node = self.next?;
        if self.remaining == 0 {
            self.next = None;
            return None;
        }
        self.remaining -= 1;
        let inner = self.tree.inner.borrow();
        let at = |id: NodeId| inner.nodes.get(id.index()).and_then(|n| n.as_ref());
        // Pre-order successor: first child wins; otherwise climb toward the
        // root until a node with a next sibling appears, stopping at the
        // subtree root — the root itself and anything above or beside it is
        // never yielded.
        self.next = if let Some(first) = at(node).and_then(|n| n.first_child) {
            Some(first)
        } else {
            let mut found = None;
            let mut cur = node;
            // The climb loops forever only on a cyclic parent chain; bound it
            // by the slot count, same verdict as the eager walk's caps.
            for _ in 0..=inner.nodes.len() {
                if cur == self.root {
                    break;
                }
                if let Some(sibling) = at(cur).and_then(|n| n.next_sibling) {
                    found = Some(sibling);
                    break;
                }
                match at(cur).and_then(|n| n.parent) {
                    Some(parent) => cur = parent,
                    None => break,
                }
            }
            found
        };
        Some(node)
    }
}

impl DomTree {
    /// 0-based index of `n` among its parent's children (single `RefCell` borrow).
    pub fn child_index(&self, n: NodeId) -> usize {
        let view = self.read_view();
        let cap = view.node_slot_count();
        let mut i = 0usize;
        let mut cur = view.get(n).and_then(|x| x.prev_sibling);
        while let Some(p) = cur {
            i += 1;
            if i > cap {
                break;
            }
            cur = view.get(p).and_then(|x| x.prev_sibling);
        }
        i
    }

    /// Preorder (document) order comparison of two nodes: `-1` before, `1` after, `0` same.
    pub fn compare_node_order(&self, a: NodeId, b: NodeId) -> i32 {
        if a == b {
            return 0;
        }
        let view = self.read_view();
        let cap = view.node_slot_count();
        let ancestors = |start: NodeId| {
            let mut v = vec![start];
            let mut cur = start;
            while let Some(p) = view.get(cur).and_then(|x| x.parent) {
                v.push(p);
                if v.len() > cap {
                    break;
                }
                cur = p;
            }
            v.reverse();
            v
        };
        let aa = ancestors(a);
        let bb = ancestors(b);
        if aa[0] != bb[0] {
            return if a.index() < b.index() { -1 } else { 1 };
        }
        let mut i = 0usize;
        while i < aa.len() && i < bb.len() && aa[i] == bb[i] {
            i += 1;
        }
        if i >= aa.len() {
            return -1;
        }
        if i >= bb.len() {
            return 1;
        }
        let idx_of = |start: NodeId| {
            let mut count = 0usize;
            let mut cur = view.get(start).and_then(|x| x.prev_sibling);
            while let Some(p) = cur {
                count += 1;
                if count > cap {
                    break;
                }
                cur = view.get(p).and_then(|x| x.prev_sibling);
            }
            count
        };
        if idx_of(aa[i]) < idx_of(bb[i]) { -1 } else { 1 }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{DomTree, NodeId};
    use diting_html5ever::LocalName;

    #[test]
    fn descendants_and_children_match_preorder_across_deep_and_wide_trees() {
        let tree = DomTree::new();
        let root = tree.new_plain_html_element(LocalName::from("div"), false);
        assert!(tree.children(root).is_empty());
        assert!(tree.descendants(root).is_empty());

        // Deep tree > 64 nesting levels with right siblings at every level to exercise spill stack.
        let mut expected_desc: Vec<NodeId> = Vec::new();
        let mut right_sibs: Vec<NodeId> = Vec::new();
        let mut cur = root;
        for _ in 0..80 {
            let left = tree.new_plain_html_element(LocalName::from("div"), false);
            let right = tree.new_plain_html_element(LocalName::from("span"), false);
            tree.append_child(cur, left);
            tree.append_child(cur, right);
            expected_desc.push(left);
            right_sibs.push(right);
            cur = left;
        }
        // Wide leaf list (120 children) at the deepest node.
        let mut wide_kids = Vec::with_capacity(120);
        for _ in 0..120 {
            let leaf = tree.new_plain_html_element(LocalName::from("i"), false);
            tree.append_child(cur, leaf);
            wide_kids.push(leaf);
            expected_desc.push(leaf);
        }
        for &r in right_sibs.iter().rev() {
            expected_desc.push(r);
        }

        assert_eq!(tree.children(cur), wide_kids);
        let desc = tree.descendants(root);
        assert_eq!(desc, expected_desc);
        let iter_desc: Vec<NodeId> = tree.descendants_iter(root).collect();
        assert_eq!(desc, iter_desc);
    }
}
