//! Clone and import nodes.
//!
//! `clone_node` copies within one tree. `import_node_from` copies out of
//! another tree. Shadow roots are not cloned; template contents are a
//! separate document node and get their own copy.

use std::rc::Rc;

use rustc_hash::FxHashSet;

use super::style_epoch::{is_stylesheet_element, node_has_inline_style};
use super::{DomTree, DomTreeInner, Node, NodeData, NodeId, ShadowRoot};

fn take_template_contents(data: &mut NodeData) -> Option<NodeId> {
    match data {
        NodeData::Element {
            template_contents, ..
        } => template_contents.take(),
        _ => None,
    }
}

#[inline]
fn alloc_node_inner(dest: &mut DomTreeInner, data: NodeData, saw_id: &mut bool) -> NodeId {
    let slot = if let Some(slot) = dest.free_list.pop() {
        slot
    } else {
        let idx = dest.nodes.len() as u32;
        dest.nodes.push(None);
        if dest.generations.len() <= idx as usize {
            dest.generations.resize(idx as usize + 1, 0);
        }
        dest.attr_revs.push(0);
        idx
    };
    let id = NodeId::from_slot(slot, dest.generations[slot as usize]);
    if let NodeData::Element {
        ref name,
        ref attrs,
        ..
    } = data
    {
        if name.local.as_str() == "base" {
            dest.base_ever = true;
        }
        if super::id_index::is_named_doc_item_candidate(name, attrs) {
            dest.named_doc_item_nodes.insert(id);
        }
        if let Some(id_attr) = attrs
            .iter()
            .find(|a| a.name.ns.is_empty() && a.name.local.as_str() == "id")
            && !id_attr.value.is_empty()
        {
            *saw_id = true;
            if let Some(&existing) = dest.id_index.get(&id_attr.value) {
                if existing != id {
                    dest.id_index.remove(&id_attr.value);
                    dest.fast_aux.bump_id_index_gen();
                    dest.dup_ids.insert(id_attr.value.clone());
                }
            } else if !dest.dup_ids.contains(&id_attr.value) {
                dest.id_index.insert(id_attr.value.clone(), id);
                dest.fast_aux.bump_id_index_gen();
            }
        }
    }
    dest.nodes[id.index()] = Some(Node {
        parent: None,
        first_child: None,
        last_child: None,
        prev_sibling: None,
        next_sibling: None,
        child_count: 0,
        data,
    });
    dest.live_nodes += 1;
    id
}

#[inline]
fn link_fresh_child_inner(dest: &mut DomTreeInner, parent_id: NodeId, child_id: NodeId) {
    let old_last = dest
        .nodes
        .get(parent_id.index())
        .and_then(|n| n.as_ref())
        .and_then(|n| n.last_child);
    if let Some(Some(child)) = dest.nodes.get_mut(child_id.index()) {
        child.parent = Some(parent_id);
        child.prev_sibling = old_last;
        child.next_sibling = None;
    }
    if let Some(old_last_id) = old_last
        && let Some(Some(old_last_node)) = dest.nodes.get_mut(old_last_id.index())
    {
        old_last_node.next_sibling = Some(child_id);
    }
    if let Some(Some(parent)) = dest.nodes.get_mut(parent_id.index()) {
        if parent.first_child.is_none() {
            parent.first_child = Some(child_id);
        }
        parent.last_child = Some(child_id);
        parent.child_count = parent.child_count.saturating_add(1);
    }
    dest.fast_aux.bump_link_topo();
}

#[inline]
fn push_source_children_rev(
    src: &DomTreeInner,
    src_parent: NodeId,
    dest_parent: Option<NodeId>,
    in_template: bool,
    stack: &mut Vec<(Option<NodeId>, NodeId, bool)>,
) {
    let mut cur = src
        .nodes
        .get(src_parent.index())
        .and_then(|n| n.as_ref())
        .and_then(|n| n.last_child);
    let cap = src.nodes.len();
    let mut steps = 0usize;
    while let Some(cid) = cur {
        steps += 1;
        if steps > cap {
            break;
        }
        stack.push((dest_parent, cid, in_template));
        cur = src
            .nodes
            .get(cid.index())
            .and_then(|n| n.as_ref())
            .and_then(|n| n.prev_sibling);
    }
}

fn count_clone_subtree_inner(inner: &DomTreeInner, root: NodeId, deep: bool) -> usize {
    let cap = inner.nodes.len();
    let has_shadows = !inner.shadow_roots_by_host.is_empty();
    let mut stack: Vec<(NodeId, bool)> = Vec::with_capacity(16);
    stack.push((root, deep));
    let mut count = 0usize;
    while let Some((id, recurse)) = stack.pop() {
        if count >= cap {
            break;
        }
        if inner.generations.get(id.index()).copied() != Some(id.generation()) {
            continue;
        }
        let Some(node) = inner.nodes.get(id.index()).and_then(Option::as_ref) else {
            continue;
        };
        count += 1;
        if let NodeData::Element {
            template_contents: Some(tc),
            ..
        } = &node.data
        {
            count += 1;
            if recurse {
                let mut c = inner
                    .nodes
                    .get(tc.index())
                    .and_then(Option::as_ref)
                    .and_then(|n| n.first_child);
                let mut steps = 0usize;
                while let Some(cid) = c {
                    steps += 1;
                    if steps > cap {
                        break;
                    }
                    stack.push((cid, true));
                    c = inner
                        .nodes
                        .get(cid.index())
                        .and_then(Option::as_ref)
                        .and_then(|n| n.next_sibling);
                }
            }
        }
        if has_shadows
            && let Some(&sr) = inner.shadow_roots_by_host.get(&id)
            && inner.shadow_root_flags.get(&sr).is_some_and(|f| f.clonable)
        {
            count += 1;
            let mut c = inner
                .nodes
                .get(sr.index())
                .and_then(Option::as_ref)
                .and_then(|n| n.first_child);
            let mut steps = 0usize;
            while let Some(cid) = c {
                steps += 1;
                if steps > cap {
                    break;
                }
                stack.push((cid, true));
                c = inner
                    .nodes
                    .get(cid.index())
                    .and_then(Option::as_ref)
                    .and_then(|n| n.next_sibling);
            }
        }
        if recurse {
            let mut c = node.first_child;
            let mut steps = 0usize;
            while let Some(cid) = c {
                steps += 1;
                if steps > cap {
                    break;
                }
                stack.push((cid, true));
                c = inner
                    .nodes
                    .get(cid.index())
                    .and_then(Option::as_ref)
                    .and_then(|n| n.next_sibling);
            }
        }
    }
    count
}

#[inline]
fn push_children_rev_clone(
    inner: &DomTreeInner,
    src_parent: NodeId,
    dest_parent: NodeId,
    stack: &mut Vec<(Option<NodeId>, NodeId, bool)>,
    cap: usize,
) {
    let mut cur = inner
        .nodes
        .get(src_parent.index())
        .and_then(Option::as_ref)
        .and_then(|n| n.last_child);
    let mut steps = 0usize;
    while let Some(cid) = cur {
        steps += 1;
        if steps > cap {
            break;
        }
        stack.push((Some(dest_parent), cid, true));
        cur = inner
            .nodes
            .get(cid.index())
            .and_then(Option::as_ref)
            .and_then(|n| n.prev_sibling);
    }
}

impl DomTree {
    /// Single-borrow scan checking whether `root`'s shadow-including subtree
    /// contains any custom-element candidate (an element whose local name
    /// contains `-` or that carries a null-namespace `is` attribute).
    /// Returns `false` when no custom-element upgrade/connect work is possible.
    pub fn subtree_has_custom_element_candidate(&self, root: NodeId, include_root: bool) -> bool {
        let inner = self.inner.borrow();
        if inner.generations.get(root.index()).copied() != Some(root.generation()) {
            return false;
        }
        if inner
            .nodes
            .get(root.index())
            .and_then(Option::as_ref)
            .is_none()
        {
            return false;
        }
        let has_shadows = !inner.shadow_roots_by_host.is_empty();
        let cap = inner.nodes.len();
        let mut stack: Vec<NodeId> = Vec::with_capacity(16);
        stack.push(root);
        let mut visited = 0usize;
        while let Some(id) = stack.pop() {
            visited += 1;
            if visited > cap {
                break;
            }
            let Some(node) = inner.nodes.get(id.index()).and_then(Option::as_ref) else {
                continue;
            };
            if (include_root || id != root)
                && let NodeData::Element { name, attrs, .. } = &node.data
            {
                if name.local.as_str().as_bytes().contains(&b'-') {
                    return true;
                }
                if attrs
                    .iter()
                    .any(|a| a.name.ns.is_empty() && a.name.local.as_str() == "is")
                {
                    return true;
                }
            }
            if has_shadows && let Some(&sr) = inner.shadow_roots_by_host.get(&id) {
                stack.push(sr);
            }
            let mut child = node.first_child;
            let mut steps = 0usize;
            while let Some(cid) = child {
                steps += 1;
                if steps > cap {
                    break;
                }
                stack.push(cid);
                child = inner
                    .nodes
                    .get(cid.index())
                    .and_then(Option::as_ref)
                    .and_then(|n| n.next_sibling);
            }
        }
        false
    }

    /// Clone one node within this tree without attaching the clone.
    ///
    /// Runs in a single `RefCell` mutable borrow, pre-reserving arena storage
    /// and omitting connected/iframe layout & match-dirty epoch bumps because
    /// the freshly cloned subtree is detached.
    pub fn clone_node(&self, source_node_id: NodeId, deep: bool) -> Option<NodeId> {
        let mut inner = self.inner.borrow_mut();
        // DOM cloneNode is not defined for ShadowRoot nodes. A host clone keeps
        // its light subtree only (unless its shadow root has `clonable = true`).
        if inner.shadow_roots.contains_key(&source_node_id) {
            return None;
        }
        if inner.generations.get(source_node_id.index()).copied()
            != Some(source_node_id.generation())
        {
            return None;
        }
        inner
            .nodes
            .get(source_node_id.index())
            .and_then(Option::as_ref)?;

        let orig_cap = inner.nodes.len();
        let src_has_cdata = !inner.cdata_nodes.is_empty();
        let src_has_nonces = !inner.hidden_nonces.is_empty();
        let src_has_eof_scripts = !inner.eof_unclosed_scripts.is_empty();
        let src_has_shadows = !inner.shadow_roots_by_host.is_empty();

        // Pre-reserve arena capacity in one shot for deep clones (e.g. `<template>`).
        if deep {
            let est = count_clone_subtree_inner(&inner, source_node_id, true);
            let grow = est.saturating_sub(inner.free_list.len());
            if grow > 0 {
                inner.nodes.reserve(grow);
                inner.generations.reserve(grow);
                inner.attr_revs.reserve(grow);
            }
        }

        let mut saw_id = false;
        let mut allocated: u64 = 0;
        let mut cloned_root: Option<NodeId> = None;
        let mut stack: Vec<(Option<NodeId>, NodeId, bool)> =
            Vec::with_capacity(if deep { 16 } else { 2 });
        stack.push((None, source_node_id, deep));

        let mut steps = 0usize;
        while let Some((dest_parent, src_id, recurse)) = stack.pop() {
            steps += 1;
            if steps > orig_cap.saturating_add(16) {
                break;
            }
            let (mut source_data, has_kids) = {
                if inner.generations.get(src_id.index()).copied() != Some(src_id.generation()) {
                    continue;
                }
                let Some(node) = inner.nodes.get(src_id.index()).and_then(Option::as_ref) else {
                    continue;
                };
                (node.data.clone(), node.first_child.is_some())
            };
            let src_contents = take_template_contents(&mut source_data);
            let new_id = alloc_node_inner(&mut inner, source_data, &mut saw_id);
            allocated += 1;

            if src_has_cdata && inner.cdata_nodes.contains(&src_id) {
                inner.cdata_nodes.insert(new_id);
            }
            if src_has_nonces && let Some(hn) = inner.hidden_nonces.get(&src_id).cloned() {
                inner.hidden_nonces.insert(new_id, hn);
            }
            if src_has_eof_scripts && inner.eof_unclosed_scripts.contains(&src_id) {
                inner.eof_unclosed_scripts.insert(new_id);
            }
            if let Some(parent) = dest_parent {
                link_fresh_child_inner(&mut inner, parent, new_id);
            } else {
                cloned_root = Some(new_id);
            }

            // Push in reverse order of LIFO processing: light children first so
            // template contents / shadow root process cleanly, or light children
            // last (both preserve exact per-parent child order).
            if recurse && has_kids {
                push_children_rev_clone(&inner, src_id, new_id, &mut stack, orig_cap);
            }

            if let Some(src_tc) = src_contents {
                let dest_tc = alloc_node_inner(&mut inner, NodeData::DocumentFragment, &mut saw_id);
                allocated += 1;
                if let Some(Some(host_node)) = inner.nodes.get_mut(new_id.index())
                    && let NodeData::Element {
                        template_contents, ..
                    } = &mut host_node.data
                {
                    *template_contents = Some(dest_tc);
                }
                inner.template_hosts_by_contents.insert(dest_tc, new_id);
                if recurse {
                    push_children_rev_clone(&inner, src_tc, dest_tc, &mut stack, orig_cap);
                }
            }

            if src_has_shadows
                && let Some(&src_sr) = inner.shadow_roots_by_host.get(&src_id)
                && let Some(&flags) = inner.shadow_root_flags.get(&src_sr)
                && flags.clonable
                && let Some(info) = inner.shadow_roots.get(&src_sr).copied()
            {
                let dest_sr = alloc_node_inner(&mut inner, NodeData::DocumentFragment, &mut saw_id);
                allocated += 1;
                inner.shadow_roots.insert(
                    dest_sr,
                    ShadowRoot {
                        id: dest_sr,
                        host: new_id,
                        mode: info.mode,
                    },
                );
                inner.shadow_roots_by_host.insert(new_id, dest_sr);
                inner.shadow_root_flags.insert(dest_sr, flags);
                super::shadow::on_shadow_root_added(&mut inner, new_id, dest_sr);
                push_children_rev_clone(&inner, src_sr, dest_sr, &mut stack, orig_cap);
            }
        }

        if allocated > 0 {
            inner.epoch_gen = inner.epoch_gen.wrapping_add(allocated);
            inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        }

        cloned_root
    }

    pub fn import_children_from(&self, parent_id: NodeId, source: &DomTree, source_node: NodeId) {
        if !Rc::ptr_eq(&self.inner, &source.inner) {
            let _ = self.import_bulk_distinct(Some(parent_id), source, source_node, true);
            return;
        }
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

    /// Single-borrow fast path when `self` and `source` are distinct `DomTree`
    /// instances (100% of `innerHTML`, `DOMParser`, and `document.write`
    /// imports): holds one shared borrow of `source` and one mutable borrow of
    /// `self`, skipping per-node cycle checks, detaches, child `Vec` allocs,
    /// and redundant epoch/style/match-dirty updates.
    fn import_bulk_distinct(
        &self,
        root_parent: Option<NodeId>,
        source: &DomTree,
        source_node_id: NodeId,
        children_only: bool,
    ) -> Option<NodeId> {
        let src = source.inner.borrow();
        let mut dest = self.inner.borrow_mut();

        let effective_root_parent =
            root_parent.filter(|pid| dest.nodes.get(pid.index()).is_some_and(Option::is_some));

        let mut stack: Vec<(Option<NodeId>, NodeId, bool)> = Vec::with_capacity(32);
        let mut top_level_remaining: usize;
        if children_only {
            push_source_children_rev(
                &src,
                source_node_id,
                effective_root_parent,
                false,
                &mut stack,
            );
            top_level_remaining = stack.len();
            if top_level_remaining == 0 {
                return None;
            }
        } else {
            stack.push((effective_root_parent, source_node_id, false));
            top_level_remaining = 1;
        }

        let src_has_cdata = !src.cdata_nodes.is_empty();
        let src_has_eof_scripts = !src.eof_unclosed_scripts.is_empty();
        let src_has_shadows = !src.shadow_roots_by_host.is_empty();

        let mut imported_root = None;
        let mut attached_roots: Vec<NodeId> = Vec::with_capacity(top_level_remaining);
        let mut visited: FxHashSet<NodeId> = FxHashSet::default();
        let mut allocated: u64 = 0;
        let mut inline_style_count: usize = 0;
        let mut stylesheet_elem_count: usize = 0;
        let mut saw_id = false;
        let mut attached_shadow_roots = false;

        while let Some((dest_parent, src_id, in_template)) = stack.pop() {
            let is_top_level = dest_parent == effective_root_parent
                && effective_root_parent.is_some()
                && !in_template
                && top_level_remaining > 0;
            if !visited.insert(src_id) {
                if is_top_level {
                    top_level_remaining -= 1;
                }
                continue;
            }
            let Some(src_node) = src.nodes.get(src_id.index()).and_then(Option::as_ref) else {
                if is_top_level {
                    top_level_remaining -= 1;
                }
                continue;
            };
            let mut node_data = src_node.data.clone();
            let src_contents = take_template_contents(&mut node_data);

            let new_id = alloc_node_inner(&mut dest, node_data, &mut saw_id);
            allocated += 1;

            if !in_template && let Some(Some(n)) = dest.nodes.get(new_id.index()) {
                if node_has_inline_style(n) {
                    inline_style_count += 1;
                }
                if is_stylesheet_element(n) {
                    stylesheet_elem_count += 1;
                }
            }

            if src_has_cdata && src.cdata_nodes.contains(&src_id) {
                dest.cdata_nodes.insert(new_id);
            }
            if src_has_eof_scripts && src.eof_unclosed_scripts.contains(&src_id) {
                dest.eof_unclosed_scripts.insert(new_id);
            }
            if let Some(parent) = dest_parent {
                link_fresh_child_inner(&mut dest, parent, new_id);
            }
            if is_top_level {
                attached_roots.push(new_id);
                top_level_remaining -= 1;
            }
            if imported_root.is_none() {
                imported_root = Some(new_id);
            }

            // Remap `<template>` contents into a fresh DocumentFragment in `dest`.
            if let Some(src_contents) = src_contents {
                let dest_contents =
                    alloc_node_inner(&mut dest, NodeData::DocumentFragment, &mut saw_id);
                allocated += 1;
                if let Some(Some(host_node)) = dest.nodes.get_mut(new_id.index())
                    && let NodeData::Element {
                        template_contents, ..
                    } = &mut host_node.data
                {
                    *template_contents = Some(dest_contents);
                }
                dest.template_hosts_by_contents
                    .insert(dest_contents, new_id);
                push_source_children_rev(&src, src_contents, Some(dest_contents), true, &mut stack);
            }

            if src_has_shadows
                && let Some(&src_sr) = src.shadow_roots_by_host.get(&src_id)
                && let Some(info) = src.shadow_roots.get(&src_sr)
                && dest
                    .nodes
                    .get(new_id.index())
                    .and_then(Option::as_ref)
                    .is_some_and(Node::is_element)
                && !dest.shadow_roots_by_host.contains_key(&new_id)
            {
                let dest_sr = alloc_node_inner(&mut dest, NodeData::DocumentFragment, &mut saw_id);
                allocated += 1;
                dest.shadow_roots.insert(
                    dest_sr,
                    ShadowRoot {
                        id: dest_sr,
                        host: new_id,
                        mode: info.mode,
                    },
                );
                dest.shadow_roots_by_host.insert(new_id, dest_sr);
                if let Some(&flags) = src.shadow_root_flags.get(&src_sr) {
                    dest.shadow_root_flags.insert(dest_sr, flags);
                }
                super::shadow::on_shadow_root_added(&mut dest, new_id, dest_sr);
                attached_shadow_roots = true;
                push_source_children_rev(&src, src_sr, Some(dest_sr), in_template, &mut stack);
            }

            push_source_children_rev(&src, src_id, Some(new_id), in_template, &mut stack);
        }

        if allocated > 0 {
            dest.epoch_gen = dest.epoch_gen.wrapping_add(allocated);
            dest.mutate_gen = dest.mutate_gen.wrapping_add(1);
        }
        if let Some(pid) = effective_root_parent
            && !attached_roots.is_empty()
        {
            super::id_index::maybe_invalidate_exact_attr_on_insert_slice(
                &mut dest,
                &attached_roots,
            );
            if dest.has_any_match_cache() {
                dest.stamp_match_dirty(|d| {
                    d.parent_zone(pid);
                    for &r in &attached_roots {
                        d.inserted(r);
                    }
                });
            }
            let anc = super::style_epoch::ancestor_info_inner(&dest, pid);
            if anc.connected {
                dest.bump_main_layout_epoch();
                dest.structure_epoch_gen = dest.structure_epoch_gen.wrapping_add(1);
                dest.inline_style_count += inline_style_count;
                dest.stylesheet_elem_count += stylesheet_elem_count;
                if anc.inside_style || stylesheet_elem_count > 0 {
                    dest.stylesheet_epoch_gen = dest.stylesheet_epoch_gen.wrapping_add(1);
                }
                if !anc.crossed_shadow && dest.id_index_complete && saw_id {
                    dest.id_index_complete = false;
                }
                if anc.crossed_shadow && saw_id {
                    dest.within_id_struct_gen = dest.within_id_struct_gen.wrapping_add(1);
                }
            } else {
                dest.within_epoch_gen = dest.within_epoch_gen.wrapping_add(1);
                dest.within_structure_epoch_gen = dest.within_structure_epoch_gen.wrapping_add(1);
                if saw_id {
                    dest.within_id_struct_gen = dest.within_id_struct_gen.wrapping_add(1);
                }
                if anc.inside_style || stylesheet_elem_count > 0 || attached_shadow_roots {
                    dest.within_stylesheet_epoch_gen =
                        dest.within_stylesheet_epoch_gen.wrapping_add(1);
                }
            }
        } else if attached_shadow_roots {
            dest.within_epoch_gen = dest.within_epoch_gen.wrapping_add(1);
            dest.within_structure_epoch_gen = dest.within_structure_epoch_gen.wrapping_add(1);
            dest.within_stylesheet_epoch_gen = dest.within_stylesheet_epoch_gen.wrapping_add(1);
        }

        imported_root
    }

    fn import_subtree_inner(
        &self,
        root_parent: Option<NodeId>,
        source: &DomTree,
        source_node_id: NodeId,
    ) -> Option<NodeId> {
        if !Rc::ptr_eq(&self.inner, &source.inner) {
            return self.import_bulk_distinct(root_parent, source, source_node_id, false);
        }
        // Fallback when importing within the exact same `DomTree` instance.
        let mut imported_root = None;
        let mut visited: FxHashSet<NodeId> = FxHashSet::default();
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
            if imported_root.is_none() {
                imported_root = Some(new_id);
            }

            if let Some(src_contents) = src_contents {
                let dest_contents = self.new_node(NodeData::DocumentFragment);
                self.set_template_contents(new_id, dest_contents);
                for child_id in source.children(src_contents).into_iter().rev() {
                    stack.push((Some(dest_contents), child_id));
                }
            }

            if let Some(src_sr) = source.shadow_root(src_id)
                && let Some(info) = source.shadow_root_info(src_sr)
            {
                let flags = source.shadow_root_flags(src_sr);
                if let Ok(dest_sr) = self.attach_shadow_root(new_id, info.mode) {
                    self.set_shadow_root_flags(dest_sr, flags);
                    for child_id in source.children(src_sr).into_iter().rev() {
                        stack.push((Some(dest_sr), child_id));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ShadowRootFlags, ShadowRootMode, parse_html};
    use diting_html5ever::{LocalName, QualName, ns};

    #[test]
    fn import_children_bulk_preserves_order_templates_shadows_ids_and_style_counters() {
        let dest = parse_html("<html><body><div id='host'></div></body></html>");
        let host = dest.get_element_by_id("host").unwrap();
        let ss0 = dest.stylesheet_epoch();
        let inline0 = dest.inline_style_count();

        let src = parse_html(
            "<html><body>\
             <ul id='list'><li style='color:red'>one</li><li>two</li></ul>\
             <template id='tpl'><span style='color:blue'>inert</span><style>.x{}</style></template>\
             <div id='shost'></div>\
             </body></html>",
        );
        let src_body = src.query_selector("body").unwrap().unwrap();
        let src_shost = src.get_element_by_id("shost").unwrap();
        let sr = src
            .attach_shadow_root(src_shost, ShadowRootMode::Open)
            .unwrap();
        src.set_shadow_root_flags(
            sr,
            ShadowRootFlags {
                delegates_focus: true,
                clonable: true,
                serializable: false,
                manual_slots: false,
            },
        );
        let sr_style = src.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from("style")),
            attrs: Vec::new(),
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        src.append_child(sr, sr_style);

        dest.import_children_from(host, &src, src_body);

        // Exact child order preserved under host.
        let kids = dest.children(host);
        assert_eq!(kids.len(), 3);
        let list = dest.get_element_by_id("list").unwrap();
        assert_eq!(list, kids[0]);
        assert_eq!(dest.children(list).len(), 2);

        // Template contents remapped cleanly and kept inert from connected style counters.
        let tpl = dest.get_element_by_id("tpl").unwrap();
        let tpl_c = dest.template_contents_existing(tpl).unwrap();
        assert_eq!(dest.children(tpl_c).len(), 2);
        assert_eq!(dest.inline_style_count(), inline0 + 1);

        // Shadow root + flags + <style> child inside shadow root imported and counted.
        let shost = dest.get_element_by_id("shost").unwrap();
        let dest_sr = dest.shadow_root(shost).unwrap();
        assert!(dest.shadow_root_flags(dest_sr).delegates_focus);
        assert_eq!(dest.children(dest_sr).len(), 1);
        assert!(dest.stylesheet_epoch() > ss0);
    }

    #[test]
    fn import_detached_subtree_bulk_and_self_import_fallback() {
        let src = parse_html("<html><body><p><span>hello</span></p></body></html>");
        let src_html = src.query_selector("html").unwrap().unwrap();
        let dest = DomTree::new();
        let imported = dest.import_detached_subtree_from(&src, src_html).unwrap();
        assert!(!dest.is_connected(imported));
        assert_eq!(dest.text_content(imported), "hello");

        // Self-import (Rc::ptr_eq) must not panic on overlapping RefCell borrows.
        let dup = dest.import_detached_subtree_from(&dest, imported).unwrap();
        assert_ne!(dup, imported);
        assert_eq!(dest.text_content(dup), "hello");
    }

    #[test]
    fn clone_node_single_borrow_preserves_template_clonable_shadow_and_skips_layout_epoch() {
        let tree = parse_html(
            "<html><body>\
             <div id='wrap'><template id='tpl'><section><span class='a'>hi</span></section></template>\
             <div id='shost'></div></div>\
             </body></html>",
        );
        let shost = tree.get_element_by_id("shost").unwrap();
        let sr = tree
            .attach_shadow_root(shost, ShadowRootMode::Open)
            .unwrap();
        tree.set_shadow_root_flags(
            sr,
            ShadowRootFlags {
                delegates_focus: true,
                clonable: true,
                serializable: true,
                manual_slots: false,
            },
        );
        let sr_text = tree.new_node(NodeData::Text {
            contents: "inside shadow".into(),
        });
        tree.append_child(sr, sr_text);

        let wrap = tree.get_element_by_id("wrap").unwrap();
        let layout0 = tree.layout_epoch();
        let within0 = tree.within_epoch();
        let cloned = tree.clone_node(wrap, true).unwrap();
        assert!(!tree.is_connected(cloned));
        // Cloning into a detached subtree must not bump layout or within epochs.
        assert_eq!(tree.layout_epoch(), layout0);
        assert_eq!(tree.within_epoch(), within0);

        let kids = tree.children(cloned);
        assert_eq!(kids.len(), 2);
        let cloned_tpl = kids[0];
        let tpl_c = tree.template_contents_existing(cloned_tpl).unwrap();
        assert_eq!(tree.text_content(tpl_c), "hi");

        let cloned_shost = kids[1];
        let cloned_sr = tree.shadow_root(cloned_shost).unwrap();
        assert_ne!(cloned_sr, sr);
        let flags = tree.shadow_root_flags(cloned_sr);
        assert!(flags.delegates_focus && flags.clonable && flags.serializable);
        assert_eq!(tree.text_content(cloned_sr), "inside shadow");
    }

    #[test]
    fn subtree_custom_element_candidate_detects_hyphen_and_is_attr() {
        let plain = parse_html("<html><body><div><span>hello</span></div></body></html>");
        let plain_body = plain.query_selector("body").unwrap().unwrap();
        assert!(!plain.subtree_has_custom_element_candidate(plain_body, true));

        let with_ce = parse_html("<html><body><div><my-widget>ok</my-widget></div></body></html>");
        let ce_body = with_ce.query_selector("body").unwrap().unwrap();
        assert!(with_ce.subtree_has_custom_element_candidate(ce_body, false));

        let with_is = parse_html("<html><body><button is='fancy-btn'>click</button></body></html>");
        let is_body = with_is.query_selector("body").unwrap().unwrap();
        assert!(with_is.subtree_has_custom_element_candidate(is_body, false));
    }
}
