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
        }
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
    core.has_mo.set(!reg.observers.is_empty());
    reg.observers.len() as i32
}

pub(crate) fn mo_disconnect(core: &DomCore, moid: u32) -> i32 {
    let mut reg = core.mo_registry.borrow_mut();
    reg.observers.retain(|(id, _)| *id != moid);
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

/// O(1) check whether any active `MutationObserver` in `core` watches
/// `"attributes"` mutations (allowing same-value `setAttribute` no-ops even
/// when a `childList`-only observer is registered).
#[inline]
pub(crate) fn mo_has_attribute_observer(core: &DomCore) -> bool {
    if !core.has_mo.get() {
        return false;
    }
    let reg = core.mo_registry.borrow();
    reg.observers.iter().any(|(_, obs)| {
        !(obs.signal_only && obs.dirty) && obs.targets.iter().any(|t| t.options.attributes)
    })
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
    let mut reg = core.mo_registry.borrow_mut();
    if reg.observers.is_empty() {
        return false;
    }
    let norm_ns = attr_ns.filter(|s| !s.is_empty());
    let is_child_list = kind_static == "childList";
    let is_attrs = kind_static == "attributes";
    let mut chain_ready = false;
    let mut chain_stack = [target; 64];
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
                            chain_stack[chain_len] = p;
                            chain_len += 1;
                        } else {
                            chain_overflow.get_or_insert_with(Vec::new).push(p);
                        }
                        total += 1;
                        cur = rv.get(p).and_then(|n| n.parent);
                    }
                }
                chain_stack[..chain_len].contains(&t.nid)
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
    out
}

pub(crate) fn mo_has_pending_records(core: &DomCore) -> bool {
    if !core.has_mo.get() {
        return false;
    }
    let Ok(reg) = core.mo_registry.try_borrow() else {
        return true;
    };
    reg.observers.iter().any(|(_, obs)| !obs.queue.is_empty())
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
        return Vec::new();
    }
    std::mem::take(&mut obs.queue)
        .into_iter()
        .map(into_dom_record)
        .collect()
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
}
