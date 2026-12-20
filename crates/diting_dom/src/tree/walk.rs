//! Parent, child, and ancestor walks.
//!
//! Every walk is iterative and capped at the node-slot count. A cycle in
//! the parent or sibling links stops the walk instead of hanging the engine.

use super::{DomTree, NodeId};

impl DomTree {
    pub fn children(&self, node_id: NodeId) -> Vec<NodeId> {
        let inner = self.inner.borrow();
        let mut result = Vec::new();
        let mut current = inner
            .nodes
            .get(node_id.index())
            .and_then(|n| n.as_ref())
            .and_then(|n| n.first_child);
        while let Some(child_id) = current {
            result.push(child_id);
            // Defense in depth, same bound as descendants(): a valid sibling
            // chain is at most nodes.len() long. Exceeding it means
            // next_sibling forms a cycle; stop rather than loop forever.
            if result.len() > inner.nodes.len() {
                let _ = std::io::Write::write_fmt(
                    &mut std::io::stderr(),
                    format_args!(
                        "diting: children() cap hit at node {} - cycle\n",
                        node_id.index()
                    ),
                );
                break;
            }
            current = inner
                .nodes
                .get(child_id.index())
                .and_then(|n| n.as_ref())
                .and_then(|n| n.next_sibling);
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
        let mut result = Vec::new();
        let mut stack = Vec::new();

        let mut first = inner
            .nodes
            .get(node_id.index())
            .and_then(|n| n.as_ref())
            .and_then(|n| n.first_child);
        let mut children_to_push = Vec::new();
        while let Some(child_id) = first {
            children_to_push.push(child_id);
            if children_to_push.len() > inner.nodes.len() {
                let _ = std::io::Write::write_fmt(
                    &mut std::io::stderr(),
                    format_args!(
                        "diting: sibling-chain cap hit at node {} - cycle\n",
                        node_id.index()
                    ),
                );
                break;
            }
            first = inner
                .nodes
                .get(child_id.index())
                .and_then(|n| n.as_ref())
                .and_then(|n| n.next_sibling);
        }
        for child_id in children_to_push.into_iter().rev() {
            stack.push(child_id);
        }

        while let Some(current) = stack.pop() {
            result.push(current);
            // Defense in depth: a well-formed subtree has at most nodes.len()
            // descendants. Exceeding that means the parent/child graph is cyclic
            // (which the append_child / insert_before guards prevent); stop rather
            // than grow the stack and result forever and wedge the engine. On a
            // valid tree this bound is never reached, so the hot path is unchanged.
            if result.len() > inner.nodes.len() {
                let _ = std::io::Write::write_fmt(
                    &mut std::io::stderr(),
                    format_args!(
                        "diting: descendants() cap hit at node {} ({} nodes) - tree has a cycle\n",
                        node_id.index(),
                        inner.nodes.len()
                    ),
                );
                break;
            }

            let mut child = inner
                .nodes
                .get(current.index())
                .and_then(|n| n.as_ref())
                .and_then(|n| n.first_child);
            let mut children_to_push = Vec::new();
            while let Some(child_id) = child {
                children_to_push.push(child_id);
                if children_to_push.len() > inner.nodes.len() {
                    let _ = std::io::Write::write_fmt(
                        &mut std::io::stderr(),
                        format_args!(
                            "diting: sibling-chain cap hit at node {} - cycle\n",
                            current.index()
                        ),
                    );
                    break;
                }
                child = inner
                    .nodes
                    .get(child_id.index())
                    .and_then(|n| n.as_ref())
                    .and_then(|n| n.next_sibling);
            }
            for child_id in children_to_push.into_iter().rev() {
                stack.push(child_id);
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
        let mut result = Vec::new();
        let mut current = inner
            .nodes
            .get(node_id.index())
            .and_then(|n| n.as_ref())
            .and_then(|n| n.parent);
        while let Some(parent_id) = current {
            result.push(parent_id);
            // Defense in depth: a valid parent chain is at most nodes.len()
            // long. Exceeding it means parent forms a cycle; stop rather
            // than loop forever.
            if result.len() > inner.nodes.len() {
                let _ = std::io::Write::write_fmt(
                    &mut std::io::stderr(),
                    format_args!(
                        "diting: ancestors() cap hit at node {} - cycle\n",
                        node_id.index()
                    ),
                );
                break;
            }
            current = inner
                .nodes
                .get(parent_id.index())
                .and_then(|n| n.as_ref())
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
        if idx_of(aa[i]) < idx_of(bb[i]) {
            -1
        } else {
            1
        }
    }
}
