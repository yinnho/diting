//! Subtree traversal and incremental re-match zone construction for
//! [`super`] (`within.rs`).
//!
//! Split into a sibling module to keep `within.rs` well under the 1,500-line
//! god-file cap while isolating hot element-only walks, shadow-crossing
//! traversal, and memoized attachment/dedup zone builders.

use rustc_hash::FxHashSet;

use super::super::invalidation::{Bloom128, InvalidationSet, elem_bloom128};
use crate::tree::{DomTree, DomTreeInner, Node, NodeId};

#[inline]
pub(super) fn is_live_inner(inner: &DomTreeInner, nid: NodeId) -> bool {
    let i = nid.index();
    inner.generations.get(i).copied() == Some(nid.generation())
        && inner.nodes.get(i).is_some_and(Option::is_some)
}

#[inline]
pub(super) fn is_detached_root(inner: &DomTreeInner, root: NodeId) -> bool {
    if !is_live_inner(inner, root) || inner.shadow_roots.contains_key(&root) {
        return false;
    }
    inner
        .nodes
        .get(root.index())
        .and_then(|n| n.as_ref())
        .is_some_and(|n| n.parent.is_none() && n.prev_sibling.is_none() && n.next_sibling.is_none())
}

fn push_children_rev_inner(
    inner: &DomTreeInner,
    parent_id: NodeId,
    stack: &mut Vec<NodeId>,
    max_nodes: usize,
) {
    let mut child = inner
        .nodes
        .get(parent_id.index())
        .and_then(|n| n.as_ref())
        .and_then(|n| n.last_child);
    let mut count = 0usize;
    while let Some(child_id) = child {
        stack.push(child_id);
        count += 1;
        if count > max_nodes {
            break;
        }
        child = inner
            .nodes
            .get(child_id.index())
            .and_then(|n| n.as_ref())
            .and_then(|n| n.prev_sibling);
    }
}

/// Collect all probeable node IDs in `root`'s inclusive subtree, crossing
/// shadow-root host edges iteratively so arbitrarily nested shadow DOM inside
/// an iframe subdocument is covered identically by both uncached
/// `rule_match_sets_within` and incremental `rule_match_sets_within_incremental`.
///
/// When `all_nodes` is `Some`, inserts `root`, every light descendant, every
/// visited shadow root, and every shadow descendant into `all_nodes`.
pub(in crate::selector::match_index) fn collect_within_probe_ids_inner(
    inner: &DomTreeInner,
    root: NodeId,
    probe_ids: &mut Vec<NodeId>,
    all_nodes: Option<&mut FxHashSet<NodeId>>,
) {
    collect_within_probe_ids_scoped_inner(inner, root, true, probe_ids, all_nodes);
}

pub(in crate::selector) fn collect_within_probe_ids_scoped_inner(
    inner: &DomTreeInner,
    root: NodeId,
    cross_shadows: bool,
    probe_ids: &mut Vec<NodeId>,
    mut all_nodes: Option<&mut FxHashSet<NodeId>>,
) {
    if !is_live_inner(inner, root) {
        return;
    }
    let max_nodes = inner.nodes.len();
    let has_shadows = cross_shadows && !inner.shadow_roots_by_host.is_empty();
    let mut visited_sr: FxHashSet<NodeId> = FxHashSet::default();
    let mut shadow_queue: Vec<NodeId> = Vec::new();
    let mut stack: Vec<NodeId> = Vec::with_capacity(64);

    if let Some(ref mut set) = all_nodes {
        set.insert(root);
    }
    let Some(Some(root_n)) = inner.nodes.get(root.index()) else {
        return;
    };
    if root_n.is_element() {
        probe_ids.push(root);
        if has_shadows && let Some(&sr) = inner.shadow_roots_by_host.get(&root) {
            shadow_queue.push(sr);
        }
    }

    if all_nodes.is_none() {
        // Fast element-only path: skip pushing text/comment nodes and childless
        // leaf elements onto `stack` — cuts stack traffic by >70%.
        let push_elem_children_rev =
            |parent_last: Option<NodeId>,
             stack: &mut Vec<NodeId>,
             probe_ids: &mut Vec<NodeId>,
             shadow_queue: &mut Vec<NodeId>| {
                let mut child = parent_last;
                let mut count = 0usize;
                while let Some(cid) = child {
                    count += 1;
                    if count > max_nodes {
                        break;
                    }
                    let Some(Some(cn)) = inner.nodes.get(cid.index()) else {
                        break;
                    };
                    child = cn.prev_sibling;
                    if cn.is_element() {
                        if cn.last_child.is_some() {
                            stack.push(cid);
                        } else {
                            probe_ids.push(cid);
                            if has_shadows && let Some(&sr) = inner.shadow_roots_by_host.get(&cid) {
                                shadow_queue.push(sr);
                            }
                        }
                    } else if cn.last_child.is_some() {
                        stack.push(cid);
                    }
                }
            };
        if root_n.last_child.is_some() {
            push_elem_children_rev(root_n.last_child, &mut stack, probe_ids, &mut shadow_queue);
        }
        let mut steps = 0usize;
        loop {
            while let Some(cur) = stack.pop() {
                steps += 1;
                if steps > max_nodes {
                    return;
                }
                if let Some(Some(n)) = inner.nodes.get(cur.index()) {
                    if n.is_element() {
                        probe_ids.push(cur);
                        if has_shadows && let Some(&sr) = inner.shadow_roots_by_host.get(&cur) {
                            shadow_queue.push(sr);
                        }
                    }
                    if n.last_child.is_some() {
                        push_elem_children_rev(
                            n.last_child,
                            &mut stack,
                            probe_ids,
                            &mut shadow_queue,
                        );
                    }
                }
            }
            let Some(sr) = shadow_queue.pop() else {
                break;
            };
            if !visited_sr.insert(sr) || !is_live_inner(inner, sr) {
                continue;
            }
            if let Some(Some(sn)) = inner.nodes.get(sr.index())
                && sn.last_child.is_some()
            {
                push_elem_children_rev(sn.last_child, &mut stack, probe_ids, &mut shadow_queue);
            }
        }
        return;
    }

    let set = all_nodes.expect("checked Some above");
    if root_n.last_child.is_some() {
        push_children_rev_inner(inner, root, &mut stack, max_nodes);
    }
    let mut steps = 0usize;
    loop {
        while let Some(cur) = stack.pop() {
            steps += 1;
            if steps > max_nodes {
                return;
            }
            set.insert(cur);
            if let Some(Some(n)) = inner.nodes.get(cur.index()) {
                if n.is_element() {
                    probe_ids.push(cur);
                    if has_shadows && let Some(&sr) = inner.shadow_roots_by_host.get(&cur) {
                        shadow_queue.push(sr);
                    }
                }
                if n.last_child.is_some() {
                    let mut child = n.last_child;
                    let mut csteps = 0usize;
                    while let Some(cid) = child {
                        csteps += 1;
                        if csteps > max_nodes {
                            break;
                        }
                        let Some(Some(cn)) = inner.nodes.get(cid.index()) else {
                            break;
                        };
                        child = cn.prev_sibling;
                        if cn.last_child.is_some() {
                            stack.push(cid);
                        } else {
                            set.insert(cid);
                            if cn.is_element() {
                                probe_ids.push(cid);
                                if has_shadows
                                    && let Some(&sr) = inner.shadow_roots_by_host.get(&cid)
                                {
                                    shadow_queue.push(sr);
                                }
                            }
                        }
                    }
                }
            }
        }
        let Some(sr) = shadow_queue.pop() else {
            break;
        };
        if !visited_sr.insert(sr) || !is_live_inner(inner, sr) {
            continue;
        }
        set.insert(sr);
        push_children_rev_inner(inner, sr, &mut stack, max_nodes);
    }
}

/// Collect element nodes in `start`'s inclusive subtree (crossing shadow-root
/// boundaries), inserting into `seen` and `out`, and returning `false` as soon
/// as `out.len() > cap`.
pub(in crate::selector::match_index) fn collect_element_subtree_inclusive_inner(
    inner: &DomTreeInner,
    start: NodeId,
    cap: usize,
    seen: &mut FxHashSet<NodeId>,
    out: &mut Vec<NodeId>,
) -> bool {
    if !is_live_inner(inner, start) || !seen.insert(start) {
        return true;
    }
    let max_nodes = inner.nodes.len();
    let has_shadows = !inner.shadow_roots_by_host.is_empty();
    let mut shadow_queue: Vec<NodeId> = Vec::new();
    let mut stack: Vec<NodeId> = Vec::with_capacity(32);

    if let Some(Some(sn)) = inner.nodes.get(start.index()) {
        if sn.is_element() {
            out.push(start);
            if out.len() > cap {
                return false;
            }
        }
        if has_shadows && let Some(&sr) = inner.shadow_roots_by_host.get(&start) {
            shadow_queue.push(sr);
        }
        if sn.last_child.is_some() {
            stack.push(start);
        }
    }

    loop {
        while let Some(cur) = stack.pop() {
            let Some(Some(n)) = inner.nodes.get(cur.index()) else {
                continue;
            };
            let mut child = n.last_child;
            let mut csteps = 0usize;
            while let Some(cid) = child {
                csteps += 1;
                if csteps > max_nodes {
                    break;
                }
                let Some(Some(cn)) = inner.nodes.get(cid.index()) else {
                    break;
                };
                child = cn.prev_sibling;
                if !cn.is_element() {
                    continue;
                }
                if !seen.insert(cid) {
                    continue;
                }
                out.push(cid);
                if out.len() > cap {
                    return false;
                }
                if has_shadows && let Some(&sr) = inner.shadow_roots_by_host.get(&cid) {
                    shadow_queue.push(sr);
                }
                if cn.last_child.is_some() {
                    stack.push(cid);
                }
            }
        }
        let Some(sr) = shadow_queue.pop() else {
            break;
        };
        if !seen.insert(sr) || !is_live_inner(inner, sr) {
            continue;
        }
        if inner
            .nodes
            .get(sr.index())
            .and_then(|n| n.as_ref())
            .is_some_and(|n| n.last_child.is_some())
        {
            stack.push(sr);
        }
    }
    true
}

/// Collect strict descendants of `start` (crossing shadow boundaries iff
/// `cross_shadows` is true), stopping once `out.len() > cap`.
pub(super) fn collect_descendants_inclusive_scoped_inner(
    inner: &DomTreeInner,
    start: NodeId,
    cross_shadows: bool,
    cap: usize,
    out: &mut Vec<NodeId>,
) {
    if !is_live_inner(inner, start) {
        return;
    }
    let max_nodes = inner.nodes.len();
    let has_shadows = cross_shadows && !inner.shadow_roots_by_host.is_empty();
    let mut visited_sr: FxHashSet<NodeId> = FxHashSet::default();
    let mut shadow_queue: Vec<NodeId> = Vec::new();
    let mut stack: Vec<NodeId> = Vec::with_capacity(32);

    if has_shadows && let Some(&sr) = inner.shadow_roots_by_host.get(&start) {
        shadow_queue.push(sr);
    }
    let Some(Some(start_n)) = inner.nodes.get(start.index()) else {
        return;
    };
    if start_n.last_child.is_some() {
        push_children_rev_inner(inner, start, &mut stack, max_nodes);
    }

    loop {
        while let Some(cur) = stack.pop() {
            out.push(cur);
            if out.len() > cap {
                return;
            }
            if has_shadows && let Some(&sr) = inner.shadow_roots_by_host.get(&cur) {
                shadow_queue.push(sr);
            }
            if let Some(Some(n)) = inner.nodes.get(cur.index())
                && n.last_child.is_some()
            {
                let mut child = n.last_child;
                let mut csteps = 0usize;
                while let Some(cid) = child {
                    csteps += 1;
                    if csteps > max_nodes {
                        break;
                    }
                    let Some(Some(cn)) = inner.nodes.get(cid.index()) else {
                        break;
                    };
                    child = cn.prev_sibling;
                    if cn.last_child.is_some()
                        || (has_shadows && inner.shadow_roots_by_host.contains_key(&cid))
                    {
                        stack.push(cid);
                    } else {
                        out.push(cid);
                        if out.len() > cap {
                            return;
                        }
                    }
                }
            }
        }
        let Some(sr) = shadow_queue.pop() else {
            break;
        };
        if !visited_sr.insert(sr) || !is_live_inner(inner, sr) {
            continue;
        }
        out.push(sr);
        if out.len() > cap {
            return;
        }
        push_children_rev_inner(inner, sr, &mut stack, max_nodes);
    }
}

/// Whether `nid` is live and reachable from `root` through `parent` edges
/// (plus `shadow_host` edges iff `cross_shadows` is true).
pub(super) fn match_probe_attached_within_scoped(
    inner: &DomTreeInner,
    nid: NodeId,
    root: NodeId,
    cross_shadows: bool,
) -> bool {
    let mut current = Some(nid);
    for _ in 0..=inner.nodes.len() {
        let Some(c) = current else { return false };
        if inner.generations.get(c.index()).copied() != Some(c.generation()) {
            return false;
        }
        let Some(node) = inner.nodes.get(c.index()).and_then(|n| n.as_ref()) else {
            return false;
        };
        if c == root {
            return true;
        }
        if let Some(p) = node.parent {
            current = Some(p);
        } else if cross_shadows && let Some(sr) = inner.shadow_roots.get(&c) {
            current = Some(sr.host);
        } else {
            return false;
        }
    }
    false
}

/// Whether `nid` is live and reachable from `root` through parent and
/// shadow-root-to-host edges — verifying generation at every step.
pub(super) fn match_probe_attached_within(inner: &DomTreeInner, nid: NodeId, root: NodeId) -> bool {
    match_probe_attached_within_scoped(inner, nid, root, true)
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum ZoneReach {
    Anchors,
    Children,
    Subtree,
}

/// Compute the bitwise union of cumulative ancestor `Bloom128` masks across
/// every element in `zone_ids` with zero heap allocations. Any non-shadow-
/// crossing rule whose `rule_common_cum_mask()` is not a subset of this union
/// is provably unable to match ANY element in `zone_ids`.
pub(super) fn compute_zone_anc_bloom(tree: &DomTree, zone_ids: &[NodeId]) -> Bloom128 {
    let inner = tree.borrow_inner();
    let nodes = inner.nodes.as_slice();
    let gens = inner.generations.as_slice();
    let cap = nodes.len().min(gens.len());
    let mut union = Bloom128::ZERO;
    let mut last_parent: Option<Option<NodeId>> = None;
    let mut visited = [NodeId::new(0); 16];
    let mut visited_len = 0usize;
    for &nid in zone_ids {
        let idx = nid.index();
        if idx >= cap {
            continue;
        }
        let Some(node) = nodes[idx].as_ref() else {
            continue;
        };
        let parent_elem = node.parent.filter(|&p| {
            let pi = p.index();
            pi < cap
                && gens[pi] == p.generation()
                && nodes[pi].as_ref().is_some_and(Node::is_element)
        });
        if last_parent == Some(parent_elem) {
            continue;
        }
        last_parent = Some(parent_elem);
        let Some(mut cur) = parent_elem else {
            continue;
        };
        if visited[..visited_len].contains(&cur) {
            continue;
        }
        if visited_len < visited.len() {
            visited[visited_len] = cur;
            visited_len += 1;
        }
        let mut hops = 0usize;
        loop {
            hops += 1;
            if hops > cap {
                break;
            }
            let Some(cn) = nodes.get(cur.index()).and_then(Option::as_ref) else {
                break;
            };
            union = union.union(elem_bloom128(cn));
            let Some(next) = cn.parent.filter(|&p| {
                let pi = p.index();
                pi < cap
                    && gens[pi] == p.generation()
                    && nodes[pi].as_ref().is_some_and(Node::is_element)
            }) else {
                break;
            };
            if visited[..visited_len].contains(&next) {
                break;
            }
            if visited_len < visited.len() {
                visited[visited_len] = next;
                visited_len += 1;
            }
            cur = next;
        }
    }
    union
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_zone_within(
    tree: &DomTree,
    anchors: &FxHashSet<NodeId>,
    always_include: &FxHashSet<NodeId>,
    skip_attached: Option<&FxHashSet<NodeId>>,
    inv_filter: Option<&InvalidationSet>,
    root: NodeId,
    root_is_detached: bool,
    budget: usize,
    reach: ZoneReach,
) -> Option<(FxHashSet<usize>, Vec<NodeId>)> {
    let inner = tree.borrow_inner();
    let mut seen: FxHashSet<usize> = FxHashSet::default();
    let mut ids: Vec<NodeId> = Vec::new();
    let max_nodes = inner.nodes.len();
    let has_shadows = !inner.shadow_roots_by_host.is_empty();

    let mark = |c: NodeId, seen: &mut FxHashSet<usize>, ids: &mut Vec<NodeId>| -> bool {
        if skip_attached.is_some_and(|s| s.contains(&c)) {
            return true;
        }
        if seen.insert(c.index()) {
            ids.push(c);
            if ids.len() > budget {
                return false;
            }
        }
        true
    };

    let root_parent = if root_is_detached {
        None
    } else {
        inner
            .nodes
            .get(root.index())
            .and_then(|n| n.as_ref())
            .and_then(|n| n.parent)
    };

    // Memoize verified attached/detached nodes across anchors so sibling
    // anchors sharing a parent chain terminate in 1-2 hops.
    let use_attach_memo = anchors.len() > 2;
    let mut attached_yes: FxHashSet<usize> = FxHashSet::default();
    let mut attached_no: FxHashSet<usize> = FxHashSet::default();
    let mut trail: Vec<usize> = Vec::new();
    if use_attach_memo {
        attached_yes.insert(root.index());
    }
    let mut is_attached_memo = |nid: NodeId| -> bool {
        if !use_attach_memo {
            return match_probe_attached_within(&inner, nid, root);
        }
        trail.clear();
        let mut current = Some(nid);
        let mut ok = false;
        for _ in 0..=max_nodes {
            let Some(c) = current else { break };
            if inner.generations.get(c.index()).copied() != Some(c.generation()) {
                break;
            }
            let Some(node) = inner.nodes.get(c.index()).and_then(|n| n.as_ref()) else {
                break;
            };
            if c == root || attached_yes.contains(&c.index()) {
                ok = true;
                break;
            }
            if attached_no.contains(&c.index()) {
                break;
            }
            trail.push(c.index());
            if let Some(p) = node.parent {
                current = Some(p);
            } else if let Some(sr) = inner.shadow_roots.get(&c) {
                current = Some(sr.host);
            } else {
                break;
            }
        }
        let dst = if ok {
            &mut attached_yes
        } else {
            &mut attached_no
        };
        for &slot in &trail {
            dst.insert(slot);
        }
        ok
    };

    // Hoist traversal buffers outside the anchor loop and deduplicate
    // overlapping subtree walks when `anchors.len() > 1`.
    let mut visited_sr: FxHashSet<NodeId> = FxHashSet::default();
    let mut shadow_queue: Vec<NodeId> = Vec::new();
    let mut stack: Vec<NodeId> = Vec::new();
    let mut walked_subtrees: FxHashSet<usize> = FxHashSet::default();
    let dedup_subtrees = reach == ZoneReach::Subtree && anchors.len() > 1;

    let push_subtree_kids = |last_child: Option<NodeId>,
                             stack: &mut Vec<NodeId>,
                             shadow_queue: &mut Vec<NodeId>,
                             seen: &mut FxHashSet<usize>,
                             ids: &mut Vec<NodeId>,
                             walked: &mut FxHashSet<usize>|
     -> bool {
        let mut c = last_child;
        let mut csteps = 0usize;
        while let Some(cid) = c {
            csteps += 1;
            if csteps > max_nodes {
                break;
            }
            let Some(Some(cn)) = inner.nodes.get(cid.index()) else {
                break;
            };
            c = cn.prev_sibling;
            if !cn.is_element() {
                if cn.last_child.is_some() {
                    stack.push(cid);
                }
                continue;
            }
            // Pass 1 already probed every element in `skip_attached` AND its
            // entire inclusive subtree against ALL rules in `RuleIndex`.
            if !has_shadows && skip_attached.is_some_and(|s| s.contains(&cid)) {
                continue;
            }
            if dedup_subtrees && !walked.insert(cid.index()) {
                continue;
            }
            let include = match inv_filter {
                Some(inv) => always_include.contains(&cid) || inv.matches_node(cn),
                None => true,
            };
            if include && !mark(cid, seen, ids) {
                return false;
            }
            if has_shadows && let Some(&sr) = inner.shadow_roots_by_host.get(&cid) {
                shadow_queue.push(sr);
            }
            if cn.last_child.is_some() {
                stack.push(cid);
            }
        }
        true
    };

    for &a in anchors {
        if !is_attached_memo(a) {
            if !root_is_detached && match_probe_attached_within(&inner, root, a) {
                match reach {
                    ZoneReach::Anchors => continue,
                    ZoneReach::Children => {
                        if root_parent == Some(a) {
                            return None;
                        }
                        continue;
                    }
                    ZoneReach::Subtree => return None,
                }
            }
            continue;
        }
        if !has_shadows && skip_attached.is_some_and(|s| s.contains(&a)) {
            continue;
        }
        if !mark(a, &mut seen, &mut ids) {
            return None;
        }
        match reach {
            ZoneReach::Anchors => {}
            ZoneReach::Children => {
                let mut child = inner
                    .nodes
                    .get(a.index())
                    .and_then(|n| n.as_ref())
                    .and_then(|n| n.first_child);
                let mut steps = 0usize;
                while let Some(c) = child {
                    steps += 1;
                    if steps > max_nodes {
                        break;
                    }
                    if let Some(cn) = inner.nodes.get(c.index()).and_then(Option::as_ref) {
                        if cn.is_element() && !mark(c, &mut seen, &mut ids) {
                            return None;
                        }
                        child = cn.next_sibling;
                    } else {
                        break;
                    }
                }
            }
            ZoneReach::Subtree => {
                if dedup_subtrees && !walked_subtrees.insert(a.index()) {
                    continue;
                }
                stack.clear();
                shadow_queue.clear();
                if has_shadows && let Some(&sr) = inner.shadow_roots_by_host.get(&a) {
                    shadow_queue.push(sr);
                }
                let Some(Some(an)) = inner.nodes.get(a.index()) else {
                    continue;
                };
                if an.last_child.is_some()
                    && !push_subtree_kids(
                        an.last_child,
                        &mut stack,
                        &mut shadow_queue,
                        &mut seen,
                        &mut ids,
                        &mut walked_subtrees,
                    )
                {
                    return None;
                }
                let mut steps = 0usize;
                loop {
                    while let Some(cur) = stack.pop() {
                        steps += 1;
                        if steps > max_nodes {
                            break;
                        }
                        if let Some(Some(cn)) = inner.nodes.get(cur.index())
                            && cn.last_child.is_some()
                            && !push_subtree_kids(
                                cn.last_child,
                                &mut stack,
                                &mut shadow_queue,
                                &mut seen,
                                &mut ids,
                                &mut walked_subtrees,
                            )
                        {
                            return None;
                        }
                    }
                    let Some(sr) = shadow_queue.pop() else {
                        break;
                    };
                    if !visited_sr.insert(sr) || !is_live_inner(&inner, sr) {
                        continue;
                    }
                    if let Some(Some(sn)) = inner.nodes.get(sr.index())
                        && sn.last_child.is_some()
                        && !push_subtree_kids(
                            sn.last_child,
                            &mut stack,
                            &mut shadow_queue,
                            &mut seen,
                            &mut ids,
                            &mut walked_subtrees,
                        )
                    {
                        return None;
                    }
                }
            }
        }
    }
    Some((seen, ids))
}
