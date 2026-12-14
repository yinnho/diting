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
use diting_ops::diting_op;
use diting_runtime::state::OpState;

use super::SharedState;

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

fn parse_csv_nids(csv: &str) -> Vec<NodeId> {
    csv.split(',')
        .filter_map(|p| p.trim().parse::<u32>().ok())
        .map(NodeId::new)
        .collect()
}

fn record_json(r: &MoRecord) -> String {
    let added: Vec<u32> = r.added.iter().map(|n| n.raw()).collect();
    let removed: Vec<u32> = r.removed.iter().map(|n| n.raw()).collect();
    serde_json::to_string(&serde_json::json!({
        "seq": r.seq,
        "type": r.kind,
        "target": r.target.raw(),
        "added": added,
        "removed": removed,
        "attr": r.attr_name,
        "ns": r.attr_ns,
        "old": r.eff_old,
        "prev": r.prev.map(|n| n.raw()),
        "next": r.next.map(|n| n.raw()),
    }))
    .unwrap_or_else(|_| "null".into())
}

#[diting_op]
pub(super) fn op_mo_new(state: &OpState) -> i32 {
    let shared = state.borrow::<SharedState>().clone();
    let st = shared.borrow();
    let reg = st.mo_registry.borrow();
    let id = reg.next_id.get();
    reg.next_id.set(id + 1);
    id as i32
}

/// Args after the target are the normalized options; `filter` is a csv of
/// attribute local names (empty = no filter). Returns the live registration
/// count so JS can mirror it as a fast-path gate cache (never read for
/// semantics — Rust is the only matcher).
const MAX_MO_OBSERVERS: usize = 2048;
const MAX_MO_TARGETS_PER_OBSERVER: usize = 4096;
const MAX_MO_QUEUE_PER_OBSERVER: usize = 16_384;
const MAX_MO_FILTER_LEN: usize = 512;

#[diting_op]
#[allow(clippy::too_many_arguments)]
pub(super) fn op_mo_observe(
    state: &OpState,
    moid: u32,
    target: u32,
    child_list: bool,
    attributes: bool,
    character_data: bool,
    subtree: bool,
    attr_old: bool,
    cd_old: bool,
    #[string] filter: String,
) -> i32 {
    let shared = state.borrow::<SharedState>().clone();
    let st = shared.borrow();
    let mut reg = st.mo_registry.borrow_mut();
    let attribute_filter = if let Some(rest) = filter.strip_prefix('\x01') {
        if rest.is_empty() {
            Some(Vec::new())
        } else {
            Some(
                rest.split('\0')
                    .take(MAX_MO_FILTER_LEN)
                    .map(|s| s.to_string())
                    .collect(),
            )
        }
    } else if filter.is_empty() {
        None
    } else {
        Some(
            filter
                .split(',')
                .take(MAX_MO_FILTER_LEN)
                .map(|s| s.to_string())
                .collect(),
        )
    };
    let options = MoOptions {
        child_list,
        attributes,
        character_data,
        subtree,
        attribute_old_value: attr_old,
        character_data_old_value: cd_old,
        attribute_filter,
    };
    let entry = reg
        .observers
        .iter_mut()
        .find(|(id, _)| *id == moid)
        .map(|(_, o)| o);
    let obs = match entry {
        Some(o) => o,
        None => {
            if reg.observers.len() >= MAX_MO_OBSERVERS {
                return reg.observers.len() as i32;
            }
            reg.observers.push((
                moid,
                MoObserver {
                    targets: Vec::new(),
                    queue: Vec::new(),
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
    reg.observers.len() as i32
}

/// Drops registration AND queued records (Chrome empties the queue on
/// disconnect: takeRecords returns [] and no late callback fires).
#[diting_op]
pub(super) fn op_mo_disconnect(state: &OpState, moid: u32) -> i32 {
    let shared = state.borrow::<SharedState>().clone();
    let st = shared.borrow();
    let mut reg = st.mo_registry.borrow_mut();
    reg.observers.retain(|(id, _)| *id != moid);
    reg.observers.len() as i32
}

/// One mutation, matched and queued for every interested observer in one
/// crossing. Returns whether anyone matched (the JS bridge arms the
/// microtask flush only then).
#[diting_op]
#[allow(clippy::too_many_arguments)]
pub(super) fn op_mo_notify(
    state: &OpState,
    #[string] kind: String,
    target: u32,
    #[string] added: String,
    #[string] removed: String,
    #[string] attr_name: String,
    has_old: bool,
    #[string] old_value: String,
    prev: i32,
    next: i32,
) -> bool {
    let shared = state.borrow::<SharedState>().clone();
    let st = shared.borrow();
    let target = NodeId::new(target);
    let added = parse_csv_nids(&added);
    let removed = parse_csv_nids(&removed);
    let old = if has_old { Some(old_value) } else { None };
    let prev = (prev > 0).then(|| NodeId::new(prev as u32));
    let next = (next > 0).then(|| NodeId::new(next as u32));
    let kind_static: &'static str = match kind.as_str() {
        "attributes" => "attributes",
        "characterData" => "characterData",
        _ => "childList",
    };
    let Some(dom) = st.dom.as_ref() else {
        return false;
    };
    mo_emit(
        &st,
        dom,
        kind_static,
        target,
        &added,
        &removed,
        if attr_name.is_empty() {
            None
        } else {
            Some(&attr_name)
        },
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
    let mut reg = st.mo_registry.borrow_mut();
    if reg.observers.is_empty() {
        return false;
    }
    let norm_ns = attr_ns.filter(|s| !s.is_empty());
    let mut chain: Option<Vec<NodeId>> = None;
    let mut matched_any = false;
    let seq = reg.seq.get();
    for (_, obs) in reg.observers.iter_mut() {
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
            if kind_static == "childList" && !removed.is_empty() && t.options.subtree {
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
            if obs.queue.len() < MAX_MO_QUEUE_PER_OBSERVER {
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

/// The microtask checkpoint drain: every observer's queue in registration
/// order, as one JSON payload. JS builds the record objects (wrappers are
/// author-facing) and invokes the callbacks.
#[diting_op]
#[string]
pub(super) fn op_mo_flush_drain(state: &OpState) -> String {
    let shared = state.borrow::<SharedState>().clone();
    let st = shared.borrow();
    let mut reg = st.mo_registry.borrow_mut();
    let mut out = String::from("[");
    let mut first = true;
    for (id, obs) in reg.observers.iter_mut() {
        obs.targets.retain(|t| !t.transient);
        if obs.queue.is_empty() {
            continue;
        }
        let records = std::mem::take(&mut obs.queue);
        if !first {
            out.push(',');
        }
        first = false;
        out.push_str(&format!(
            "{{\"m\":{},\"r\":[{}]}}",
            id,
            records
                .iter()
                .map(record_json)
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    out.push(']');
    out
}

/// takeRecords: synchronous drain of one observer's queue.
#[diting_op]
#[string]
pub(super) fn op_mo_take_records(state: &OpState, moid: u32) -> String {
    let shared = state.borrow::<SharedState>().clone();
    let st = shared.borrow();
    let mut reg = st.mo_registry.borrow_mut();
    let Some((_, obs)) = reg.observers.iter_mut().find(|(id, _)| *id == moid) else {
        return "[]".into();
    };
    let records = std::mem::take(&mut obs.queue);
    format!(
        "[{}]",
        records
            .iter()
            .map(record_json)
            .collect::<Vec<_>>()
            .join(",")
    )
}
