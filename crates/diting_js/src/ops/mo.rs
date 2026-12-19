//! MutationObserver engine semantics in Rust: the observer registry
//! (registration order is delivery order), per-observer optioned matching
//! (type gating, attributeFilter, subtree chain walk — native tree side),
//! and the record queues. What stays in JS is the author-facing face only:
//! the MutationObserver class object, record object construction (wrappers),
//! and callback invocation at the microtask checkpoint.
//!
//! Chrome truths the shapes below pin: re-observing one target replaces its
//! options (never stacks); disconnect drops both registration and queued
//! records; observers whose effective oldValue gating agrees share one
//! record instance (the JS drain dedups on (seq, effold)); a mutation
//! matching several of one observer's targets delivers ONE record.

use std::cell::Cell;

use diting_dom::NodeId;
use diting_runtime::dom_host::{DomMoBatch, DomMoObserve, DomMoRecord};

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
}

/// One queued mutation as one observer sees it: the mutation facts plus
/// this observer's effective oldValue. `seq` orders mutations within a
/// drain batch and keys cross-observer record sharing in JS.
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

pub(crate) struct MoRegistry {
    /// Registration order — the spec's delivery order at the checkpoint.
    pub(crate) observers: Vec<(u32, MoObserver)>,
    next_id: Cell<u32>,
    seq: Cell<u64>,
}

impl MoRegistry {
    pub(crate) fn new() -> Self {
        Self {
            observers: Vec::new(),
            next_id: Cell::new(1),
            seq: Cell::new(1),
        }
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

pub(super) fn mo_new(st: &super::JsState) -> i32 {
    let reg = st.mo_registry.borrow();
    let id = reg.next_id.get();
    reg.next_id.set(id + 1);
    id as i32
}

/// Registers (or updates) one target on an observer and returns the live
/// observer count so JS can mirror it as a fast-path gate cache (never read
/// for semantics — Rust is the only matcher).
const MAX_MO_OBSERVERS: usize = 2048;
const MAX_MO_TARGETS_PER_OBSERVER: usize = 4096;
const MAX_MO_QUEUE_PER_OBSERVER: usize = 16_384;
const MAX_MO_FILTER_LEN: usize = 512;

pub(super) fn mo_observe(st: &super::JsState, moid: u32, target: u32, opts: DomMoObserve) -> i32 {
    let mut reg = st.mo_registry.borrow_mut();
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
    obs.targets.retain(|t| t.nid != nid);
    if obs.targets.len() < MAX_MO_TARGETS_PER_OBSERVER {
        obs.targets.push(MoTarget {
            nid,
            options,
            transient: false,
        });
    }
    st.has_mo.set(!reg.observers.is_empty());
    reg.observers.len() as i32
}

/// Drops registration AND queued records (Chrome empties the queue on
/// disconnect: takeRecords returns [] and no late callback fires).
pub(super) fn mo_disconnect(st: &super::JsState, moid: u32) -> i32 {
    let mut reg = st.mo_registry.borrow_mut();
    reg.observers.retain(|(id, _)| *id != moid);
    st.has_mo.set(!reg.observers.is_empty());
    reg.observers.len() as i32
}

/// One mutation, matched and queued for every interested observer directly
/// from typed Rust slices (zero CSV serialization / `_OPS` overhead).
#[allow(clippy::too_many_arguments)]
pub(super) fn mo_notify(
    st: &super::JsState,
    kind: &str,
    target: u32,
    added: &[i32],
    removed: &[i32],
    attr_name: Option<&str>,
    old_value: Option<&str>,
    prev: i32,
    next: i32,
) -> bool {
    let Some(dom) = st.dom.as_ref() else {
        return false;
    };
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
        st,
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

/// The matching/queueing core, shared by the op crossing above (composite
/// mutations the JS orchestrates — fragment inserts, whole-list swaps) and
/// by the mutation ops themselves (ops/dom_cmds.rs), which emit inline in
/// the same crossing as the tree change. `old` is the pre-mutation value
/// the mutation site captured; the per-observer oldValue gating decides
/// which queues actually carry it. Returns whether anyone matched — the
/// caller's microtask-arming decision.
#[allow(clippy::too_many_arguments)]
pub(crate) fn mo_emit(
    st: &super::JsState,
    dom: &diting_dom::DomTree,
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
        st,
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
    st: &super::JsState,
    dom: &diting_dom::DomTree,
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
    if !st.has_mo.get() {
        return false;
    }
    let mut reg = st.mo_registry.borrow_mut();
    if reg.observers.is_empty() {
        return false;
    }
    let norm_ns = attr_ns.filter(|s| !s.is_empty());
    let mut chain: Option<Vec<NodeId>> = None;
    let mut matched_any = false;
    let seq = reg.seq.get();
    for (_, obs) in reg.observers.iter_mut() {
        if obs.signal_only && obs.dirty {
            continue;
        }
        let mut matched_obs = false;
        let mut wants_old = false;
        let mut new_transients: Vec<MoTarget> = Vec::new();
        for t in &obs.targets {
            let direct = t.nid == target;
            let in_subtree = if !direct && t.options.subtree {
                if chain.is_none() {
                    let mut v = Vec::new();
                    let max_anc = dom.node_slot_count().saturating_add(1);
                    let mut cur = dom.get_node(target).and_then(|n| n.parent);
                    while let Some(p) = cur {
                        if v.len() >= max_anc {
                            break;
                        }
                        v.push(p);
                        cur = dom.get_node(p).and_then(|n| n.parent);
                    }
                    chain = Some(v);
                }
                chain.as_ref().unwrap().contains(&t.nid)
            } else {
                false
            };
            if !direct && !in_subtree {
                continue;
            }
            if !obs.signal_only
                && kind_static == "childList"
                && !removed.is_empty()
                && t.options.subtree
            {
                for &rem in removed {
                    if !obs.targets.iter().any(|et| et.nid == rem)
                        && !new_transients.iter().any(|nt| nt.nid == rem)
                    {
                        new_transients.push(MoTarget {
                            nid: rem,
                            options: t.options.clone(),
                            transient: true,
                        });
                    }
                }
            }
            let wants = match kind_static {
                "attributes" => {
                    t.options.attributes
                        && match (&t.options.attribute_filter, attr_name) {
                            (Some(f), Some(a)) => norm_ns.is_none() && f.iter().any(|x| x == a),
                            (Some(_), None) => false,
                            (None, _) => true,
                        }
                }
                "characterData" => t.options.character_data,
                _ => t.options.child_list,
            };
            if !wants {
                continue;
            }
            matched_obs = true;
            if obs.signal_only {
                break;
            }
            match kind_static {
                "attributes" if t.options.attribute_old_value => wants_old = true,
                "characterData" if t.options.character_data_old_value => wants_old = true,
                _ => {}
            }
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
    matched_any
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

/// The microtask checkpoint drain: every observer's queue in registration
/// order as plain Rust DTOs (zero JSON serialization).
pub(super) fn mo_flush_drain(st: &super::JsState) -> Vec<DomMoBatch> {
    let mut reg = st.mo_registry.borrow_mut();
    flush_drain_reg(&mut reg)
}

/// Compact layout/scroll/viewport stamp for internal IO/RO recheck gating.
/// Empty when layout is burst-borrowed or screenshot layout state is absent
/// (callers treat empty as "always re-evaluate").
pub(super) fn observer_geom_stamp(st: &super::JsState) -> String {
    #[cfg(feature = "screenshot")]
    {
        st.geom_stamp_observed.set(true);
        if st.layout_burst_borrowed.get() {
            return String::new();
        }
        let (le, sg) = st
            .dom
            .as_ref()
            .map(|d| (d.layout_epoch(), d.scroll_gen()))
            .unwrap_or((0, 0));
        let lr = st.layout_rev.get();
        let (sx, sy) = st.scroll_offset;
        let (vw, vh) = st.viewport;
        format!(
            "{le}:{lr}:{sg}:{}:{}:{}:{}",
            sx.to_bits(),
            sy.to_bits(),
            vw.to_bits(),
            vh.to_bits()
        )
    }
    #[cfg(not(feature = "screenshot"))]
    {
        let _ = st;
        String::new()
    }
}

/// takeRecords: synchronous drain of one observer's queue as plain Rust DTOs.
pub(super) fn mo_take_records(st: &super::JsState, moid: u32) -> Vec<DomMoRecord> {
    let mut reg = st.mo_registry.borrow_mut();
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
        let gs = super::super::JsState::new();

        {
            let mut reg = gs.mo_registry.borrow_mut();
            gs.has_mo.set(true);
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
                    }],
                    queue: Vec::new(),
                    signal_only: true,
                    dirty: false,
                },
            ));
        }

        // First matching mutation sets signal-only #1 dirty (but not #2 because filter is "style").
        assert!(mo_emit(
            &gs,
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
        // Second identical mutation: #1 is already dirty and #2 doesn't match -> returns false (skips arming!).
        assert!(!mo_emit(
            &gs,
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
            let reg = gs.mo_registry.borrow();
            assert!(reg.observers[0].1.dirty);
            assert!(reg.observers[0].1.queue.is_empty());
            assert!(!reg.observers[1].1.dirty);
        }
        // Matching style mutation dirties #2 without allocating records.
        assert!(mo_emit(
            &gs,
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
        let drained = {
            let mut reg = gs.mo_registry.borrow_mut();
            flush_drain_reg(&mut reg)
        };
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
        // Draining resets dirty flags so another drain is empty, and a fresh mutation fires again.
        let drained2 = {
            let mut reg = gs.mo_registry.borrow_mut();
            flush_drain_reg(&mut reg)
        };
        assert!(drained2.is_empty());
        assert!(mo_emit(
            &gs,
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
        let drained3 = {
            let mut reg = gs.mo_registry.borrow_mut();
            flush_drain_reg(&mut reg)
        };
        assert_eq!(
            drained3,
            vec![DomMoBatch {
                moid: 1,
                signal_only: true,
                records: Vec::new(),
            }]
        );
    }

    #[cfg(feature = "screenshot")]
    #[test]
    fn observer_geom_stamp_tracks_layout_paint_scroll_and_burst() {
        let dom = diting_dom::parse_html("<html><body><div id='a'></div></body></html>");
        let div = dom.query_selector("#a").unwrap().unwrap();
        let mut gs = super::super::JsState::new();
        gs.dom = Some(dom);

        let s0 = observer_geom_stamp(&gs);
        assert!(!s0.is_empty());

        // Detached node creation does not change layout_epoch / layout_rev / scroll_gen.
        let detached = gs
            .dom
            .as_ref()
            .unwrap()
            .new_node(diting_dom::NodeData::Text {
                contents: "x".into(),
            });
        assert_eq!(observer_geom_stamp(&gs), s0);

        // Connected insertion bumps layout_epoch -> stamp changes.
        gs.dom.as_ref().unwrap().append_child(div, detached);
        let s1 = observer_geom_stamp(&gs);
        assert_ne!(s1, s0);

        // Paint-only / layout invalidation bumps layout_rev -> stamp changes.
        gs.drop_paint_only();
        let s2 = observer_geom_stamp(&gs);
        assert_ne!(s2, s1);

        // Element scroll bumps scroll_gen -> stamp changes.
        gs.dom.as_ref().unwrap().set_node_scroll(div, 0.0, 42.0);
        let s3 = observer_geom_stamp(&gs);
        assert_ne!(s3, s2);

        // Burst-borrowed layout returns empty stamp (disables skip).
        gs.layout_burst_borrowed.set(true);
        assert!(observer_geom_stamp(&gs).is_empty());
    }
}
