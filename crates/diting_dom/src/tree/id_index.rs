//! Element id index.
//!
//! `update_id_index` records an id when an attribute changes.
//! `get_element_by_id` trusts that entry only when the node is still in
//! the light tree; otherwise it rescans document order and refreshes it.

use super::{DomTree, NodeId};

impl DomTree {
    pub fn get_element_by_id(&self, id: &str) -> Option<NodeId> {
        if id.is_empty() {
            return None;
        }
        let (indexed, is_dup) = {
            let inner = self.inner.borrow();
            (inner.id_index.get(id).copied(), inner.dup_ids.contains(id))
        };
        if !is_dup
            && indexed.is_some_and(|node| {
                self.containing_shadow_root(node).is_none()
                    && self.is_in_document(node)
                    && self
                        .with_node(node, |n| n.get_attribute_ns("", "id") == Some(id))
                        .unwrap_or(false)
            })
        {
            return indexed;
        }

        let found = self
            .descendants(self.document())
            .into_iter()
            .find(|node_id| {
                self.with_node(*node_id, |node| node.get_attribute_ns("", "id") == Some(id))
                    .unwrap_or(false)
            });
        if !is_dup {
            if let Some(node) = found {
                self.inner
                    .borrow_mut()
                    .id_index
                    .insert(id.to_string(), node);
            }
        }
        found
    }

    pub fn update_id_index(&self, node_id: NodeId, old_id: Option<&str>, new_id: Option<&str>) {
        let mut inner = self.inner.borrow_mut();
        if let Some(old) = old_id {
            if inner.id_index.get(old) == Some(&node_id) {
                inner.id_index.remove(old);
            }
        }
        if let Some(new) = new_id.filter(|s| !s.is_empty()) {
            if !inner.dup_ids.contains(new) {
                if inner.id_index.get(new).is_some_and(|&ex| ex != node_id) {
                    inner.id_index.remove(new);
                    inner.dup_ids.insert(new.to_string());
                } else {
                    inner.id_index.insert(new.to_string(), node_id);
                }
            }
        }
    }
}
