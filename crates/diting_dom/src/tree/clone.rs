//! Clone and import nodes.
//!
//! `clone_node` copies within one tree. `import_node_from` copies out of
//! another tree. Shadow roots are not cloned; template contents are a
//! separate document node and get their own copy.

use std::collections::HashSet;

use super::{DomTree, NodeData, NodeId};

fn take_template_contents(data: &mut NodeData) -> Option<NodeId> {
    match data {
        NodeData::Element {
            template_contents, ..
        } => template_contents.take(),
        _ => None,
    }
}

impl DomTree {
    /// Clone one node within this tree without attaching the clone.
    ///
    /// This operates on node data directly instead of serializing and parsing
    /// HTML. Besides avoiding context-sensitive fragment parsing (`<html>`,
    /// table children, and foreign content), it preserves the cloned root's
    /// element type and namespace. Template contents are stored in a separate
    /// document node and therefore need their own remapped clone.
    pub fn clone_node(&self, source_node_id: NodeId, deep: bool) -> Option<NodeId> {
        // DOM cloneNode is not defined for ShadowRoot nodes. A host clone keeps
        // its light subtree only; the separate registry means the shadow root
        // is naturally omitted from that traversal.
        if self.is_shadow_root(source_node_id) {
            return None;
        }
        let mut source_data = self.get_node(source_node_id)?.data;
        let root_contents = take_template_contents(&mut source_data);
        let cloned_root = self.new_node(source_data);
        if self.is_cdata(source_node_id) {
            self.mark_cdata(cloned_root);
        }
        if let Some(hn) = self.hidden_nonce(source_node_id) {
            self.set_hidden_nonce(cloned_root, hn);
        }
        if self.is_eof_unclosed_script(source_node_id) {
            self.mark_eof_unclosed_script(cloned_root);
        }
        let mut visited: HashSet<NodeId> = HashSet::new();
        visited.insert(source_node_id);
        let mut stack = Vec::new();
        self.prepare_cloned_children(source_node_id, root_contents, cloned_root, deep, &mut stack);

        while let Some((dest_parent, source_node)) = stack.pop() {
            if !visited.insert(source_node) {
                continue;
            }
            let mut source_data = match self.get_node(source_node) {
                Some(node) => node.data,
                None => continue,
            };
            let src_contents = take_template_contents(&mut source_data);
            let cloned_node = self.new_node(source_data);
            if self.is_cdata(source_node) {
                self.mark_cdata(cloned_node);
            }
            if let Some(hn) = self.hidden_nonce(source_node) {
                self.set_hidden_nonce(cloned_node, hn);
            }
            if self.is_eof_unclosed_script(source_node) {
                self.mark_eof_unclosed_script(cloned_node);
            }
            self.append_child(dest_parent, cloned_node);
            self.prepare_cloned_children(source_node, src_contents, cloned_node, true, &mut stack);
        }

        Some(cloned_root)
    }

    fn prepare_cloned_children(
        &self,
        source_node: NodeId,
        source_contents: Option<NodeId>,
        cloned_node: NodeId,
        deep: bool,
        stack: &mut Vec<(NodeId, NodeId)>,
    ) {
        if let Some(source_contents) = source_contents {
            let cloned_contents = self.new_node(NodeData::DocumentFragment);
            self.set_template_contents(cloned_node, cloned_contents);
            if deep {
                for child in self.children(source_contents).into_iter().rev() {
                    stack.push((cloned_contents, child));
                }
            }
        }

        if let Some(source_sr) = self.shadow_root(source_node) {
            let flags = self.shadow_root_flags(source_sr);
            if flags.clonable {
                if let Some(info) = self.shadow_root_info(source_sr) {
                    if let Ok(cloned_sr) = self.attach_shadow_root(cloned_node, info.mode) {
                        self.set_shadow_root_flags(cloned_sr, flags);
                        for child in self.children(source_sr).into_iter().rev() {
                            stack.push((cloned_sr, child));
                        }
                    }
                }
            }
        }

        if deep {
            for child in self.children(source_node).into_iter().rev() {
                stack.push((cloned_node, child));
            }
        }
    }

    pub fn import_children_from(&self, parent_id: NodeId, source: &DomTree, source_node: NodeId) {
        let source_children = source.children(source_node);
        for source_child_id in source_children {
            let _ = self.import_node_from(parent_id, source, source_child_id);
        }
    }

    /// Copies a node together with its subtree from `source` and attaches it to
    /// `parent_id`. Returns the copy of `source_node_id` itself, so a caller
    /// that keeps parsing into `source` (the document.write input stream) can
    /// map the source node to its copy.
    pub fn import_node_from(
        &self,
        parent_id: NodeId,
        source: &DomTree,
        source_node_id: NodeId,
    ) -> Option<NodeId> {
        self.import_subtree_inner(Some(parent_id), source, source_node_id)
    }

    /// Copies `source_node_id` together with its subtree from `source` into
    /// `self` as a detached node (not attached to any parent in `self`).
    pub fn import_detached_subtree_from(
        &self,
        source: &DomTree,
        source_node_id: NodeId,
    ) -> Option<NodeId> {
        self.import_subtree_inner(None, source, source_node_id)
    }

    fn import_subtree_inner(
        &self,
        root_parent: Option<NodeId>,
        source: &DomTree,
        source_node_id: NodeId,
    ) -> Option<NodeId> {
        // Iterative DFS with an explicit (dest_parent, source_node) stack so a
        // deeply nested source tree cannot overflow the thread stack. Children
        // are pushed in reverse so they are appended in document order.
        let mut imported_root = None;
        let mut visited: HashSet<NodeId> = HashSet::new();
        let mut stack: Vec<(Option<NodeId>, NodeId)> = vec![(root_parent, source_node_id)];
        while let Some((dest_parent, src_id)) = stack.pop() {
            if !visited.insert(src_id) {
                continue;
            }
            let (mut node_data, is_cdata, is_eof_unclosed) = {
                let source_inner = source.inner.borrow();
                match source_inner.nodes.get(src_id.index()) {
                    Some(Some(node)) => (
                        node.data.clone(),
                        source_inner.cdata_nodes.contains(&src_id),
                        source_inner.eof_unclosed_scripts.contains(&src_id),
                    ),
                    _ => continue,
                }
            };
            let src_contents = take_template_contents(&mut node_data);

            let new_id = self.new_node(node_data);
            if is_cdata {
                self.mark_cdata(new_id);
            }
            if is_eof_unclosed {
                self.mark_eof_unclosed_script(new_id);
            }
            if let Some(parent) = dest_parent {
                self.append_child(parent, new_id);
            }
            // The first node off the stack is source_node_id itself.
            if imported_root.is_none() {
                imported_root = Some(new_id);
            }

            // A <template>'s children hang off a separate contents document, so
            // the child walk below never reaches them. Worse, the cloned data
            // carried the *source* tree's contents NodeId, which here indexes
            // whatever unrelated node occupies that slot. Allocate a real
            // contents node and queue the source contents' children into it, so
            // the reference is remapped rather than left dangling.
            if let Some(src_contents) = src_contents {
                let dest_contents = self.new_node(NodeData::DocumentFragment);
                self.set_template_contents(new_id, dest_contents);
                for child_id in source.children(src_contents).into_iter().rev() {
                    stack.push((Some(dest_contents), child_id));
                }
            }

            if let Some(src_sr) = source.shadow_root(src_id) {
                if let Some(info) = source.shadow_root_info(src_sr) {
                    let flags = source.shadow_root_flags(src_sr);
                    if let Ok(dest_sr) = self.attach_shadow_root(new_id, info.mode) {
                        self.set_shadow_root_flags(dest_sr, flags);
                        for child_id in source.children(src_sr).into_iter().rev() {
                            stack.push((Some(dest_sr), child_id));
                        }
                    }
                }
            }

            for child_id in source.children(src_id).into_iter().rev() {
                stack.push((Some(new_id), child_id));
            }
        }
        imported_root
    }
}
