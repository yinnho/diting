//! Zero-copy read-only view into [`DomTree`](super::DomTree) holding a single
//! `RefCell` borrow for fast tree traversals (Markdown export, simple selector
//! scans, cascade walk, iframe CSS collection).

use super::{DomTree, DomTreeInner, Node, NodeId, state};

/// Zero-copy read-only view into `DomTree` for the duration of a single
/// traversal (such as Markdown export). Holds the `RefCell` borrow so callers
/// can borrow `&Node`, tag names, text contents, and attribute values directly.
pub struct DomReadView<'a>(pub(super) std::cell::Ref<'a, DomTreeInner>);

impl DomReadView<'_> {
    pub fn document(&self) -> NodeId {
        self.0.document
    }

    pub fn get(&self, id: NodeId) -> Option<&Node> {
        if self.0.generations.get(id.index()).copied() != Some(id.generation()) {
            return None;
        }
        self.0.nodes.get(id.index())?.as_ref()
    }

    pub fn shadow_root(&self, host: NodeId) -> Option<NodeId> {
        self.0.shadow_roots_by_host.get(&host).copied()
    }

    pub fn shadow_host(&self, root: NodeId) -> Option<NodeId> {
        self.0.shadow_roots.get(&root).map(|sr| sr.host)
    }

    pub fn has_shadow_roots(&self) -> bool {
        !self.0.shadow_roots_by_host.is_empty()
    }

    pub fn has_template_hosts(&self) -> bool {
        !self.0.template_hosts_by_contents.is_empty()
    }

    pub fn template_host(&self, contents: NodeId) -> Option<NodeId> {
        self.0.template_hosts_by_contents.get(&contents).copied()
    }

    pub fn is_connected(&self, id: NodeId) -> bool {
        DomTree::is_connected_inner(&self.0, id)
    }

    pub fn node_slot_count(&self) -> usize {
        self.0.nodes.len()
    }

    #[inline]
    pub fn attr_rev(&self, id: NodeId) -> u32 {
        if self.0.generations.get(id.index()).copied() != Some(id.generation()) {
            return 0;
        }
        self.0.attr_revs.get(id.index()).copied().unwrap_or(0)
    }

    #[inline]
    pub fn is_focus_visible(&self, id: NodeId) -> bool {
        state::is_focus_visible_inner(&self.0, id)
    }

    /// Nodes directly assigned to an HTML `<slot>` element, or `None` if
    /// `slot` is not an HTML `<slot>` in a shadow tree (or `Some(Vec::new())`
    /// for duplicate later same-name slots, matching `DomTree::assigned_nodes`).
    pub fn assigned_nodes(&self, slot: NodeId) -> Option<Vec<NodeId>> {
        let slot_node = self.get(slot)?;
        let slot_el = slot_node.as_element()?;
        if slot_el.ns.as_str() != "http://www.w3.org/1999/xhtml" || slot_el.local.as_str() != "slot"
        {
            return None;
        }
        let mut cur = slot;
        let mut root = None;
        for _ in 0..=self.0.nodes.len() {
            let n = self.get(cur)?;
            match n.parent {
                Some(p) => cur = p,
                None => {
                    if self.0.shadow_roots.contains_key(&cur) {
                        root = Some(cur);
                    }
                    break;
                }
            }
        }
        let root = root?;
        let host = self.0.shadow_roots.get(&root)?.host;
        let name = slot_node.get_attribute_ns("", "name").unwrap_or("");

        let mut stack = Vec::new();
        if let Some(first) = self.get(root).and_then(|n| n.first_child) {
            let mut kids = Vec::new();
            let mut c = Some(first);
            while let Some(cid) = c {
                if kids.len() > self.0.nodes.len() {
                    break;
                }
                kids.push(cid);
                c = self.get(cid).and_then(|n| n.next_sibling);
            }
            for cid in kids.into_iter().rev() {
                stack.push(cid);
            }
        }
        let max_steps = self.0.nodes.len().saturating_add(16);
        let mut steps = 0usize;
        while let Some(cand) = stack.pop() {
            steps += 1;
            if steps > max_steps {
                break;
            }
            if cand == slot {
                break;
            }
            if let Some(cn) = self.get(cand) {
                if let Some(cel) = cn.as_element()
                    && cel.ns.as_str() == "http://www.w3.org/1999/xhtml"
                    && cel.local.as_str() == "slot"
                    && cn.get_attribute("name").unwrap_or("") == name
                {
                    return Some(Vec::new());
                }
                let mut kids = Vec::new();
                let mut c = cn.first_child;
                while let Some(cid) = c {
                    if kids.len() > self.0.nodes.len() {
                        break;
                    }
                    kids.push(cid);
                    c = self.get(cid).and_then(|n| n.next_sibling);
                }
                for cid in kids.into_iter().rev() {
                    stack.push(cid);
                }
            }
        }

        let mut assigned = Vec::new();
        let mut c = self.get(host).and_then(|n| n.first_child);
        let limit = self.0.nodes.len();
        while let Some(cid) = c {
            if assigned.len() > limit {
                break;
            }
            if let Some(cn) = self.get(cid) {
                let matches = if cn.is_element() {
                    cn.get_attribute("slot").unwrap_or("") == name
                } else if cn.text_content_of_text_node().is_some() {
                    name.is_empty()
                } else {
                    false
                };
                if matches {
                    assigned.push(cid);
                }
                c = cn.next_sibling;
            } else {
                break;
            }
        }
        Some(assigned)
    }
}
