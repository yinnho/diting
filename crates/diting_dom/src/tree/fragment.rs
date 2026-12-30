//! Parsed fragments and template documents.
//!
//! `fragment_root` is the node whose children are the fragment as written.
//! `template_contents` is the separate document behind a `<template>`.

use super::{DomTree, DomTreeInner, Node, NodeData, NodeId};

#[cold]
#[inline(never)]
fn register_batch_ids_cold(inner: &mut DomTreeInner, ids: &[NodeId]) {
    for &id in ids {
        let id_val = inner
            .nodes
            .get(id.index())
            .and_then(Option::as_ref)
            .and_then(|n| match &n.data {
                NodeData::Element { attrs, .. } => attrs.iter().find_map(|a| {
                    (a.name.local == diting_html5ever::local_name!("id") && a.name.ns.is_empty())
                        .then_some(a.value.as_str())
                }),
                _ => None,
            })
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        if let Some(val) = id_val {
            if let Some(&existing) = inner.id_index.get(&val) {
                if existing != id {
                    inner.id_index.remove(&val);
                    inner.dup_ids.insert(val);
                }
            } else if !inner.dup_ids.contains(&val) {
                inner.id_index.insert(val, id);
            }
        }
    }
}

#[cold]
#[inline(never)]
fn register_batch_named_doc_items_cold(inner: &mut DomTreeInner, ids: &[NodeId]) {
    for &id in ids {
        if let Some(Some(n)) = inner.nodes.get(id.index())
            && let NodeData::Element {
                ref name,
                ref attrs,
                ..
            } = n.data
            && super::id_index::is_named_doc_item_candidate(name, attrs)
        {
            inner.named_doc_item_nodes.insert(id);
        }
    }
}

/// Sentinel index for absent relative links in [`BatchNode`].
pub const BATCH_NONE: u32 = u32::MAX;

/// Descriptor for one pre-linked detached node in
/// [`DomTree::materialize_nodes_batch`]. Relative indices (`BATCH_NONE` for
/// none) refer to positions in the input batch slice.
pub struct BatchNode {
    pub data: NodeData,
    pub parent: u32,
    pub first_child: u32,
    pub last_child: u32,
    pub prev_sibling: u32,
    pub next_sibling: u32,
    pub child_count: u32,
}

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
            let conn = Self::is_connected_inner(&inner, host_id);
            super::bulk_free::on_node_attached(&mut inner, host_id, contents_id, conn);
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
            super::bulk_free::on_node_detached(&mut inner, cid, host_id);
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
            forbidden_descendants: Option<&FxHashSet<NodeId>>,
            forbidden_slice: &[NodeId],
            forbidden_root: NodeId,
            check_roots_against_forbidden: bool,
            check_descendants_against_forbidden: bool,
        ) -> Option<(usize, bool)> {
            if roots.is_empty() {
                return Some((0, false));
            }
            let has_shadow = !inner.shadow_roots_by_host.is_empty();
            let mut inline_styles = 0usize;
            let mut has_id = false;
            let cap = inner.nodes.len().saturating_add(16);
            let mut steps = 0usize;
            let check_forb = |id: NodeId| -> bool {
                if let Some(set) = forbidden_descendants {
                    set.contains(&id)
                } else {
                    !forbidden_slice.is_empty() && forbidden_slice.contains(&id)
                }
            };
            // Stackless preorder traversal over each root (zero Vec heap allocation).
            for &root in roots {
                let mut cur = root;
                loop {
                    steps += 1;
                    if steps > cap || cur == forbidden_root {
                        return None;
                    }
                    let is_top_root = cur == root;
                    if (is_top_root && check_roots_against_forbidden
                        || !is_top_root && check_descendants_against_forbidden)
                        && check_forb(cur)
                    {
                        return None;
                    }
                    if has_shadow && inner.shadow_roots_by_host.contains_key(&cur) {
                        return None;
                    }
                    let node = inner.nodes.get(cur.index()).and_then(Option::as_ref)?;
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
                        if is_special_replace_tag(local) || local.as_bytes().contains(&b'-') {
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
                    if let Some(child) = node.first_child {
                        if child == cur {
                            return None;
                        }
                        cur = child;
                        continue;
                    }
                    if cur == root {
                        break;
                    }
                    if let Some(next) = node.next_sibling {
                        if next == cur {
                            return None;
                        }
                        cur = next;
                        continue;
                    }
                    let mut p_opt = node.parent;
                    loop {
                        let Some(p) = p_opt else {
                            cur = root;
                            break;
                        };
                        if p == root {
                            cur = root;
                            break;
                        }
                        let pnode = inner.nodes.get(p.index()).and_then(Option::as_ref)?;
                        if let Some(next) = pnode.next_sibling {
                            if next == p {
                                return None;
                            }
                            cur = next;
                            break;
                        }
                        p_opt = pnode.parent.filter(|&gp| gp != p);
                    }
                    if cur == root {
                        break;
                    }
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

        // Collect ancestor chain of `parent_id` only when incoming nodes exist.
        let mut parent_ancestors: Vec<NodeId> = Vec::new();
        let mut new_set: Option<FxHashSet<NodeId>> = None;
        let mut prior_parents: Vec<NodeId> = Vec::new();
        let mut all_new_parentless = true;
        if !new_children.is_empty() {
            parent_ancestors.reserve(16);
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
            if new_children.len() > 4 {
                new_set = Some(FxHashSet::with_capacity_and_hasher(
                    new_children.len(),
                    Default::default(),
                ));
            }
            for (idx, &cid) in new_children.iter().enumerate() {
                let dup = if let Some(ref mut set) = new_set {
                    !set.insert(cid)
                } else {
                    new_children[..idx].contains(&cid)
                };
                if cid == parent_id
                    || inner.generations.get(cid.index()).copied() != Some(cid.generation())
                    || inner.shadow_roots.contains_key(&cid)
                    || inner.template_hosts_by_contents.contains_key(&cid)
                    || parent_ancestors.contains(&cid)
                    || dup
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
                    all_new_parentless = false;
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
                if inner.shadow_roots.contains_key(&op)
                    || inner.shadow_roots_by_host.contains_key(&op)
                {
                    return None;
                }
                let op_anc = super::style_epoch::ancestor_info_inner(&inner, op);
                if op_anc.connected || op_anc.inside_style || op_anc.crossed_shadow {
                    return None;
                }
            }
        }

        // If all incoming nodes share one prior parent `op` whose tree root is
        // disjoint from `parent_id`'s root, none of `new_children` can be a
        // descendant of `old_children` or of any sibling in `new_children`.
        let disjoint_single_prior = !all_new_parentless
            && prior_parents.len() == 1
            && parent_ancestors.last().is_some_and(|&p_root| {
                let mut cur = prior_parents[0];
                let mut hops = 0usize;
                while let Some(p) = inner
                    .nodes
                    .get(cur.index())
                    .and_then(Option::as_ref)
                    .and_then(|n| n.parent)
                {
                    hops += 1;
                    if hops > inner.nodes.len() {
                        return false;
                    }
                    cur = p;
                }
                cur != p_root
            });
        let need_forb_check =
            !new_children.is_empty() && !all_new_parentless && !disjoint_single_prior;

        // Collect existing children of `parent_id`.
        let mut old_children = Vec::new();
        {
            let mut cur = parent_first_child;
            let cap = inner.nodes.len();
            while let Some(oid) = cur {
                if old_children.len() >= cap {
                    return None;
                }
                if need_forb_check {
                    let hit = match new_set.as_ref() {
                        Some(set) => set.contains(&oid),
                        None => new_children.contains(&oid),
                    };
                    if hit {
                        return None;
                    }
                }
                let on = inner.nodes.get(oid.index()).and_then(Option::as_ref)?;
                old_children.push(oid);
                cur = on.next_sibling;
            }
        }

        // Validate both old and new subtrees before mutating anything.
        let (old_inline_styles, old_has_id) = scan_subtrees_safe(
            &inner,
            &old_children,
            new_set.as_ref(),
            new_children,
            parent_id,
            need_forb_check,
            need_forb_check,
        )?;
        let (new_inline_styles, new_has_id) = scan_subtrees_safe(
            &inner,
            new_children,
            new_set.as_ref(),
            new_children,
            parent_id,
            false,
            need_forb_check,
        )?;
        if anc.connected && (old_has_id || new_has_id) {
            return None;
        }

        let has_match_cache = inner.has_any_match_cache();
        let has_any_state = inner.hovered_node.is_some()
            || inner.focused_node.is_some()
            || inner.active_node.is_some();
        let mut has_state_anchor = false;
        if has_match_cache && has_any_state {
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
                super::bulk_free::on_node_detached(&mut inner, cid, op_id);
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
        super::bulk_free::on_nodes_detached(&mut inner, &old_children, parent_id);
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
        super::bulk_free::on_nodes_attached(&mut inner, parent_id, new_children, anc.connected);

        // 4. Update counters, dirty bits, incremental match stamps, and epochs once.
        super::dirty_bits::mark_dirty_inner(
            &mut inner,
            parent_id,
            super::DIRTY_STYLE_SELF | super::DIRTY_LAYOUT_SELF,
        );
        for &cid in new_children {
            super::dirty_bits::mark_dirty_inner(
                &mut inner,
                cid,
                super::DIRTY_STYLE_SELF | super::DIRTY_STYLE_SUBTREE | super::DIRTY_LAYOUT_SELF,
            );
        }
        if anc.connected {
            inner.inline_style_count = inner
                .inline_style_count
                .saturating_sub(old_inline_styles)
                .saturating_add(new_inline_styles);
            inner.bump_main_layout_epoch();
            inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
            super::id_index::invalidate_detached_cache_if_connected_light(&mut inner);
        } else {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            if old_has_id || new_has_id {
                inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
            }
        }
        if !prior_parents.is_empty() && anc.connected {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            if new_has_id {
                inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
            }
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
        super::id_index::maybe_invalidate_exact_attr_on_insert_slice(&mut inner, new_children);
        Some((old_children, anc.connected))
    }

    /// Allocate and link a pre-built forest of detached nodes in a single
    /// `RefCell` borrow, translating relative indices (`usize::MAX` for none)
    /// into the newly allocated [`NodeId`]s.
    ///
    /// Drains `nodes` (preserving its allocation for caller scratch reuse),
    /// populates `ids_out` parallel to the drained input, and appends every
    /// top-level root (`parent == usize::MAX`) to `top_roots_out`.
    pub fn materialize_nodes_batch(
        &self,
        nodes: &mut Vec<BatchNode>,
        ids_out: &mut Vec<NodeId>,
        top_roots_out: &mut Vec<NodeId>,
    ) {
        ids_out.clear();
        top_roots_out.clear();
        let n = nodes.len();
        if n == 0 {
            return;
        }
        ids_out.reserve(n);
        let mut inner = self.inner.borrow_mut();

        // Pass 1: pop up to `n` lowest arena slots in ascending order via
        // `FreeSlotBitmap` and reserve fresh slots without zero-filling `nodes`.
        let take = {
            let d = &mut *inner;
            let gens = d.generations.as_slice();
            let dirty = d.dirty_bits.as_mut_slice();
            let dirty_len = dirty.len();
            let take = d.free_list.pop_n_with(n, |slot| {
                let s = slot as usize;
                if s < dirty_len {
                    dirty[s] = 0;
                }
                ids_out.push(NodeId::from_slot(slot, gens[s]));
            });
            let fresh = n - take;
            if fresh > 0 {
                let start = d.nodes.len();
                let end = start + fresh;
                d.nodes.reserve(fresh);
                if d.generations.len() < end {
                    d.generations.resize(end, 0);
                }
                d.attr_revs.resize(end, 0);
                if d.dirty_bits.len() < end {
                    d.dirty_bits.resize(end, 0);
                }
                for (offset, &g) in d.generations[start..end].iter().enumerate() {
                    ids_out.push(NodeId::from_slot((start + offset) as u32, g));
                }
            }
            take
        };

        // Pass 2: move `NodeData` into arena slots with wired relative links
        // and maintain `base_ever` + `id_index` parity with `new_node`.
        let mut saw_id = false;
        let ids = ids_out.as_slice();
        {
            let d = &mut *inner;
            let mut drain = nodes.drain(..);
            if take > 0 {
                let arena_nodes = d.nodes.as_mut_slice();
                for (&id, spec) in ids[..take].iter().zip(drain.by_ref()) {
                    if let NodeData::Element {
                        ref name,
                        ref attrs,
                        ..
                    } = spec.data
                    {
                        if name.local == diting_html5ever::local_name!("base") {
                            d.base_ever = true;
                        }
                        if super::id_index::is_named_doc_item_candidate(name, attrs) {
                            d.named_doc_item_nodes.insert(id);
                        }
                        if !saw_id
                            && attrs.iter().any(|a| {
                                a.name.local == diting_html5ever::local_name!("id")
                                    && a.name.ns.is_empty()
                                    && !a.value.is_empty()
                            })
                        {
                            saw_id = true;
                        }
                    }
                    let parent = ids.get(spec.parent as usize).copied();
                    let (prev_sibling, next_sibling) = if parent.is_some() {
                        (
                            ids.get(spec.prev_sibling as usize).copied(),
                            ids.get(spec.next_sibling as usize).copied(),
                        )
                    } else {
                        top_roots_out.push(id);
                        (None, None)
                    };
                    arena_nodes[id.index()] = Some(Node {
                        parent,
                        first_child: ids.get(spec.first_child as usize).copied(),
                        last_child: ids.get(spec.last_child as usize).copied(),
                        prev_sibling,
                        next_sibling,
                        child_count: spec.child_count,
                        data: spec.data,
                    });
                }
            }
            if take < n {
                for (&id, spec) in ids[take..].iter().zip(drain) {
                    if let NodeData::Element {
                        ref name,
                        ref attrs,
                        ..
                    } = spec.data
                    {
                        if name.local == diting_html5ever::local_name!("base") {
                            d.base_ever = true;
                        }
                        if super::id_index::is_named_doc_item_candidate(name, attrs) {
                            d.named_doc_item_nodes.insert(id);
                        }
                        if !saw_id
                            && attrs.iter().any(|a| {
                                a.name.local == diting_html5ever::local_name!("id")
                                    && a.name.ns.is_empty()
                                    && !a.value.is_empty()
                            })
                        {
                            saw_id = true;
                        }
                    }
                    let parent = ids.get(spec.parent as usize).copied();
                    let (prev_sibling, next_sibling) = if parent.is_some() {
                        (
                            ids.get(spec.prev_sibling as usize).copied(),
                            ids.get(spec.next_sibling as usize).copied(),
                        )
                    } else {
                        top_roots_out.push(id);
                        (None, None)
                    };
                    d.nodes.push(Some(Node {
                        parent,
                        first_child: ids.get(spec.first_child as usize).copied(),
                        last_child: ids.get(spec.last_child as usize).copied(),
                        prev_sibling,
                        next_sibling,
                        child_count: spec.child_count,
                        data: spec.data,
                    }));
                }
            }
        }
        if saw_id {
            register_batch_ids_cold(&mut inner, ids_out);
        }
        inner.live_nodes += n;
        inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
    }

    /// Fused single-borrow materialization + child replacement for fast-parsed
    /// HTML fragments (`fast_html_parse.rs`).
    ///
    /// Eliminates `FxHashSet` allocation, redundant `scan_subtrees_safe` walks
    /// over freshly parsed nodes, redundant `"base"`/`"id"` scans, and separate
    /// `attach_top_roots` + dirty-mark borrows. Callers guarantee `nodes` were
    /// just produced by `fast_html_parse` (no `<base>`, `<style>`, `<link>`,
    /// `<script>`, `<template>`, shadow roots, or existing parents; top-level
    /// roots have `parent == usize::MAX` and sibling links wired among top
    /// roots). Returns `false` without consuming `nodes` if `target` hits an
    /// edge case so the caller can fall back cleanly.
    #[allow(clippy::too_many_arguments)]
    pub fn materialize_and_replace_children_fast(
        &self,
        target: NodeId,
        nodes: &mut Vec<BatchNode>,
        ids_out: &mut Vec<NodeId>,
        top_roots_out: &mut Vec<NodeId>,
        new_inline_styles: usize,
        new_has_id: bool,
        new_has_named_doc_item: bool,
        detach_existing: bool,
        old_style_summary: Option<(usize, usize, bool)>,
    ) -> bool {
        let mut inner = self.inner.borrow_mut();
        if !inner.parser_form_owners.is_empty()
            || !super::dirty_bits::is_live_slot(&inner, target)
            || inner.shadow_roots.contains_key(&target)
            || inner.shadow_roots_by_host.contains_key(&target)
        {
            return false;
        }
        let (target_first_child, target_child_count) = {
            let Some(Some(p)) = inner.nodes.get(target.index()) else {
                return false;
            };
            if !inner.shadow_roots_by_host.is_empty()
                && p.parent
                    .is_some_and(|gp| inner.shadow_roots_by_host.contains_key(&gp))
            {
                return false;
            }
            match &p.data {
                NodeData::Element {
                    name,
                    template_contents: None,
                    ..
                } => {
                    let local = name.local.as_str();
                    if matches!(local, "style" | "script" | "slot" | "html" | "head") {
                        return false;
                    }
                    (p.first_child, p.child_count)
                }
                NodeData::DocumentFragment => (p.first_child, p.child_count),
                _ => return false,
            }
        };
        if !detach_existing && target_first_child.is_some() {
            return false;
        }
        let anc = super::style_epoch::ancestor_info_inner(&inner, target);
        if anc.inside_style || anc.crossed_shadow {
            return false;
        }

        let n = nodes.len();
        ids_out.clear();
        top_roots_out.clear();
        if target_first_child.is_none() && n == 0 {
            return true;
        }

        let has_match_cache = inner.has_any_match_cache();
        // Check if any hover/focus/active state anchor lies strictly inside
        // `target` BEFORE unlinking old children (O(depth), 0ns when no anchors).
        let mut has_state_anchor = false;
        if target_first_child.is_some()
            && has_match_cache
            && (inner.hovered_node.is_some()
                || inner.focused_node.is_some()
                || inner.active_node.is_some())
        {
            for anchor in [inner.hovered_node, inner.focused_node, inner.active_node]
                .into_iter()
                .flatten()
            {
                if anchor == target {
                    continue;
                }
                let mut cur = inner
                    .nodes
                    .get(anchor.index())
                    .and_then(Option::as_ref)
                    .and_then(|nd| nd.parent);
                let mut hops = 0usize;
                while let Some(p) = cur {
                    if p == target {
                        has_state_anchor = true;
                        break;
                    }
                    hops += 1;
                    if hops > inner.nodes.len() {
                        break;
                    }
                    cur = inner
                        .nodes
                        .get(p.index())
                        .and_then(Option::as_ref)
                        .and_then(|nd| nd.parent);
                }
                if has_state_anchor {
                    break;
                }
            }
        }

        // Collect and unlink existing direct children of `target` (if any).
        // Because `target` is not itself a shadow host (guarded above), any
        // detached old child contains a shadow root iff `target` is in
        // `ShadowAncestorsCache::ancestors`, so one O(1) check is exact.
        if target_first_child.is_some() && !inner.shadow_roots.is_empty() {
            super::shadow::on_shadow_anc_node_moved(&mut inner, target);
        }
        let target_root_rid = if !anc.connected
            && target_first_child.is_some()
            && !inner.fast_aux.root_default_realms.is_empty()
        {
            super::bulk_free::root_default_realm_of(&inner, target)
        } else {
            0
        };
        let need_old_vec = if anc.connected {
            (inner.match_cache.is_some() && !inner.match_dirty.full)
                || (inner
                    .within_match_cache
                    .as_ref()
                    .is_some_and(|w| !w.root_is_detached)
                    && !inner.within_match_dirty.full)
        } else {
            inner.within_match_cache.is_some() && !inner.within_match_dirty.full
        };
        let mut old_children = std::mem::take(&mut inner.fast_aux.scratch_old_children);
        old_children.clear();
        let mut within_id_state = super::id_index::WithinIdReplaceState::NoOp;
        let (old_inline_styles, old_stylesheet_elems) = if target_first_child.is_some() {
            let cap = inner.nodes.len();
            if let Some((old_inline, old_ss, old_has_id)) = old_style_summary {
                if !anc.connected {
                    within_id_state = super::id_index::prepare_within_id_cache_for_replace(
                        &mut inner, target, old_has_id, new_has_id,
                    );
                }
                if need_old_vec {
                    old_children.reserve((target_child_count as usize).min(cap));
                }
                // Fused single-pass collect + unlink + dirty stamp when caller
                // already pre-scanned `(old_inline_styles, old_ss, old_has_id)`.
                let d = &mut *inner;
                let arena_nodes = d.nodes.as_mut_slice();
                let dirty_bits = d.dirty_bits.as_mut_slice();
                let dirty_len = dirty_bits.len();
                let fast_aux = &mut d.fast_aux;
                let detach_dirty = super::DIRTY_STYLE_SELF | super::DIRTY_LAYOUT_SELF;
                if target_root_rid != 0 {
                    fast_aux.reserve_root_realms((target_child_count as usize).min(cap));
                }
                let mut added_realms = 0u32;
                let mut cur = target_first_child;
                let mut steps = 0usize;
                while let Some(oid) = cur {
                    steps += 1;
                    if steps > cap {
                        break;
                    }
                    let idx = oid.index();
                    let Some(Some(on)) = arena_nodes.get_mut(idx) else {
                        break;
                    };
                    let next = on.next_sibling;
                    on.parent = None;
                    on.prev_sibling = None;
                    on.next_sibling = None;
                    if idx < dirty_len {
                        dirty_bits[idx] |= detach_dirty;
                    }
                    if target_root_rid != 0 && fast_aux.set_root_realm_no_ref(oid, target_root_rid)
                    {
                        added_realms = added_realms.saturating_add(1);
                    }
                    if need_old_vec {
                        old_children.push(oid);
                    }
                    cur = next;
                }
                if added_realms > 0 {
                    fast_aux.finish_root_realm_adds(target_root_rid, added_realms);
                }
                (old_inline, old_ss)
            } else {
                old_children.reserve((target_child_count as usize).min(cap));
                let mut cur = target_first_child;
                while let Some(oid) = cur {
                    if old_children.len() >= cap {
                        old_children.clear();
                        inner.fast_aux.scratch_old_children = old_children;
                        return false;
                    }
                    let next = match inner.nodes.get(oid.index()).and_then(Option::as_ref) {
                        Some(on) => on.next_sibling,
                        None => break,
                    };
                    old_children.push(oid);
                    cur = next;
                }
                let (o_inline, o_ss, o_has_id) = if anc.connected
                    && inner.inline_style_count == 0
                    && inner.stylesheet_elem_count == 0
                {
                    (0, 0, true)
                } else {
                    let mut o_inline = 0usize;
                    let mut o_ss = 0usize;
                    let mut o_has_id = false;
                    let has_shadow = !inner.shadow_roots_by_host.is_empty();
                    let count_inline = anc.connected && inner.inline_style_count > 0;
                    let count_ss = !anc.connected || inner.stylesheet_elem_count > 0;
                    let check_id = !anc.connected;
                    if count_inline || count_ss || check_id {
                        if !has_shadow {
                            let nodes_slice = inner.nodes.as_slice();
                            let walk_cap = nodes_slice.len().saturating_add(16);
                            let mut stack = [NodeId::new(0); 64];
                            let mut spill: Vec<NodeId> = Vec::new();
                            let mut steps = 0usize;
                            for &root in &old_children {
                                let mut sp = 0usize;
                                spill.clear();
                                let mut c = root;
                                loop {
                                    steps += 1;
                                    if steps > walk_cap {
                                        o_has_id = true;
                                        break;
                                    }
                                    let Some(nd) =
                                        nodes_slice.get(c.index()).and_then(Option::as_ref)
                                    else {
                                        break;
                                    };
                                    if let NodeData::Element { name, attrs, .. } = &nd.data {
                                        if count_ss {
                                            if name.local == diting_html5ever::local_name!("style")
                                                || name.local
                                                    == diting_html5ever::local_name!("link")
                                            {
                                                o_ss += 1;
                                            } else if !matches!(
                                                name.local,
                                                diting_html5ever::local_name!("li")
                                                    | diting_html5ever::local_name!("div")
                                                    | diting_html5ever::local_name!("input")
                                                    | diting_html5ever::local_name!("label")
                                                    | diting_html5ever::local_name!("button")
                                                    | diting_html5ever::local_name!("span")
                                                    | diting_html5ever::local_name!("a")
                                                    | diting_html5ever::local_name!("p")
                                            ) {
                                                let s = name.local.as_str();
                                                if (s.len() == 5 && s.eq_ignore_ascii_case("style"))
                                                    || (s.len() == 4
                                                        && s.eq_ignore_ascii_case("link"))
                                                {
                                                    o_ss += 1;
                                                }
                                            }
                                        }
                                        if (count_inline || (check_id && !o_has_id))
                                            && !attrs.is_empty()
                                        {
                                            let mut elem_has_style = false;
                                            for a in attrs {
                                                if !a.name.ns.is_empty() {
                                                    continue;
                                                }
                                                if count_inline
                                                    && !elem_has_style
                                                    && a.name.local
                                                        == diting_html5ever::local_name!("style")
                                                {
                                                    elem_has_style = true;
                                                    o_inline += 1;
                                                    if !check_id || o_has_id {
                                                        break;
                                                    }
                                                } else if check_id
                                                    && !o_has_id
                                                    && a.name.local
                                                        == diting_html5ever::local_name!("id")
                                                    && !a.value.is_empty()
                                                {
                                                    o_has_id = true;
                                                    if !count_inline || elem_has_style {
                                                        break;
                                                    }
                                                }
                                            }
                                        }
                                    }
                                    let fc = nd.first_child.filter(|&x| x != c);
                                    let ns = if c == root {
                                        None
                                    } else {
                                        nd.next_sibling.filter(|&x| x != c)
                                    };
                                    if let Some(child) = fc {
                                        if let Some(sib) = ns {
                                            if sp < stack.len() {
                                                stack[sp] = sib;
                                                sp += 1;
                                            } else {
                                                spill.push(sib);
                                            }
                                        }
                                        c = child;
                                    } else if let Some(sib) = ns {
                                        c = sib;
                                    } else if let Some(next) = spill.pop() {
                                        c = next;
                                    } else if sp > 0 {
                                        sp -= 1;
                                        c = stack[sp];
                                    } else {
                                        break;
                                    }
                                }
                            }
                        } else {
                            o_has_id = true;
                            if count_inline || count_ss {
                                for &root in &old_children {
                                    let st = super::style_epoch::subtree_style_stats(&inner, root);
                                    o_inline += st.inline_style_count;
                                    o_ss += st.stylesheet_elem_count;
                                }
                            }
                        }
                    }
                    (o_inline, o_ss, o_has_id)
                };
                if !anc.connected {
                    within_id_state = super::id_index::prepare_within_id_cache_for_replace(
                        &mut inner, target, o_has_id, new_has_id,
                    );
                }
                for &oid in &old_children {
                    let idx = oid.index();
                    if let Some(Some(on)) = inner.nodes.get_mut(idx) {
                        on.parent = None;
                        on.prev_sibling = None;
                        on.next_sibling = None;
                    }
                    if let Some(b) = inner.dirty_bits.get_mut(idx) {
                        *b |= super::DIRTY_STYLE_SELF | super::DIRTY_LAYOUT_SELF;
                    }
                    if target_root_rid != 0 {
                        inner.fast_aux.set_root_realm(oid, target_root_rid);
                    }
                }
                (o_inline, o_ss)
            }
        } else {
            if !anc.connected && new_has_id {
                within_id_state = super::id_index::prepare_within_id_cache_for_replace(
                    &mut inner, target, false, true,
                );
            }
            (0, 0)
        };

        // Pass 1: bulk allocate `n` lowest arena slots into `ids_out` in
        // ascending order via `FreeSlotBitmap` and reserve fresh tail slots.
        ids_out.reserve(n);
        let take = {
            let d = &mut *inner;
            if d.dirty_bits.len() < d.nodes.len() {
                d.dirty_bits.resize(d.nodes.len(), 0);
            }
            let gens = d.generations.as_slice();
            let dirty = d.dirty_bits.as_slice();
            let spare = ids_out.spare_capacity_mut();
            let mut out_idx = 0usize;
            let take = d.free_list.pop_n_with(n, |slot| {
                let s = slot as usize;
                debug_assert_eq!(dirty[s], 0);
                // SAFETY: `pop_n_with(n, ..)` invokes callback at most `n` times and
                // `spare.len() >= n` after `ids_out.clear(); ids_out.reserve(n);`.
                unsafe {
                    spare
                        .get_unchecked_mut(out_idx)
                        .write(NodeId::from_slot(slot, gens[s]));
                }
                out_idx += 1;
            });
            let fresh = n - take;
            if fresh > 0 {
                let start = d.nodes.len();
                let end = start + fresh;
                d.nodes.reserve(fresh);
                if d.generations.len() < end {
                    d.generations.resize(end, 0);
                }
                d.attr_revs.resize(end, 0);
                if d.dirty_bits.len() < end {
                    d.dirty_bits.resize(end, 0);
                }
                for (offset, &g) in d.generations[start..end].iter().enumerate() {
                    // SAFETY: `out_idx < n <= spare.len()`.
                    unsafe {
                        spare
                            .get_unchecked_mut(out_idx)
                            .write(NodeId::from_slot((start + offset) as u32, g));
                    }
                    out_idx += 1;
                }
            }
            // SAFETY: `out_idx == n` slots were initialized above.
            unsafe {
                ids_out.set_len(out_idx);
            }
            take
        };

        // Pass 2: materialize `BatchNode`s directly attached under `target` by
        // reading `&BatchNode` in place (avoiding `Drain::next` copying each
        // ~120-byte `BatchNode` through a stack temporary before writing `Node`).
        struct BatchDrainGuard {
            ptr: *mut BatchNode,
            consumed: usize,
            len: usize,
        }
        impl Drop for BatchDrainGuard {
            fn drop(&mut self) {
                if self.consumed < self.len {
                    // SAFETY: `[consumed..len]` were not moved out and still live in `nodes`.
                    unsafe {
                        std::ptr::drop_in_place(std::ptr::slice_from_raw_parts_mut(
                            self.ptr.add(self.consumed),
                            self.len - self.consumed,
                        ));
                    }
                }
            }
        }
        let root_dirty =
            super::DIRTY_STYLE_SELF | super::DIRTY_STYLE_SUBTREE | super::DIRTY_LAYOUT_SELF;
        let ids = ids_out.as_slice();
        {
            let d = &mut *inner;
            let src_ptr = nodes.as_mut_ptr();
            // SAFETY: `guard` drops any unconsumed tail on unwind while leaving
            // `nodes` empty with its allocation preserved for scratch reuse.
            unsafe {
                nodes.set_len(0);
            }
            let mut guard = BatchDrainGuard {
                ptr: src_ptr,
                consumed: 0,
                len: n,
            };
            if take > 0 {
                let arena_nodes = d.nodes.as_mut_slice();
                let dirty_bits = d.dirty_bits.as_mut_slice();
                for (i, &id) in ids[..take].iter().enumerate() {
                    // SAFETY: `i < take <= n == guard.len`; element `i` has not been moved yet.
                    let spec = unsafe { &*guard.ptr.add(i) };
                    let slot_idx = id.index();
                    let parent = if spec.parent == BATCH_NONE {
                        top_roots_out.push(id);
                        dirty_bits[slot_idx] = root_dirty;
                        Some(target)
                    } else {
                        ids.get(spec.parent as usize).copied()
                    };
                    let (first_child, last_child) = if spec.first_child == BATCH_NONE {
                        (None, None)
                    } else {
                        (
                            ids.get(spec.first_child as usize).copied(),
                            ids.get(spec.last_child as usize).copied(),
                        )
                    };
                    let slot = &mut arena_nodes[slot_idx];
                    debug_assert!(slot.is_none(), "free_list popped non-empty arena slot");
                    guard.consumed = i + 1;
                    // SAFETY: Every slot popped from `free_list` was cleared to `None` before
                    // pushing (`mutate.rs` / `bulk_free.rs`), and `guard.consumed` already
                    // accounts for moving `spec.data` out of `guard.ptr.add(i)`.
                    unsafe {
                        std::ptr::write(
                            slot,
                            Some(Node {
                                parent,
                                first_child,
                                last_child,
                                prev_sibling: ids.get(spec.prev_sibling as usize).copied(),
                                next_sibling: ids.get(spec.next_sibling as usize).copied(),
                                child_count: spec.child_count,
                                data: std::ptr::read(&spec.data),
                            }),
                        );
                    }
                }
            }
            if take < n {
                let dirty_bits = d.dirty_bits.as_mut_slice();
                for (offset, &id) in ids[take..].iter().enumerate() {
                    let i = take + offset;
                    // SAFETY: `i < n == guard.len`; element `i` has not been moved yet.
                    let spec = unsafe { &*guard.ptr.add(i) };
                    let parent = if spec.parent == BATCH_NONE {
                        top_roots_out.push(id);
                        dirty_bits[id.index()] = root_dirty;
                        Some(target)
                    } else {
                        ids.get(spec.parent as usize).copied()
                    };
                    let (first_child, last_child) = if spec.first_child == BATCH_NONE {
                        (None, None)
                    } else {
                        (
                            ids.get(spec.first_child as usize).copied(),
                            ids.get(spec.last_child as usize).copied(),
                        )
                    };
                    guard.consumed = i + 1;
                    // SAFETY: `guard.consumed` accounts for moving `spec.data`; `d.nodes`
                    // already reserved `fresh` slots in Pass 1.
                    let data = unsafe { std::ptr::read(&spec.data) };
                    d.nodes.push(Some(Node {
                        parent,
                        first_child,
                        last_child,
                        prev_sibling: ids.get(spec.prev_sibling as usize).copied(),
                        next_sibling: ids.get(spec.next_sibling as usize).copied(),
                        child_count: spec.child_count,
                        data,
                    }));
                }
            }
        }
        if new_has_named_doc_item {
            register_batch_named_doc_items_cold(&mut inner, ids_out);
        }
        if new_has_id {
            register_batch_ids_cold(&mut inner, ids_out);
        }
        if let Some(Some(p)) = inner.nodes.get_mut(target.index()) {
            p.first_child = top_roots_out.first().copied();
            p.last_child = top_roots_out.last().copied();
            p.child_count = top_roots_out.len() as u32;
        }

        inner.live_nodes += n;
        // Mark `target` dirty ONCE (propagating descendant flags to ancestors
        // once instead of per-child).
        super::dirty_bits::mark_dirty_inner(&mut inner, target, root_dirty);
        if anc.connected {
            inner.inline_style_count = inner
                .inline_style_count
                .saturating_sub(old_inline_styles)
                .saturating_add(new_inline_styles);
            inner.stylesheet_elem_count = inner
                .stylesheet_elem_count
                .saturating_sub(old_stylesheet_elems);
            if old_stylesheet_elems > 0 {
                inner.stylesheet_epoch_gen = inner.stylesheet_epoch_gen.wrapping_add(1);
            }
            if new_has_id && !anc.crossed_shadow {
                inner.id_index_complete = false;
            }
            inner.bump_main_layout_epoch();
            inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
            super::id_index::invalidate_detached_cache_if_connected_light(&mut inner);
        } else {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            super::id_index::finish_within_id_cache_for_replace(
                &mut inner,
                within_id_state,
                ids_out,
                new_has_id,
            );
            if old_stylesheet_elems > 0 {
                inner.within_stylesheet_epoch_gen =
                    inner.within_stylesheet_epoch_gen.wrapping_add(1);
            }
            if n > 0 {
                super::bulk_free::note_orphan_attach_inner(&mut inner, target);
            }
        }
        if has_match_cache {
            super::dirty_bits::stamp_match_dirty_scoped(&mut inner, anc.connected, |d| {
                if has_state_anchor {
                    d.state = true;
                }
                d.parent_zone(target);
                d.detached_slice(&old_children);
                d.inserted_slice(top_roots_out);
            });
        }
        inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        if n > 0 {
            super::id_index::maybe_invalidate_exact_attr_on_flat_nodes(&mut inner, ids_out);
        }
        old_children.clear();
        if old_children.capacity() > 4096 {
            old_children.shrink_to(512);
        }
        inner.fast_aux.scratch_old_children = old_children;
        true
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

    #[test]
    fn materialize_nodes_batch_wires_hierarchy_ids_and_reuses_free_slots() {
        let tree = parse_html("<html><body><div id='keep'></div></body></html>");
        let tmp = make_el(&tree, "span", &[]);
        tree.free_subtree(tmp);

        let mk_el_data = |tag: &str, id: Option<&str>| -> NodeData {
            let mut attrs = Vec::new();
            if let Some(idv) = id {
                attrs.push(crate::tree::Attribute {
                    name: QualName::new(None, ns!(), LocalName::from("id")),
                    value: idv.to_string(),
                });
            }
            NodeData::Element {
                name: QualName::new(None, ns!(html), LocalName::from(tag)),
                attrs,
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            }
        };

        // Two top-level roots: [0]=<section id="s1"> with children [1]=<p> and [2]=text,
        // and [3]=<div id="s2"> (empty).
        let mut specs = vec![
            BatchNode {
                data: mk_el_data("section", Some("s1")),
                parent: BATCH_NONE,
                first_child: 1,
                last_child: 2,
                prev_sibling: BATCH_NONE,
                next_sibling: BATCH_NONE,
                child_count: 2,
            },
            BatchNode {
                data: mk_el_data("p", Some("p1")),
                parent: 0,
                first_child: BATCH_NONE,
                last_child: BATCH_NONE,
                prev_sibling: BATCH_NONE,
                next_sibling: 2,
                child_count: 0,
            },
            BatchNode {
                data: NodeData::Text {
                    contents: "hello".into(),
                },
                parent: 0,
                first_child: BATCH_NONE,
                last_child: BATCH_NONE,
                prev_sibling: 1,
                next_sibling: BATCH_NONE,
                child_count: 0,
            },
            BatchNode {
                data: mk_el_data("div", Some("s2")),
                parent: BATCH_NONE,
                first_child: BATCH_NONE,
                last_child: BATCH_NONE,
                prev_sibling: BATCH_NONE,
                next_sibling: BATCH_NONE,
                child_count: 0,
            },
        ];
        let mut ids = Vec::new();
        let mut roots = Vec::new();
        tree.materialize_nodes_batch(&mut specs, &mut ids, &mut roots);
        assert_eq!(ids.len(), 4);
        assert_eq!(roots, vec![ids[0], ids[3]]);
        assert_eq!(tree.children(ids[0]), vec![ids[1], ids[2]]);
        assert_eq!(tree.get_node(ids[1]).unwrap().parent, Some(ids[0]));
        assert_eq!(tree.get_node(ids[2]).unwrap().prev_sibling, Some(ids[1]));
        assert_eq!(tree.get_element_by_id("s1"), None);
        let body = tree.query_selector("body").unwrap().unwrap();
        for &r in &roots {
            tree.append_child(body, r);
        }
        assert_eq!(tree.get_element_by_id("s1"), Some(ids[0]));
        assert_eq!(tree.get_element_by_id("p1"), Some(ids[1]));
        assert_eq!(tree.get_element_by_id("s2"), Some(ids[3]));
    }

    #[test]
    fn cached_shadow_queries_and_detached_free_subtree_epochs_stay_exact() {
        let tree = parse_html("<html><body><div id='host'></div></body></html>");
        let host = tree.get_element_by_id("host").unwrap();
        let html = tree.query_selector("html").unwrap().unwrap();
        assert!(!tree.has_connected_shadow_roots());
        assert!(!tree.subtree_has_shadow_roots(html));

        // Attach shadow root to connected host -> both queries flip to true.
        let sr = tree
            .attach_shadow_root(host, crate::ShadowRootMode::Open)
            .unwrap();
        assert!(tree.has_connected_shadow_roots());
        assert!(tree.subtree_has_shadow_roots(html));

        // Detached subdoc with its own shadow root.
        let sub_html = make_el(&tree, "html", &[]);
        let sub_host = make_el(&tree, "div", &[]);
        tree.append_child(sub_html, sub_host);
        assert!(!tree.subtree_has_shadow_roots(sub_html));
        let _sub_sr = tree
            .attach_shadow_root(sub_host, crate::ShadowRootMode::Open)
            .unwrap();
        assert!(tree.subtree_has_shadow_roots(sub_html));

        // Detach connected host -> has_connected_shadow_roots flips back to false,
        // while sub_html still reports true.
        tree.remove(host);
        assert!(!tree.has_connected_shadow_roots());
        assert!(!tree.subtree_has_shadow_roots(html));
        assert!(tree.subtree_has_shadow_roots(sub_html));
        let _ = sr;

        // Freeing an already-detached dead node must NOT bump within_epoch or
        // within_stylesheet_epoch (preserving live iframe layout/sheet caches!).
        let dead = make_el(&tree, "div", &[]);
        let dead_child = make_el(&tree, "span", &[]);
        tree.append_child(dead, dead_child);
        let we_before = tree.within_epoch();
        let wse_before = tree.within_stylesheet_epoch();
        let wst_before = tree.within_structure_epoch();
        tree.free_subtree(dead);
        assert_eq!(tree.within_epoch(), we_before);
        assert_eq!(tree.within_stylesheet_epoch(), wse_before);
        assert_eq!(tree.within_structure_epoch(), wst_before);

        // Pure checkbox live_checked toggle via with_node_mut must stamp
        // DIRTY_STYLE_SELF only (not DIRTY_LAYOUT_SELF).
        let chk = make_el(&tree, "input", &[("type", "checkbox")]);
        let body = tree.query_selector("body").unwrap().unwrap();
        tree.append_child(body, chk);
        tree.clear_dirty_subtree(tree.document(), crate::tree::DIRTY_ALL_MASK);
        tree.with_node_mut(chk, |n| {
            n.set_live_checked(true);
        });
        assert_ne!(tree.dirty_bits(chk) & crate::tree::DIRTY_STYLE_SELF, 0);
        assert_eq!(tree.dirty_bits(chk) & crate::tree::DIRTY_LAYOUT_SELF, 0);
    }

    #[test]
    fn materialize_and_replace_children_fast_updates_styles_ids_and_epochs() {
        let tree = parse_html(
            "<html><body><ul id='list'><li style='color:red'>old1</li><li><style>.x{}</style></li></ul></body></html>",
        );
        let ul = tree.get_element_by_id("list").unwrap();
        assert_eq!(tree.inline_style_count(), 1);
        let ss_before = tree.stylesheet_epoch();

        let mk_el = |tag: &str, attrs: &[(&str, &str)]| -> NodeData {
            NodeData::Element {
                name: QualName::new(None, ns!(html), LocalName::from(tag)),
                attrs: attrs
                    .iter()
                    .map(|&(k, v)| crate::tree::Attribute {
                        name: QualName::new(None, ns!(), LocalName::from(k)),
                        value: v.to_string(),
                    })
                    .collect(),
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            }
        };

        // Two top-level roots pre-linked as siblings: [0]=<li id="n1" style="opacity:1">[1=text]</li>,
        // [2]=<li style="opacity:0.5"></li>.
        let mut specs = vec![
            BatchNode {
                data: mk_el("li", &[("id", "n1"), ("style", "opacity:1")]),
                parent: BATCH_NONE,
                first_child: 1,
                last_child: 1,
                prev_sibling: BATCH_NONE,
                next_sibling: 2,
                child_count: 1,
            },
            BatchNode {
                data: NodeData::Text {
                    contents: "item".into(),
                },
                parent: 0,
                first_child: BATCH_NONE,
                last_child: BATCH_NONE,
                prev_sibling: BATCH_NONE,
                next_sibling: BATCH_NONE,
                child_count: 0,
            },
            BatchNode {
                data: mk_el("li", &[("style", "opacity:0.5")]),
                parent: BATCH_NONE,
                first_child: BATCH_NONE,
                last_child: BATCH_NONE,
                prev_sibling: 0,
                next_sibling: BATCH_NONE,
                child_count: 0,
            },
        ];
        let mut ids = Vec::new();
        let mut roots = Vec::new();
        assert!(tree.materialize_and_replace_children_fast(
            ul, &mut specs, &mut ids, &mut roots, 2, true, false, true, None,
        ));
        assert_eq!(roots, vec![ids[0], ids[2]]);
        assert_eq!(tree.children(ul), vec![ids[0], ids[2]]);
        assert_eq!(tree.get_node(ids[0]).unwrap().parent, Some(ul));
        assert_eq!(tree.get_node(ids[0]).unwrap().next_sibling, Some(ids[2]));
        assert_eq!(tree.get_node(ids[2]).unwrap().prev_sibling, Some(ids[0]));
        assert_eq!(tree.inline_style_count(), 2);
        assert_ne!(
            tree.stylesheet_epoch(),
            ss_before,
            "removing connected <style> child must bump stylesheet_epoch"
        );
        assert_eq!(tree.get_element_by_id("n1"), Some(ids[0]));
    }

    #[test]
    fn free_detached_subtrees_bulk_frees_nested_leaves_and_preserves_epochs() {
        let tree = parse_html("<html><body><div id='live'>keep</div></body></html>");
        let live_div = tree.get_element_by_id("live").unwrap();

        let det_parent = make_el(&tree, "li", &[("id", "dead-li")]);
        let det_child = make_el(&tree, "span", &[("id", "dead-span")]);
        let det_leaf = tree.new_node(NodeData::Text {
            contents: "ws".into(),
        });
        tree.append_child(det_parent, det_child);

        let we0 = tree.within_epoch();
        let wse0 = tree.within_stylesheet_epoch();
        let wst0 = tree.within_structure_epoch();

        // Connected nodes (`live_div`, `document`) must be ignored; detached roots freed.
        assert!(tree.free_detached_subtrees_bulk(&[
            tree.document(),
            live_div,
            det_parent,
            det_leaf
        ]));
        assert!(tree.get_node(live_div).is_some());
        assert!(tree.get_node(det_parent).is_none());
        assert!(tree.get_node(det_child).is_none());
        assert!(tree.get_node(det_leaf).is_none());
        assert_eq!(tree.within_epoch(), we0);
        assert_eq!(tree.within_stylesheet_epoch(), wse0);
        assert_eq!(tree.within_structure_epoch(), wst0);
        assert_eq!(tree.get_element_by_id("dead-li"), None);
        assert_eq!(tree.get_element_by_id("dead-span"), None);

        // Shadow-root fallback path in `free_detached_subtrees_bulk`.
        let det_host = make_el(&tree, "div", &[]);
        let sr = tree
            .attach_shadow_root(det_host, crate::ShadowRootMode::Open)
            .unwrap();
        let sr_child = make_el(&tree, "p", &[]);
        tree.append_child(sr, sr_child);
        assert!(tree.free_detached_subtrees_bulk(&[det_host]));
        assert!(tree.get_node(det_host).is_none());
        assert!(tree.get_node(sr).is_none());
        assert!(tree.get_node(sr_child).is_none());
    }

    #[test]
    fn free_detached_subtrees_bulk_clears_side_tables_and_within_caches() {
        let tree = parse_html("<html><body><div id='keep'>ok</div></body></html>");
        let keep = tree.get_element_by_id("keep").unwrap();

        let subdoc = make_el(&tree, "div", &[("id", "subdoc-root")]);
        let child_el = make_el(&tree, "section", &[("id", "sub-child")]);
        let cdata = tree.new_node(NodeData::Text {
            contents: "cdata".into(),
        });
        tree.append_child(subdoc, child_el);
        tree.append_child(child_el, cdata);

        // Populate single-entry fast-paths (`subdoc_roots`, `scroll_offsets`) plus
        // additional side tables (`open_popovers`, `cdata_nodes`, `within_id_cache`).
        tree.set_subdoc_root(subdoc, true);
        {
            let mut inner = tree.inner.borrow_mut();
            inner.scroll_offsets.insert(child_el, [12.0, 34.0]);
            inner.open_popovers.insert(child_el);
            inner.cdata_nodes.insert(cdata);
            inner.focused_node = Some(child_el);
        }
        assert_eq!(
            tree.get_element_by_id_within(subdoc, "sub-child"),
            Some(child_el)
        );
        assert!(tree.inner.borrow().within_id_cache.is_some());

        let we0 = tree.within_epoch();
        let wse0 = tree.within_stylesheet_epoch();
        assert!(tree.free_detached_subtrees_bulk(&[subdoc]));

        assert!(tree.get_node(subdoc).is_none());
        assert!(tree.get_node(child_el).is_none());
        assert!(tree.get_node(cdata).is_none());
        assert_eq!(tree.get_element_by_id("keep"), Some(keep));
        assert_eq!(tree.get_element_by_id("subdoc-root"), None);
        assert_eq!(tree.get_element_by_id("sub-child"), None);
        assert_ne!(tree.within_epoch(), we0);
        assert_ne!(tree.within_stylesheet_epoch(), wse0);

        let inner = tree.inner.borrow();
        assert!(inner.subdoc_roots.is_empty());
        assert!(inner.scroll_offsets.is_empty());
        assert!(inner.open_popovers.is_empty());
        assert!(inner.cdata_nodes.is_empty());
        assert!(inner.focused_node.is_none());
        assert!(inner.within_id_cache.is_none());
    }

    #[test]
    fn iframe_inner_html_without_ids_preserves_within_id_cache_even_with_unrelated_shadow_root() {
        let tree = parse_html("<html><body><div id='shadow-host'></div></body></html>");
        let host = tree.get_element_by_id("shadow-host").unwrap();
        let _sr = tree
            .attach_shadow_root(host, crate::ShadowRootMode::Open)
            .unwrap();

        let iframe_root = make_el(&tree, "html", &[]);
        let body = make_el(&tree, "body", &[]);
        let ul = make_el(&tree, "ul", &[("id", "todo-list")]);
        let old_li = make_el(&tree, "li", &[("class", "item")]);
        tree.append_child(iframe_root, body);
        tree.append_child(body, ul);
        tree.append_child(ul, old_li);

        assert_eq!(
            tree.get_element_by_id_within(iframe_root, "todo-list"),
            Some(ul)
        );
        let gen0 = tree.inner.borrow().within_id_struct_gen;

        let mk_li = |id: Option<&str>| -> BatchNode {
            let mut attrs = Vec::new();
            if let Some(v) = id {
                attrs.push(crate::tree::Attribute {
                    name: QualName::new(None, ns!(), LocalName::from("id")),
                    value: v.to_string(),
                });
            }
            BatchNode {
                data: NodeData::Element {
                    name: QualName::new(None, ns!(html), LocalName::from("li")),
                    attrs,
                    template_contents: None,
                    mathml_annotation_xml_integration_point: false,
                    live_value: None,
                    live_checked: None,
                    live_indeterminate: false,
                },
                parent: BATCH_NONE,
                first_child: BATCH_NONE,
                last_child: BATCH_NONE,
                prev_sibling: BATCH_NONE,
                next_sibling: BATCH_NONE,
                child_count: 0,
            }
        };

        // 1. Replacing ID-less children with ID-less children via pre-scanned summary
        // must NOT bump `within_id_struct_gen` even though an unrelated shadow root exists.
        let mut specs = vec![mk_li(None)];
        let mut ids = Vec::new();
        let mut roots = Vec::new();
        assert!(tree.materialize_and_replace_children_fast(
            ul,
            &mut specs,
            &mut ids,
            &mut roots,
            0,
            false,
            false,
            true,
            Some((0, 0, false)),
        ));
        assert_eq!(tree.inner.borrow().within_id_struct_gen, gen0);
        assert_eq!(
            tree.get_element_by_id_within(iframe_root, "todo-list"),
            Some(ul)
        );

        // 2. Inserting a child WITH an `id` MUST bump `within_id_struct_gen`.
        let mut specs2 = vec![mk_li(Some("item-1"))];
        assert!(tree.materialize_and_replace_children_fast(
            ul,
            &mut specs2,
            &mut ids,
            &mut roots,
            0,
            true,
            false,
            true,
            Some((0, 0, false)),
        ));
        let gen1 = tree.inner.borrow().within_id_struct_gen;
        assert_ne!(gen1, gen0);
        assert_eq!(
            tree.get_element_by_id_within(iframe_root, "item-1"),
            Some(ids[0])
        );

        // 3. Removing a child WITH an `id` (replaced by ID-less child) MUST bump it too.
        let mut specs3 = vec![mk_li(None)];
        assert!(tree.materialize_and_replace_children_fast(
            ul,
            &mut specs3,
            &mut ids,
            &mut roots,
            0,
            false,
            false,
            true,
            Some((0, 0, true)),
        ));
        let gen2 = tree.inner.borrow().within_id_struct_gen;
        assert_ne!(gen2, gen1);
        assert_eq!(tree.get_element_by_id_within(iframe_root, "item-1"), None);

        // 4. `replace_children_fast` with ID-less children also preserves `within_id_struct_gen`.
        let plain_li = make_el(&tree, "li", &[]);
        assert!(tree.replace_children_fast(ul, &[plain_li]).is_some());
        assert_eq!(tree.inner.borrow().within_id_struct_gen, gen2);
    }

    #[test]
    fn dom_fast_aux_root_inherited_realms_cross_realm_moves_and_refcounts() {
        let tree = parse_html("<html><body><div id='host'></div></body></html>");
        let body = tree.query_selector("body").unwrap().unwrap();
        let iframe_root = make_el(&tree, "html", &[]);
        let ul = make_el(&tree, "ul", &[]);
        tree.append_child(iframe_root, ul);
        tree.set_subdoc_root(iframe_root, true);

        // O(1) root default realm stamp for iframe document (rid = 7).
        tree.stamp_subtree_realm(iframe_root, 7, true);
        {
            let rv = tree.read_view();
            assert!(!rv.has_node_realm_overrides());
            assert_eq!(rv.root_default_realm(iframe_root), 7);
            assert_eq!(rv.effective_node_realm(iframe_root), 7);
            assert_eq!(rv.effective_node_realm(ul), 7);
            assert_eq!(rv.realm_ref_count(7), 1);
        }

        // Batch materialize inside `ul` and stamp O(1) — STILL zero per-node overrides!
        let mut specs = vec![
            BatchNode {
                data: NodeData::Element {
                    name: QualName::new(None, ns!(html), LocalName::from("li")),
                    attrs: Vec::new(),
                    template_contents: None,
                    mathml_annotation_xml_integration_point: false,
                    live_value: None,
                    live_checked: None,
                    live_indeterminate: false,
                },
                parent: BATCH_NONE,
                first_child: 1,
                last_child: 1,
                prev_sibling: BATCH_NONE,
                next_sibling: BATCH_NONE,
                child_count: 1,
            },
            BatchNode {
                data: NodeData::Element {
                    name: QualName::new(None, ns!(html), LocalName::from("span")),
                    attrs: Vec::new(),
                    template_contents: None,
                    mathml_annotation_xml_integration_point: false,
                    live_value: None,
                    live_checked: None,
                    live_indeterminate: false,
                },
                parent: 0,
                first_child: BATCH_NONE,
                last_child: BATCH_NONE,
                prev_sibling: BATCH_NONE,
                next_sibling: BATCH_NONE,
                child_count: 0,
            },
        ];
        let mut ids = Vec::new();
        let mut roots = Vec::new();
        assert!(tree.materialize_and_replace_children_fast(
            ul,
            &mut specs,
            &mut ids,
            &mut roots,
            0,
            false,
            false,
            false,
            Some((0, 0, false)),
        ));
        let (li, span) = (ids[0], ids[1]);
        tree.stamp_subtree_realm(ul, 7, false);
        {
            let rv = tree.read_view();
            assert!(!rv.has_node_realm_overrides());
            assert_eq!(rv.effective_node_realm(li), 7);
            assert_eq!(rv.effective_node_realm(span), 7);
            assert_eq!(rv.realm_ref_count(7), 1);
        }

        // Detach `li`: inherits root realm 7 in O(1), refcount becomes 2.
        tree.detach(li);
        {
            let rv = tree.read_view();
            assert!(!rv.has_node_realm_overrides());
            assert_eq!(rv.root_default_realm(li), 7);
            assert_eq!(rv.effective_node_realm(span), 7);
            assert_eq!(rv.realm_ref_count(7), 2);
        }

        // Cross-realm move `li` into main `body` (realm 0): preserves realm 7 on both `li` & `span`!
        tree.append_child(body, li);
        {
            let rv = tree.read_view();
            assert!(rv.has_node_realm_overrides());
            assert_eq!(rv.effective_node_realm(body), 0);
            assert_eq!(rv.effective_node_realm(li), 7);
            assert_eq!(rv.effective_node_realm(span), 7);
        }

        // Cross-realm move main-doc element (realm 0) into iframe `ul` (realm 7): stays realm 0!
        let main_div = make_el(&tree, "div", &[]);
        tree.append_child(ul, main_div);
        assert_eq!(tree.read_view().effective_node_realm(main_div), 0);

        // Detach & bulk-free all realm-7 nodes -> refcount returns cleanly to 0!
        tree.detach(li);
        tree.set_subdoc_root(iframe_root, false);
        let (freed, freed_canvas) = tree.free_detached_subtrees_bulk_stats(&[li, iframe_root]);
        assert!(freed);
        assert!(!freed_canvas);
        assert_eq!(tree.read_view().realm_ref_count(7), 0);
        assert!(!tree.read_view().has_node_realm_overrides());
    }

    #[test]
    fn bulk_free_stats_inline_shadow_template_canvas_and_freelist_compaction() {
        let tree = parse_html("<html><body></body></html>");
        // Shadow root + template + canvas in detached subtrees freed inline in one pass.
        let host = make_el(&tree, "div", &[]);
        let sr = tree
            .attach_shadow_root(host, crate::ShadowRootMode::Open)
            .unwrap();
        let sr_child = make_el(&tree, "span", &[]);
        tree.append_child(sr, sr_child);
        let tmpl = make_el(&tree, "template", &[]);
        let tc = tree.new_node(NodeData::DocumentFragment);
        let tc_child = make_el(&tree, "p", &[]);
        tree.append_child(tc, tc_child);
        tree.set_template_contents(tmpl, tc);
        tree.append_child(host, tmpl);

        assert_eq!(tree.shadow_root_count(), 1);
        let (freed, freed_canvas) = tree.free_detached_subtrees_bulk_stats(&[host]);
        assert!(freed);
        assert!(!freed_canvas);
        assert_eq!(tree.shadow_root_count(), 0);
        assert!(tree.get_node(sr).is_none());
        assert!(tree.get_node(tc_child).is_none());

        // Freeing a `<canvas>` reports `freed_canvas == true`.
        let cv = make_el(&tree, "canvas", &[]);
        let (freed_cv, has_cv) = tree.free_detached_subtrees_bulk_stats(&[cv]);
        assert!(freed_cv);
        assert!(has_cv);

        // Arena churn -> O(1) lowest-slot `FreeSlotBitmap` always hands out low slots first!
        let mut batch: Vec<NodeId> = (0..3000).map(|_| make_el(&tree, "li", &[])).collect();
        // Free in reverse order: lowest freed slot must still be allocated first.
        batch.reverse();
        let (freed_b, _) = tree.free_detached_subtrees_bulk_stats(&batch);
        assert!(freed_b);
        let next_alloc = make_el(&tree, "li", &[]);
        assert!(
            next_alloc.index() < 64,
            "FreeSlotBitmap must hand out low arena slots first, got {}",
            next_alloc.index()
        );
        // Even freeing a single low slot when thousands of high slots are free reuses it immediately.
        let low_idx = next_alloc.index();
        let (freed_one, _) = tree.free_detached_subtrees_bulk_stats(&[next_alloc]);
        assert!(freed_one);
        let reused = make_el(&tree, "li", &[]);
        assert_eq!(reused.index(), low_idx);
    }

    #[test]
    fn p1_31_materialize_replace_evicts_deleted_nodes_from_connected_within_cache_when_main_full() {
        let tree = parse_html(
            "<html><body><div id='sub'><ul id='list'><li class='item'>a</li><li class='item'>b</li></ul></div></body></html>",
        );
        let sub = tree.get_element_by_id("sub").unwrap();
        let list = tree.get_element_by_id("list").unwrap();
        let rules = [".item"];

        // Warm both main match_cache and connected within_match_cache.
        let main_s = tree.rule_match_sets_incremental(&rules, 1);
        assert_eq!(main_s.hits.get(&0).map(Vec::len), Some(2));
        let within_s = tree.rule_match_sets_within_incremental(&rules, sub, 1);
        assert_eq!(within_s.hits.get(&0).map(Vec::len), Some(2));

        // Force main match_dirty.full = true while within_match_dirty remains incremental.
        tree.note_match_full();
        assert!(tree.inner.borrow().match_dirty.full);
        assert!(!tree.inner.borrow().within_match_dirty.full);

        // Replace `list`'s children via fast materialize path with pre-scanned summary.
        let mut nodes = vec![BatchNode {
            parent: BATCH_NONE,
            first_child: BATCH_NONE,
            last_child: BATCH_NONE,
            prev_sibling: BATCH_NONE,
            next_sibling: BATCH_NONE,
            child_count: 0,
            data: NodeData::Element {
                name: QualName::new(None, ns!(html), LocalName::from("span")),
                attrs: vec![crate::tree::Attribute {
                    name: QualName::new(None, ns!(), LocalName::from("class")),
                    value: "other".to_string(),
                }],
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            },
        }];
        let mut ids = Vec::new();
        let mut roots = Vec::new();
        assert!(tree.materialize_and_replace_children_fast(
            list,
            &mut nodes,
            &mut ids,
            &mut roots,
            0,
            false,
            false,
            true,
            Some((0, 0, false)),
        ));

        // Connected within_match_cache must evict both deleted `<li class='item'>` nodes.
        let within_after = tree.rule_match_sets_within_incremental(&rules, sub, 1);
        assert!(
            within_after.hits.get(&0).is_none_or(Vec::is_empty),
            "deleted children must be evicted from warm connected within_match_cache, got {:?}",
            within_after.hits.get(&0)
        );
    }

    #[test]
    fn bulk_free_plain_fast_path_handles_canvas_ids_focus_and_batched_realms() {
        let tree = parse_html("<html><body><div id='keep'></div></body></html>");
        let keep = tree.get_element_by_id("keep").unwrap();
        let iframe_root = make_el(&tree, "html", &[]);
        let ul = make_el(&tree, "ul", &[]);
        tree.append_child(iframe_root, ul);
        tree.set_subdoc_root(iframe_root, true);
        tree.stamp_subtree_realm(iframe_root, 7, true);
        assert_eq!(tree.read_view().realm_ref_count(7), 1);

        // Build 3 detached roots: one with id + canvas, one with focused child, one leaf.
        let r1 = make_el(&tree, "li", &[("id", "dead-id")]);
        let cnv = make_el(&tree, "canvas", &[]);
        tree.append_child(r1, cnv);
        let r2 = make_el(&tree, "li", &[]);
        let focused = make_el(&tree, "input", &[]);
        tree.append_child(r2, focused);
        let r3 = make_el(&tree, "span", &[]);
        tree.append_child(ul, r1);
        tree.append_child(ul, r2);
        tree.append_child(ul, r3);
        tree.inner.borrow_mut().focused_node = Some(focused);

        // Detach all 3 via fused replace (stamps realm 7 on all 3 roots in batch).
        let mut specs = vec![BatchNode {
            parent: BATCH_NONE,
            first_child: BATCH_NONE,
            last_child: BATCH_NONE,
            prev_sibling: BATCH_NONE,
            next_sibling: BATCH_NONE,
            child_count: 0,
            data: NodeData::Text {
                contents: "new".into(),
            },
        }];
        let mut ids = Vec::new();
        let mut roots = Vec::new();
        assert!(tree.materialize_and_replace_children_fast(
            ul,
            &mut specs,
            &mut ids,
            &mut roots,
            0,
            false,
            false,
            true,
            Some((0, 0, false)),
        ));
        assert_eq!(tree.read_view().realm_ref_count(7), 4);

        let (freed, freed_canvas) = tree.free_detached_subtrees_bulk_stats(&[r1, r2, r3]);
        assert!(freed);
        assert!(freed_canvas);
        assert!(tree.get_node(r1).is_none());
        assert!(tree.get_node(cnv).is_none());
        assert!(tree.get_node(r2).is_none());
        assert!(tree.get_node(focused).is_none());
        assert!(tree.get_node(r3).is_none());
        assert_eq!(tree.get_element_by_id("keep"), Some(keep));
        assert_eq!(tree.get_element_by_id("dead-id"), None);
        assert!(tree.inner.borrow().focused_node.is_none());
        // Batched removal drops all 3 detached root realm refs and restores single_root_realm.
        assert_eq!(tree.read_view().realm_ref_count(7), 1);
        assert_eq!(
            tree.inner.borrow().fast_aux.single_root_realm,
            Some((iframe_root, 7))
        );
    }

    #[test]
    #[ignore = "TodoMVC-jQuery 300x innerHTML DomTree churn & trailing-None compaction benchmark"]
    fn bench_todomvc_jquery_300x_dom_churn_and_compaction() {
        use std::time::Instant;
        let tree = parse_html("<html><body></body></html>");
        let iframe_root = make_el(&tree, "html", &[]);
        let body = make_el(&tree, "body", &[]);
        let ul = make_el(&tree, "ul", &[("id", "todo-list")]);
        tree.append_child(iframe_root, body);
        tree.append_child(body, ul);
        tree.set_subdoc_root(iframe_root, true);
        tree.stamp_subtree_realm(iframe_root, 1, true);

        let build_batch = |count: usize, completed: usize, out: &mut Vec<BatchNode>| {
            out.clear();
            let nodes_per_item = 7usize;
            out.reserve(count * nodes_per_item);
            for i in 0..count {
                let base = (i * nodes_per_item) as u32;
                let prev_li = if i == 0 {
                    BATCH_NONE
                } else {
                    ((i - 1) * nodes_per_item) as u32
                };
                let next_li = if i + 1 == count {
                    BATCH_NONE
                } else {
                    ((i + 1) * nodes_per_item) as u32
                };
                let mut li_attrs = Vec::with_capacity(2);
                if i < completed {
                    li_attrs.push(crate::tree::Attribute {
                        name: QualName::new(None, ns!(), LocalName::from("class")),
                        value: "completed".to_string(),
                    });
                }
                li_attrs.push(crate::tree::Attribute {
                    name: QualName::new(None, ns!(), LocalName::from("data-id")),
                    value: format!("id-{i}"),
                });
                // 0: <li>
                out.push(BatchNode {
                    data: NodeData::Element {
                        name: QualName::new(None, ns!(html), diting_html5ever::local_name!("li")),
                        attrs: li_attrs,
                        template_contents: None,
                        mathml_annotation_xml_integration_point: false,
                        live_value: None,
                        live_checked: None,
                        live_indeterminate: false,
                    },
                    parent: BATCH_NONE,
                    first_child: base + 1,
                    last_child: base + 6,
                    prev_sibling: prev_li,
                    next_sibling: next_li,
                    child_count: 2,
                });
                // 1: <div class="view">
                out.push(BatchNode {
                    data: NodeData::Element {
                        name: QualName::new(None, ns!(html), diting_html5ever::local_name!("div")),
                        attrs: vec![crate::tree::Attribute {
                            name: QualName::new(None, ns!(), LocalName::from("class")),
                            value: "view".to_string(),
                        }],
                        template_contents: None,
                        mathml_annotation_xml_integration_point: false,
                        live_value: None,
                        live_checked: None,
                        live_indeterminate: false,
                    },
                    parent: base,
                    first_child: base + 2,
                    last_child: base + 5,
                    prev_sibling: BATCH_NONE,
                    next_sibling: base + 6,
                    child_count: 3,
                });
                // 2: <input class="toggle" type="checkbox">
                out.push(BatchNode {
                    data: NodeData::Element {
                        name: QualName::new(
                            None,
                            ns!(html),
                            diting_html5ever::local_name!("input"),
                        ),
                        attrs: vec![
                            crate::tree::Attribute {
                                name: QualName::new(None, ns!(), LocalName::from("class")),
                                value: "toggle".to_string(),
                            },
                            crate::tree::Attribute {
                                name: QualName::new(None, ns!(), LocalName::from("type")),
                                value: "checkbox".to_string(),
                            },
                        ],
                        template_contents: None,
                        mathml_annotation_xml_integration_point: false,
                        live_value: None,
                        live_checked: None,
                        live_indeterminate: false,
                    },
                    parent: base + 1,
                    first_child: BATCH_NONE,
                    last_child: BATCH_NONE,
                    prev_sibling: BATCH_NONE,
                    next_sibling: base + 3,
                    child_count: 0,
                });
                // 3: <label>
                out.push(BatchNode {
                    data: NodeData::Element {
                        name: QualName::new(
                            None,
                            ns!(html),
                            diting_html5ever::local_name!("label"),
                        ),
                        attrs: Vec::new(),
                        template_contents: None,
                        mathml_annotation_xml_integration_point: false,
                        live_value: None,
                        live_checked: None,
                        live_indeterminate: false,
                    },
                    parent: base + 1,
                    first_child: base + 4,
                    last_child: base + 4,
                    prev_sibling: base + 2,
                    next_sibling: base + 5,
                    child_count: 1,
                });
                // 4: text
                out.push(BatchNode {
                    data: NodeData::Text {
                        contents: format!("Something to do {i}"),
                    },
                    parent: base + 3,
                    first_child: BATCH_NONE,
                    last_child: BATCH_NONE,
                    prev_sibling: BATCH_NONE,
                    next_sibling: BATCH_NONE,
                    child_count: 0,
                });
                // 5: <button class="destroy">
                out.push(BatchNode {
                    data: NodeData::Element {
                        name: QualName::new(
                            None,
                            ns!(html),
                            diting_html5ever::local_name!("button"),
                        ),
                        attrs: vec![crate::tree::Attribute {
                            name: QualName::new(None, ns!(), LocalName::from("class")),
                            value: "destroy".to_string(),
                        }],
                        template_contents: None,
                        mathml_annotation_xml_integration_point: false,
                        live_value: None,
                        live_checked: None,
                        live_indeterminate: false,
                    },
                    parent: base + 1,
                    first_child: BATCH_NONE,
                    last_child: BATCH_NONE,
                    prev_sibling: base + 3,
                    next_sibling: BATCH_NONE,
                    child_count: 0,
                });
                // 6: <input class="edit" value="...">
                out.push(BatchNode {
                    data: NodeData::Element {
                        name: QualName::new(
                            None,
                            ns!(html),
                            diting_html5ever::local_name!("input"),
                        ),
                        attrs: vec![
                            crate::tree::Attribute {
                                name: QualName::new(None, ns!(), LocalName::from("class")),
                                value: "edit".to_string(),
                            },
                            crate::tree::Attribute {
                                name: QualName::new(None, ns!(), LocalName::from("value")),
                                value: format!("Something to do {i}"),
                            },
                        ],
                        template_contents: None,
                        mathml_annotation_xml_integration_point: false,
                        live_value: None,
                        live_checked: None,
                        live_indeterminate: false,
                    },
                    parent: base,
                    first_child: BATCH_NONE,
                    last_child: BATCH_NONE,
                    prev_sibling: base + 1,
                    next_sibling: BATCH_NONE,
                    child_count: 0,
                });
            }
        };

        let mut batch = Vec::new();
        let mut ids = Vec::new();
        let mut roots = Vec::new();
        let mut pending_free: Vec<NodeId> = Vec::new();
        let mut replace_ns = 0u128;
        let mut free_ns = 0u128;
        let mut peak_slots = 0usize;

        // 300 steps: 100 adds (1..=100), 100 completes (100), 100 deletes (99..=0)
        for iter in 0..3 {
            let mut step_fn = |count: usize, completed: usize| {
                build_batch(count, completed, &mut batch);
                let prev_roots = tree.children(ul);
                let t0 = Instant::now();
                assert!(tree.materialize_and_replace_children_fast(
                    ul,
                    &mut batch,
                    &mut ids,
                    &mut roots,
                    0,
                    false,
                    false,
                    true,
                    Some((0, 0, false)),
                ));
                if iter > 0 {
                    replace_ns += t0.elapsed().as_nanos();
                }
                pending_free.extend(prev_roots);
                peak_slots = peak_slots.max(tree.inner.borrow().nodes.len());
                if pending_free.len() >= 200 {
                    let tf0 = Instant::now();
                    let _ = tree.free_detached_subtrees_bulk_stats(&pending_free);
                    if iter > 0 {
                        free_ns += tf0.elapsed().as_nanos();
                    }
                    pending_free.clear();
                }
            };
            for i in 1..=100 {
                step_fn(i, 0);
            }
            for i in 1..=100 {
                step_fn(100, i);
            }
            for i in (0..100).rev() {
                step_fn(i, i);
            }
            if !pending_free.is_empty() {
                let tf0 = Instant::now();
                let _ = tree.free_detached_subtrees_bulk_stats(&pending_free);
                if iter > 0 {
                    free_ns += tf0.elapsed().as_nanos();
                }
                pending_free.clear();
            }
        }
        let post_compact_slots = tree.inner.borrow().nodes.len();
        tree.clear_idle_caches();
        let post_idle_slots = tree.inner.borrow().nodes.len();
        let post_idle_cap = tree.inner.borrow().nodes.capacity();
        eprintln!(
            "=== TODOMVC-JQUERY 300x DOM CHURN (avg/2 iters) === replace={}us free={}us total={}us | peak_slots={} post_compact_slots={} post_idle_slots={} post_idle_cap={}",
            replace_ns / 2 / 1000,
            free_ns / 2 / 1000,
            (replace_ns + free_ns) / 2 / 1000,
            peak_slots,
            post_compact_slots,
            post_idle_slots,
            post_idle_cap,
        );
        assert!(post_compact_slots < 64, "trailing Nones must compact down");
    }
}
