//! Incremental refcounted [`ShadowAncestorsCache`] for O(1)
//! `DomTree::subtree_has_shadow_roots` across shadow attach, detach, splice,
//! clone, remove, and bulk-free mutations.
//!
//! Split out of `shadow.rs` to keep both modules cohesive and well below the
//! layering audit's 1,500-line production cap.

use std::collections::hash_map::Entry;

use rustc_hash::FxHashMap;

use super::{DomTreeInner, NodeId};

/// Cached exact refcounted multiset of all inclusive shadow-including ancestors
/// of every live shadow host (`sr.host` for `sr` in `inner.shadow_roots`).
///
/// Each entry `ancestors[node] = count` records the exact number of live shadow
/// roots hosted at or below `node` (crossing `parent` and `ShadowRoot -> host`
/// edges). Maintained incrementally in O(depth) on shadow attach, host/subtree
/// attach/detach/splice, clone, remove, and bulk free so shadow-heavy suites
/// (`TodoMVC-WebComponents`, `TodoMVC-Lit-Complex-DOM`) incur ZERO full
/// rebuilds after initial warmup.
#[derive(Default)]
pub(crate) struct ShadowAncestorsCache {
    pub(super) valid: bool,
    pub(super) shadow_count: usize,
    #[allow(dead_code)]
    pub(super) rebuild_count: u64,
    pub(super) ancestors: FxHashMap<NodeId, u32>,
}

impl ShadowAncestorsCache {
    #[inline]
    pub(crate) fn invalidate(&mut self) {
        self.valid = false;
        self.ancestors.clear();
        if self.ancestors.capacity() > 4096 {
            self.ancestors.shrink_to(512);
        }
    }

    #[cold]
    #[inline(never)]
    pub(super) fn rebuild(&mut self, inner: &DomTreeInner, shadow_count: usize) {
        self.ancestors.clear();
        let target_cap = shadow_count.saturating_mul(2).max(64);
        if self.ancestors.capacity() < target_cap {
            self.ancestors.reserve(target_cap - self.ancestors.len());
        }
        let doc = inner.document;
        let max_steps = inner.nodes.len();
        for sr in inner.shadow_roots.values() {
            let mut cur = Some(sr.host);
            for _ in 0..=max_steps {
                let Some(c) = cur else {
                    break;
                };
                let entry = self.ancestors.entry(c).or_insert(0);
                *entry = entry.saturating_add(1);
                if c == doc {
                    break;
                }
                let next_parent = inner
                    .nodes
                    .get(c.index())
                    .and_then(|n| n.as_ref())
                    .and_then(|n| n.parent);
                cur = next_parent.or_else(|| inner.shadow_roots.get(&c).map(|r| r.host));
            }
        }
        self.shadow_count = shadow_count;
        self.rebuild_count = self.rebuild_count.wrapping_add(1);
        self.valid = true;
    }
}

#[inline]
pub(crate) fn bump_shadow_topo(inner: &mut DomTreeInner) {
    inner.connected_shadow_cache.set(None);
    inner.subtree_shadow_cache.set([None, None]);
    inner.fast_aux.shadow_topo_gen = inner.fast_aux.shadow_topo_gen.wrapping_add(1);
    inner.fast_aux.bump_link_topo();
}

#[inline]
fn next_shadow_anc_hop(inner: &DomTreeInner, c: NodeId) -> Option<NodeId> {
    if c == inner.document {
        return None;
    }
    let next_parent = inner
        .nodes
        .get(c.index())
        .and_then(|n| n.as_ref())
        .and_then(|n| n.parent);
    next_parent.or_else(|| inner.shadow_roots.get(&c).map(|r| r.host))
}

#[inline]
fn add_anc_delta(
    inner: &DomTreeInner,
    sac: &mut ShadowAncestorsCache,
    start: Option<NodeId>,
    delta: u32,
) -> bool {
    if delta == 0 {
        return false;
    }
    let mut key_changed = false;
    let max_steps = inner.nodes.len();
    let mut cur = start;
    for _ in 0..=max_steps {
        let Some(c) = cur else {
            break;
        };
        match sac.ancestors.entry(c) {
            Entry::Occupied(mut e) => {
                *e.get_mut() = e.get().saturating_add(delta);
            }
            Entry::Vacant(v) => {
                v.insert(delta);
                key_changed = true;
            }
        }
        cur = next_shadow_anc_hop(inner, c);
    }
    key_changed
}

#[inline]
fn sub_anc_delta(
    inner: &DomTreeInner,
    sac: &mut ShadowAncestorsCache,
    start: Option<NodeId>,
    delta: u32,
) -> bool {
    if delta == 0 {
        return false;
    }
    let mut key_changed = false;
    let max_steps = inner.nodes.len();
    let mut cur = start;
    for _ in 0..=max_steps {
        let Some(c) = cur else {
            break;
        };
        match sac.ancestors.entry(c) {
            Entry::Occupied(mut e) => {
                let v = *e.get();
                if v > delta {
                    *e.get_mut() = v - delta;
                } else if v == delta {
                    e.remove();
                    key_changed = true;
                } else {
                    sac.invalidate();
                    return true;
                }
            }
            Entry::Vacant(_) => {
                sac.invalidate();
                return true;
            }
        }
        cur = next_shadow_anc_hop(inner, c);
    }
    key_changed
}

/// Unconditionally invalidate `ShadowAncestorsCache` and both shadow-query
/// fast caches (fallback for rare arbitrary parent edits).
#[allow(dead_code)]
#[inline]
pub(crate) fn invalidate_shadow_anc_all(inner: &mut DomTreeInner) {
    bump_shadow_topo(inner);
    inner.fast_aux.invalidate_shadow_anc();
}

/// Incremental O(depth) update after inserting `(root, host)` into
/// `inner.shadow_roots` / `inner.shadow_roots_by_host`.
#[inline]
pub(crate) fn on_shadow_root_added(inner: &mut DomTreeInner, host: NodeId, root: NodeId) {
    let key_changed = {
        let mut sac = inner.fast_aux.shadow_anc.borrow_mut();
        if !sac.valid {
            true
        } else if sac.shadow_count.saturating_add(1) != inner.shadow_roots.len() {
            sac.invalidate();
            true
        } else {
            let nested = sac.ancestors.get(&root).copied().unwrap_or(0);
            let delta = 1u32.saturating_add(nested);
            let changed = add_anc_delta(inner, &mut sac, Some(host), delta);
            sac.shadow_count = inner.shadow_roots.len();
            changed
        }
    };
    if key_changed {
        bump_shadow_topo(inner);
    }
}

/// Incremental O(depth) update after attaching light child `child_id` under `parent_id`.
#[inline]
pub(crate) fn on_shadow_anc_node_attached(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    child_id: NodeId,
) {
    if inner.shadow_roots.is_empty()
        || inner.shadow_roots.contains_key(&child_id)
        || (!inner.template_hosts_by_contents.is_empty()
            && inner.template_hosts_by_contents.contains_key(&child_id))
    {
        return;
    }
    let key_changed = {
        let mut sac = inner.fast_aux.shadow_anc.borrow_mut();
        if !sac.valid {
            false
        } else if sac.shadow_count != inner.shadow_roots.len() {
            sac.invalidate();
            true
        } else if let Some(&k) = sac.ancestors.get(&child_id) {
            add_anc_delta(inner, &mut sac, Some(parent_id), k)
        } else {
            false
        }
    };
    if key_changed {
        bump_shadow_topo(inner);
    }
}

/// Batch incremental O(depth) update after attaching light `children` under `parent_id`.
#[inline]
pub(crate) fn on_shadow_anc_nodes_attached(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    children: &[NodeId],
) {
    if children.is_empty() || inner.shadow_roots.is_empty() {
        return;
    }
    let key_changed = {
        let mut sac = inner.fast_aux.shadow_anc.borrow_mut();
        if !sac.valid {
            false
        } else if sac.shadow_count != inner.shadow_roots.len() {
            sac.invalidate();
            true
        } else {
            let mut total_k = 0u32;
            let has_tmpl = !inner.template_hosts_by_contents.is_empty();
            for &cid in children {
                if !inner.shadow_roots.contains_key(&cid)
                    && (!has_tmpl || !inner.template_hosts_by_contents.contains_key(&cid))
                    && let Some(&k) = sac.ancestors.get(&cid)
                {
                    total_k = total_k.saturating_add(k);
                }
            }
            add_anc_delta(inner, &mut sac, Some(parent_id), total_k)
        }
    };
    if key_changed {
        bump_shadow_topo(inner);
    }
}

/// Incremental O(depth) update after detaching light child `node_id` from `old_parent_id`.
#[inline]
pub(crate) fn on_shadow_anc_node_detached(
    inner: &mut DomTreeInner,
    old_parent_id: NodeId,
    node_id: NodeId,
) {
    if inner.shadow_roots.is_empty() || inner.shadow_roots.contains_key(&node_id) {
        return;
    }
    let key_changed = {
        let mut sac = inner.fast_aux.shadow_anc.borrow_mut();
        if !sac.valid {
            false
        } else if sac.shadow_count != inner.shadow_roots.len() {
            sac.invalidate();
            true
        } else if let Some(&k) = sac.ancestors.get(&node_id) {
            sub_anc_delta(inner, &mut sac, Some(old_parent_id), k)
        } else {
            false
        }
    };
    if key_changed {
        bump_shadow_topo(inner);
    }
}

/// Batch incremental O(depth) update after detaching light `nodes` from `old_parent_id`.
#[inline]
pub(crate) fn on_shadow_anc_nodes_detached(
    inner: &mut DomTreeInner,
    old_parent_id: NodeId,
    nodes: &[NodeId],
) {
    if nodes.is_empty() || inner.shadow_roots.is_empty() {
        return;
    }
    let key_changed = {
        let mut sac = inner.fast_aux.shadow_anc.borrow_mut();
        if !sac.valid {
            false
        } else if sac.shadow_count != inner.shadow_roots.len() {
            sac.invalidate();
            true
        } else {
            let mut total_k = 0u32;
            for &id in nodes {
                if !inner.shadow_roots.contains_key(&id)
                    && let Some(&k) = sac.ancestors.get(&id)
                {
                    total_k = total_k.saturating_add(k);
                }
            }
            sub_anc_delta(inner, &mut sac, Some(old_parent_id), total_k)
        }
    };
    if key_changed {
        bump_shadow_topo(inner);
    }
}

/// Incremental O(depth) update after splicing all children of detached
/// DocumentFragment `frag_id` into `parent_id`.
#[inline]
pub(crate) fn on_shadow_anc_fragment_spliced(
    inner: &mut DomTreeInner,
    parent_id: NodeId,
    frag_id: NodeId,
) {
    if inner.shadow_roots.is_empty() {
        return;
    }
    let key_changed = {
        let mut sac = inner.fast_aux.shadow_anc.borrow_mut();
        if !sac.valid {
            false
        } else if sac.shadow_count != inner.shadow_roots.len() {
            sac.invalidate();
            true
        } else if let Some(total_k) = sac.ancestors.remove(&frag_id) {
            let _ = add_anc_delta(inner, &mut sac, Some(parent_id), total_k);
            true
        } else {
            false
        }
    };
    if key_changed {
        bump_shadow_topo(inner);
    }
}

/// Incremental O(depth) update when ALL direct children of non-shadow-host
/// `target` are detached at once (e.g. `materialize_and_replace_children_fast`).
#[inline]
pub(crate) fn on_shadow_anc_all_children_detached(inner: &mut DomTreeInner, target: NodeId) {
    if inner.shadow_roots.is_empty() {
        return;
    }
    let key_changed = {
        let mut sac = inner.fast_aux.shadow_anc.borrow_mut();
        if !sac.valid {
            false
        } else if sac.shadow_count != inner.shadow_roots.len() {
            sac.invalidate();
            true
        } else if let Some(total_k) = sac.ancestors.remove(&target) {
            let start = next_shadow_anc_hop(inner, target);
            let _ = sub_anc_delta(inner, &mut sac, start, total_k);
            true
        } else {
            false
        }
    };
    if key_changed {
        bump_shadow_topo(inner);
    }
}

/// Incremental update for `DomTree::remove` after removing `removed_shadow_count`
/// shadow roots from `inner.shadow_roots` (with `direct_sr_host` set when
/// `root_node` itself was a live `ShadowRoot`).
pub(crate) fn on_shadow_anc_detached_nodes_freed(
    inner: &mut DomTreeInner,
    root_node: NodeId,
    nodes_to_remove: &[NodeId],
    direct_sr_host: Option<(NodeId, u32)>,
    removed_shadow_count: usize,
) {
    let key_changed = {
        let mut sac = inner.fast_aux.shadow_anc.borrow_mut();
        if !sac.valid {
            removed_shadow_count > 0
        } else if sac.shadow_count
            != inner
                .shadow_roots
                .len()
                .saturating_add(removed_shadow_count)
        {
            sac.invalidate();
            true
        } else {
            let mut changed = false;
            if let Some((host, delta)) = direct_sr_host {
                changed |= sub_anc_delta(inner, &mut sac, Some(host), delta);
            }
            if sac.valid && (removed_shadow_count > 0 || sac.ancestors.contains_key(&root_node)) {
                for &id in nodes_to_remove {
                    if sac.ancestors.remove(&id).is_some() {
                        changed = true;
                    }
                }
            }
            if sac.valid {
                sac.shadow_count = inner.shadow_roots.len();
            }
            changed || !sac.valid
        }
    };
    if key_changed {
        bump_shadow_topo(inner);
    }
}

/// O(1) check used by `bulk_free` to decide whether a detached subtree root (or
/// `<template>` contents) has any entries in `ShadowAncestorsCache::ancestors`.
#[inline]
pub(crate) fn sac_contains_if_valid(inner: &DomTreeInner, id: NodeId) -> bool {
    let sac = inner.fast_aux.shadow_anc.borrow();
    sac.valid && sac.ancestors.contains_key(&id)
}

/// O(1) query of `1 + sac.ancestors[sr]` before direct removal of a `ShadowRoot`.
#[inline]
pub(crate) fn sac_direct_sr_delta(inner: &DomTreeInner, sr: NodeId) -> u32 {
    let sac = inner.fast_aux.shadow_anc.borrow();
    if sac.valid {
        1u32.saturating_add(sac.ancestors.get(&sr).copied().unwrap_or(0))
    } else {
        1
    }
}

/// Remove a freed node inside a detached subtree from `ShadowAncestorsCache`.
#[inline]
pub(crate) fn sac_remove_freed_detached_node(inner: &DomTreeInner, id: NodeId) -> bool {
    let mut sac = inner.fast_aux.shadow_anc.borrow_mut();
    sac.valid && sac.ancestors.remove(&id).is_some()
}

/// Incrementally update `ShadowAncestorsCache` when `bulk_free` removes a
/// detached shadow host `host` and its shadow root `sr`.
#[inline]
pub(crate) fn sac_note_detached_shadow_root_removed(
    inner: &DomTreeInner,
    host: NodeId,
    sr: NodeId,
) {
    let mut sac = inner.fast_aux.shadow_anc.borrow_mut();
    if sac.valid {
        sac.ancestors.remove(&host);
        sac.ancestors.remove(&sr);
        if sac.shadow_count == inner.shadow_roots.len().saturating_add(1) {
            sac.shadow_count = inner.shadow_roots.len();
        } else {
            sac.invalidate();
        }
    }
}

/// Fallback invalidation when `with_node_mut` directly edits `id.parent`.
/// O(1) no-op whenever `id` is not a shadow-host ancestor.
#[inline]
pub(crate) fn on_shadow_anc_node_moved(inner: &mut DomTreeInner, id: NodeId) {
    if inner.shadow_roots.is_empty() {
        return;
    }
    let needs_inval = {
        let mut sac = inner.fast_aux.shadow_anc.borrow_mut();
        if sac.valid
            && (sac.shadow_count != inner.shadow_roots.len() || sac.ancestors.contains_key(&id))
        {
            sac.invalidate();
            true
        } else {
            false
        }
    };
    if needs_inval {
        bump_shadow_topo(inner);
    }
}

/// Exact O(1) check whether `root` or any descendant hosts a shadow root when
/// `ShadowAncestorsCache` is valid, rebuilding lazily on first use.
#[inline]
pub(crate) fn sac_subtree_has_shadow_roots(inner: &DomTreeInner, root: NodeId) -> bool {
    let shadow_count = inner.shadow_roots.len();
    if shadow_count == 0 {
        return false;
    }
    let mut sac = inner.fast_aux.shadow_anc.borrow_mut();
    if !sac.valid || sac.shadow_count != shadow_count {
        sac.rebuild(inner, shadow_count);
    }
    sac.ancestors.contains_key(&root)
}

#[cfg(test)]
mod wave16d_shadow_anc_tests {
    use super::super::{DomTree, NodeData, NodeId, ShadowRootMode};
    use crate::ShadowRootFlags;
    use diting_html5ever::LocalName;

    fn brute_subtree_has_shadow_roots(tree: &DomTree, root: NodeId) -> bool {
        let inner = tree.inner.borrow();
        let doc = inner.document;
        let max_steps = inner.nodes.len();
        for sr in inner.shadow_roots.values() {
            let mut cur = Some(sr.host);
            for _ in 0..=max_steps {
                let Some(c) = cur else { break };
                if c == root {
                    return true;
                }
                if c == doc {
                    break;
                }
                let next_parent = inner
                    .nodes
                    .get(c.index())
                    .and_then(|n| n.as_ref())
                    .and_then(|n| n.parent);
                cur = next_parent.or_else(|| inner.shadow_roots.get(&c).map(|r| r.host));
            }
        }
        false
    }

    #[test]
    fn incremental_shadow_attach_detach_clone_free_zero_rebuilds_exact_parity() {
        let tree = DomTree::new();
        let mk = |tag: &str| tree.new_plain_html_element(LocalName::from(tag), false);

        let sub = mk("html");
        let body = mk("body");
        let app = mk("todo-app");
        let list_wrap = mk("div");
        let list = mk("todo-list");
        let sib_empty = mk("section");
        tree.append_child(sub, body);
        tree.append_child(body, app);
        tree.append_child(body, sib_empty);
        let app_sr = tree.attach_shadow_root(app, ShadowRootMode::Open).unwrap();
        tree.append_child(app_sr, list_wrap);
        tree.append_child(list_wrap, list);
        let list_sr = tree.attach_shadow_root(list, ShadowRootMode::Open).unwrap();
        let list_ul = mk("ul");
        tree.append_child(list_sr, list_ul);

        // Prime ShadowAncestorsCache ONCE.
        assert!(tree.subtree_has_shadow_roots(sub));
        assert!(!tree.subtree_has_shadow_roots(sib_empty));
        let start_rebuilds = tree
            .inner
            .borrow()
            .fast_aux
            .shadow_anc
            .borrow()
            .rebuild_count;
        assert_eq!(start_rebuilds, 1);

        let check_all = |probes: &[NodeId]| {
            for &p in probes {
                assert_eq!(
                    tree.subtree_has_shadow_roots(p),
                    brute_subtree_has_shadow_roots(&tree, p),
                    "parity mismatch on node {p:?}"
                );
            }
            let inner = tree.inner.borrow();
            let sac = inner.fast_aux.shadow_anc.borrow();
            assert!(sac.valid, "ShadowAncestorsCache must remain valid");
            assert_eq!(
                sac.rebuild_count, start_rebuilds,
                "zero rebuilds allowed on incremental shadow mutations"
            );
        };

        // 1. Attach 200 <todo-item> shadow hosts (some with nested shadow roots!)
        //    under `list_sr` via append_child, insert_before, and DocumentFragment splice.
        let mut items: Vec<(NodeId, NodeId)> = Vec::with_capacity(200);
        let mut nested_hosts = Vec::new();
        for i in 0..200 {
            let item = mk("todo-item");
            let sr = tree.attach_shadow_root(item, ShadowRootMode::Open).unwrap();
            let inner_div = mk("div");
            tree.append_child(sr, inner_div);
            if i % 10 == 0 {
                let sub_host = mk("x-badge");
                tree.append_child(inner_div, sub_host);
                let sub_sr = tree
                    .attach_shadow_root(sub_host, ShadowRootMode::Closed)
                    .unwrap();
                let sp = mk("span");
                tree.append_child(sub_sr, sp);
                nested_hosts.push((sub_host, sub_sr));
            }
            if i % 3 == 0 {
                let frag = tree.new_node(NodeData::DocumentFragment);
                tree.append_child(frag, item);
                assert!(tree.splice_fragment_children(list_ul, frag));
                assert!(!tree.subtree_has_shadow_roots(frag));
            } else if i % 3 == 1 && !items.is_empty() {
                tree.insert_before(items[0].0, item);
            } else {
                tree.append_child(list_ul, item);
            }
            items.push((item, sr));
        }
        check_all(&[
            tree.document(),
            sub,
            body,
            app,
            app_sr,
            list_wrap,
            list,
            list_sr,
            list_ul,
            sib_empty,
            items[0].0,
            items[0].1,
            nested_hosts[0].0,
            nested_hosts[0].1,
        ]);

        // 2. Reparent half to `sib_empty`, verify parity, then detach & bulk_free them.
        let mut moved_to_sib = Vec::new();
        for &(item, _) in &items[..100] {
            tree.append_child(sib_empty, item);
            moved_to_sib.push(item);
        }
        check_all(&[sub, body, app, list_sr, sib_empty, moved_to_sib[0]]);
        for &item in &moved_to_sib {
            tree.detach(item);
        }
        check_all(&[sub, body, app, list_sr, sib_empty, moved_to_sib[0]]);
        assert!(tree.free_detached_subtrees_bulk(&moved_to_sib));
        check_all(&[sub, body, app, list_sr, sib_empty]);

        // 3. Clone a clonable nested shadow host & remove it via `remove()`.
        tree.set_shadow_root_flags(
            items[100].1,
            ShadowRootFlags {
                clonable: true,
                ..Default::default()
            },
        );
        let cloned = tree.clone_node(items[100].0, true).unwrap();
        tree.append_child(sib_empty, cloned);
        check_all(&[sub, sib_empty, cloned]);
        tree.remove(cloned);
        check_all(&[sub, sib_empty]);

        // 4. Directly remove a nested shadow root while its host stays alive.
        let (nh_host, nh_sr) = nested_hosts[15];
        tree.remove(nh_sr);
        check_all(&[sub, list_sr, nh_host]);

        // 5. Detach remaining 100 items via materialize_and_replace_children_fast on a wrapper
        //    and bulk_free them.
        let holder = mk("div");
        tree.append_child(sib_empty, holder);
        let mut rest = Vec::new();
        for &(item, _) in &items[100..] {
            tree.append_child(holder, item);
            rest.push(item);
        }
        check_all(&[sub, sib_empty, holder, list_sr]);
        let (mut mn, mut mi, mut mt) = (Vec::new(), Vec::new(), Vec::new());
        assert!(tree.materialize_and_replace_children_fast(
            holder, &mut mn, &mut mi, &mut mt, 0, false, false, true, None,
        ));
        check_all(&[sub, sib_empty, holder, rest[0]]);
        assert!(tree.free_detached_subtrees_bulk(&rest));
        check_all(&[sub, sib_empty, holder, app, app_sr, list, list_sr]);

        // Finally remove `list` and `app`, leaving zero shadow roots and zero rebuilds!
        tree.remove(app);
        check_all(&[tree.document(), sub, body, sib_empty]);
        assert_eq!(tree.shadow_root_count(), 0);
        assert_eq!(
            tree.inner
                .borrow()
                .fast_aux
                .shadow_anc
                .borrow()
                .rebuild_count,
            start_rebuilds
        );
    }

    #[test]
    #[ignore = "Wave 16D T1 microbench: 200x shadow attach/detach/bulk_free cycle (WebComponents/Lit)"]
    fn bench_wave16d_shadow_anc_incremental_200() {
        let tree = DomTree::new();
        let mk = |tag: &str| tree.new_plain_html_element(LocalName::from(tag), false);
        let sub = mk("html");
        let body = mk("body");
        let app = mk("todo-app");
        let list = mk("todo-list");
        tree.append_child(sub, body);
        tree.append_child(body, app);
        let app_sr = tree.attach_shadow_root(app, ShadowRootMode::Open).unwrap();
        tree.append_child(app_sr, list);
        let list_sr = tree.attach_shadow_root(list, ShadowRootMode::Open).unwrap();
        let list_ul = mk("ul");
        tree.append_child(list_sr, list_ul);
        assert!(tree.subtree_has_shadow_roots(sub));
        let start_rebuilds = tree
            .inner
            .borrow()
            .fast_aux
            .shadow_anc
            .borrow()
            .rebuild_count;

        let t0 = std::time::Instant::now();
        for _cycle in 0..20 {
            let mut items = Vec::with_capacity(100);
            for _ in 0..100 {
                let item = mk("todo-item");
                let sr = tree.attach_shadow_root(item, ShadowRootMode::Open).unwrap();
                let li = mk("li");
                tree.append_child(sr, li);
                tree.append_child(list_sr, item);
                assert!(tree.subtree_has_shadow_roots(sub));
                items.push(item);
            }
            for &item in &items {
                tree.detach(item);
                assert!(tree.subtree_has_shadow_roots(sub));
            }
            assert!(tree.free_detached_subtrees_bulk(&items));
        }
        let dt = t0.elapsed();
        let end_rebuilds = tree
            .inner
            .borrow()
            .fast_aux
            .shadow_anc
            .borrow()
            .rebuild_count;
        assert_eq!(end_rebuilds, start_rebuilds);
        eprintln!(
            "=== WAVE16D T1 SHADOW_ANC (20x100 shadow host attach/detach/bulk_free) === rebuilds={} elapsed={:?}",
            end_rebuilds - start_rebuilds,
            dt
        );
    }
}
