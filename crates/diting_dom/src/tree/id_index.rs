//! Element id index.
//!
//! `update_id_index` records an id when an attribute changes.
//! `get_element_by_id` trusts that entry only when the node is still in
//! the light tree; otherwise it rescans document order and refreshes it.

use rustc_hash::FxHashMap;

use super::{DomTree, DomTreeInner, NodeId, WithinIdCache};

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
    inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
    if let Some(old) = old_id
        && inner.id_index.get(old) == Some(&node_id)
    {
        inner.id_index.remove(old);
    }
    if let Some(new) = new_id.filter(|s| !s.is_empty())
        && !inner.dup_ids.contains(new)
    {
        if inner.id_index.get(new).is_some_and(|&ex| ex != node_id) {
            inner.id_index.remove(new);
            inner.dup_ids.insert(new.to_string());
        } else {
            inner.id_index.insert(new.to_string(), node_id);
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
            if let Some(id_str) = id_val
                && !inner.dup_ids.contains(&id_str)
            {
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

    /// O(1) lazy-indexed `getElementById` scoped to a detached/iframe subtree
    /// rooted at `root` (including `root` itself, matching HTML Document order
    /// and staying within `root`'s light tree).
    pub fn get_element_by_id_within(&self, root: NodeId, id: &str) -> Option<NodeId> {
        if id.is_empty() {
            return None;
        }
        {
            let inner = self.inner.borrow();
            if inner.generations.get(root.index()).copied() != Some(root.generation())
                || inner
                    .nodes
                    .get(root.index())
                    .and_then(Option::as_ref)
                    .is_none()
            {
                return None;
            }
            if let Some(cache) = inner.within_id_cache.as_deref()
                && cache.root == root
                && cache.struct_gen == inner.within_id_struct_gen
                && cache.main_struct_gen == inner.structure_epoch_gen
            {
                return cache.map.get(id).copied();
            }
        }
        let mut inner = self.inner.borrow_mut();
        let struct_gen = inner.within_id_struct_gen;
        let main_struct_gen = inner.structure_epoch_gen;
        let max_nodes = inner.nodes.len();
        let mut map: FxHashMap<String, NodeId> = FxHashMap::default();
        let mut stack = vec![root];
        let mut steps = 0usize;
        while let Some(cur) = stack.pop() {
            steps += 1;
            if steps > max_nodes {
                break;
            }
            let Some(node) = inner.nodes.get(cur.index()).and_then(Option::as_ref) else {
                continue;
            };
            if let Some(id_val) = node.get_attribute_ns("", "id")
                && !id_val.is_empty()
                && !map.contains_key(id_val)
            {
                map.insert(id_val.to_string(), cur);
            }
            let mut child = node.last_child;
            let mut ksteps = 0usize;
            while let Some(cid) = child {
                ksteps += 1;
                if ksteps > max_nodes {
                    break;
                }
                stack.push(cid);
                child = inner
                    .nodes
                    .get(cid.index())
                    .and_then(Option::as_ref)
                    .and_then(|c| c.prev_sibling);
            }
        }
        let found = map.get(id).copied();
        inner.within_id_cache = Some(Box::new(WithinIdCache {
            root,
            struct_gen,
            main_struct_gen,
            map,
        }));
        found
    }

    /// Strict-descendant variant of [`Self::get_element_by_id_within`] for
    /// `root.querySelector("#id")` on detached/iframe subtrees.
    pub fn get_descendant_by_id_within(&self, root: NodeId, id: &str) -> Option<NodeId> {
        let hit = self.get_element_by_id_within(root, id)?;
        if hit != root {
            return Some(hit);
        }
        // Rare case: `root` itself carries `id`; scan strict descendants in tree order.
        let inner = self.inner.borrow();
        let max_nodes = inner.nodes.len();
        let mut stack = Vec::new();
        if let Some(node) = inner.nodes.get(root.index()).and_then(Option::as_ref) {
            let mut child = node.last_child;
            let mut ksteps = 0usize;
            while let Some(cid) = child {
                ksteps += 1;
                if ksteps > max_nodes {
                    break;
                }
                stack.push(cid);
                child = inner
                    .nodes
                    .get(cid.index())
                    .and_then(Option::as_ref)
                    .and_then(|c| c.prev_sibling);
            }
        }
        let mut steps = 0usize;
        while let Some(cur) = stack.pop() {
            steps += 1;
            if steps > max_nodes {
                break;
            }
            let Some(node) = inner.nodes.get(cur.index()).and_then(Option::as_ref) else {
                continue;
            };
            if node.get_attribute_ns("", "id") == Some(id) {
                return Some(cur);
            }
            let mut child = node.last_child;
            let mut ksteps = 0usize;
            while let Some(cid) = child {
                ksteps += 1;
                if ksteps > max_nodes {
                    break;
                }
                stack.push(cid);
                child = inner
                    .nodes
                    .get(cid.index())
                    .and_then(Option::as_ref)
                    .and_then(|c| c.prev_sibling);
            }
        }
        None
    }

    /// Drop subtree-scoped id/match caches and clear focus/hover/active anchors
    /// pointing inside an unloaded iframe subtree root.
    pub fn invalidate_iframe_subtree_caches(&self, root: NodeId) {
        let mut inner = self.inner.borrow_mut();
        if inner
            .within_id_cache
            .as_ref()
            .is_some_and(|c| c.root == root)
        {
            inner.within_id_cache = None;
        }
        if inner
            .within_match_cache
            .as_ref()
            .is_some_and(|c| c.root == root)
        {
            inner.within_match_cache = None;
            inner.within_match_dirty.clear();
        }
        let in_root = |inner: &DomTreeInner, target: Option<NodeId>| -> bool {
            let Some(mut cur) = target else { return false };
            for _ in 0..=inner.nodes.len() {
                if cur == root {
                    return true;
                }
                if cur == inner.document {
                    return false;
                }
                let Some(n) = inner.nodes.get(cur.index()).and_then(Option::as_ref) else {
                    return false;
                };
                if let Some(p) = n.parent {
                    cur = p;
                } else if let Some(sr) = inner.shadow_roots.get(&cur) {
                    cur = sr.host;
                } else {
                    return false;
                }
            }
            false
        };
        if in_root(&inner, inner.focused_node) {
            inner.focused_node = None;
        }
        if in_root(&inner, inner.hovered_node) {
            inner.hovered_node = None;
        }
        if in_root(&inner, inner.active_node) {
            inner.active_node = None;
            inner.active_control = None;
            inner.active_self_only = false;
        } else if in_root(&inner, inner.active_control) {
            inner.active_control = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use diting_html5ever::{LocalName, QualName, ns};

    use crate::tree::Attribute;
    use crate::{DomTree, NodeData, NodeId, ShadowRootMode, parse_html};

    fn mk_el(tree: &DomTree, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
        let converted = attrs
            .iter()
            .map(|(k, v)| Attribute {
                name: QualName::new(None, ns!(), LocalName::from(*k)),
                value: (*v).to_string(),
            })
            .collect();
        tree.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from(tag)),
            attrs: converted,
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        })
    }

    #[test]
    fn within_id_index_and_simple_selectors_match_spec_across_mutations() {
        let tree = parse_html("<html><body><div id='host-box' class='card'></div></body></html>");
        let root = mk_el(&tree, "html", &[("id", "frame-root")]);
        tree.set_subdoc_root(root, true);
        let body = mk_el(&tree, "body", &[]);
        let first = mk_el(&tree, "div", &[("id", "dup"), ("class", "card hot")]);
        let second = mk_el(&tree, "span", &[("id", "dup"), ("class", "hot")]);
        let target = mk_el(&tree, "button", &[("id", "btn"), ("data-k", "1")]);
        let host = mk_el(&tree, "div", &[("id", "shadow-host")]);
        tree.append_child(root, body);
        tree.append_child(body, first);
        tree.append_child(body, second);
        tree.append_child(body, target);
        tree.append_child(body, host);

        // Shadow DOM encapsulation: ID inside shadow tree must not leak to get_element_by_id_within.
        let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let inner = mk_el(&tree, "div", &[("id", "secret-shadow-id")]);
        tree.append_child(sr, inner);

        assert_eq!(
            tree.get_element_by_id_within(root, "frame-root"),
            Some(root)
        );
        assert_eq!(tree.get_descendant_by_id_within(root, "frame-root"), None);
        assert_eq!(tree.get_element_by_id_within(root, "dup"), Some(first));
        assert_eq!(tree.get_element_by_id_within(root, "btn"), Some(target));
        assert_eq!(
            tree.get_element_by_id_within(root, "secret-shadow-id"),
            None
        );
        assert_eq!(tree.get_element_by_id_within(root, "host-box"), None);

        // Simple selector fast paths on detached/iframe subtree match tree order & strict descendants.
        assert_eq!(
            tree.query_selector_from(root, "#btn").unwrap(),
            Some(target)
        );
        assert_eq!(tree.query_selector_from(root, "#frame-root").unwrap(), None);
        assert_eq!(
            tree.query_selector_all_from(root, ".hot").unwrap(),
            vec![first, second]
        );
        assert_eq!(
            tree.query_selector_all_from(root, "span.hot").unwrap(),
            vec![second]
        );
        assert_eq!(
            tree.query_selector_all_from(root, "[data-k]").unwrap(),
            vec![target]
        );
        assert_eq!(
            tree.query_selector_all_from(root, "#dup").unwrap(),
            vec![first, second]
        );
        // Invalid selectors still error.
        assert!(tree.query_selector_from(root, ".123invalid").is_err());
        assert!(tree.query_selector_all_from(root, "#123invalid").is_err());

        // Dynamic ID mutation and detachment invalidate within_id_cache immediately.
        tree.set_attribute_noted(first, "id", "renamed");
        assert_eq!(tree.get_element_by_id_within(root, "dup"), Some(second));
        assert_eq!(tree.get_element_by_id_within(root, "renamed"), Some(first));
        tree.detach(second);
        assert_eq!(tree.get_element_by_id_within(root, "dup"), None);
    }

    #[test]
    fn detached_state_flips_do_not_bump_main_layout_epoch() {
        let tree = parse_html("<html><body><button id='main-btn'>M</button></body></html>");
        let main_btn = tree.get_element_by_id("main-btn").unwrap();
        let iframe_root = mk_el(&tree, "html", &[]);
        let iframe_btn = mk_el(&tree, "button", &[("id", "sub-btn")]);
        tree.append_child(iframe_root, iframe_btn);
        tree.set_subdoc_root(iframe_root, true);

        let main_le0 = tree.layout_epoch();
        let within_e0 = tree.within_epoch();

        // Focusing, hovering, and activating inside the detached iframe must NOT bump main layout_epoch.
        tree.set_focused_node(Some(iframe_btn));
        tree.set_focus_visible_ex(Some(iframe_btn), true, Some(true), false);
        tree.set_hovered_node(Some(iframe_btn));
        tree.set_active_node_mode(Some(iframe_btn), false);
        tree.set_active_control(Some(iframe_btn));
        tree.set_active_node_mode(None, false);
        tree.set_hovered_node(None);
        tree.set_focused_node(None);

        assert_eq!(
            tree.layout_epoch(),
            main_le0,
            "detached iframe interaction state flips must not invalidate main-document layout_epoch"
        );
        assert!(
            tree.within_epoch() > within_e0,
            "detached iframe interaction state flips must bump within_epoch"
        );

        // Connected main-document focus MUST bump main layout_epoch.
        tree.set_focused_node(Some(main_btn));
        assert!(tree.layout_epoch() > main_le0);
        let main_le1 = tree.layout_epoch();
        // Moving focus from main-document node into detached iframe MUST also bump main layout_epoch
        // so the old main element loses :focus!
        tree.set_focused_node(Some(iframe_btn));
        assert!(tree.layout_epoch() > main_le1);
    }
}
