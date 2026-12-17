// dom_scan: the insertion/removal preorder scan family split out of dom_cmds
// (god-file ratchet, #75) — one payload per mutation carrying the bookkeeping
// families plus the ordered custom-element reaction records.

use diting_dom::{DomTree, NodeData, NodeId};

use super::state::CeNodeState;

/// Preorder scan of a freshly inserted subtree: the insertion pipeline's
/// whole bookkeeping surface in one payload. `c` is the shadow-including
/// connectivity verdict of the parent chain (the inserted node's own
/// connectivity after insertion); the family lists are preorder nids —
/// tree order, which is the order scripts must prepare in and iframes
/// register in. `n` carries elements bearing a non-empty id, or a non-empty
/// name on the tags either named-access registry cares about (superset of
/// both — tracking a non-bearer no-ops, missing one breaks window/doc
/// named resolution). `ce`/`dce` are not candidate lists but ordered
/// reaction records (`[nid, "u"|"c"|"d"]`): upgrade/connect in insertion
/// order, with a move's disconnect half materialized before it.
pub(crate) fn scan_insertion(
    dom: &DomTree,
    parent: NodeId,
    root: NodeId,
    moved_conn: bool,
    nd: &super::named_reg::NamedDelta,
    ce_states: &std::collections::HashMap<NodeId, CeNodeState>,
) -> ScanPayload {
    let conn = dom
        .shadow_including_root(parent)
        .is_some_and(|r| r == dom.document());
    scan_families(dom, root, conn, moved_conn, nd, ce_states)
}

/// Shadow-including document connectivity of a node — the pre-mutation
/// verdict the move semantics need: re-inserting an already-connected node
/// is a spec remove+insert pair, so its subtree's custom elements must
/// disconnect before they reconnect.
pub(crate) fn shadow_conn(dom: &DomTree, nid: NodeId) -> bool {
    dom.shadow_including_root(nid)
        .is_some_and(|r| r == dom.document())
}

/// Shadow-including preorder element candidates for custom-element
/// reactions. DOM defines the order as ordinary preorder except that an
/// element's shadow root is traversed immediately after the element itself
/// (therefore before its light children). The general-purpose `e` scan stays
/// light-tree-only for named access and animation bookkeeping; CE reactions
/// are the one consumer whose spec traversal crosses host edges.
pub(crate) fn shadow_including_elements(dom: &DomTree, root: NodeId) -> Vec<NodeId> {
    shadow_including_elements_filtered(dom, root, "")
}

/// Shadow-including preorder element traversal with an optional HTML-namespace
/// local-name filter:
/// - `""`: all elements (any namespace)
/// - `"*"`: HTML elements whose local name contains `'-'` (custom-element
///   candidates for `customElements.upgrade(root)`)
/// - any other non-empty string: HTML elements whose local name equals
///   `tag_filter` (for `customElements.define(name, ctor)`)
pub(crate) fn shadow_including_elements_filtered(
    dom: &DomTree,
    root: NodeId,
    tag_filter: &str,
) -> Vec<NodeId> {
    const HTML_NS: &str = "http://www.w3.org/1999/xhtml";
    let mut out = Vec::new();
    let mut stack = vec![root];
    let mut seen = std::collections::HashSet::new();
    while let Some(nid) = stack.pop() {
        if !seen.insert(nid) {
            continue;
        }
        let matches = dom
            .with_node(nid, |node| match &node.data {
                NodeData::Element { name, .. } => {
                    if tag_filter.is_empty() {
                        true
                    } else if tag_filter == "*" {
                        name.ns.as_str() == HTML_NS && name.local.contains('-')
                    } else {
                        name.ns.as_str() == HTML_NS && name.local.as_str() == tag_filter
                    }
                }
                _ => false,
            })
            .unwrap_or(false);
        if matches {
            out.push(nid);
        }
        // Push light children in reverse first, then shadow root on top so LIFO
        // pops shadow_root immediately before the first light child.
        let children = dom.children(nid);
        for &child in children.iter().rev() {
            stack.push(child);
        }
        if let Some(shadow_root) = dom.shadow_root(nid) {
            stack.push(shadow_root);
        }
    }
    out
}

fn ce_candidate(dom: &DomTree, nid: NodeId) -> bool {
    dom.with_node(nid, |node| match &node.data {
        NodeData::Element { name, .. } => name.local.contains('-'),
        _ => false,
    })
    .unwrap_or(false)
}

/// Insertion-side reaction sequence, already in the order JS must drain it.
/// `u` means upgrade (the constructor side effect stays in JS), `c` means an
/// already-upgraded element enters connectivity. A move is a remove+insert
/// pair: its connected state is treated as already-stripped here because the
/// `dce` disconnect half drains before these insertion reactions.
fn insertion_ce_reactions(
    dom: &DomTree,
    candidates: &[NodeId],
    conn: bool,
    moved_conn: bool,
    states: &std::collections::HashMap<NodeId, CeNodeState>,
) -> Vec<(i32, u8)> {
    let mut out = Vec::new();
    for &nid in candidates {
        if !ce_candidate(dom, nid) {
            continue;
        }
        let st = states.get(&nid).copied().unwrap_or_default();
        let upgraded = st.upgraded;
        let connected = st.connected;
        let effectively_connected = if moved_conn { false } else { connected };
        if !upgraded {
            out.push((nid.raw() as i32, 1));
        } else if conn && !effectively_connected {
            out.push((nid.raw() as i32, 2));
        }
    }
    out
}

fn removal_ce_reactions(
    dom: &DomTree,
    candidates: &[NodeId],
    states: &std::collections::HashMap<NodeId, CeNodeState>,
) -> Vec<(i32, u8)> {
    let mut out = Vec::new();
    for &nid in candidates {
        if !ce_candidate(dom, nid) {
            continue;
        }
        let st = states.get(&nid).copied().unwrap_or_default();
        if st.upgraded && st.connected {
            out.push((nid.raw() as i32, 3));
        }
    }
    out
}

/// Shared family walk behind the insertion/standalone scans. The bearer
/// predicate (any non-empty id, or a non-empty name on the union of both
/// registries' tags) is a superset of what either named-access registry can
/// consume — tracking a non-bearer no-ops, missing one breaks resolution.
/// The structured scan payload — the binary/typed boundary shape. nid
/// lists are bare; ce reactions carry a tag code (1=upgrade, 2=connect,
/// 3=disconnect); nd is the only string section (touched names).
#[derive(Default)]
pub(crate) struct ScanPayload {
    pub conn: bool,
    pub moved_conn: bool,
    pub mo: bool,
    pub s: Vec<i32>,
    pub l: Vec<i32>,
    pub y: Vec<i32>,
    pub f: Vec<i32>,
    pub e: Vec<i32>,
    /// Every nid preorder (removal scans only) — the wrapper-demotion pass
    /// needs text/comment nodes too, not just elements (刀17).
    pub a: Vec<i32>,
    pub ce: Vec<(i32, u8)>,
    pub dce: Vec<i32>,
    pub nd: Vec<String>,
    pub sc: Vec<i32>,
    /// Parent of the mutation is `<select>` or `<optgroup>` (bit 0x800).
    pub select_parent: bool,
    /// Mutated node/subtree includes a `<base>` element (bit 0x1000).
    pub has_base: bool,
    /// Removed subtree includes a `<dialog>` element (bit 0x2000).
    pub has_dialog: bool,
    /// Removed subtree includes a `<link>` element (bit 0x4000).
    pub has_link: bool,
    /// Mutated subtree includes a `<details>` element (bit 0x8000).
    pub has_details: bool,
    /// Connected insertion occurred while document CSP is active (bit 0x10000).
    pub has_csp: bool,
}

pub(crate) type SlotSnapshot = Vec<(NodeId, Vec<(NodeId, Vec<NodeId>)>)>;

pub(crate) fn snapshot_affected_shadow_slots(dom: &DomTree, nodes: &[NodeId]) -> SlotSnapshot {
    if !dom.read_view().has_shadow_roots() {
        return Vec::new();
    }
    let mut roots: Vec<NodeId> = Vec::new();
    for &n in nodes {
        if let Some(sr) = dom.shadow_root(n) {
            if !roots.contains(&sr) {
                roots.push(sr);
            }
        }
        if let Some(sr) = dom.containing_shadow_root(n) {
            if !roots.contains(&sr) {
                roots.push(sr);
            }
        }
    }
    roots
        .into_iter()
        .map(|sr| {
            let slots = dom
                .slots_in_shadow_root(sr)
                .into_iter()
                .map(|s| (s, dom.assigned_nodes(s).unwrap_or_default()))
                .collect();
            (sr, slots)
        })
        .collect()
}

pub(crate) fn diff_shadow_slots(
    dom: &DomTree,
    before: SlotSnapshot,
    post_nodes: &[NodeId],
) -> Vec<i32> {
    if before.is_empty() && !dom.read_view().has_shadow_roots() {
        return Vec::new();
    }
    let mut all_roots = before;
    for &n in post_nodes {
        for sr in [dom.shadow_root(n), dom.containing_shadow_root(n)]
            .into_iter()
            .flatten()
        {
            if !all_roots.iter().any(|(r, _)| *r == sr) {
                all_roots.push((sr, Vec::new()));
            }
        }
    }
    let mut signaled: Vec<i32> = Vec::new();
    for (sr, prev_slots) in all_roots {
        let cur_slots = dom.slots_in_shadow_root(sr);
        let cur_with_nodes: Vec<(NodeId, Vec<NodeId>)> = cur_slots
            .iter()
            .map(|&s| (s, dom.assigned_nodes(s).unwrap_or_default()))
            .collect();
        // WHATWG DOM §4.2.2.3: when a slotable's `slot` attribute changes from
        // an old slot to a new slot, signal the old slot (which lost a node)
        // before the new slot (which gained a node).
        for (s, now) in &cur_with_nodes {
            let lost = prev_slots
                .iter()
                .find(|(ps, _)| *ps == *s)
                .is_some_and(|(_, prev)| prev.iter().any(|n| !now.contains(n)));
            let raw = s.raw() as i32;
            if lost && !signaled.contains(&raw) {
                signaled.push(raw);
            }
        }
        for (s, now) in &cur_with_nodes {
            let changed = match prev_slots.iter().find(|(ps, _)| *ps == *s) {
                Some((_, prev)) => prev != now,
                None => !now.is_empty(),
            };
            let raw = s.raw() as i32;
            if changed && !signaled.contains(&raw) {
                signaled.push(raw);
            }
        }
        for (ps, prev) in prev_slots {
            if !cur_slots.contains(&ps) && !prev.is_empty() {
                let raw = ps.raw() as i32;
                if !signaled.contains(&raw) {
                    signaled.push(raw);
                }
            }
        }
    }
    signaled
}

pub(crate) fn scan_families(
    dom: &DomTree,
    root: NodeId,
    conn: bool,
    moved_conn: bool,
    nd: &super::named_reg::NamedDelta,
    ce_states: &std::collections::HashMap<NodeId, CeNodeState>,
) -> ScanPayload {
    let mut scripts: Vec<i32> = Vec::new();
    let mut links: Vec<i32> = Vec::new();
    let mut styles: Vec<i32> = Vec::new();
    let mut iframes: Vec<i32> = Vec::new();
    // Lazy cursor (刀5): the eager descendants() Vec this replaces allocated
    // the whole subtree plus a scratch Vec per node — thousands of
    // allocations per large insertion for a walk that consumes every node
    // anyway. Order is the proven-identical preorder.
    let mut all: Vec<i32> = Vec::new();
    let mut has_base = false;
    let mut has_details = false;
    for nid in std::iter::once(root).chain(dom.descendants_iter(root)) {
        dom.with_node(nid, |node| {
            all.push(nid.raw() as i32);
            let NodeData::Element { name, .. } = &node.data else {
                return;
            };
            // The named-bearer quadruples and the preorder element list this
            // walk used to serialize are dead payload: the named registry
            // lives in Rust (Phase 1) and every insertion-side consumer of
            // `e` retired with the reaction/mutation migrations — the removal
            // scan carries its own list for the cancellation passes. Their
            // per-node attr loop and json allocation were the scan's largest
            // marshaling cost, paid per insertion for nobody.
            match name.local.as_str() {
                "script" => scripts.push(nid.raw() as i32),
                "link" => links.push(nid.raw() as i32),
                "style" => styles.push(nid.raw() as i32),
                "iframe" | "frame" => iframes.push(nid.raw() as i32),
                "base" => has_base = true,
                "details" => has_details = true,
                _ => {}
            }
        });
    }
    let ce_candidates = shadow_including_elements(dom, root);
    let ce = insertion_ce_reactions(dom, &ce_candidates, conn, moved_conn, ce_states);
    // dce tags are constant disconnect — strip to bare nids for the wire.
    let dce = if moved_conn {
        removal_ce_reactions(dom, &ce_candidates, ce_states)
            .into_iter()
            .map(|(nid, _)| nid)
            .collect()
    } else {
        Vec::new()
    };
    ScanPayload {
        conn,
        moved_conn,
        mo: false,
        s: scripts,
        l: links,
        y: styles,
        f: iframes,
        e: Vec::new(),
        a: all,
        ce,
        dce,
        nd: nd.touched.clone(),
        sc: Vec::new(),
        select_parent: false,
        has_base,
        has_dialog: false,
        has_link: false,
        has_details,
        has_csp: false,
    }
}

/// Removal-side scan: the same bearer superset but with raw attr values
/// attached (`[nid, tag, id, name]`), so the untrack side reproduces exactly
/// the registry names the track side computed. `e` is every element nid
/// preorder for the animation/transition cancellation passes; `ce` is the
/// ordered custom-element disconnect reaction list.
pub(crate) fn scan_removal(
    dom: &DomTree,
    root: NodeId,
    nd: &super::named_reg::NamedDelta,
    ce_states: &std::collections::HashMap<NodeId, CeNodeState>,
) -> ScanPayload {
    let mut elements: Vec<i32> = Vec::new();
    let mut all: Vec<i32> = Vec::new();
    let mut has_base = false;
    let mut has_dialog = false;
    let mut has_link = false;
    let mut has_details = false;
    for nid in std::iter::once(root).chain(dom.descendants_iter(root)) {
        let Some(node) = dom.get_node(nid) else {
            continue;
        };
        all.push(nid.raw() as i32);
        let NodeData::Element { name, .. } = &node.data else {
            continue;
        };
        match name.local.as_str() {
            "base" => has_base = true,
            "dialog" => has_dialog = true,
            "link" => has_link = true,
            "details" => has_details = true,
            _ => {}
        }
        // `e` is live (the cancellation passes iterate it); the named
        // quadruples that used to ride alongside were dead — the registry
        // untrack is Rust-internal since Phase 1.
        elements.push(nid.raw() as i32);
    }
    let ce_candidates = shadow_including_elements(dom, root);
    ScanPayload {
        ce: removal_ce_reactions(dom, &ce_candidates, ce_states),
        e: elements,
        a: all,
        nd: nd.touched.clone(),
        has_base,
        has_dialog,
        has_link,
        has_details,
        ..ScanPayload::default()
    }
}
