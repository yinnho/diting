//! Preorder insertion/removal scan helpers directly producing [`DomScanPayload`].

use std::collections::HashMap;
use std::mem::MaybeUninit;

use diting_dom::diting_html5ever::{LocalName, local_name};
use diting_dom::{DomTree, NodeData, NodeId};

use crate::layout_host::DomScanPayload;

use super::CeNodeState;
use super::named_reg::NamedDelta;

#[allow(dead_code)]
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

fn append_template_roots(dom: &DomTree, mut stack: Vec<NodeId>, all: &mut Vec<i32>) {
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

/// Fast O(1) static-atom classification for `scan_families` (zero `as_str()`
/// and zero `contains('-')` byte scan for all common HTML/SVG tags).
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn classify_insert_elem(
    local: &LocalName,
    nid: NodeId,
    raw: i32,
    in_shadow: bool,
    scripts: &mut Vec<i32>,
    links: &mut Vec<i32>,
    styles: &mut Vec<i32>,
    iframes: &mut Vec<i32>,
    ce_candidates: &mut Vec<NodeId>,
    has_base: &mut bool,
    has_details: &mut bool,
    has_sc_opt: &mut bool,
) {
    match *local {
        local_name!("div")
        | local_name!("span")
        | local_name!("a")
        | local_name!("p")
        | local_name!("li")
        | local_name!("ul")
        | local_name!("img")
        | local_name!("h1")
        | local_name!("h2")
        | local_name!("h3")
        | local_name!("h4")
        | local_name!("h5")
        | local_name!("h6")
        | local_name!("section")
        | local_name!("article")
        | local_name!("header")
        | local_name!("footer")
        | local_name!("nav")
        | local_name!("main")
        | local_name!("aside")
        | local_name!("button")
        | local_name!("input")
        | local_name!("label")
        | local_name!("strong")
        | local_name!("em")
        | local_name!("br")
        | local_name!("hr")
        | local_name!("b")
        | local_name!("i")
        | local_name!("small")
        | local_name!("ol")
        | local_name!("form")
        | local_name!("tr")
        | local_name!("td")
        | local_name!("th")
        | local_name!("tbody")
        | local_name!("thead")
        | local_name!("table")
        | local_name!("figure")
        | local_name!("figcaption")
        | local_name!("time")
        | local_name!("svg")
        | local_name!("path")
        | local_name!("g")
        | local_name!("rect")
        | local_name!("circle")
        | local_name!("line")
        | local_name!("canvas")
        | local_name!("picture")
        | local_name!("source")
        | local_name!("use")
        | local_name!("defs")
        | local_name!("symbol")
        | local_name!("polygon")
        | local_name!("polyline")
        | local_name!("ellipse")
        | local_name!("meta")
        | local_name!("title")
        | local_name!("noscript")
        | local_name!("template")
        | local_name!("dl")
        | local_name!("dt")
        | local_name!("dd")
        | local_name!("pre")
        | local_name!("code")
        | local_name!("blockquote")
        | local_name!("select")
        | local_name!("textarea")
        | local_name!("fieldset")
        | local_name!("legend")
        | local_name!("optgroup")
        | local_name!("video")
        | local_name!("audio")
        | local_name!("track")
        | local_name!("sup")
        | local_name!("sub")
        | local_name!("mark")
        | local_name!("abbr")
        | local_name!("cite")
        | local_name!("q")
        | local_name!("s")
        | local_name!("u")
        | local_name!("del")
        | local_name!("ins")
        | local_name!("caption")
        | local_name!("colgroup")
        | local_name!("col")
        | local_name!("tfoot") => {}
        local_name!("script") => {
            if !in_shadow {
                scripts.push(raw);
            }
        }
        local_name!("link") => {
            if !in_shadow {
                links.push(raw);
            }
        }
        local_name!("style") => {
            if !in_shadow {
                styles.push(raw);
            }
        }
        local_name!("iframe") | local_name!("frame") => iframes.push(raw),
        local_name!("base") => {
            if !in_shadow {
                *has_base = true;
            }
        }
        local_name!("details") => {
            if !in_shadow {
                *has_details = true;
            }
        }
        local_name!("option") => {
            if !in_shadow {
                *has_sc_opt = true;
            }
        }
        _ => {
            let s = local.as_str();
            if s.as_bytes().contains(&b'-') {
                ce_candidates.push(nid);
            } else if !in_shadow && s == "selectedcontent" {
                *has_sc_opt = true;
            }
        }
    }
}

/// Fast O(1) static-atom classification for `scan_removal`.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn classify_remove_elem(
    local: &LocalName,
    nid: NodeId,
    in_shadow: bool,
    has_ce_states: bool,
    ce_candidates: &mut Vec<NodeId>,
    has_base: &mut bool,
    has_dialog: &mut bool,
    has_link: &mut bool,
    has_details: &mut bool,
) {
    match *local {
        local_name!("div")
        | local_name!("span")
        | local_name!("a")
        | local_name!("p")
        | local_name!("li")
        | local_name!("ul")
        | local_name!("img")
        | local_name!("h1")
        | local_name!("h2")
        | local_name!("h3")
        | local_name!("h4")
        | local_name!("h5")
        | local_name!("h6")
        | local_name!("section")
        | local_name!("article")
        | local_name!("header")
        | local_name!("footer")
        | local_name!("nav")
        | local_name!("main")
        | local_name!("aside")
        | local_name!("button")
        | local_name!("input")
        | local_name!("label")
        | local_name!("strong")
        | local_name!("em")
        | local_name!("br")
        | local_name!("hr")
        | local_name!("b")
        | local_name!("i")
        | local_name!("small")
        | local_name!("ol")
        | local_name!("form")
        | local_name!("tr")
        | local_name!("td")
        | local_name!("th")
        | local_name!("tbody")
        | local_name!("thead")
        | local_name!("table")
        | local_name!("figure")
        | local_name!("figcaption")
        | local_name!("time")
        | local_name!("svg")
        | local_name!("path")
        | local_name!("g")
        | local_name!("rect")
        | local_name!("circle")
        | local_name!("line")
        | local_name!("canvas")
        | local_name!("picture")
        | local_name!("source")
        | local_name!("use")
        | local_name!("defs")
        | local_name!("symbol")
        | local_name!("polygon")
        | local_name!("polyline")
        | local_name!("ellipse")
        | local_name!("meta")
        | local_name!("title")
        | local_name!("noscript")
        | local_name!("template")
        | local_name!("dl")
        | local_name!("dt")
        | local_name!("dd")
        | local_name!("pre")
        | local_name!("code")
        | local_name!("blockquote")
        | local_name!("select")
        | local_name!("textarea")
        | local_name!("fieldset")
        | local_name!("legend")
        | local_name!("optgroup")
        | local_name!("option")
        | local_name!("style")
        | local_name!("script")
        | local_name!("iframe")
        | local_name!("frame")
        | local_name!("video")
        | local_name!("audio")
        | local_name!("track")
        | local_name!("sup")
        | local_name!("sub")
        | local_name!("mark")
        | local_name!("abbr")
        | local_name!("cite")
        | local_name!("q")
        | local_name!("s")
        | local_name!("u")
        | local_name!("del")
        | local_name!("ins")
        | local_name!("caption")
        | local_name!("colgroup")
        | local_name!("col")
        | local_name!("tfoot") => {}
        local_name!("base") => {
            if !in_shadow {
                *has_base = true;
            }
        }
        local_name!("dialog") => *has_dialog = true,
        local_name!("link") => *has_link = true,
        local_name!("details") => *has_details = true,
        _ => {
            if has_ce_states && local.as_str().as_bytes().contains(&b'-') {
                ce_candidates.push(nid);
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
    let raw_root = root.raw() as i32;
    let has_shadow = view.has_shadow_roots();
    let root_has_shadow = has_shadow && view.subtree_has_shadow_roots(root);
    let has_tmpl = view.has_template_hosts();
    let root_has_tc = has_tmpl
        && matches!(
            root_node.data,
            NodeData::Element {
                template_contents: Some(_),
                ..
            }
        );

    // O(1) leaf fast path (Text, Comment, or childless plain Element without shadow/template).
    if root_node.first_child.is_none() && !root_has_shadow && !root_has_tc {
        let mut scripts = Vec::new();
        let mut links = Vec::new();
        let mut styles = Vec::new();
        let mut iframes = Vec::new();
        let mut ce_candidates = Vec::new();
        let mut has_base = false;
        let mut has_details = false;
        let mut has_sc_opt = false;
        if let NodeData::Element { name, .. } = &root_node.data {
            classify_insert_elem(
                &name.local,
                root,
                raw_root,
                false,
                &mut scripts,
                &mut links,
                &mut styles,
                &mut iframes,
                &mut ce_candidates,
                &mut has_base,
                &mut has_details,
                &mut has_sc_opt,
            );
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
        return DomScanPayload {
            conn,
            moved_conn,
            s: scripts,
            l: links,
            y: styles,
            f: iframes,
            a: vec![raw_root],
            ce,
            dce,
            nd: nd.touched.clone(),
            has_base,
            has_details,
            has_sc_opt,
            ..DomScanPayload::default()
        };
    }

    // O(1) single-leaf-text/comment child fast path (`<span>text</span>`, `<a>title</a>`,
    // `<td>123</td>`): avoids `Vec::with_capacity(16)` overallocation and DFS stack setup.
    if !root_has_shadow
        && !root_has_tc
        && let Some(sole) = root_node.first_child
        && root_node.last_child == Some(sole)
        && sole != root
        && let Some(sole_node) = view
            .raw_nodes_slice()
            .get(sole.index())
            .and_then(Option::as_ref)
        && sole_node.first_child.is_none()
        && matches!(
            sole_node.data,
            NodeData::Text { .. } | NodeData::Comment { .. }
        )
    {
        let mut scripts = Vec::new();
        let mut links = Vec::new();
        let mut styles = Vec::new();
        let mut iframes = Vec::new();
        let mut ce_candidates = Vec::new();
        let mut has_base = false;
        let mut has_details = false;
        let mut has_sc_opt = false;
        if let NodeData::Element { name, .. } = &root_node.data {
            classify_insert_elem(
                &name.local,
                root,
                raw_root,
                false,
                &mut scripts,
                &mut links,
                &mut styles,
                &mut iframes,
                &mut ce_candidates,
                &mut has_base,
                &mut has_details,
                &mut has_sc_opt,
            );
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
        return DomScanPayload {
            conn,
            moved_conn,
            s: scripts,
            l: links,
            y: styles,
            f: iframes,
            a: vec![raw_root, sole.raw() as i32],
            ce,
            dce,
            nd: nd.touched.clone(),
            has_base,
            has_details,
            has_sc_opt,
            ..DomScanPayload::default()
        };
    }

    let cap = view.node_slot_count().min(200_000);
    let init_cap = (root_node.child_count as usize)
        .saturating_mul(2)
        .saturating_add(2)
        .clamp(4, cap.max(4));
    let mut scripts: Vec<i32> = Vec::new();
    let mut links: Vec<i32> = Vec::new();
    let mut styles: Vec<i32> = Vec::new();
    let mut iframes: Vec<i32> = Vec::new();
    let mut all: Vec<i32> = Vec::with_capacity(init_cap);
    let mut ce_candidates: Vec<NodeId> = Vec::new();
    let mut tmpl_roots: Vec<NodeId> = Vec::new();
    let mut has_base = false;
    let mut has_details = false;
    let mut has_sc_opt = false;

    if !root_has_shadow {
        // Peel `root_node` before the descendant loop and index `raw_nodes_slice()`
        // directly (internal parent/child/sibling links are live slots).
        if cap > 0 {
            let nodes = view.raw_nodes_slice();
            all.push(raw_root);
            if let NodeData::Element {
                name,
                template_contents,
                ..
            } = &root_node.data
            {
                classify_insert_elem(
                    &name.local,
                    root,
                    raw_root,
                    false,
                    &mut scripts,
                    &mut links,
                    &mut styles,
                    &mut iframes,
                    &mut ce_candidates,
                    &mut has_base,
                    &mut has_details,
                    &mut has_sc_opt,
                );
                if has_tmpl && let Some(tc) = *template_contents {
                    tmpl_roots.push(tc);
                }
            }
            if let Some(mut cur) = root_node.first_child.filter(|&c| c != root) {
                let mut stack = [const { MaybeUninit::<NodeId>::uninit() }; 64];
                let mut sp = 0usize;
                let mut spill: Vec<NodeId> = Vec::new();
                let mut steps = 1usize;
                loop {
                    steps += 1;
                    if steps > cap {
                        break;
                    }
                    let Some(Some(node)) = nodes.get(cur.index()) else {
                        break;
                    };
                    let raw = cur.raw() as i32;
                    all.push(raw);
                    if let NodeData::Element {
                        name,
                        template_contents,
                        ..
                    } = &node.data
                    {
                        classify_insert_elem(
                            &name.local,
                            cur,
                            raw,
                            false,
                            &mut scripts,
                            &mut links,
                            &mut styles,
                            &mut iframes,
                            &mut ce_candidates,
                            &mut has_base,
                            &mut has_details,
                            &mut has_sc_opt,
                        );
                        if has_tmpl && let Some(tc) = *template_contents {
                            tmpl_roots.push(tc);
                        }
                    }
                    let fc = node.first_child.filter(|&c| c != cur);
                    let ns = node.next_sibling.filter(|&s| s != cur);
                    if let Some(child) = fc {
                        if let Some(sib) = ns {
                            if sp < stack.len() {
                                stack[sp].write(sib);
                                sp += 1;
                            } else {
                                spill.push(sib);
                            }
                        }
                        cur = child;
                    } else if let Some(sib) = ns {
                        cur = sib;
                    } else if sp == stack.len() && !spill.is_empty() {
                        cur = spill.pop().unwrap();
                    } else if sp > 0 {
                        sp -= 1;
                        // SAFETY: `sp` only increments after `stack[sp].write(sib)`.
                        cur = unsafe { stack[sp].assume_init() };
                    } else {
                        break;
                    }
                }
            }
        }
    } else {
        // Shadow-including single-fetch preorder walk (shadow subtree before light children).
        let mut stack = [const { MaybeUninit::<(NodeId, bool, bool)>::uninit() }; 64];
        let mut sp = 0usize;
        let mut spill: Vec<(NodeId, bool, bool)> = Vec::new();
        let mut cur = root;
        let mut in_shadow = false;
        let mut is_subroot = true;
        let mut cur_node_opt = Some(root_node);
        let mut steps = 0usize;
        loop {
            steps += 1;
            if steps > cap {
                break;
            }
            let Some(node) = cur_node_opt.take().or_else(|| view.get(cur)) else {
                break;
            };
            let raw = cur.raw() as i32;
            all.push(raw);
            let mut sr_opt = None;
            if let NodeData::Element {
                name,
                template_contents,
                ..
            } = &node.data
            {
                classify_insert_elem(
                    &name.local,
                    cur,
                    raw,
                    in_shadow,
                    &mut scripts,
                    &mut links,
                    &mut styles,
                    &mut iframes,
                    &mut ce_candidates,
                    &mut has_base,
                    &mut has_details,
                    &mut has_sc_opt,
                );
                if has_tmpl && let Some(tc) = *template_contents {
                    tmpl_roots.push(tc);
                }
                sr_opt = view.shadow_root(cur);
            }
            let fc = node.first_child.filter(|&c| c != cur);
            let ns = if is_subroot {
                None
            } else {
                node.next_sibling.filter(|&s| s != cur)
            };
            let push_item = |item: (NodeId, bool, bool),
                             stack: &mut [MaybeUninit<(NodeId, bool, bool)>; 64],
                             sp: &mut usize,
                             spill: &mut Vec<(NodeId, bool, bool)>| {
                if *sp < stack.len() {
                    stack[*sp].write(item);
                    *sp += 1;
                } else {
                    spill.push(item);
                }
            };
            if let Some(sr) = sr_opt {
                if let Some(sib) = ns {
                    push_item((sib, in_shadow, false), &mut stack, &mut sp, &mut spill);
                }
                if let Some(child) = fc {
                    push_item((child, in_shadow, false), &mut stack, &mut sp, &mut spill);
                }
                cur = sr;
                in_shadow = true;
                is_subroot = true;
            } else if let Some(child) = fc {
                if let Some(sib) = ns {
                    push_item((sib, in_shadow, false), &mut stack, &mut sp, &mut spill);
                }
                cur = child;
                is_subroot = false;
            } else if let Some(sib) = ns {
                cur = sib;
                is_subroot = false;
            } else if sp == stack.len() && !spill.is_empty() {
                (cur, in_shadow, is_subroot) = spill.pop().unwrap();
            } else if sp > 0 {
                sp -= 1;
                // SAFETY: `sp` only increments after `stack[sp].write(...)`.
                (cur, in_shadow, is_subroot) = unsafe { stack[sp].assume_init() };
            } else {
                break;
            }
        }
    }
    drop(view);
    if !tmpl_roots.is_empty() {
        append_template_roots(dom, tmpl_roots, &mut all);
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
    let raw_root = root.raw() as i32;
    let has_shadow = view.has_shadow_roots();
    let root_has_shadow = has_shadow && view.subtree_has_shadow_roots(root);
    let has_tmpl = view.has_template_hosts();
    let has_ce_states = !ce_states.is_empty();
    let root_has_tc = has_tmpl
        && matches!(
            root_node.data,
            NodeData::Element {
                template_contents: Some(_),
                ..
            }
        );

    // O(1) leaf fast path.
    if root_node.first_child.is_none() && !root_has_shadow && !root_has_tc {
        let mut elements = Vec::new();
        let mut ce_candidates = Vec::new();
        let mut has_base = false;
        let mut has_dialog = false;
        let mut has_link = false;
        let mut has_details = false;
        if let NodeData::Element { name, .. } = &root_node.data {
            classify_remove_elem(
                &name.local,
                root,
                false,
                has_ce_states,
                &mut ce_candidates,
                &mut has_base,
                &mut has_dialog,
                &mut has_link,
                &mut has_details,
            );
            elements.push(raw_root);
        }
        let ce = if ce_candidates.is_empty() {
            Vec::new()
        } else {
            removal_ce_reactions_pre(&ce_candidates, ce_states)
        };
        return DomScanPayload {
            ce,
            e: elements,
            a: vec![raw_root],
            nd: nd.touched.clone(),
            has_base,
            has_dialog,
            has_link,
            has_details,
            ..DomScanPayload::default()
        };
    }

    // O(1) single-leaf-text/comment child fast path (`<td>123</td>`, `<span>hi</span>`):
    // avoids two `Vec::with_capacity(16)` allocations on every removed leaf-text wrapper.
    if !root_has_shadow
        && !root_has_tc
        && let Some(sole) = root_node.first_child
        && root_node.last_child == Some(sole)
        && sole != root
        && let Some(sole_node) = view
            .raw_nodes_slice()
            .get(sole.index())
            .and_then(Option::as_ref)
        && sole_node.first_child.is_none()
        && matches!(
            sole_node.data,
            NodeData::Text { .. } | NodeData::Comment { .. }
        )
    {
        let mut elements = Vec::new();
        let mut ce_candidates = Vec::new();
        let mut has_base = false;
        let mut has_dialog = false;
        let mut has_link = false;
        let mut has_details = false;
        if let NodeData::Element { name, .. } = &root_node.data {
            classify_remove_elem(
                &name.local,
                root,
                false,
                has_ce_states,
                &mut ce_candidates,
                &mut has_base,
                &mut has_dialog,
                &mut has_link,
                &mut has_details,
            );
            elements.push(raw_root);
        }
        let ce = if ce_candidates.is_empty() {
            Vec::new()
        } else {
            removal_ce_reactions_pre(&ce_candidates, ce_states)
        };
        return DomScanPayload {
            ce,
            e: elements,
            a: vec![raw_root, sole.raw() as i32],
            nd: nd.touched.clone(),
            has_base,
            has_dialog,
            has_link,
            has_details,
            ..DomScanPayload::default()
        };
    }

    let cap = view.node_slot_count().min(200_000);
    let init_cap = (root_node.child_count as usize)
        .saturating_mul(2)
        .saturating_add(2)
        .clamp(4, cap.max(4));
    let mut elements: Vec<i32> = Vec::with_capacity(init_cap);
    let mut all: Vec<i32> = Vec::with_capacity(init_cap);
    let mut ce_candidates: Vec<NodeId> = Vec::new();
    let mut tmpl_roots: Vec<NodeId> = Vec::new();
    let mut has_base = false;
    let mut has_dialog = false;
    let mut has_link = false;
    let mut has_details = false;

    if !root_has_shadow {
        if cap > 0 {
            let nodes = view.raw_nodes_slice();
            all.push(raw_root);
            if let NodeData::Element {
                name,
                template_contents,
                ..
            } = &root_node.data
            {
                classify_remove_elem(
                    &name.local,
                    root,
                    false,
                    has_ce_states,
                    &mut ce_candidates,
                    &mut has_base,
                    &mut has_dialog,
                    &mut has_link,
                    &mut has_details,
                );
                elements.push(raw_root);
                if has_tmpl && let Some(tc) = *template_contents {
                    tmpl_roots.push(tc);
                }
            }
            if let Some(mut cur) = root_node.first_child.filter(|&c| c != root) {
                let mut stack = [const { MaybeUninit::<NodeId>::uninit() }; 64];
                let mut sp = 0usize;
                let mut spill: Vec<NodeId> = Vec::new();
                let mut steps = 1usize;
                loop {
                    steps += 1;
                    if steps > cap {
                        break;
                    }
                    let Some(Some(node)) = nodes.get(cur.index()) else {
                        break;
                    };
                    let raw = cur.raw() as i32;
                    all.push(raw);
                    if let NodeData::Element {
                        name,
                        template_contents,
                        ..
                    } = &node.data
                    {
                        classify_remove_elem(
                            &name.local,
                            cur,
                            false,
                            has_ce_states,
                            &mut ce_candidates,
                            &mut has_base,
                            &mut has_dialog,
                            &mut has_link,
                            &mut has_details,
                        );
                        elements.push(raw);
                        if has_tmpl && let Some(tc) = *template_contents {
                            tmpl_roots.push(tc);
                        }
                    }
                    let fc = node.first_child.filter(|&c| c != cur);
                    let ns = node.next_sibling.filter(|&s| s != cur);
                    if let Some(child) = fc {
                        if let Some(sib) = ns {
                            if sp < stack.len() {
                                stack[sp].write(sib);
                                sp += 1;
                            } else {
                                spill.push(sib);
                            }
                        }
                        cur = child;
                    } else if let Some(sib) = ns {
                        cur = sib;
                    } else if sp == stack.len() && !spill.is_empty() {
                        cur = spill.pop().unwrap();
                    } else if sp > 0 {
                        sp -= 1;
                        // SAFETY: `sp` only increments after `stack[sp].write(sib)`.
                        cur = unsafe { stack[sp].assume_init() };
                    } else {
                        break;
                    }
                }
            }
        }
    } else {
        let mut stack = [const { MaybeUninit::<(NodeId, bool, bool)>::uninit() }; 64];
        let mut sp = 0usize;
        let mut spill: Vec<(NodeId, bool, bool)> = Vec::new();
        let mut cur = root;
        let mut in_shadow = false;
        let mut is_subroot = true;
        let mut cur_node_opt = Some(root_node);
        let mut steps = 0usize;
        loop {
            steps += 1;
            if steps > cap {
                break;
            }
            let Some(node) = cur_node_opt.take().or_else(|| view.get(cur)) else {
                break;
            };
            let raw = cur.raw() as i32;
            all.push(raw);
            let mut sr_opt = None;
            if let NodeData::Element {
                name,
                template_contents,
                ..
            } = &node.data
            {
                classify_remove_elem(
                    &name.local,
                    cur,
                    in_shadow,
                    has_ce_states,
                    &mut ce_candidates,
                    &mut has_base,
                    &mut has_dialog,
                    &mut has_link,
                    &mut has_details,
                );
                elements.push(raw);
                if has_tmpl && let Some(tc) = *template_contents {
                    tmpl_roots.push(tc);
                }
                sr_opt = view.shadow_root(cur);
            }
            let fc = node.first_child.filter(|&c| c != cur);
            let ns = if is_subroot {
                None
            } else {
                node.next_sibling.filter(|&s| s != cur)
            };
            let push_item = |item: (NodeId, bool, bool),
                             stack: &mut [MaybeUninit<(NodeId, bool, bool)>; 64],
                             sp: &mut usize,
                             spill: &mut Vec<(NodeId, bool, bool)>| {
                if *sp < stack.len() {
                    stack[*sp].write(item);
                    *sp += 1;
                } else {
                    spill.push(item);
                }
            };
            if let Some(sr) = sr_opt {
                if let Some(sib) = ns {
                    push_item((sib, in_shadow, false), &mut stack, &mut sp, &mut spill);
                }
                if let Some(child) = fc {
                    push_item((child, in_shadow, false), &mut stack, &mut sp, &mut spill);
                }
                cur = sr;
                in_shadow = true;
                is_subroot = true;
            } else if let Some(child) = fc {
                if let Some(sib) = ns {
                    push_item((sib, in_shadow, false), &mut stack, &mut sp, &mut spill);
                }
                cur = child;
                is_subroot = false;
            } else if let Some(sib) = ns {
                cur = sib;
                is_subroot = false;
            } else if sp == stack.len() && !spill.is_empty() {
                (cur, in_shadow, is_subroot) = spill.pop().unwrap();
            } else if sp > 0 {
                sp -= 1;
                // SAFETY: `sp` only increments after `stack[sp].write(...)`.
                (cur, in_shadow, is_subroot) = unsafe { stack[sp].assume_init() };
            } else {
                break;
            }
        }
    }
    drop(view);
    if !tmpl_roots.is_empty() {
        append_template_roots(dom, tmpl_roots, &mut all);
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
