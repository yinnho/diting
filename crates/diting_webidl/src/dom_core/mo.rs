//! MutationObserver engine semantics in Rust: observer registry, per-observer
//! optioned matching, and record queues. Lives directly in `diting_webidl` on
//! [`super::DomCore`] so mutations bypass `LayoutStyleHost` completely.

use std::cell::Cell;

use diting_dom::{DomTree, NodeId};

use crate::layout_host::{DomMoBatch, DomMoObserve, DomMoRecord};

use super::DomCore;

#[derive(Clone)]
pub(crate) struct MoOptions {
    child_list: bool,
    attributes: bool,
    character_data: bool,
    subtree: bool,
    attribute_old_value: bool,
    character_data_old_value: bool,
    attribute_filter: Option<Vec<String>>,
}

#[derive(Clone)]
pub(crate) struct MoTarget {
    nid: NodeId,
    options: MoOptions,
    transient: bool,
    source_nid: Option<NodeId>,
}

pub(crate) struct MoRecord {
    seq: u64,
    kind: &'static str,
    target: NodeId,
    added: Vec<NodeId>,
    removed: Vec<NodeId>,
    attr_name: Option<String>,
    attr_ns: Option<String>,
    eff_old: Option<String>,
    prev: Option<NodeId>,
    next: Option<NodeId>,
}

pub(crate) struct MoObserver {
    targets: Vec<MoTarget>,
    queue: Vec<MoRecord>,
    signal_only: bool,
    dirty: bool,
}

pub struct MoRegistry {
    pub(crate) observers: Vec<(u32, MoObserver)>,
    next_id: Cell<u32>,
    seq: Cell<u64>,
    has_attr_mo: bool,
    has_child_mo: bool,
    has_chardata_mo: bool,
    has_pending_records: bool,
}

impl Default for MoRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl MoRegistry {
    pub fn new() -> Self {
        Self {
            observers: Vec::new(),
            next_id: Cell::new(1),
            seq: Cell::new(1),
            has_attr_mo: false,
            has_child_mo: false,
            has_chardata_mo: false,
            has_pending_records: false,
        }
    }

    pub(crate) fn recompute_flags(&mut self) {
        let mut attr = false;
        let mut child = false;
        let mut chardata = false;
        let mut pending = false;
        for (_, obs) in &self.observers {
            if !obs.queue.is_empty() {
                pending = true;
            }
            if obs.signal_only && obs.dirty {
                continue;
            }
            for t in &obs.targets {
                if t.options.attributes {
                    attr = true;
                }
                if t.options.child_list || (!obs.signal_only && t.options.subtree) {
                    child = true;
                }
                if t.options.character_data {
                    chardata = true;
                }
            }
        }
        self.has_attr_mo = attr;
        self.has_child_mo = child;
        self.has_chardata_mo = chardata;
        self.has_pending_records = pending;
    }

    pub fn len(&self) -> usize {
        self.observers.len()
    }

    pub fn is_empty(&self) -> bool {
        self.observers.is_empty()
    }
}

fn into_dom_record(r: MoRecord) -> DomMoRecord {
    DomMoRecord {
        seq: r.seq,
        kind: r.kind,
        target: r.target.raw() as i32,
        added: r.added.into_iter().map(|n| n.raw() as i32).collect(),
        removed: r.removed.into_iter().map(|n| n.raw() as i32).collect(),
        attr_name: r.attr_name,
        attr_ns: r.attr_ns,
        eff_old: r.eff_old,
        prev: r.prev.map(|n| n.raw() as i32),
        next: r.next.map(|n| n.raw() as i32),
    }
}

pub(crate) fn mo_new(core: &DomCore) -> i32 {
    let reg = core.mo_registry.borrow();
    let id = reg.next_id.get();
    reg.next_id.set(id + 1);
    id as i32
}

const MAX_MO_OBSERVERS: usize = 2048;
const MAX_MO_TARGETS_PER_OBSERVER: usize = 4096;
const MAX_MO_QUEUE_PER_OBSERVER: usize = 16_384;
const MAX_MO_FILTER_LEN: usize = 512;

pub(crate) fn mo_observe(core: &DomCore, moid: u32, target: u32, opts: DomMoObserve) -> i32 {
    let mut reg = core.mo_registry.borrow_mut();
    let attribute_filter = opts.attribute_filter.map(|mut list| {
        list.truncate(MAX_MO_FILTER_LEN);
        list
    });
    let signal_only = opts.signal_only;
    let options = MoOptions {
        child_list: opts.child_list,
        attributes: opts.attributes,
        character_data: opts.character_data,
        subtree: opts.subtree,
        attribute_old_value: opts.attribute_old_value,
        character_data_old_value: opts.character_data_old_value,
        attribute_filter,
    };
    let entry = reg
        .observers
        .iter_mut()
        .find(|(id, _)| *id == moid)
        .map(|(_, o)| o);
    let obs = match entry {
        Some(o) => {
            o.signal_only = signal_only;
            if signal_only {
                o.queue.clear();
            }
            o
        }
        None => {
            if reg.observers.len() >= MAX_MO_OBSERVERS {
                return reg.observers.len() as i32;
            }
            reg.observers.push((
                moid,
                MoObserver {
                    targets: Vec::new(),
                    queue: Vec::new(),
                    signal_only,
                    dirty: false,
                },
            ));
            &mut reg.observers.last_mut().unwrap().1
        }
    };
    let nid = NodeId::new(target);
    // DOM §4.3.2 step 7.1: re-observing `nid` replaces its registration AND
    // removes all transient registered observers sourced from it.
    obs.targets
        .retain(|t| t.nid != nid && t.source_nid != Some(nid));
    if obs.targets.len() < MAX_MO_TARGETS_PER_OBSERVER {
        obs.targets.push(MoTarget {
            nid,
            options,
            transient: false,
            source_nid: None,
        });
    }
    reg.recompute_flags();
    core.has_mo.set(!reg.observers.is_empty());
    reg.observers.len() as i32
}

pub(crate) fn mo_disconnect(core: &DomCore, moid: u32) -> i32 {
    let mut reg = core.mo_registry.borrow_mut();
    reg.observers.retain(|(id, _)| *id != moid);
    reg.recompute_flags();
    core.has_mo.set(!reg.observers.is_empty());
    reg.observers.len() as i32
}

/// Disconnect every observer in `dead_moids`, prune any targets/queued records
/// pointing into `dead_nids`, and drop any observer whose targets all lived in
/// `dead_nids`. Returns `(removed_moids, remaining_observer_count)`.
pub(crate) fn mo_prune_subtree_and_ids(
    core: &DomCore,
    dead_nids: &std::collections::HashSet<u32>,
    dead_moids: &std::collections::HashSet<u32>,
) -> (Vec<u32>, i32) {
    let mut reg = core.mo_registry.borrow_mut();
    if reg.observers.is_empty() {
        return (Vec::new(), 0);
    }
    let mut removed: Vec<u32> = Vec::new();
    reg.observers.retain_mut(|(id, obs)| {
        if dead_moids.contains(id) {
            removed.push(*id);
            return false;
        }
        if !dead_nids.is_empty() {
            let had_targets = !obs.targets.is_empty();
            obs.targets.retain(|t| !dead_nids.contains(&t.nid.raw()));
            if !obs.queue.is_empty() {
                obs.queue.retain(|r| !dead_nids.contains(&r.target.raw()));
            }
            if had_targets && obs.targets.is_empty() {
                removed.push(*id);
                return false;
            }
        }
        true
    });
    reg.recompute_flags();
    core.has_mo.set(!reg.observers.is_empty());
    (removed, reg.observers.len() as i32)
}

/// Fast O(observers × ancestor depth) check for whether ANY registered
/// `MutationObserver` watches `target` directly or watches any strict ancestor
/// of `target` with `subtree: true`. Returns `false` in O(1) when no observers
/// exist, and returns `false` for iframe subtrees when only main-document nodes
/// are observed.
pub(crate) fn mo_has_observer_on_chain(core: &DomCore, dom: &DomTree, target: NodeId) -> bool {
    if !core.has_mo.get() {
        return false;
    }
    let reg = core.mo_registry.borrow();
    if reg.observers.is_empty() {
        return false;
    }
    let rv = dom.read_view();
    let mut cur = Some(target);
    let mut is_self = true;
    let mut hops = 0usize;
    while let Some(id) = cur {
        hops += 1;
        if hops > 65_536 {
            return true;
        }
        for (_, obs) in &reg.observers {
            for t in &obs.targets {
                if t.nid == id && (is_self || t.options.subtree) {
                    return true;
                }
            }
        }
        is_self = false;
        cur = rv.get(id).and_then(|n| n.parent);
    }
    false
}

/// Kind filter for Blink-style per-TreeScope `MutationObserver` interest checks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MoKindMask {
    Attributes,
    ChildList,
    CharacterData,
}

/// TreeScope root of `id` walking `parent` pointers ONLY (stops at `Document`,
/// `IframeDocRoot`, `ShadowRoot`, or detached tree root; NEVER crosses
/// `ShadowRoot -> shadow_host`, matching WHATWG DOM §4.3.2).
///
/// When `!rv.has_shadow_roots()`, delegates directly to O(1)-cached `root_of_fast`.
#[inline(always)]
pub(crate) fn tree_scope_root(rv: &diting_dom::DomReadView<'_>, id: NodeId) -> NodeId {
    if !rv.has_shadow_roots() {
        return rv.root_of_fast(id);
    }
    if rv.get(id).is_none() {
        return id;
    }
    let nodes = rv.raw_nodes_slice();
    let mut cur = id;
    let cap = nodes.len().min(65_536);
    for _ in 0..cap {
        let Some(Some(n)) = nodes.get(cur.index()) else {
            break;
        };
        match n.parent {
            Some(p) if p != cur => cur = p,
            _ => return cur,
        }
    }
    cur
}

/// Per-TreeScope `MutationObserver` interest check: returns `true` iff ANY
/// active observer (including transient targets!) has a registered target whose
/// live `tree_scope_root` equals `root_id`. Computed live from `DomReadView`
/// (bounded to 32 targets) so target reparenting (`appendChild`/`adoptNode`)
/// NEVER produces stale cache misses.
#[inline]
pub(crate) fn mo_may_watch_tree_root(
    core: &DomCore,
    rv: &diting_dom::DomReadView<'_>,
    root_id: NodeId,
) -> bool {
    if !core.has_mo.get() {
        return false;
    }
    let reg = core.mo_registry.borrow();
    if reg.observers.is_empty() || (!reg.has_attr_mo && !reg.has_child_mo && !reg.has_chardata_mo) {
        return false;
    }
    let mut checked = 0usize;
    for (_, obs) in &reg.observers {
        if obs.signal_only && obs.dirty {
            continue;
        }
        for t in &obs.targets {
            checked += 1;
            if checked > 32 {
                return true;
            }
            if tree_scope_root(rv, t.nid) == root_id {
                return true;
            }
        }
    }
    false
}

/// Spec-exact per-node + per-TreeScope `MutationObserver` interest check:
/// - O(1) `false` when `!core.has_mo.get()` or no observer watches `kind`.
/// - Direct target matches (`t.nid == target`) require ZERO tree walks.
/// - Subtree targets (`t.options.subtree`) compare `tree_scope_root(rv, t.nid)`
///   against `tree_scope_root(rv, target)` live (immune to reparenting; never
///   leaks across `Document` / `IframeDocRoot` / `ShadowRoot` boundaries;
///   includes transient registered observers in `obs.targets`).
#[inline]
pub(crate) fn mo_may_watch_node(
    core: &DomCore,
    rv: &diting_dom::DomReadView<'_>,
    target: NodeId,
    kind: MoKindMask,
) -> bool {
    if !core.has_mo.get() {
        return false;
    }
    let reg = core.mo_registry.borrow();
    let kind_active = match kind {
        MoKindMask::Attributes => reg.has_attr_mo,
        MoKindMask::ChildList => reg.has_child_mo,
        MoKindMask::CharacterData => reg.has_chardata_mo,
    };
    if !kind_active {
        return false;
    }
    let mut target_root: Option<NodeId> = None;
    let mut checked = 0usize;
    for (_, obs) in &reg.observers {
        if obs.signal_only && obs.dirty {
            continue;
        }
        for t in &obs.targets {
            let wants = match kind {
                MoKindMask::Attributes => t.options.attributes,
                MoKindMask::ChildList => {
                    t.options.child_list || (!obs.signal_only && t.options.subtree)
                }
                MoKindMask::CharacterData => t.options.character_data,
            };
            if !wants {
                continue;
            }
            if t.nid == target {
                return true;
            }
            if t.options.subtree {
                checked += 1;
                if checked > 32 {
                    return true;
                }
                let tr = *target_root.get_or_insert_with(|| tree_scope_root(rv, target));
                if tree_scope_root(rv, t.nid) == tr {
                    return true;
                }
            }
        }
    }
    false
}

/// Convenience wrapper over [`mo_may_watch_node`] that skips `dom.read_view()`
/// completely when `!core.has_mo.get()`.
#[inline(always)]
pub(crate) fn mo_may_watch_node_in_dom(
    core: &DomCore,
    dom: &DomTree,
    target: NodeId,
    kind: MoKindMask,
) -> bool {
    if !core.has_mo.get() {
        return false;
    }
    let rv = dom.read_view();
    mo_may_watch_node(core, &rv, target, kind)
}

/// Convenience wrapper checking multiple candidate targets (e.g. `(parent, frag)`
/// or `(parent, old_parent)`) under a single `DomReadView` borrow.
#[inline(always)]
pub(crate) fn mo_may_watch_nodes_in_dom(
    core: &DomCore,
    dom: &DomTree,
    targets: &[NodeId],
    kind: MoKindMask,
) -> bool {
    if !core.has_mo.get() || targets.is_empty() {
        return false;
    }
    let rv = dom.read_view();
    targets
        .iter()
        .any(|&t| mo_may_watch_node(core, &rv, t, kind))
}

/// O(1) check whether any active `MutationObserver` in `core` watches
/// `"attributes"` mutations (allowing same-value `setAttribute` no-ops even
/// when a `childList`-only observer is registered).
#[cfg(test)]
#[inline(always)]
pub(crate) fn mo_has_attribute_observer(core: &DomCore) -> bool {
    core.has_mo.get() && core.mo_registry.borrow().has_attr_mo
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn mo_notify(
    core: &DomCore,
    dom: &DomTree,
    kind: &str,
    target: u32,
    added: &[i32],
    removed: &[i32],
    attr_name: Option<&str>,
    old_value: Option<&str>,
    prev: i32,
    next: i32,
) -> bool {
    if !core.has_mo.get() {
        return false;
    }
    let target = NodeId::new(target);
    let added_ids: Vec<NodeId> = added
        .iter()
        .filter(|&&n| n >= 0)
        .map(|&n| NodeId::new(n as u32))
        .collect();
    let removed_ids: Vec<NodeId> = removed
        .iter()
        .filter(|&&n| n >= 0)
        .map(|&n| NodeId::new(n as u32))
        .collect();
    let old = old_value.map(str::to_string);
    let prev = (prev > 0).then(|| NodeId::new(prev as u32));
    let next = (next > 0).then(|| NodeId::new(next as u32));
    let kind_static: &'static str = match kind {
        "attributes" => "attributes",
        "characterData" => "characterData",
        _ => "childList",
    };
    mo_emit(
        core,
        dom,
        kind_static,
        target,
        &added_ids,
        &removed_ids,
        attr_name.filter(|s| !s.is_empty()),
        old,
        prev,
        next,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn mo_emit(
    core: &DomCore,
    dom: &DomTree,
    kind_static: &'static str,
    target: NodeId,
    added: &[NodeId],
    removed: &[NodeId],
    attr_name: Option<&str>,
    old: Option<String>,
    prev: Option<NodeId>,
    next: Option<NodeId>,
) -> bool {
    mo_emit_with_ns(
        core,
        dom,
        kind_static,
        target,
        added,
        removed,
        attr_name,
        None,
        old,
        prev,
        next,
    )
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) fn mo_emit_with_ns(
    core: &DomCore,
    dom: &DomTree,
    kind_static: &'static str,
    target: NodeId,
    added: &[NodeId],
    removed: &[NodeId],
    attr_name: Option<&str>,
    attr_ns: Option<&str>,
    old: Option<String>,
    prev: Option<NodeId>,
    next: Option<NodeId>,
) -> bool {
    if !core.has_mo.get() {
        return false;
    }
    let want = {
        let reg = core.mo_registry.borrow();
        match kind_static.as_bytes().first().copied() {
            Some(b'a') => reg.has_attr_mo,
            Some(b'c') if kind_static == "childList" => reg.has_child_mo,
            _ => reg.has_chardata_mo,
        }
    };
    if !want {
        return false;
    }
    mo_emit_with_ns_slow(
        core,
        dom,
        kind_static,
        target,
        added,
        removed,
        attr_name,
        attr_ns,
        old,
        prev,
        next,
    )
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn mo_emit_with_ns_slow(
    core: &DomCore,
    dom: &DomTree,
    kind_static: &'static str,
    target: NodeId,
    added: &[NodeId],
    removed: &[NodeId],
    attr_name: Option<&str>,
    attr_ns: Option<&str>,
    old: Option<String>,
    prev: Option<NodeId>,
    next: Option<NodeId>,
) -> bool {
    let mut reg = core.mo_registry.borrow_mut();
    if reg.observers.is_empty() {
        return false;
    }
    let norm_ns = attr_ns.filter(|s| !s.is_empty());
    let is_child_list = kind_static == "childList";
    let is_attrs = kind_static == "attributes";
    let mut chain_ready = false;
    let mut chain_stack = [std::mem::MaybeUninit::<NodeId>::uninit(); 64];
    let mut chain_len = 0usize;
    let mut chain_overflow: Option<Vec<NodeId>> = None;
    let mut matched_any = false;
    let mut any_transients = false;
    let seq = reg.seq.get();
    for (_, obs) in reg.observers.iter_mut() {
        if obs.signal_only && obs.dirty {
            continue;
        }
        let mut matched_obs = false;
        let mut wants_old = false;
        let mut new_transients: Vec<MoTarget> = Vec::new();
        for t in &obs.targets {
            // Check kind + attributeFilter BEFORE walking DOM ancestors so e.g.
            // `childList`-only observers never walk ancestors during `setAttribute`.
            let wants = if is_attrs {
                t.options.attributes
                    && match (&t.options.attribute_filter, attr_name) {
                        (Some(f), Some(a)) => norm_ns.is_none() && f.iter().any(|x| x == a),
                        (Some(_), None) => false,
                        (None, _) => true,
                    }
            } else if is_child_list {
                t.options.child_list
            } else {
                t.options.character_data
            };
            let need_transients =
                !obs.signal_only && is_child_list && !removed.is_empty() && t.options.subtree;
            if !wants && !need_transients {
                continue;
            }
            let direct = t.nid == target;
            let in_subtree = if !direct && t.options.subtree {
                if !chain_ready {
                    chain_ready = true;
                    let rv = dom.read_view();
                    let max_anc = rv.node_slot_count().saturating_add(1);
                    let mut cur = rv.get(target).and_then(|n| n.parent);
                    let mut total = 0usize;
                    while let Some(p) = cur {
                        if total >= max_anc {
                            break;
                        }
                        if chain_len < chain_stack.len() {
                            chain_stack[chain_len].write(p);
                            chain_len += 1;
                        } else {
                            chain_overflow.get_or_insert_with(Vec::new).push(p);
                        }
                        total += 1;
                        cur = rv.get(p).and_then(|n| n.parent);
                    }
                }
                // SAFETY: `chain_stack[..chain_len]` was initialized above.
                let init_chain = unsafe {
                    std::slice::from_raw_parts(chain_stack.as_ptr() as *const NodeId, chain_len)
                };
                init_chain.contains(&t.nid)
                    || chain_overflow.as_ref().is_some_and(|v| v.contains(&t.nid))
            } else {
                false
            };
            if !direct && !in_subtree {
                continue;
            }
            if need_transients {
                for &rem in removed {
                    if !obs.targets.iter().any(|et| et.nid == rem)
                        && !new_transients.iter().any(|nt| nt.nid == rem)
                    {
                        new_transients.push(MoTarget {
                            nid: rem,
                            options: t.options.clone(),
                            transient: true,
                            source_nid: Some(t.source_nid.unwrap_or(t.nid)),
                        });
                    }
                }
            }
            if !wants {
                continue;
            }
            matched_obs = true;
            if obs.signal_only {
                break;
            }
            if (is_attrs && t.options.attribute_old_value)
                || (!is_attrs && !is_child_list && t.options.character_data_old_value)
            {
                wants_old = true;
            }
        }
        if !new_transients.is_empty() {
            any_transients = true;
        }
        for nt in new_transients {
            if obs.targets.len() >= MAX_MO_TARGETS_PER_OBSERVER {
                break;
            }
            obs.targets.push(nt);
        }
        if matched_obs {
            matched_any = true;
            if obs.signal_only {
                obs.dirty = true;
            } else if obs.queue.len() < MAX_MO_QUEUE_PER_OBSERVER {
                obs.queue.push(MoRecord {
                    seq,
                    kind: kind_static,
                    target,
                    added: added.to_vec(),
                    removed: removed.to_vec(),
                    attr_name: attr_name.map(|a| a.to_string()),
                    attr_ns: norm_ns.map(|s| s.to_string()),
                    eff_old: if wants_old { old.clone() } else { None },
                    prev,
                    next,
                });
            }
        }
    }
    if matched_any {
        reg.seq.set(seq + 1);
    }
    if matched_any || any_transients {
        reg.recompute_flags();
    }
    matched_any || any_transients
}

fn flush_drain_reg(reg: &mut MoRegistry) -> Vec<DomMoBatch> {
    let mut out = Vec::new();
    for (id, obs) in reg.observers.iter_mut() {
        obs.targets.retain(|t| !t.transient);
        if obs.signal_only {
            if !obs.dirty {
                continue;
            }
            obs.dirty = false;
            out.push(DomMoBatch {
                moid: *id,
                signal_only: true,
                records: Vec::new(),
            });
            continue;
        }
        if obs.queue.is_empty() {
            continue;
        }
        let records = std::mem::take(&mut obs.queue)
            .into_iter()
            .map(into_dom_record)
            .collect();
        out.push(DomMoBatch {
            moid: *id,
            signal_only: false,
            records,
        });
    }
    reg.recompute_flags();
    out
}

#[inline(always)]
pub(crate) fn mo_has_pending_records(core: &DomCore) -> bool {
    if !core.has_mo.get() {
        return false;
    }
    core.mo_registry
        .try_borrow()
        .map_or(true, |reg| reg.has_pending_records)
}

pub(crate) fn mo_has_full_child_list_observer(core: &DomCore) -> bool {
    if !core.has_mo.get() {
        return false;
    }
    let Ok(reg) = core.mo_registry.try_borrow() else {
        return false;
    };
    reg.observers
        .iter()
        .any(|(_, obs)| !obs.signal_only && obs.targets.iter().any(|t| t.options.child_list))
}

pub(crate) fn mo_collect_pending_nids(
    core: &DomCore,
    out: &mut std::collections::HashSet<i32>,
) -> bool {
    if !core.has_mo.get() {
        return true;
    }
    let Ok(reg) = core.mo_registry.try_borrow() else {
        return false;
    };
    for (_, obs) in &reg.observers {
        for r in &obs.queue {
            out.insert(r.target.raw() as i32);
            for n in &r.added {
                out.insert(n.raw() as i32);
            }
            for n in &r.removed {
                out.insert(n.raw() as i32);
            }
            if let Some(p) = r.prev {
                out.insert(p.raw() as i32);
            }
            if let Some(n) = r.next {
                out.insert(n.raw() as i32);
            }
        }
    }
    true
}

pub(crate) fn mo_flush_drain(core: &DomCore) -> Vec<DomMoBatch> {
    let mut reg = core.mo_registry.borrow_mut();
    flush_drain_reg(&mut reg)
}

pub(crate) fn mo_take_records(core: &DomCore, moid: u32) -> Vec<DomMoRecord> {
    let mut reg = core.mo_registry.borrow_mut();
    let Some((_, obs)) = reg.observers.iter_mut().find(|(id, _)| *id == moid) else {
        return Vec::new();
    };
    if obs.signal_only {
        obs.dirty = false;
        reg.recompute_flags();
        return Vec::new();
    }
    let out = std::mem::take(&mut obs.queue)
        .into_iter()
        .map(into_dom_record)
        .collect();
    reg.recompute_flags();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_only_mo_coalesces_without_allocating_records() {
        let dom = diting_dom::parse_html("<html><body><div id='a'></div></body></html>");
        let root = dom.query_selector("html").unwrap().unwrap();
        let div = dom.query_selector("#a").unwrap().unwrap();
        let core = DomCore::new();

        {
            let mut reg = core.mo_registry.borrow_mut();
            core.has_mo.set(true);
            reg.observers.push((
                1,
                MoObserver {
                    targets: vec![MoTarget {
                        nid: root,
                        options: MoOptions {
                            child_list: true,
                            attributes: true,
                            character_data: false,
                            subtree: true,
                            attribute_old_value: false,
                            character_data_old_value: false,
                            attribute_filter: None,
                        },
                        transient: false,
                        source_nid: None,
                    }],
                    queue: Vec::new(),
                    signal_only: true,
                    dirty: false,
                },
            ));
            reg.observers.push((
                2,
                MoObserver {
                    targets: vec![MoTarget {
                        nid: root,
                        options: MoOptions {
                            child_list: false,
                            attributes: true,
                            character_data: false,
                            subtree: true,
                            attribute_old_value: false,
                            character_data_old_value: false,
                            attribute_filter: Some(vec!["style".to_string()]),
                        },
                        transient: false,
                        source_nid: None,
                    }],
                    queue: Vec::new(),
                    signal_only: true,
                    dirty: false,
                },
            ));
            reg.recompute_flags();
        }

        assert!(mo_emit(
            &core,
            &dom,
            "attributes",
            div,
            &[],
            &[],
            Some("data-x"),
            None,
            None,
            None
        ));
        assert!(!mo_emit(
            &core,
            &dom,
            "attributes",
            div,
            &[],
            &[],
            Some("data-y"),
            None,
            None,
            None
        ));
        {
            let reg = core.mo_registry.borrow();
            assert!(reg.observers[0].1.dirty);
            assert!(reg.observers[0].1.queue.is_empty());
            assert!(!reg.observers[1].1.dirty);
        }
        assert!(mo_emit(
            &core,
            &dom,
            "attributes",
            div,
            &[],
            &[],
            Some("style"),
            None,
            None,
            None
        ));
        let drained = mo_flush_drain(&core);
        assert_eq!(
            drained,
            vec![
                DomMoBatch {
                    moid: 1,
                    signal_only: true,
                    records: Vec::new(),
                },
                DomMoBatch {
                    moid: 2,
                    signal_only: true,
                    records: Vec::new(),
                },
            ]
        );
        assert!(mo_flush_drain(&core).is_empty());
        assert!(mo_emit(
            &core,
            &dom,
            "childList",
            div,
            &[div],
            &[],
            None,
            None,
            None,
            None
        ));
        assert_eq!(
            mo_flush_drain(&core),
            vec![DomMoBatch {
                moid: 1,
                signal_only: true,
                records: Vec::new(),
            }]
        );
    }

    #[test]
    fn wave20b_mo_o1_kind_flags_gate_emit_and_reset_on_disconnect() {
        let core = DomCore::new();
        let dom = diting_dom::parse_html("<html><body><div id='a'></div></body></html>");
        let div = dom.query_selector("#a").unwrap().unwrap();

        // No observers -> all O(1) kind flags false, emit short-circuits cleanly.
        assert!(!mo_has_attribute_observer(&core));
        assert!(!mo_has_pending_records(&core));
        assert!(!mo_emit(
            &core,
            &dom,
            "attributes",
            div,
            &[],
            &[],
            Some("d"),
            None,
            None,
            None
        ));

        // Observe childList only -> `has_attr_mo` stays false, `has_child_mo` true.
        mo_observe(
            &core,
            10,
            div.raw(),
            DomMoObserve {
                child_list: true,
                attributes: false,
                character_data: false,
                subtree: false,
                attribute_old_value: false,
                character_data_old_value: false,
                attribute_filter: None,
                signal_only: false,
            },
        );
        assert!(!mo_has_attribute_observer(&core));
        assert!(!mo_emit(
            &core,
            &dom,
            "attributes",
            div,
            &[],
            &[],
            Some("d"),
            None,
            None,
            None
        ));
        assert!(mo_emit(
            &core,
            &dom,
            "childList",
            div,
            &[div],
            &[],
            None,
            None,
            None,
            None
        ));
        assert!(mo_has_pending_records(&core));
        assert!(!mo_take_records(&core, 10).is_empty());
        assert!(!mo_has_pending_records(&core));

        // Add attribute observer -> `has_attr_mo` flips true, disconnect flips false.
        mo_observe(
            &core,
            11,
            div.raw(),
            DomMoObserve {
                child_list: false,
                attributes: true,
                character_data: false,
                subtree: false,
                attribute_old_value: false,
                character_data_old_value: false,
                attribute_filter: None,
                signal_only: false,
            },
        );
        assert!(mo_has_attribute_observer(&core));
        assert!(mo_emit(
            &core,
            &dom,
            "attributes",
            div,
            &[],
            &[],
            Some("d"),
            None,
            None,
            None
        ));
        mo_disconnect(&core, 11);
        assert!(!mo_has_attribute_observer(&core));
        assert!(!mo_has_pending_records(&core));
        mo_disconnect(&core, 10);
        assert!(!core.mo_registry.borrow().has_child_mo);
    }

    #[test]
    fn wave25c_per_tree_scope_mo_isolates_iframes_shadow_roots_and_tracks_reparenting() {
        use diting_dom::diting_html5ever::local_name;

        let core = DomCore::new();
        let dom = diting_dom::parse_html("<html><body><div id='host'></div></body></html>");
        let doc = dom.document();
        let host = dom.query_selector("#host").unwrap().unwrap();

        // Build an iframe-like detached document root + child, and a ShadowRoot on `host`.
        let iframe_root = dom.new_plain_html_element(local_name!("html"), false);
        let iframe_div = dom.new_plain_html_element(local_name!("div"), false);
        dom.append_child(iframe_root, iframe_div);

        let sr = dom
            .attach_shadow_root(host, diting_dom::ShadowRootMode::Open)
            .unwrap();
        let sr_span = dom.new_plain_html_element(local_name!("span"), false);
        dom.append_child(sr, sr_span);

        // 1. MO observing outer `document` with `subtree: true`:
        //    - MUST match outer `document` and `host`.
        //    - MUST NOT match `iframe_root` / `iframe_div`.
        //    - MUST NOT match `sr` / `sr_span` (ShadowRoot boundary).
        mo_observe(
            &core,
            1,
            doc.raw(),
            DomMoObserve {
                child_list: true,
                attributes: true,
                character_data: false,
                subtree: true,
                attribute_old_value: false,
                character_data_old_value: false,
                attribute_filter: None,
                signal_only: false,
            },
        );
        {
            let rv = dom.read_view();
            assert_eq!(tree_scope_root(&rv, doc), doc);
            assert_eq!(tree_scope_root(&rv, host), doc);
            assert_eq!(tree_scope_root(&rv, iframe_div), iframe_root);
            assert_eq!(tree_scope_root(&rv, sr), sr);
            assert_eq!(tree_scope_root(&rv, sr_span), sr);

            assert!(mo_may_watch_tree_root(&core, &rv, doc));
            assert!(!mo_may_watch_tree_root(&core, &rv, iframe_root));
            assert!(!mo_may_watch_tree_root(&core, &rv, sr));

            assert!(mo_may_watch_node(&core, &rv, host, MoKindMask::ChildList));
            assert!(mo_may_watch_node(&core, &rv, host, MoKindMask::Attributes));
            assert!(!mo_may_watch_node(
                &core,
                &rv,
                host,
                MoKindMask::CharacterData
            ));
            assert!(!mo_may_watch_node(
                &core,
                &rv,
                iframe_div,
                MoKindMask::ChildList
            ));
            assert!(!mo_may_watch_node(
                &core,
                &rv,
                iframe_div,
                MoKindMask::Attributes
            ));
            assert!(!mo_may_watch_node(
                &core,
                &rv,
                sr_span,
                MoKindMask::ChildList
            ));
            assert!(!mo_may_watch_node(
                &core,
                &rv,
                sr_span,
                MoKindMask::Attributes
            ));
        }

        // 2. MO observing light-DOM `host` directly still does NOT leak into `sr`.
        mo_observe(
            &core,
            2,
            host.raw(),
            DomMoObserve {
                child_list: true,
                attributes: true,
                character_data: true,
                subtree: true,
                attribute_old_value: false,
                character_data_old_value: false,
                attribute_filter: None,
                signal_only: false,
            },
        );
        assert!(!mo_may_watch_node_in_dom(
            &core,
            &dom,
            sr_span,
            MoKindMask::ChildList
        ));
        assert!(!mo_may_watch_node_in_dom(
            &core,
            &dom,
            sr_span,
            MoKindMask::Attributes
        ));
        assert!(!mo_may_watch_node_in_dom(
            &core,
            &dom,
            sr_span,
            MoKindMask::CharacterData
        ));

        // 3. Reparenting an observed detached node into `sr` or `iframe_root`
        //    IMMEDIATELY enables matching inside the destination TreeScope!
        let detached = dom.new_plain_html_element(local_name!("section"), false);
        let detached_child = dom.new_plain_html_element(local_name!("p"), false);
        dom.append_child(detached, detached_child);
        mo_observe(
            &core,
            3,
            detached.raw(),
            DomMoObserve {
                child_list: true,
                attributes: false,
                character_data: false,
                subtree: true,
                attribute_old_value: false,
                character_data_old_value: false,
                attribute_filter: None,
                signal_only: false,
            },
        );
        assert!(!mo_may_watch_node_in_dom(
            &core,
            &dom,
            sr_span,
            MoKindMask::ChildList
        ));
        // Append `detached` into `sr`: now `detached` & `detached_child` live in `sr`!
        dom.append_child(sr, detached);
        assert!(mo_may_watch_node_in_dom(
            &core,
            &dom,
            detached,
            MoKindMask::ChildList
        ));
        assert!(mo_may_watch_node_in_dom(
            &core,
            &dom,
            detached_child,
            MoKindMask::ChildList
        ));
        assert!(mo_emit(
            &core,
            &dom,
            "childList",
            detached_child,
            &[detached_child],
            &[],
            None,
            None,
            None,
            None
        ));
        assert_eq!(mo_take_records(&core, 3).len(), 1);

        // Move `detached` to `iframe_root`: `sr` is clean again and `iframe_root` matches!
        dom.append_child(iframe_root, detached);
        assert!(!mo_may_watch_node_in_dom(
            &core,
            &dom,
            sr_span,
            MoKindMask::ChildList
        ));
        assert!(mo_may_watch_node_in_dom(
            &core,
            &dom,
            detached_child,
            MoKindMask::ChildList
        ));

        // 4. Transient observer: removing `detached_child` from `detached` registers
        //    a transient target on `detached_child`, which stays watched even when
        //    detached or moved back into `sr` until `mo_flush_drain` clears transients.
        dom.remove_child(detached_child);
        assert!(mo_emit(
            &core,
            &dom,
            "childList",
            detached,
            &[],
            &[detached_child],
            None,
            None,
            None,
            None
        ));
        dom.append_child(sr, detached_child);
        assert!(mo_may_watch_node_in_dom(
            &core,
            &dom,
            detached_child,
            MoKindMask::ChildList
        ));
        let _ = mo_flush_drain(&core);
        assert!(!mo_may_watch_node_in_dom(
            &core,
            &dom,
            detached_child,
            MoKindMask::ChildList
        ));
    }
}
