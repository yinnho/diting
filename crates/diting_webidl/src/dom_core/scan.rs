//! Preorder insertion/removal scan helpers directly producing [`DomScanPayload`].

use std::collections::HashMap;

use diting_dom::{DomTree, NodeData, NodeId};

use crate::layout_host::DomScanPayload;

use super::CeNodeState;
use super::named_reg::NamedDelta;

pub(crate) fn scan_insertion(
    dom: &DomTree,
    parent: NodeId,
    root: NodeId,
    moved_conn: bool,
    nd: &NamedDelta,
    ce_states: &HashMap<NodeId, CeNodeState>,
) -> DomScanPayload {
    let conn = dom
        .shadow_including_root(parent)
        .is_some_and(|r| r == dom.document());
    scan_families(dom, root, conn, moved_conn, nd, ce_states)
}

pub(crate) fn shadow_conn(dom: &DomTree, nid: NodeId) -> bool {
    dom.shadow_including_root(nid)
        .is_some_and(|r| r == dom.document())
}

pub(crate) fn shadow_including_elements(dom: &DomTree, root: NodeId) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![root];
    let mut seen = std::collections::HashSet::new();
    while let Some(nid) = stack.pop() {
        if !seen.insert(nid) {
            continue;
        }
        let is_el = dom
            .with_node(nid, |node| matches!(node.data, NodeData::Element { .. }))
            .unwrap_or(false);
        if is_el {
            out.push(nid);
        }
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

fn insertion_ce_reactions_pre(
    candidates: &[NodeId],
    conn: bool,
    moved_conn: bool,
    states: &HashMap<NodeId, CeNodeState>,
) -> Vec<(i32, u8)> {
    let mut out = Vec::new();
    for &nid in candidates {
        let st = states.get(&nid).copied().unwrap_or_default();
        let effectively_connected = if moved_conn { false } else { st.connected };
        if !st.upgraded {
            out.push((nid.raw() as i32, 1));
        } else if conn && !effectively_connected {
            out.push((nid.raw() as i32, 2));
        }
    }
    out
}

fn removal_ce_reactions_pre(
    candidates: &[NodeId],
    states: &HashMap<NodeId, CeNodeState>,
) -> Vec<(i32, u8)> {
    let mut out = Vec::new();
    for &nid in candidates {
        if let Some(st) = states.get(&nid)
            && st.upgraded
            && st.connected
        {
            out.push((nid.raw() as i32, 3));
        }
    }
    out
}

pub(crate) type SlotSnapshot = Vec<(NodeId, Vec<(NodeId, Vec<NodeId>)>)>;

pub(crate) fn snapshot_affected_shadow_slots(dom: &DomTree, nodes: &[NodeId]) -> SlotSnapshot {
    if !dom.read_view().has_shadow_roots() {
        return Vec::new();
    }
    let mut roots: Vec<NodeId> = Vec::new();
    for &n in nodes {
        if let Some(sr) = dom.shadow_root(n)
            && !roots.contains(&sr)
        {
            roots.push(sr);
        }
        if let Some(sr) = dom.containing_shadow_root(n)
            && !roots.contains(&sr)
        {
            roots.push(sr);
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

fn append_template_content_nids(dom: &DomTree, all: &mut Vec<i32>) {
    if !dom.read_view().has_template_hosts() {
        return;
    }
    let mut stack: Vec<NodeId> = Vec::new();
    for &raw in all.iter() {
        if raw >= 0
            && let Some(tc) = dom.template_contents_existing(NodeId::new(raw as u32))
        {
            stack.push(tc);
        }
    }
    if stack.is_empty() {
        return;
    }
    let mut seen: std::collections::HashSet<NodeId> = std::collections::HashSet::new();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) || seen.len() > 200_000 {
            continue;
        }
        all.push(id.raw() as i32);
        for desc in dom.descendants_iter(id) {
            if !seen.insert(desc) || seen.len() > 200_000 {
                continue;
            }
            all.push(desc.raw() as i32);
            if let Some(sr) = dom.shadow_root(desc) {
                stack.push(sr);
            }
            if let Some(tc) = dom.template_contents_existing(desc) {
                stack.push(tc);
            }
        }
    }
}

pub(crate) fn scan_families(
    dom: &DomTree,
    root: NodeId,
    conn: bool,
    moved_conn: bool,
    nd: &NamedDelta,
    ce_states: &HashMap<NodeId, CeNodeState>,
) -> DomScanPayload {
    let view = dom.read_view();
    let Some(root_node) = view.get(root) else {
        return DomScanPayload {
            conn,
            moved_conn,
            nd: nd.touched.clone(),
            ..DomScanPayload::default()
        };
    };
    // O(1) leaf fast path for Text / Comment nodes: never have children, shadow
    // roots, template contents, special element tags, or custom-element names.
    if matches!(
        root_node.data,
        NodeData::Text { .. } | NodeData::Comment { .. }
    ) && root_node.first_child.is_none()
    {
        return DomScanPayload {
            conn,
            moved_conn,
            a: vec![root.raw() as i32],
            nd: nd.touched.clone(),
            ..DomScanPayload::default()
        };
    }

    let has_shadow = view.has_shadow_roots();
    let has_tmpl = view.has_template_hosts();
    let cap = view.node_slot_count().min(200_000);
    let mut scripts: Vec<i32> = Vec::new();
    let mut links: Vec<i32> = Vec::new();
    let mut styles: Vec<i32> = Vec::new();
    let mut iframes: Vec<i32> = Vec::new();
    let mut all: Vec<i32> = Vec::with_capacity(8);
    let mut ce_candidates: Vec<NodeId> = Vec::new();
    let mut has_base = false;
    let mut has_details = false;
    let mut has_sc_opt = false;

    // Single preorder walk over light + shadow subtrees (`in_shadow = false` for
    // `root`'s light subtree, `true` inside any attached `ShadowRoot`).
    let mut stack: Vec<(NodeId, bool)> = Vec::with_capacity(16);
    stack.push((root, false));
    let mut steps = 0usize;
    while let Some((nid, in_shadow)) = stack.pop() {
        steps += 1;
        if steps > cap {
            break;
        }
        let Some(node) = view.get(nid) else {
            continue;
        };
        let raw = nid.raw() as i32;
        all.push(raw);
        if let NodeData::Element { name, .. } = &node.data {
            let local = name.local.as_str();
            if local.contains('-') {
                ce_candidates.push(nid);
            }
            if !in_shadow {
                match local {
                    "script" => scripts.push(raw),
                    "link" => links.push(raw),
                    "style" => styles.push(raw),
                    "iframe" | "frame" => iframes.push(raw),
                    "base" => has_base = true,
                    "details" => has_details = true,
                    "selectedcontent" | "option" => has_sc_opt = true,
                    _ => {}
                }
            } else if matches!(local, "iframe" | "frame") {
                iframes.push(raw);
            }
        }
        // Push light children in reverse so preorder pops `first_child` first,
        // and push `shadow_root` on top so shadow-including order matches
        // `shadow_including_elements` identically.
        if let Some(last) = node.last_child {
            let mut c = Some(last);
            let mut cs = 0usize;
            while let Some(cid) = c {
                cs += 1;
                if cs > cap || cid == nid {
                    break;
                }
                stack.push((cid, in_shadow));
                c = view.get(cid).and_then(|n| n.prev_sibling);
            }
        }
        if has_shadow && let Some(sr) = view.shadow_root(nid) {
            stack.push((sr, true));
        }
    }
    drop(view);
    if has_tmpl {
        append_template_content_nids(dom, &mut all);
    }
    let ce = if ce_candidates.is_empty() {
        Vec::new()
    } else {
        insertion_ce_reactions_pre(&ce_candidates, conn, moved_conn, ce_states)
    };
    let dce = if moved_conn && !ce_candidates.is_empty() {
        removal_ce_reactions_pre(&ce_candidates, ce_states)
            .into_iter()
            .map(|(nid, _)| nid)
            .collect()
    } else {
        Vec::new()
    };
    DomScanPayload {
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
        has_sc_opt,
    }
}

pub(crate) fn scan_removal(
    dom: &DomTree,
    root: NodeId,
    nd: &NamedDelta,
    ce_states: &HashMap<NodeId, CeNodeState>,
) -> DomScanPayload {
    let view = dom.read_view();
    let Some(root_node) = view.get(root) else {
        return DomScanPayload {
            nd: nd.touched.clone(),
            ..DomScanPayload::default()
        };
    };
    // O(1) leaf fast path for Text / Comment nodes.
    if matches!(
        root_node.data,
        NodeData::Text { .. } | NodeData::Comment { .. }
    ) && root_node.first_child.is_none()
    {
        return DomScanPayload {
            a: vec![root.raw() as i32],
            nd: nd.touched.clone(),
            ..DomScanPayload::default()
        };
    }

    let has_shadow = view.has_shadow_roots();
    let has_tmpl = view.has_template_hosts();
    let has_ce_states = !ce_states.is_empty();
    let cap = view.node_slot_count().min(200_000);
    let mut elements: Vec<i32> = Vec::with_capacity(8);
    let mut all: Vec<i32> = Vec::with_capacity(8);
    let mut ce_candidates: Vec<NodeId> = Vec::new();
    let mut has_base = false;
    let mut has_dialog = false;
    let mut has_link = false;
    let mut has_details = false;

    let mut stack: Vec<(NodeId, bool)> = Vec::with_capacity(16);
    stack.push((root, false));
    let mut steps = 0usize;
    while let Some((nid, in_shadow)) = stack.pop() {
        steps += 1;
        if steps > cap {
            break;
        }
        let Some(node) = view.get(nid) else {
            continue;
        };
        let raw = nid.raw() as i32;
        all.push(raw);
        if let NodeData::Element { name, .. } = &node.data {
            let local = name.local.as_str();
            if has_ce_states && local.contains('-') {
                ce_candidates.push(nid);
            }
            match local {
                "base" if !in_shadow => has_base = true,
                "dialog" => has_dialog = true,
                "link" => has_link = true,
                "details" => has_details = true,
                _ => {}
            }
            elements.push(raw);
        }
        if let Some(last) = node.last_child {
            let mut c = Some(last);
            let mut cs = 0usize;
            while let Some(cid) = c {
                cs += 1;
                if cs > cap || cid == nid {
                    break;
                }
                stack.push((cid, in_shadow));
                c = view.get(cid).and_then(|n| n.prev_sibling);
            }
        }
        if has_shadow && let Some(sr) = view.shadow_root(nid) {
            stack.push((sr, true));
        }
    }
    drop(view);
    if has_tmpl {
        append_template_content_nids(dom, &mut all);
    }
    let ce = if ce_candidates.is_empty() {
        Vec::new()
    } else {
        removal_ce_reactions_pre(&ce_candidates, ce_states)
    };
    DomScanPayload {
        ce,
        e: elements,
        a: all,
        nd: nd.touched.clone(),
        has_base,
        has_dialog,
        has_link,
        has_details,
        ..DomScanPayload::default()
    }
}
