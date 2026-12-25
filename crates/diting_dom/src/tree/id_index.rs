//! Element id index.
//!
//! `update_id_index` records an id when an attribute changes.
//! `get_element_by_id` trusts that entry only when the node is still in
//! the light tree; otherwise it rescans document order and refreshes it.

use super::{DomTree, DomTreeInner, NodeId};

#[inline]
pub(super) fn fnv1a_64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in s.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub(super) fn update_id_index_inner(
    inner: &mut DomTreeInner,
    node_id: NodeId,
    old_id: Option<&str>,
    new_id: Option<&str>,
) {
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

impl DomTree {
    fn rebuild_id_index(&self) {
        let doc = self.document();
        let all = self.descendants(doc);
        let mut inner = self.inner.borrow_mut();
        inner.id_index.clear();
        inner.dup_ids.clear();
        for node_id in all {
            let id_val = inner
                .nodes
                .get(node_id.index())
                .and_then(|n| n.as_ref())
                .and_then(|n| n.get_attribute_ns("", "id"))
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if let Some(id_str) = id_val {
                if !inner.dup_ids.contains(&id_str) {
                    match inner.id_index.entry(id_str) {
                        std::collections::hash_map::Entry::Occupied(e) => {
                            let (dup_key, _) = e.remove_entry();
                            inner.dup_ids.insert(dup_key);
                        }
                        std::collections::hash_map::Entry::Vacant(e) => {
                            e.insert(node_id);
                        }
                    }
                }
            }
        }
        inner.id_index_complete = true;
    }

    pub fn get_element_by_id(&self, id: &str) -> Option<NodeId> {
        if id.is_empty() {
            return None;
        }
        let (indexed, is_dup, complete) = {
            let inner = self.inner.borrow();
            (
                inner.id_index.get(id).copied(),
                inner.dup_ids.contains(id),
                inner.id_index_complete,
            )
        };
        if complete
            && !is_dup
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
        // O(1) guaranteed miss when the index is complete and `id` is not a dup.
        if !is_dup && indexed.is_none() && complete {
            return None;
        }
        if !complete {
            self.rebuild_id_index();
            let (re_idx, re_dup) = {
                let inner = self.inner.borrow();
                (inner.id_index.get(id).copied(), inner.dup_ids.contains(id))
            };
            if !re_dup {
                return re_idx;
            }
            // Fall through knowing `id` IS a duplicate after rebuild — never
            // re-insert into `id_index` (must preserve `id_index ∩ dup_ids == ∅`).
            return self
                .descendants(self.document())
                .into_iter()
                .find(|node_id| {
                    self.with_node(*node_id, |node| node.get_attribute_ns("", "id") == Some(id))
                        .unwrap_or(false)
                });
        }

        let found = self
            .descendants(self.document())
            .into_iter()
            .find(|node_id| {
                self.with_node(*node_id, |node| node.get_attribute_ns("", "id") == Some(id))
                    .unwrap_or(false)
            });
        if !is_dup {
            let mut inner = self.inner.borrow_mut();
            if let Some(node) = found {
                inner.id_index.insert(id.to_string(), node);
            } else {
                // Evict stale detached entry so subsequent lookups hit O(1) miss.
                inner.id_index.remove(id);
            }
        }
        found
    }

    pub fn update_id_index(&self, node_id: NodeId, old_id: Option<&str>, new_id: Option<&str>) {
        let mut inner = self.inner.borrow_mut();
        update_id_index_inner(&mut inner, node_id, old_id, new_id);
    }
}
