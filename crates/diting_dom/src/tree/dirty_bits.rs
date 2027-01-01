//! Per-node 1-byte dirty flags, O(depth) ancestor propagation, O(dirty) clearing,
//! and strict main-document vs detached/iframe `MatchDirty` routing.
//!
//! Kept in its own module so `tree.rs` and `tree/state.rs` stay well under the
//! layering audit's god-file cap (ARCHITECTURE.md §6).

use std::mem::MaybeUninit;

use super::{DomTree, DomTreeInner, MatchDirty, NodeId};

/// This node's own style needs recomputation (attribute, inline style, or rule change).
pub const DIRTY_STYLE_SELF: u8 = 1 << 0;
/// This node and its entire subtree need style recomputation (e.g. structural
/// insert or inherited-affecting ancestor HTML attribute change).
pub const DIRTY_STYLE_SUBTREE: u8 = 1 << 1;
/// At least one strict descendant (including across shadow-root host edges)
/// has a style dirty bit set.
pub const DIRTY_STYLE_DESCENDANT: u8 = 1 << 2;
/// This node's own layout box / Taffy style / children list needs relayout.
pub const DIRTY_LAYOUT_SELF: u8 = 1 << 3;
/// At least one strict descendant (including across shadow-root host edges)
/// has a layout dirty bit set.
pub const DIRTY_LAYOUT_DESCENDANT: u8 = 1 << 4;
/// This node had a selector-relevant mutation (anything other than a pure
/// inline `style="..."` attribute write), so shadow-root rule matching must
/// re-probe its enclosing shadow root.
pub const DIRTY_MATCH_SELF: u8 = 1 << 5;
/// At least one strict descendant (including across shadow-root host edges)
/// has `DIRTY_MATCH_SELF` set.
pub const DIRTY_MATCH_DESCENDANT: u8 = 1 << 6;
/// Internal sentinel passed to `mark_dirty_inner` for pure inline `style`
/// attribute edits so `DIRTY_MATCH_*` is not stamped (never stored in `dirty_bits`).
pub(crate) const MARK_SKIP_MATCH: u8 = 1 << 7;

/// Bitmask covering all style dirty flags.
pub const DIRTY_STYLE_MASK: u8 = DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE | DIRTY_STYLE_DESCENDANT;
/// Bitmask covering all layout dirty flags.
pub const DIRTY_LAYOUT_MASK: u8 = DIRTY_LAYOUT_SELF | DIRTY_LAYOUT_DESCENDANT;
/// Bitmask covering selector-match dirty flags.
pub const DIRTY_MATCH_MASK: u8 = DIRTY_MATCH_SELF | DIRTY_MATCH_DESCENDANT;
/// Bitmask covering every stored dirty bit.
pub const DIRTY_ALL_MASK: u8 = DIRTY_STYLE_MASK | DIRTY_LAYOUT_MASK | DIRTY_MATCH_MASK;

#[inline]
pub(crate) fn is_live_slot(inner: &DomTreeInner, id: NodeId) -> bool {
    let idx = id.index();
    inner.generations.get(idx).copied() == Some(id.generation())
        && inner.nodes.get(idx).is_some_and(Option::is_some)
}

#[inline]
pub(crate) fn ensure_slot(inner: &mut DomTreeInner, slot: usize) {
    if slot >= inner.dirty_bits.len() {
        let new_len = inner.nodes.len().max(slot + 1);
        inner.dirty_bits.resize(new_len, 0);
    }
}

#[inline]
pub(crate) fn clear_slot(inner: &mut DomTreeInner, slot: usize) {
    if let Some(b) = inner.dirty_bits.get_mut(slot) {
        *b = 0;
    }
}

#[inline]
pub(crate) fn parent_or_shadow_host(inner: &DomTreeInner, id: NodeId) -> Option<NodeId> {
    let node = inner.nodes.get(id.index()).and_then(Option::as_ref)?;
    if let Some(p) = node.parent {
        Some(p)
    } else if !inner.shadow_roots.is_empty() {
        inner.shadow_roots.get(&id).map(|sr| sr.host)
    } else {
        None
    }
}

/// Stamp style/layout/match dirty bits for a `DomTree::with_node_mut` edit,
/// skipping `DIRTY_MATCH_*` on pure non-stylesheet text edits whose emptiness
/// did not flip (so `:empty` and every CSS selector stays invariant).
pub(crate) fn mark_node_mut_dirty_inner(
    inner: &mut DomTreeInner,
    id: NodeId,
    pure_check_toggle: bool,
    was_text_ne: Option<bool>,
    now_text_ne: Option<bool>,
) {
    let pid_opt = (was_text_ne.is_some() || now_text_ne.is_some())
        .then(|| {
            inner
                .nodes
                .get(id.index())
                .and_then(Option::as_ref)
                .and_then(|n| n.parent)
        })
        .flatten();
    let skip_text_match = was_text_ne.is_some()
        && was_text_ne == now_text_ne
        && pid_opt.is_none_or(|pid| {
            !inner
                .nodes
                .get(pid.index())
                .and_then(Option::as_ref)
                .is_some_and(super::style_epoch::is_stylesheet_element)
        });
    let dirty_flags = if pure_check_toggle {
        DIRTY_STYLE_SELF
    } else if skip_text_match {
        DIRTY_STYLE_SELF | DIRTY_LAYOUT_SELF | MARK_SKIP_MATCH
    } else {
        DIRTY_STYLE_SELF | DIRTY_LAYOUT_SELF
    };
    mark_dirty_inner(inner, id, dirty_flags);
    if let Some(pid) = pid_opt {
        let pflags = DIRTY_STYLE_SELF
            | DIRTY_LAYOUT_SELF
            | if skip_text_match { MARK_SKIP_MATCH } else { 0 };
        mark_dirty_inner(inner, pid, pflags);
    }
}

/// Set `flags` on `id` and propagate `DIRTY_STYLE_DESCENDANT` /
/// `DIRTY_LAYOUT_DESCENDANT` up the composed ancestor chain (parent + shadow
/// host edges). Terminates early as soon as an ancestor already carries all
/// propagated bits, giving O(depth) worst-case and O(1) amortized cost.
#[inline]
pub(crate) fn mark_dirty_inner(inner: &mut DomTreeInner, id: NodeId, flags: u8) {
    let skip_match = (flags & MARK_SKIP_MATCH) != 0;
    let mut eff = flags & !MARK_SKIP_MATCH;
    if eff == 0 {
        return;
    }
    if (eff & DIRTY_STYLE_MASK) != 0 && !skip_match {
        eff |= DIRTY_MATCH_SELF;
    }
    let slot = id.index();
    if inner.generations.get(slot).copied() != Some(id.generation()) {
        return;
    }
    let first_parent = match inner.nodes.get(slot).and_then(Option::as_ref) {
        Some(n) => n.parent,
        None => return,
    };
    let nodes_len = inner.nodes.len();
    if inner.dirty_bits.len() < nodes_len {
        inner.dirty_bits.resize(nodes_len, 0);
    }
    inner.dirty_bits[slot] |= eff;

    let mut prop = 0u8;
    if (eff & DIRTY_STYLE_MASK) != 0 {
        prop |= DIRTY_STYLE_DESCENDANT;
    }
    if (eff & DIRTY_LAYOUT_MASK) != 0 {
        prop |= DIRTY_LAYOUT_DESCENDANT;
    }
    if (eff & DIRTY_MATCH_MASK) != 0 {
        prop |= DIRTY_MATCH_DESCENDANT;
    }
    if prop == 0 {
        return;
    }

    let DomTreeInner {
        nodes,
        dirty_bits,
        shadow_roots,
        ..
    } = inner;
    let has_shadows = !shadow_roots.is_empty();
    let mut cur = match first_parent {
        Some(p) => Some(p),
        None if has_shadows => shadow_roots.get(&id).map(|sr| sr.host),
        None => None,
    };
    let mut steps = 0usize;
    while let Some(anc) = cur {
        steps += 1;
        if steps > nodes_len {
            break;
        }
        let s = anc.index();
        if s >= dirty_bits.len() {
            break;
        }
        let prev = dirty_bits[s];
        if (prev & prop) == prop {
            break;
        }
        dirty_bits[s] = prev | prop;
        cur = match nodes.get(s).and_then(Option::as_ref) {
            Some(n) => match n.parent {
                Some(p) => Some(p),
                None if has_shadows => shadow_roots.get(&anc).map(|sr| sr.host),
                None => None,
            },
            None => None,
        };
    }
}

/// Mark `id` and every composed ancestor up to the tree root with `self_flags`
/// (used for `:hover` / `:active` / `:focus-within` ancestor-chain state flips).
pub(crate) fn mark_ancestor_chain_dirty_inner(
    inner: &mut DomTreeInner,
    id: NodeId,
    self_flags: u8,
) {
    if self_flags == 0 || !is_live_slot(inner, id) {
        return;
    }
    let mut eff_self = self_flags & !MARK_SKIP_MATCH;
    let mut prop = 0u8;
    if (eff_self & DIRTY_STYLE_MASK) != 0 {
        eff_self |= DIRTY_MATCH_SELF;
        prop |= DIRTY_STYLE_DESCENDANT | DIRTY_MATCH_DESCENDANT;
    }
    if (eff_self & DIRTY_LAYOUT_MASK) != 0 {
        prop |= DIRTY_LAYOUT_DESCENDANT;
    }

    let max_steps = inner.nodes.len();
    let mut steps = 0usize;
    let mut cur = Some(id);
    let mut is_first = true;
    while let Some(nid) = cur {
        steps += 1;
        if steps > max_steps {
            break;
        }
        let s = nid.index();
        ensure_slot(inner, s);
        if is_first {
            inner.dirty_bits[s] |= eff_self;
            is_first = false;
        } else {
            inner.dirty_bits[s] |= eff_self | prop;
        }
        cur = parent_or_shadow_host(inner, nid);
    }
}

/// Clear `mask` bits on `root` and every dirty descendant in O(dirty nodes),
/// skipping any child subtree whose `DIRTY_*_DESCENDANT` bit (matching `mask`)
/// and self bits are already zero.
pub(crate) fn clear_dirty_subtree_inner(inner: &mut DomTreeInner, root: NodeId, mask: u8) {
    if mask == 0 || !is_live_slot(inner, root) {
        return;
    }
    let mut eff_mask = mask;
    let mut desc_mask = 0u8;
    if (mask & DIRTY_STYLE_MASK) != 0 {
        eff_mask |= DIRTY_MATCH_MASK;
        desc_mask |= DIRTY_STYLE_DESCENDANT | DIRTY_MATCH_DESCENDANT;
    }
    if (mask & DIRTY_LAYOUT_MASK) != 0 {
        desc_mask |= DIRTY_LAYOUT_DESCENDANT;
    }

    let DomTreeInner {
        nodes,
        dirty_bits,
        shadow_roots_by_host,
        ..
    } = inner;
    let has_shadows = !shadow_roots_by_host.is_empty();
    let cap = nodes.len().saturating_add(16);
    let check_mask = eff_mask | desc_mask;
    let clear_style = (mask & DIRTY_STYLE_MASK) != 0;
    let mut steps = 0usize;
    let mut stack_buf = [const { MaybeUninit::<NodeId>::uninit() }; 64];
    let mut sp = 1usize;
    stack_buf[0].write(root);
    let mut spill: Vec<NodeId> = Vec::new();
    while sp > 0 || !spill.is_empty() {
        let nid = if sp == stack_buf.len() && !spill.is_empty() {
            spill.pop().unwrap()
        } else {
            sp -= 1;
            // SAFETY: `sp` only increments after `stack_buf[sp].write(...)`.
            unsafe { stack_buf[sp].assume_init() }
        };
        steps += 1;
        if steps > cap {
            break;
        }
        let idx = nid.index();
        let bits = dirty_bits.get(idx).copied().unwrap_or(0);
        if (bits & check_mask) == 0 {
            continue;
        }
        if let Some(slot) = dirty_bits.get_mut(idx) {
            *slot &= !eff_mask;
        }
        // Only descend into children / shadow root when a descendant bit
        // corresponding to `mask` was set (or `DIRTY_STYLE_SUBTREE` was set).
        let should_descend =
            (bits & desc_mask) != 0 || (clear_style && (bits & DIRTY_STYLE_SUBTREE) != 0);
        if !should_descend {
            continue;
        }
        if has_shadows && let Some(&sr) = shadow_roots_by_host.get(&nid) {
            if sp < stack_buf.len() {
                stack_buf[sp].write(sr);
                sp += 1;
            } else {
                spill.push(sr);
            }
        }
        let mut child = nodes
            .get(idx)
            .and_then(Option::as_ref)
            .and_then(|n| n.first_child);
        let mut sib_steps = 0usize;
        while let Some(cid) = child {
            sib_steps += 1;
            if sib_steps > cap {
                break;
            }
            let cidx = cid.index();
            if (dirty_bits.get(cidx).copied().unwrap_or(0) & check_mask) != 0 {
                if sp < stack_buf.len() {
                    stack_buf[sp].write(cid);
                    sp += 1;
                } else {
                    spill.push(cid);
                }
            }
            child = nodes
                .get(cidx)
                .and_then(Option::as_ref)
                .and_then(|n| n.next_sibling);
        }
    }
}

#[inline]
pub(super) fn node_in_subtree(
    inner: &DomTreeInner,
    node: NodeId,
    root: NodeId,
    strict: bool,
) -> bool {
    let has_shadow = !inner.shadow_roots.is_empty();
    let step = |id: NodeId| {
        inner
            .nodes
            .get(id.index())
            .and_then(|n| n.as_ref())
            .and_then(|n| n.parent)
            .or_else(|| {
                has_shadow
                    .then(|| inner.shadow_roots.get(&id).map(|sr| sr.host))
                    .flatten()
            })
    };
    let mut cur = if strict { step(node) } else { Some(node) };
    for _ in 0..=inner.nodes.len() {
        let Some(c) = cur else { break };
        if c == root {
            return true;
        }
        cur = step(c);
    }
    false
}

/// Preserve former-ancestor coverage for pending ancestor-propagating state
/// seeds (`:focus-within`, `:hover`, `:active`) when unlinking `root` (or all
/// strict descendants of `root` when `strict` is true) from `parent_id`.
///
/// When a state transition records only the leaf node in
/// `match_dirty.state_nodes` and that leaf's subtree is then detached or
/// reparented before the next style sync, walking ancestors from the leaf at
/// sync time can no longer reach `parent_id` or its ancestors. Recording
/// `parent_id` into `state_nodes` preserves the exact old ancestor chain in
/// O(depth) with a single branch when `state_nodes` is empty.
#[inline]
pub(super) fn preserve_state_ancestors_on_unlink(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    root: NodeId,
    strict: bool,
) {
    let check_main = inner.match_cache.is_some()
        && !inner.match_dirty.state
        && inner.match_dirty.state_ancestors
        && !inner.match_dirty.state_nodes.is_empty();
    let check_within = inner.within_match_cache.is_some()
        && !inner.within_match_dirty.state
        && inner.within_match_dirty.state_ancestors
        && !inner.within_match_dirty.state_nodes.is_empty();
    if !check_main && !check_within {
        return;
    }
    if check_main
        && inner
            .match_dirty
            .state_nodes
            .iter()
            .any(|&sn| node_in_subtree(inner, sn, root, strict))
    {
        let kinds = inner.match_dirty.state_kinds;
        inner
            .match_dirty
            .note_state_nodes(&[parent_id], kinds, true);
    }
    if check_within
        && inner
            .within_match_dirty
            .state_nodes
            .iter()
            .any(|&sn| node_in_subtree(inner, sn, root, strict))
    {
        let kinds = inner.within_match_dirty.state_kinds;
        inner
            .within_match_dirty
            .note_state_nodes(&[parent_id], kinds, true);
    }
}

/// Strictly route a `MatchDirty` update to the main-document registry and/or
/// detached/within registry using a known `connected` flag:
/// - Connected main-document mutations update `match_dirty`, and NEVER touch a
///   detached iframe's `within_match_dirty` (only a connected subroot's
///   `within_match_dirty` when `!root_is_detached`).
/// - Detached/iframe mutations update `within_match_dirty` ONLY, NEVER
///   `match_dirty`.
#[inline]
pub(crate) fn stamp_match_dirty_scoped(
    inner: &mut DomTreeInner,
    connected: bool,
    mut f: impl FnMut(&mut MatchDirty),
) {
    if connected {
        if inner.match_cache.is_some() {
            f(&mut inner.match_dirty);
        }
        if inner
            .within_match_cache
            .as_ref()
            .is_some_and(|w| !w.root_is_detached)
        {
            f(&mut inner.within_match_dirty);
        }
    } else if inner.within_match_cache.is_some() {
        f(&mut inner.within_match_dirty);
    }
}

fn merge_match_dirty(dst: &mut MatchDirty, src: &MatchDirty) {
    if dst.full {
        return;
    }
    if src.full {
        dst.set_full();
        return;
    }
    if src.freed {
        dst.freed = true;
    }
    if src.structure {
        dst.structure = true;
    }
    if src.state {
        if (dst.state_kinds & MatchDirty::STATE_KIND_LIVE) != 0 {
            dst.live = true;
        }
        dst.state = true;
    } else if !src.state_nodes.is_empty() {
        dst.note_state_nodes(&src.state_nodes, src.state_kinds, src.state_ancestors);
    }
    if src.live {
        dst.live = true;
    }
    for &r in &src.roots {
        dst.inserted(r);
        if dst.full {
            return;
        }
    }
    for &p in &src.purge_roots {
        dst.note_purge(p);
        if dst.full {
            return;
        }
    }
    if src.elem_zone_full {
        dst.elem_zone_full = true;
    } else {
        for &e in &src.elem_zones {
            dst.attr_zone(e, None);
        }
    }
    if src.parent_zone_full {
        dst.parent_zone_full = true;
    } else {
        for &p in &src.parent_zones {
            dst.parent_zone(p);
        }
    }
    if !src.classes.is_empty() {
        dst.classes.extend(src.classes.iter().cloned());
    }
    if !src.ids.is_empty() {
        dst.ids.extend(src.ids.iter().cloned());
    }
    if !src.attrs.is_empty() {
        dst.attrs.extend(src.attrs.iter().cloned());
    }
    if dst.classes.len() > 4096 || dst.ids.len() > 4096 || dst.attrs.len() > 4096 {
        dst.set_full();
    }
}

/// Inspect an unscoped `stamp_match_dirty` callback (from `tree/caches.rs`,
/// `tree/text.rs`, `tree/clone.rs`), stamp per-node `dirty_bits` for its
/// anchors, and strictly isolate main-document vs detached-iframe
/// `MatchDirty` registries based on anchor connectivity.
pub(crate) fn stamp_match_dirty_unscoped(
    inner: &mut DomTreeInner,
    mut f: impl FnMut(&mut MatchDirty),
) {
    let mut tmp = MatchDirty::default();
    f(&mut tmp);

    let mut has_connected_anchor = false;
    let mut has_detached_anchor = false;
    let mut saw_any_anchor = false;

    for &id in &tmp.elem_zones {
        saw_any_anchor = true;
        if DomTree::is_connected_inner(inner, id) {
            has_connected_anchor = true;
        } else {
            has_detached_anchor = true;
        }
    }
    for &id in &tmp.parent_zones {
        saw_any_anchor = true;
        if DomTree::is_connected_inner(inner, id) {
            has_connected_anchor = true;
        } else {
            has_detached_anchor = true;
        }
    }
    for &id in &tmp.roots {
        saw_any_anchor = true;
        if DomTree::is_connected_inner(inner, id) {
            has_connected_anchor = true;
        } else {
            has_detached_anchor = true;
        }
    }
    if !saw_any_anchor {
        for &id in &tmp.purge_roots {
            saw_any_anchor = true;
            if DomTree::is_connected_inner(inner, id) {
                has_connected_anchor = true;
            } else {
                has_detached_anchor = true;
            }
        }
    }

    // Stamp per-node dirty bits from the recorded anchors.
    if tmp.full || tmp.live || (tmp.state && !saw_any_anchor) {
        let flags = if tmp.full || tmp.live {
            DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE | DIRTY_LAYOUT_SELF
        } else {
            DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE
        };
        let doc = inner.document;
        mark_dirty_inner(inner, doc, flags);
        let subdocs: Vec<NodeId> = inner.subdoc_roots.iter().copied().collect();
        for sd in subdocs {
            mark_dirty_inner(inner, sd, flags);
        }
    } else {
        let mut elem_flags = DIRTY_STYLE_SELF;
        let mut slot_attr_changed = false;
        for attr in &tmp.attrs {
            match attr.as_str() {
                "style" | "src" | "srcset" | "width" | "height" | "value" | "placeholder"
                | "rows" | "cols" | "size" | "colspan" | "rowspan" | "type" | "multiple"
                | "media" | "hidden" | "checked" | "selected" | "align" | "valign" | "bgcolor"
                | "color" | "face" => {
                    elem_flags |= DIRTY_LAYOUT_SELF;
                }
                "cellpadding" | "cellspacing" | "border" | "rules" | "frame" | "open"
                | "disabled" | "start" | "reversed" | "dir" | "lang" => {
                    elem_flags |= DIRTY_STYLE_SUBTREE | DIRTY_LAYOUT_SELF;
                }
                "slot" => {
                    elem_flags |= DIRTY_STYLE_SUBTREE | DIRTY_LAYOUT_SELF;
                    slot_attr_changed = true;
                }
                _ => {}
            }
        }
        if tmp.classes.is_empty()
            && tmp.ids.is_empty()
            && tmp.attrs.len() == 1
            && tmp.attrs[0] == "style"
        {
            elem_flags |= MARK_SKIP_MATCH;
        }
        for &id in &tmp.elem_zones {
            mark_dirty_inner(inner, id, elem_flags);
            if slot_attr_changed
                && let Some(p) = inner
                    .nodes
                    .get(id.index())
                    .and_then(|n| n.as_ref())
                    .and_then(|n| n.parent)
                && inner.shadow_roots_by_host.contains_key(&p)
            {
                mark_dirty_inner(inner, p, DIRTY_STYLE_SELF | DIRTY_LAYOUT_SELF);
            }
        }
        for &id in &tmp.roots {
            mark_dirty_inner(
                inner,
                id,
                DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE | DIRTY_LAYOUT_SELF,
            );
        }
        if tmp.structure {
            for &pid in &tmp.parent_zones {
                mark_dirty_inner(inner, pid, DIRTY_STYLE_SELF | DIRTY_LAYOUT_SELF);
            }
        }
    }

    // Strictly route MatchDirty to main vs detached/within registries.
    let within_is_connected_subroot = inner
        .within_match_cache
        .as_ref()
        .is_some_and(|w| !w.root_is_detached);
    let route_main = inner.match_cache.is_some()
        && (!saw_any_anchor || has_connected_anchor || tmp.full || tmp.live);
    let route_within = inner.within_match_cache.is_some()
        && (!saw_any_anchor
            || has_detached_anchor
            || (has_connected_anchor && within_is_connected_subroot)
            || tmp.full
            || tmp.live);

    if route_main && route_within {
        merge_match_dirty(&mut inner.match_dirty, &tmp);
        merge_match_dirty(&mut inner.within_match_dirty, &tmp);
    } else if route_main {
        merge_match_dirty(&mut inner.match_dirty, &tmp);
    } else if route_within {
        merge_match_dirty(&mut inner.within_match_dirty, &tmp);
    }
}

/// Shared helper for `tree/state.rs`: stamp dirty bits and scoped epochs for a
/// single-node state change (returns `(affects_main, affects_within)` for
/// `note_state_change_scoped`).
pub(crate) fn on_node_state_scoped(
    inner: &mut DomTreeInner,
    id: NodeId,
    bumps_structure: bool,
) -> (bool, bool) {
    let conn = DomTree::is_connected_inner(inner, id);
    let flags = if bumps_structure {
        DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE | DIRTY_LAYOUT_SELF
    } else {
        DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE
    };
    mark_dirty_inner(inner, id, flags);
    inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
    if conn {
        inner.bump_main_layout_epoch();
        if bumps_structure {
            inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
        }
    } else {
        inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
        if bumps_structure {
            inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
        }
    }
    let within_conn = inner
        .within_match_cache
        .as_ref()
        .is_some_and(|w| !w.root_is_detached);
    (conn, !conn || (conn && within_conn))
}

/// Shared helper for `tree/state.rs`: mark old/new anchor chains dirty when
/// `:hover`, `:focus`, `:active`, or `:open` transitions between two nodes.
pub(crate) fn mark_state_pair_dirty(
    inner: &mut DomTreeInner,
    old: Option<NodeId>,
    new: Option<NodeId>,
    extra: Option<NodeId>,
) {
    for nid in [old, new, extra].into_iter().flatten() {
        mark_ancestor_chain_dirty_inner(inner, nid, DIRTY_STYLE_SELF);
    }
}

/// Shared helper for `tree/state.rs::set_fullscreen_node`: stamp dirty bits
/// and scoped epochs for all affected fullscreen nodes.
pub(crate) fn on_fullscreen_nodes_changed(
    inner: &mut DomTreeInner,
    prev: &[NodeId],
    next: Option<NodeId>,
) -> (bool, bool) {
    let mut affects_main = false;
    let mut affects_within = false;
    for &pid in prev {
        if Some(pid) != next {
            let conn = DomTree::is_connected_inner(inner, pid);
            affects_main |= conn;
            affects_within |= !conn;
            mark_dirty_inner(
                inner,
                pid,
                DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE | DIRTY_LAYOUT_SELF,
            );
        }
    }
    if let Some(nid) = next {
        let conn = DomTree::is_connected_inner(inner, nid);
        affects_main |= conn;
        affects_within |= !conn;
        mark_dirty_inner(
            inner,
            nid,
            DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE | DIRTY_LAYOUT_SELF,
        );
    }
    inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
    if affects_main {
        inner.bump_main_layout_epoch();
        inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
    }
    if affects_within {
        inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
        inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
    }
    let within_conn = inner
        .within_match_cache
        .as_ref()
        .is_some_and(|w| !w.root_is_detached);
    (
        affects_main,
        affects_within || (affects_main && within_conn),
    )
}

impl DomTree {
    /// Enable per-node dirty-bit tracking on `set_attribute_fast` /
    /// `note_attr_change` / `note_text_change` even before a selector match
    /// cache is installed.
    pub fn enable_dirty_tracking(&self) {
        self.inner.borrow_mut().dirty_tracking_enabled = true;
    }

    /// Read the 1-byte dirty bitmask for `id` (`0` if dead or clean).
    #[inline]
    pub fn dirty_bits(&self, id: NodeId) -> u8 {
        let inner = self.inner.borrow();
        if !is_live_slot(&inner, id) {
            return 0;
        }
        inner.dirty_bits.get(id.index()).copied().unwrap_or(0)
    }

    /// Mark `id` with arbitrary `DIRTY_*` flags and propagate ancestor
    /// descendant bits up the composed parent/shadow-host chain.
    pub fn mark_dirty(&self, id: NodeId, flags: u8) {
        let mut inner = self.inner.borrow_mut();
        mark_dirty_inner(&mut inner, id, flags);
    }

    /// Mark `id` as needing style recalculation (`subtree = true` also sets
    /// `DIRTY_STYLE_SUBTREE`), propagating `DIRTY_STYLE_DESCENDANT` upward.
    pub fn mark_style_dirty(&self, id: NodeId, subtree: bool) {
        let flags = if subtree {
            DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE
        } else {
            DIRTY_STYLE_SELF
        };
        let mut inner = self.inner.borrow_mut();
        mark_dirty_inner(&mut inner, id, flags);
    }

    /// Mark `id` as needing layout recalculation, propagating
    /// `DIRTY_LAYOUT_DESCENDANT` upward.
    pub fn mark_layout_dirty(&self, id: NodeId) {
        let mut inner = self.inner.borrow_mut();
        mark_dirty_inner(&mut inner, id, DIRTY_LAYOUT_SELF);
    }

    /// Clear `mask` bits on `id` itself (single-node clear).
    pub fn clear_dirty_bits(&self, id: NodeId, mask: u8) {
        let mut inner = self.inner.borrow_mut();
        if !is_live_slot(&inner, id) {
            return;
        }
        if let Some(slot) = inner.dirty_bits.get_mut(id.index()) {
            *slot &= !mask;
        }
    }

    /// Snapshot how many composed ancestors above `id` currently have
    /// `DIRTY_LAYOUT_DESCENDANT == 0` BEFORE a pure visual/paint-only inline
    /// `style` attribute write (`transform`, `opacity`, `visibility`, `color`,
    /// `background-color`, etc.), returning `None` if `id` already carries
    /// `DIRTY_LAYOUT_SELF` or is not an HTML element (e.g. SVG descendants that
    /// rely on `DIRTY_LAYOUT_SELF` for repaint).
    ///
    /// Strictly O(depth) with zero sibling scans; pair with
    /// [`Self::restore_paint_only_layout_dirty`] immediately after writing the
    /// `style` attribute so `DIRTY_STYLE_SELF` / `DIRTY_STYLE_DESCENDANT` remain
    /// set while avoiding spurious `DIRTY_LAYOUT_*` invalidation.
    pub fn snapshot_paint_only_layout_dirty(&self, id: NodeId) -> Option<u32> {
        let inner = self.inner.borrow();
        if !is_live_slot(&inner, id) {
            return None;
        }
        let slot = id.index();
        let is_html_elem = inner
            .nodes
            .get(slot)
            .and_then(Option::as_ref)
            .and_then(|n| n.as_element())
            .is_some_and(|q| q.ns == diting_html5ever::ns!(html));
        if !is_html_elem {
            return None;
        }
        let bits = inner.dirty_bits.get(slot).copied().unwrap_or(0);
        if (bits & DIRTY_LAYOUT_SELF) != 0 {
            return None;
        }
        if (bits & DIRTY_LAYOUT_DESCENDANT) != 0 {
            return Some(0);
        }
        let max_steps = inner.nodes.len().saturating_add(16);
        let mut cur = parent_or_shadow_host(&inner, id);
        let mut hops = 0u32;
        while let Some(anc) = cur {
            if (hops as usize) >= max_steps {
                break;
            }
            let abits = inner.dirty_bits.get(anc.index()).copied().unwrap_or(0);
            if (abits & DIRTY_LAYOUT_DESCENDANT) != 0 {
                break;
            }
            hops = hops.saturating_add(1);
            cur = parent_or_shadow_host(&inner, anc);
        }
        Some(hops)
    }

    /// Undo the `DIRTY_LAYOUT_SELF` + `DIRTY_LAYOUT_DESCENDANT` stamps added by
    /// an immediately preceding pure paint-only inline `style` write using the
    /// ancestor hop count returned by [`Self::snapshot_paint_only_layout_dirty`].
    ///
    /// Preserves `DIRTY_STYLE_*`, `DIRTY_MATCH_*`, and every ancestor's own
    /// `DIRTY_LAYOUT_SELF` bit.
    pub fn restore_paint_only_layout_dirty(&self, id: NodeId, clear_anc_hops: u32) {
        let mut inner = self.inner.borrow_mut();
        if !is_live_slot(&inner, id) {
            return;
        }
        if let Some(b) = inner.dirty_bits.get_mut(id.index()) {
            *b &= !DIRTY_LAYOUT_SELF;
        }
        if clear_anc_hops == 0 {
            return;
        }
        let mut cur = parent_or_shadow_host(&inner, id);
        for _ in 0..clear_anc_hops {
            let Some(anc) = cur else { break };
            if let Some(b) = inner.dirty_bits.get_mut(anc.index()) {
                *b &= !DIRTY_LAYOUT_DESCENDANT;
            }
            cur = parent_or_shadow_host(&inner, anc);
        }
    }

    /// Clear `mask` bits on `root` and every dirty descendant in O(dirty).
    pub fn clear_dirty_subtree(&self, root: NodeId, mask: u8) {
        let mut inner = self.inner.borrow_mut();
        clear_dirty_subtree_inner(&mut inner, root, mask);
    }

    /// O(1) check whether `root` or any composed descendant carries any bit in
    /// `mask` (including descendant summary bits for the requested domains).
    #[inline]
    pub fn has_dirty_in_subtree(&self, root: NodeId, mask: u8) -> bool {
        let bits = self.dirty_bits(root);
        let mut check = mask;
        if (mask & DIRTY_STYLE_MASK) != 0 {
            check |= DIRTY_STYLE_DESCENDANT;
        }
        if (mask & DIRTY_LAYOUT_MASK) != 0 {
            check |= DIRTY_LAYOUT_DESCENDANT;
        }
        (bits & check) != 0
    }

    /// Return the currently live generation-tagged [`NodeId`] occupying arena
    /// `slot`, or `None` if `slot` is out of bounds or freed.
    #[inline]
    pub fn live_node_id_at_slot(&self, slot: usize) -> Option<NodeId> {
        let inner = self.inner.borrow();
        if inner.nodes.get(slot).and_then(Option::as_ref).is_some() {
            let gen_u8 = inner.generations.get(slot).copied().unwrap_or(0);
            Some(NodeId::from_slot(slot as u32, gen_u8))
        } else {
            None
        }
    }

    /// Number of freed arena slots currently queued for generational reuse.
    pub fn free_slot_count(&self) -> usize {
        self.inner.borrow().free_list.len()
    }

    /// Detach and release every node slot in `root`'s owned subtree back into
    /// `free_list` with bumped generations. Alias for [`Self::remove`].
    pub fn free_subtree(&self, root: NodeId) {
        self.remove(root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{NodeData, ShadowRootMode, parse_html};
    use diting_html5ever::{LocalName, QualName, ns};

    fn make_div(tree: &DomTree) -> NodeId {
        tree.new_plain_html_element(LocalName::from("div"), false)
    }

    #[test]
    fn dirty_bits_propagate_to_ancestors_across_shadow_roots_and_clear_in_o_dirty() {
        let tree = parse_html("<html><body><div id='host'></div><p id='sib'>ok</p></body></html>");
        let doc = tree.document();
        let body = tree.query_selector("body").unwrap().unwrap();
        let host = tree.get_element_by_id("host").unwrap();
        let sib = tree.get_element_by_id("sib").unwrap();
        let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let inner_span = tree.new_plain_html_element(LocalName::from("span"), false);
        tree.append_child(sr, inner_span);

        tree.clear_dirty_subtree(doc, DIRTY_ALL_MASK);
        assert_eq!(tree.dirty_bits(doc), 0);
        assert_eq!(tree.dirty_bits(host), 0);
        assert_eq!(tree.dirty_bits(inner_span), 0);

        // Marking a shadow child propagates up through ShadowRoot -> host -> body -> html -> doc.
        tree.mark_style_dirty(inner_span, false);
        assert_ne!(tree.dirty_bits(inner_span) & DIRTY_STYLE_SELF, 0);
        assert_ne!(tree.dirty_bits(sr) & DIRTY_STYLE_DESCENDANT, 0);
        assert_ne!(tree.dirty_bits(host) & DIRTY_STYLE_DESCENDANT, 0);
        assert_ne!(tree.dirty_bits(body) & DIRTY_STYLE_DESCENDANT, 0);
        assert_ne!(tree.dirty_bits(doc) & DIRTY_STYLE_DESCENDANT, 0);
        assert_eq!(tree.dirty_bits(sib), 0);
        assert!(tree.has_dirty_in_subtree(doc, DIRTY_STYLE_SELF));
        assert!(!tree.has_dirty_in_subtree(doc, DIRTY_LAYOUT_SELF));

        // O(dirty) clear wipes the entire marked path.
        tree.clear_dirty_subtree(doc, DIRTY_STYLE_MASK);
        assert_eq!(tree.dirty_bits(doc), 0);
        assert_eq!(tree.dirty_bits(host), 0);
        assert_eq!(tree.dirty_bits(sr), 0);
        assert_eq!(tree.dirty_bits(inner_span), 0);
    }

    #[test]
    fn strict_epoch_and_match_dirty_isolation_between_main_and_iframe() {
        let tree = parse_html("<html><body><div id='main' class='a'></div></body></html>");
        let main_div = tree.get_element_by_id("main").unwrap();

        // Build a detached iframe subdocument root.
        let iframe_root = make_div(&tree);
        let iframe_child = make_div(&tree);
        tree.append_child(iframe_root, iframe_child);
        tree.set_subdoc_root(iframe_root, true);

        // Warm both main-doc and iframe match caches.
        let rules = [".a", ".b", "div"];
        let _ = tree.rule_match_sets_incremental(&rules, 1);
        let _ = tree.rule_match_sets_within_incremental(&rules, iframe_root, 1);

        let main_layout0 = tree.layout_epoch();
        let main_struct0 = tree.structure_epoch();
        let within_ep0 = tree.within_epoch();
        let within_st0 = tree.within_structure_epoch();

        // 1. Mutating inside detached iframe MUST NOT bump main layout_epoch or main match_dirty.
        let _ = tree.set_attribute_fast(iframe_child, "class", "b", false, false);
        let extra = make_div(&tree);
        tree.append_child(iframe_root, extra);
        assert_eq!(tree.layout_epoch(), main_layout0);
        assert_eq!(tree.structure_epoch(), main_struct0);
        assert!(!tree.match_dirty_any());
        assert!(tree.within_epoch() > within_ep0);
        assert!(tree.within_structure_epoch() > within_st0);
        assert!(tree.within_match_dirty_any());

        // Drain within dirty via incremental sync.
        let _ = tree.rule_match_sets_within_incremental(&rules, iframe_root, 1);
        assert!(!tree.within_match_dirty_any());

        let within_ep1 = tree.within_epoch();
        let within_st1 = tree.within_structure_epoch();

        // 2. Mutating main doc MUST NOT bump within_epoch or within_match_dirty.
        let _ = tree.set_attribute_fast(main_div, "class", "b", false, false);
        let main_extra = make_div(&tree);
        tree.append_child(main_div, main_extra);
        assert_eq!(tree.within_epoch(), within_ep1);
        assert_eq!(tree.within_structure_epoch(), within_st1);
        assert!(!tree.within_match_dirty_any());
        assert!(tree.match_dirty_any());
        assert!(tree.layout_epoch() > main_layout0);
    }

    #[test]
    fn slot_recycling_bounds_arena_and_rejects_stale_node_ids() {
        let tree = parse_html("<html><body><ul id='list'></ul></body></html>");
        let list = tree.get_element_by_id("list").unwrap();

        let first_batch_cap = {
            let mut batch = Vec::new();
            for _ in 0..50 {
                let li = tree.new_node(NodeData::Element {
                    name: QualName::new(None, ns!(html), LocalName::from("li")),
                    attrs: Vec::new(),
                    template_contents: None,
                    mathml_annotation_xml_integration_point: false,
                    live_value: None,
                    live_checked: None,
                    live_indeterminate: false,
                });
                tree.append_child(list, li);
                batch.push(li);
            }
            let cap = tree.node_slot_count();
            for li in batch {
                tree.free_subtree(li);
            }
            cap
        };

        assert_eq!(tree.free_slot_count(), 50);

        // Repeat 20 churn iterations: node_slot_count must stay bounded at peak live nodes!
        let mut stale_sample = None;
        for iter in 0..20 {
            let mut batch = Vec::new();
            for _ in 0..50 {
                let li = tree.new_plain_html_element(LocalName::from("li"), false);
                tree.append_child(list, li);
                batch.push(li);
            }
            if iter == 0 {
                stale_sample = Some(batch[0]);
            }
            assert_eq!(tree.node_slot_count(), first_batch_cap);
            for li in batch {
                tree.free_subtree(li);
            }
        }

        // Stale NodeId from iteration 0 must be rejected even after its slot is reused.
        let reused = tree.new_plain_html_element(LocalName::from("span"), false);
        tree.append_child(list, reused);
        let stale = stale_sample.unwrap();
        assert_ne!(stale, reused);
        assert!(tree.get_node(stale).is_none());
        // Mutating with stale NodeId must be a safe no-op (never corrupting the live occupant).
        tree.detach(stale);
        tree.remove(stale);
        assert!(tree.get_node(reused).is_some());
        assert_eq!(tree.children(list), vec![reused]);
    }

    #[test]
    fn paint_only_layout_dirty_snapshot_restore_preserves_siblings_ancestors_and_svg() {
        let tree =
            parse_html("<html><body><div id='host'></div><div id='other'></div></body></html>");
        let doc = tree.document();
        let host = tree.get_element_by_id("host").unwrap();
        let other = tree.get_element_by_id("other").unwrap();
        let sr = tree.attach_shadow_root(host, ShadowRootMode::Open).unwrap();
        let label = tree.new_plain_html_element(LocalName::from("span"), false);
        let sib = tree.new_plain_html_element(LocalName::from("span"), false);
        tree.append_child(sr, label);
        tree.append_child(sr, sib);
        let svg_rect = tree.new_node(NodeData::Element {
            name: QualName::new(None, ns!(svg), LocalName::from("rect")),
            attrs: Vec::new(),
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        tree.append_child(other, svg_rect);

        // Warm match cache so `set_attribute_fast` executes `stamp_attr_dirty_direct`.
        let _ = tree.rule_match_sets_incremental(&["span"], 1);

        // 1. Clean shadow child: snapshot + style attr write + restore leaves
        //    STYLE dirty intact while clearing newly-stamped LAYOUT dirty up to doc.
        tree.clear_dirty_subtree(doc, DIRTY_ALL_MASK);
        let hops = tree
            .snapshot_paint_only_layout_dirty(label)
            .expect("clean HTML node must snapshot");
        assert!(
            hops >= 4,
            "expected hops through sr -> host -> body -> html -> doc"
        );
        let _ = tree.set_attribute_fast(
            label,
            "style",
            "transform: translate(12px, 34px);",
            false,
            false,
        );
        assert_ne!(tree.dirty_bits(label) & DIRTY_LAYOUT_SELF, 0);
        tree.restore_paint_only_layout_dirty(label, hops);
        assert_eq!(tree.dirty_bits(label) & DIRTY_LAYOUT_MASK, 0);
        assert_ne!(tree.dirty_bits(label) & DIRTY_STYLE_SELF, 0);
        assert!(!tree.has_dirty_in_subtree(doc, DIRTY_LAYOUT_MASK));
        assert!(tree.has_dirty_in_subtree(doc, DIRTY_STYLE_SELF));

        // 2. Sibling already layout-dirty under `sr`: restore clears `label`'s
        //    own DIRTY_LAYOUT_SELF while preserving `DIRTY_LAYOUT_DESCENDANT` on
        //    `sr`, `host`, and `doc`!
        tree.clear_dirty_subtree(doc, DIRTY_ALL_MASK);
        tree.mark_layout_dirty(sib);
        let hops_sib = tree
            .snapshot_paint_only_layout_dirty(label)
            .expect("clean target with dirty sibling must still snapshot");
        assert_eq!(hops_sib, 0, "sr already had DIRTY_LAYOUT_DESCENDANT");
        let _ = tree.set_attribute_fast(
            label,
            "style",
            "transform: translate(50px, 0px);",
            false,
            false,
        );
        tree.restore_paint_only_layout_dirty(label, hops_sib);
        assert_eq!(tree.dirty_bits(label) & DIRTY_LAYOUT_SELF, 0);
        assert_ne!(tree.dirty_bits(sib) & DIRTY_LAYOUT_SELF, 0);
        assert_ne!(tree.dirty_bits(sr) & DIRTY_LAYOUT_DESCENDANT, 0);
        assert!(tree.has_dirty_in_subtree(doc, DIRTY_LAYOUT_MASK));

        // 3. Target already layout-dirty -> snapshot returns None.
        tree.mark_layout_dirty(label);
        assert!(tree.snapshot_paint_only_layout_dirty(label).is_none());

        // 4. SVG namespace element -> snapshot returns None so SVG repaint stays intact.
        tree.clear_dirty_subtree(doc, DIRTY_ALL_MASK);
        assert!(tree.snapshot_paint_only_layout_dirty(svg_rect).is_none());
    }
}
