//! Parsed fragments and template documents.
//!
//! `fragment_root` is the node whose children are the fragment as written.
//! `template_contents` is the separate document behind a `<template>`.

use super::{DomTree, NodeData, NodeId};

impl DomTree {
    /// The node whose children are a parsed fragment's top-level nodes: the
    /// synthetic root `<html>` element html5ever wraps a fragment in, or the
    /// document if there is none. Importing this node's children reproduces the
    /// fragment as written.
    ///
    /// This must NOT descend into a synthesized `<body>`. A `<body>` child of
    /// the root only appears when the fragment is parsed in the `<html>`
    /// context (documentElement.innerHTML), where html5ever's "before head"
    /// mode synthesizes both `<head>` and `<body>`; returning the body there
    /// dropped the head siblings. Every other element context leaves the
    /// parsed content directly under the root, so it is unaffected.
    pub fn fragment_root(&self) -> NodeId {
        let doc = self.document();
        for child in self.children(doc) {
            if let Some(n) = self.get_node(child)
                && n.as_element()
                    .map(|name| name.local.as_str() == "html")
                    .unwrap_or(false)
            {
                return child;
            }
        }
        doc
    }

    /// Bind `contents_id` as the `template_contents` DocumentFragment of
    /// `host_id` and record the reverse host edge for cycle detection.
    pub(crate) fn set_template_contents(&self, host_id: NodeId, contents_id: NodeId) -> bool {
        let mut inner = self.inner.borrow_mut();
        let mut prev_contents = None;
        let bound = if let Some(Some(node)) = inner.nodes.get_mut(host_id.index()) {
            if let NodeData::Element {
                template_contents, ..
            } = &mut node.data
            {
                prev_contents = template_contents.replace(contents_id);
                true
            } else {
                false
            }
        } else {
            false
        };
        if bound {
            if let Some(old) = prev_contents
                && old != contents_id
                && inner.template_hosts_by_contents.get(&old) == Some(&host_id)
            {
                inner.template_hosts_by_contents.remove(&old);
            }
            inner
                .template_hosts_by_contents
                .insert(contents_id, host_id);
        }
        bound
    }

    /// Return the template contents document for a `<template>` element,
    /// allocating one on demand for created templates — `.content` must be
    /// usable whether or not the parser pre-created it.
    ///
    /// Returns `None` for a non-element node.
    pub fn template_contents(&self, node_id: NodeId) -> Option<NodeId> {
        {
            let inner = self.inner.borrow();
            let node = inner.nodes.get(node_id.index())?.as_ref()?;
            match &node.data {
                NodeData::Element {
                    template_contents, ..
                } => {
                    if let Some(existing) = *template_contents {
                        return Some(existing);
                    }
                }
                _ => return None,
            }
        }

        // Borrow released above: `new_node` takes its own mutable borrow.
        // Matches what the tree sink allocates for a parsed template.
        let contents = self.new_node(NodeData::DocumentFragment);
        self.set_template_contents(node_id, contents)
            .then_some(contents)
    }

    /// Return the existing `template_contents` DocumentFragment of `node_id`
    /// without allocating one on demand.
    #[inline]
    pub fn template_contents_existing(&self, node_id: NodeId) -> Option<NodeId> {
        let inner = self.inner.borrow();
        let node = inner.nodes.get(node_id.index())?.as_ref()?;
        match &node.data {
            NodeData::Element {
                template_contents, ..
            } => *template_contents,
            _ => None,
        }
    }

    /// Return the `<template>` host element owning `contents_id`, if any.
    #[inline]
    pub fn template_host(&self, contents_id: NodeId) -> Option<NodeId> {
        let inner = self.inner.borrow();
        inner.template_hosts_by_contents.get(&contents_id).copied()
    }

    /// Detach `template_contents` ownership from `host_id` (used when
    /// Declarative Shadow DOM transfers ownership of `contents` to a shadow
    /// host before removing the `<template>` element).
    pub(crate) fn take_template_contents_ownership(&self, host_id: NodeId) -> Option<NodeId> {
        let mut inner = self.inner.borrow_mut();
        let taken = inner
            .nodes
            .get_mut(host_id.index())
            .and_then(|n| n.as_mut())
            .and_then(|node| match &mut node.data {
                NodeData::Element {
                    template_contents, ..
                } => template_contents.take(),
                _ => None,
            });
        if let Some(cid) = taken
            && inner.template_hosts_by_contents.get(&cid) == Some(&host_id)
        {
            inner.template_hosts_by_contents.remove(&cid);
        }
        taken
    }

    /// Single-borrow fast path for `Element.prototype.replaceChildren(...nodes)`.
    ///
    /// Atomically validates all preconditions, detaches all existing children of
    /// `parent_id`, unlinks each `new_children` node from its prior parent, and
    /// links `new_children` under `parent_id` in order — updating epochs, style
    /// counters, and incremental match stamps once.
    ///
    /// Returns `None` without mutating if any edge case is present (duplicates,
    /// ancestor/descendant overlap, shadow hosts, templates, special side-effect
    /// elements, connected elements carrying `id`s, or parser form owners) so the
    /// caller can fall back to the full spec path.
    /// On success returns `Some((old_children, parent_is_connected))`.
    pub fn replace_children_fast(
        &self,
        parent_id: NodeId,
        new_children: &[NodeId],
    ) -> Option<(Vec<NodeId>, bool)> {
        use rustc_hash::FxHashSet;

        #[inline]
        fn is_special_replace_tag(local: &str) -> bool {
            matches!(
                local,
                "iframe"
                    | "frame"
                    | "script"
                    | "style"
                    | "link"
                    | "details"
                    | "select"
                    | "option"
                    | "optgroup"
                    | "object"
                    | "embed"
                    | "dialog"
                    | "base"
                    | "form"
                    | "slot"
                    | "template"
                    | "img"
                    | "video"
                    | "audio"
                    | "source"
                    | "track"
                    | "picture"
                    | "meta"
                    | "textarea"
                    | "fieldset"
            )
        }

        fn scan_subtrees_safe(
            inner: &super::DomTreeInner,
            roots: &[NodeId],
            forbidden_descendants: &FxHashSet<NodeId>,
            forbidden_root: NodeId,
            check_roots_against_forbidden: bool,
        ) -> Option<(usize, bool)> {
            let has_shadow = !inner.shadow_roots_by_host.is_empty();
            let mut inline_styles = 0usize;
            let mut has_id = false;
            let cap = inner.nodes.len().saturating_add(16);
            let mut steps = 0usize;
            let mut stack: Vec<(NodeId, bool)> = Vec::with_capacity(roots.len().saturating_mul(2));
            for &r in roots {
                stack.push((r, true));
            }
            while let Some((id, is_top_root)) = stack.pop() {
                steps += 1;
                if steps > cap {
                    return None;
                }
                if id == forbidden_root {
                    return None;
                }
                if (!is_top_root || check_roots_against_forbidden)
                    && forbidden_descendants.contains(&id)
                {
                    return None;
                }
                if has_shadow && inner.shadow_roots_by_host.contains_key(&id) {
                    return None;
                }
                let node = inner.nodes.get(id.index()).and_then(Option::as_ref)?;
                if let NodeData::Element {
                    name,
                    attrs,
                    template_contents,
                    ..
                } = &node.data
                {
                    if template_contents.is_some() {
                        return None;
                    }
                    let local = name.local.as_str();
                    if is_special_replace_tag(local) || local.contains('-') {
                        return None;
                    }
                    let is_input = local == "input";
                    for a in attrs {
                        if a.name.ns.is_empty() {
                            let al = a.name.local.as_str();
                            match al {
                                "style" => inline_styles += 1,
                                "id" if !a.value.is_empty() => has_id = true,
                                "is" | "nonce" | "popover" | "autofocus" => return None,
                                "form" if is_input => return None,
                                "type" if is_input && a.value.eq_ignore_ascii_case("radio") => {
                                    return None;
                                }
                                _ => {}
                            }
                        }
                    }
                }
                let mut child = node.first_child;
                let mut kid_steps = 0usize;
                while let Some(cid) = child {
                    kid_steps += 1;
                    if kid_steps > inner.nodes.len() {
                        return None;
                    }
                    stack.push((cid, false));
                    child = inner
                        .nodes
                        .get(cid.index())
                        .and_then(Option::as_ref)
                        .and_then(|n| n.next_sibling);
                }
            }
            Some((inline_styles, has_id))
        }

        let mut inner = self.inner.borrow_mut();
        if !inner.parser_form_owners.is_empty()
            || inner.generations.get(parent_id.index()).copied() != Some(parent_id.generation())
            || inner.shadow_roots.contains_key(&parent_id)
            || inner.shadow_roots_by_host.contains_key(&parent_id)
        {
            return None;
        }
        let parent_first_child = {
            let p = inner
                .nodes
                .get(parent_id.index())
                .and_then(Option::as_ref)?;
            if !inner.shadow_roots_by_host.is_empty()
                && p.parent
                    .is_some_and(|gp| inner.shadow_roots_by_host.contains_key(&gp))
            {
                return None;
            }
            match &p.data {
                NodeData::Element {
                    name,
                    template_contents: None,
                    ..
                } => {
                    let local = name.local.as_str();
                    if is_special_replace_tag(local)
                        || matches!(local, "head" | "html")
                        || local.contains('-')
                    {
                        return None;
                    }
                    p.first_child
                }
                _ => return None,
            }
        };

        let anc = super::style_epoch::ancestor_info_inner(&inner, parent_id);
        if anc.inside_style || anc.crossed_shadow {
            return None;
        }

        if parent_first_child.is_none() && new_children.is_empty() {
            return Some((Vec::new(), anc.connected));
        }

        // Collect ancestor chain of `parent_id` for O(depth) cycle checks.
        let mut parent_ancestors: Vec<NodeId> = Vec::with_capacity(16);
        {
            let mut cur = Some(parent_id);
            let mut hops = 0usize;
            while let Some(aid) = cur {
                hops += 1;
                if hops > inner.nodes.len() {
                    return None;
                }
                parent_ancestors.push(aid);
                cur = inner
                    .nodes
                    .get(aid.index())
                    .and_then(Option::as_ref)
                    .and_then(|n| n.parent);
            }
        }

        // Validate every incoming node and collect unique prior parents.
        let mut new_set: FxHashSet<NodeId> =
            FxHashSet::with_capacity_and_hasher(new_children.len(), Default::default());
        let mut prior_parents: Vec<NodeId> = Vec::new();
        for &cid in new_children {
            if cid == parent_id
                || inner.generations.get(cid.index()).copied() != Some(cid.generation())
                || inner.shadow_roots.contains_key(&cid)
                || inner.template_hosts_by_contents.contains_key(&cid)
                || parent_ancestors.contains(&cid)
                || !new_set.insert(cid)
            {
                return None;
            }
            let cn = inner.nodes.get(cid.index()).and_then(Option::as_ref)?;
            if !matches!(
                cn.data,
                NodeData::Element { .. } | NodeData::Text { .. } | NodeData::Comment { .. }
            ) {
                return None;
            }
            if let Some(op) = cn.parent {
                if op == parent_id {
                    return None;
                }
                if !prior_parents.contains(&op) {
                    prior_parents.push(op);
                }
            }
        }

        // Reject moving nodes out of a connected prior parent or special/shadow
        // prior parent (common case is detached `DOMParser` body or fragment).
        for &op in &prior_parents {
            if inner.shadow_roots.contains_key(&op) || inner.shadow_roots_by_host.contains_key(&op)
            {
                return None;
            }
            let op_anc = super::style_epoch::ancestor_info_inner(&inner, op);
            if op_anc.connected || op_anc.inside_style || op_anc.crossed_shadow {
                return None;
            }
        }

        // Collect existing children of `parent_id`.
        let mut old_children = Vec::new();
        {
            let mut cur = parent_first_child;
            let cap = inner.nodes.len();
            while let Some(oid) = cur {
                if old_children.len() >= cap || new_set.contains(&oid) {
                    return None;
                }
                let on = inner.nodes.get(oid.index()).and_then(Option::as_ref)?;
                old_children.push(oid);
                cur = on.next_sibling;
            }
        }

        // Validate both old and new subtrees before mutating anything.
        let (old_inline_styles, old_has_id) =
            scan_subtrees_safe(&inner, &old_children, &new_set, parent_id, true)?;
        let (new_inline_styles, new_has_id) =
            scan_subtrees_safe(&inner, new_children, &new_set, parent_id, false)?;
        if anc.connected && (old_has_id || new_has_id) {
            return None;
        }

        let has_match_cache = inner.has_any_match_cache();
        let mut has_state_anchor = false;
        if has_match_cache {
            for &oid in &old_children {
                if super::state::state_anchor_within(&inner, oid) {
                    has_state_anchor = true;
                    break;
                }
            }
            if !has_state_anchor {
                for &cid in new_children {
                    if super::state::state_anchor_within(&inner, cid) {
                        has_state_anchor = true;
                        break;
                    }
                }
            }
        }

        // 1. Unlink each incoming node from its prior parent (if any).
        for &cid in new_children {
            let (op, prev, next) = match inner.nodes.get(cid.index()).and_then(Option::as_ref) {
                Some(n) => (n.parent, n.prev_sibling, n.next_sibling),
                None => continue,
            };
            if let Some(op_id) = op {
                if let Some(p) = prev
                    && let Some(Some(pn)) = inner.nodes.get_mut(p.index())
                {
                    pn.next_sibling = next;
                }
                if let Some(nx) = next
                    && let Some(Some(nn)) = inner.nodes.get_mut(nx.index())
                {
                    nn.prev_sibling = prev;
                }
                if let Some(Some(opn)) = inner.nodes.get_mut(op_id.index()) {
                    if prev.is_none() {
                        opn.first_child = next;
                    }
                    if next.is_none() {
                        opn.last_child = prev;
                    }
                    opn.child_count = opn.child_count.saturating_sub(1);
                }
            }
        }

        // 2. Unlink all existing children of `parent_id`.
        for &oid in &old_children {
            if let Some(Some(on)) = inner.nodes.get_mut(oid.index()) {
                on.parent = None;
                on.prev_sibling = None;
                on.next_sibling = None;
            }
        }

        // 3. Link `new_children` directly under `parent_id`.
        for (idx, &cid) in new_children.iter().enumerate() {
            let prev = idx.checked_sub(1).map(|i| new_children[i]);
            let next = new_children.get(idx + 1).copied();
            if let Some(Some(cn)) = inner.nodes.get_mut(cid.index()) {
                cn.parent = Some(parent_id);
                cn.prev_sibling = prev;
                cn.next_sibling = next;
            }
        }
        if let Some(Some(p)) = inner.nodes.get_mut(parent_id.index()) {
            p.first_child = new_children.first().copied();
            p.last_child = new_children.last().copied();
            p.child_count = new_children.len() as u32;
        }

        // 4. Update counters, incremental match stamps, and epochs once.
        if anc.connected {
            inner.inline_style_count = inner
                .inline_style_count
                .saturating_sub(old_inline_styles)
                .saturating_add(new_inline_styles);
            inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
            inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
        } else {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
        }
        if !prior_parents.is_empty() && anc.connected {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
        }
        if has_match_cache {
            inner.stamp_match_dirty(|d| {
                if has_state_anchor {
                    d.state = true;
                }
                for &op in &prior_parents {
                    d.parent_zone(op);
                }
                d.parent_zone(parent_id);
                for &oid in &old_children {
                    d.detached(oid);
                }
                for &cid in new_children {
                    d.detached(cid);
                    d.inserted(cid);
                }
            });
        }
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        Some((old_children, anc.connected))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_html;
    use diting_html5ever::{LocalName, QualName, ns};

    fn make_el(tree: &DomTree, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
        let attrs = attrs
            .iter()
            .map(|&(k, v)| crate::tree::Attribute {
                name: QualName::new(None, ns!(), LocalName::from(k)),
                value: v.to_string(),
            })
            .collect();
        tree.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from(tag)),
            attrs,
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        })
    }

    #[test]
    fn replace_children_fast_moves_detached_children_and_updates_stats() {
        let tree = parse_html(
            "<html><body><ul id='list'><li style='color:red'>old1</li><li>old2</li></ul></body></html>",
        );
        let ul = tree.get_element_by_id("list").unwrap();
        assert_eq!(tree.inline_style_count(), 1);

        // Simulate DOMParser detached body holding new <li> items with checkbox inputs.
        let dp_body = make_el(&tree, "body", &[]);
        let li1 = make_el(&tree, "li", &[("data-id", "1"), ("style", "opacity:1")]);
        let chk = make_el(&tree, "input", &[("type", "checkbox")]);
        let li2 = make_el(&tree, "li", &[("data-id", "2"), ("style", "opacity:0.5")]);
        tree.append_child(li1, chk);
        tree.append_child(dp_body, li1);
        tree.append_child(dp_body, li2);

        let (old, conn) = tree.replace_children_fast(ul, &[li1, li2]).unwrap();
        assert!(conn);
        assert_eq!(old.len(), 2);
        assert_eq!(tree.children(dp_body).len(), 0);
        assert_eq!(tree.children(ul), vec![li1, li2]);
        assert_eq!(tree.inline_style_count(), 2);
        for oid in old {
            assert_eq!(tree.get_node(oid).unwrap().parent, None);
        }

        // Empty replace clears all children cleanly.
        let (old2, conn2) = tree.replace_children_fast(ul, &[]).unwrap();
        assert!(conn2);
        assert_eq!(old2, vec![li1, li2]);
        assert!(tree.children(ul).is_empty());
        assert_eq!(tree.inline_style_count(), 0);
    }

    #[test]
    fn replace_children_fast_bails_without_mutation_on_edge_cases() {
        let tree = parse_html("<html><body><div id='box'><span>keep</span></div></body></html>");
        let box_el = tree.get_element_by_id("box").unwrap();
        let orig = tree.children(box_el);

        // Duplicate incoming child -> bail.
        let a = make_el(&tree, "p", &[]);
        assert!(tree.replace_children_fast(box_el, &[a, a]).is_none());
        assert_eq!(tree.children(box_el), orig);

        // Ancestor cycle -> bail.
        let body = tree.query_selector("body").unwrap().unwrap();
        assert!(tree.replace_children_fast(box_el, &[body]).is_none());
        assert_eq!(tree.children(box_el), orig);

        // Radio input / script / custom element / connected id -> bail.
        let radio = make_el(&tree, "input", &[("type", "radio")]);
        assert!(tree.replace_children_fast(box_el, &[radio]).is_none());
        let script = make_el(&tree, "script", &[]);
        assert!(tree.replace_children_fast(box_el, &[script]).is_none());
        let ce = make_el(&tree, "x-todo", &[]);
        assert!(tree.replace_children_fast(box_el, &[ce]).is_none());
        let with_id = make_el(&tree, "div", &[("id", "named")]);
        assert!(tree.replace_children_fast(box_el, &[with_id]).is_none());
        assert_eq!(tree.children(box_el), orig);
    }
}
