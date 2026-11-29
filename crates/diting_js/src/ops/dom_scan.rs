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
    mv: Option<serde_json::Value>,
) -> String {
    let conn = dom
        .shadow_including_root(parent)
        .map(|r| {
            dom.with_node(r, |n| matches!(n.data, NodeData::Document))
                .unwrap_or(false)
        })
        .unwrap_or(false);
    scan_families(dom, root, conn, moved_conn, nd, ce_states, mv)
}

/// Shadow-including document connectivity of a node — the pre-mutation
/// verdict the move semantics need: re-inserting an already-connected node
/// is a spec remove+insert pair, so its subtree's custom elements must
/// disconnect before they reconnect.
pub(crate) fn shadow_conn(dom: &DomTree, nid: NodeId) -> bool {
    dom.shadow_including_root(nid)
        .map(|r| {
            dom.with_node(r, |n| matches!(n.data, NodeData::Document))
                .unwrap_or(false)
        })
        .unwrap_or(false)
}

/// Shadow-including preorder element candidates for custom-element
/// reactions. DOM defines the order as ordinary preorder except that an
/// element's shadow root is traversed immediately after the element itself
/// (therefore before its light children). The general-purpose `e` scan stays
/// light-tree-only for named access and animation bookkeeping; CE reactions
/// are the one consumer whose spec traversal crosses host edges.
fn shadow_including_elements(dom: &DomTree, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    let mut seen = std::collections::HashSet::new();
    while let Some(nid) = stack.pop() {
        if !seen.insert(nid) {
            continue;
        }
        if dom
            .get_node(nid)
            .is_some_and(|node| matches!(node.data, NodeData::Element { .. }))
        {
            out.push(nid);
        }
        let mut next = Vec::new();
        if let Some(shadow_root) = dom.shadow_root(nid) {
            next.push(shadow_root);
        }
        next.extend(dom.children(nid));
        for child in next.into_iter().rev() {
            stack.push(child);
        }
    }
    out
}

fn ce_candidate(dom: &DomTree, nid: NodeId) -> bool {
    dom.get_node(nid).is_some_and(|node| match &node.data {
        NodeData::Element { name, .. } => name.local.contains('-'),
        _ => false,
    })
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
) -> Vec<serde_json::Value> {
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
            out.push(serde_json::json!([nid.index() as i32, "u"]));
        } else if conn && !effectively_connected {
            out.push(serde_json::json!([nid.index() as i32, "c"]));
        }
    }
    out
}

fn removal_ce_reactions(
    dom: &DomTree,
    candidates: &[NodeId],
    states: &std::collections::HashMap<NodeId, CeNodeState>,
) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    for &nid in candidates {
        if !ce_candidate(dom, nid) {
            continue;
        }
        let st = states.get(&nid).copied().unwrap_or_default();
        if st.upgraded && st.connected {
            out.push(serde_json::json!([nid.index() as i32, "d"]));
        }
    }
    out
}

/// Shared family walk behind the insertion/standalone scans. The bearer
/// predicate (any non-empty id, or a non-empty name on the union of both
/// registries' tags) is a superset of what either named-access registry can
/// consume — tracking a non-bearer no-ops, missing one breaks resolution.
pub(crate) fn scan_families(
    dom: &DomTree,
    root: NodeId,
    conn: bool,
    moved_conn: bool,
    nd: &super::named_reg::NamedDelta,
    ce_states: &std::collections::HashMap<NodeId, CeNodeState>,
    mv: Option<serde_json::Value>,
) -> String {
    let mut scripts: Vec<i32> = Vec::new();
    let mut links: Vec<i32> = Vec::new();
    let mut styles: Vec<i32> = Vec::new();
    let mut iframes: Vec<i32> = Vec::new();
    let mut named: Vec<serde_json::Value> = Vec::new();
    let mut elements: Vec<i32> = Vec::new();
    let mut walk = vec![root];
    walk.extend(dom.descendants(root));
    for nid in walk {
        let Some(node) = dom.get_node(nid) else {
            continue;
        };
        let NodeData::Element { name, attrs, .. } = &node.data else {
            continue;
        };
        elements.push(nid.index() as i32);
        let tag = name.local.as_str();
        match tag {
            "script" => scripts.push(nid.index() as i32),
            "link" => links.push(nid.index() as i32),
            "style" => styles.push(nid.index() as i32),
            "iframe" => iframes.push(nid.index() as i32),
            _ => {}
        }
        let mut id_val = "";
        let mut name_val = "";
        let mut has_id = false;
        let mut has_name = false;
        for a in attrs.iter() {
            match a.name.local.as_str() {
                "id" if !a.value.is_empty() => {
                    has_id = true;
                    id_val = a.value.as_str();
                }
                "name" if !a.value.is_empty() => {
                    has_name = true;
                    name_val = a.value.as_str();
                }
                _ => {}
            }
        }
        let bearer = has_id
            || (has_name
                && matches!(
                    tag,
                    "form" | "iframe" | "embed" | "object" | "img" | "applet"
                ));
        if bearer {
            // Same quadruple shape the removal scan emits — one bearer
            // representation across every scan consumer.
            named.push(serde_json::json!([
                nid.index() as i32,
                tag,
                id_val,
                name_val
            ]));
        }
    }
    let ce_candidates = shadow_including_elements(dom, root);
    let ce = insertion_ce_reactions(dom, &ce_candidates, conn, moved_conn, ce_states);
    let dce = if moved_conn {
        removal_ce_reactions(dom, &ce_candidates, ce_states)
    } else {
        Vec::new()
    };
    serde_json::to_string(&serde_json::json!({
        "c": conn,
        "s": scripts,
        "l": links,
        "y": styles,
        "f": iframes,
        "n": named,
        "e": elements,
        "ce": ce,
        "dce": dce,
        "mc": moved_conn,
        // Move removal context captured pre-mutation: [old parent, prev
        // sibling, next sibling] of the moved node (siblings null at the
        // ends). MutationObserver childList records for a move are a
        // removal record at the old parent followed by the insertion
        // record — the JS drain fires them in that order. null when the
        // inserted node was parentless (a fresh insert, not a move).
        "mv": mv,
        "nd": nd.touched,
    }))
    .unwrap_or("{}".into())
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
) -> String {
    let mut elements: Vec<i32> = Vec::new();
    let mut named: Vec<serde_json::Value> = Vec::new();
    let mut walk = vec![root];
    walk.extend(dom.descendants(root));
    for nid in walk {
        let Some(node) = dom.get_node(nid) else {
            continue;
        };
        let NodeData::Element { name, attrs, .. } = &node.data else {
            continue;
        };
        elements.push(nid.index() as i32);
        let tag = name.local.as_str();
        let mut id_val = "";
        let mut name_val = "";
        let mut has_id = false;
        let mut has_name = false;
        for a in attrs.iter() {
            match a.name.local.as_str() {
                "id" if !a.value.is_empty() => {
                    has_id = true;
                    id_val = a.value.as_str();
                }
                "name" if !a.value.is_empty() => {
                    has_name = true;
                    name_val = a.value.as_str();
                }
                _ => {}
            }
        }
        let bearer = has_id
            || (has_name
                && matches!(
                    tag,
                    "form" | "iframe" | "embed" | "object" | "img" | "applet"
                ));
        if bearer {
            named.push(serde_json::json!([
                nid.index() as i32,
                tag,
                id_val,
                name_val
            ]));
        }
    }
    let ce_candidates = shadow_including_elements(dom, root);
    serde_json::to_string(&serde_json::json!({
        "e": elements,
        "ce": removal_ce_reactions(dom, &ce_candidates, ce_states),
        "n": named,
        "nd": nd.touched,
    }))
    .unwrap_or("{}".into())
}
