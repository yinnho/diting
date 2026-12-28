//! Bulk `DocumentFragment` append fast path for `DomCore`.
//!
//! Extracted from `mutate.rs` so single-node mutations and bulk fragment
//! splicing stay in cohesive, bounded modules.

use diting_dom::{DomTree, NodeData, NodeId};

use super::DomCore;
use super::mutate::custom_elements_active;
use super::named_reg::NamedDelta;
use crate::layout_host::{DomBulkInsertResult, LayoutStyleHost};

pub(crate) fn append_fragment_bulk(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    parent: i32,
    frag: i32,
) -> Option<DomBulkInsertResult> {
    if parent < 0 || frag < 0 || parent == frag || core.has_mo.get() {
        return None;
    }
    let parent_id = NodeId::new(parent as u32);
    let frag_id = NodeId::new(frag as u32);
    let (parent_conn, kids, promote_nids, has_named) = {
        let view = dom.read_view();
        let has_sh = view.has_shadow_roots();
        let has_tm = view.has_template_hosts();
        if (has_sh
            && (view.shadow_root(parent_id).is_some()
                || view.shadow_host(parent_id).is_some()
                || view.shadow_host(frag_id).is_some()))
            || (has_tm && view.template_host(frag_id).is_some())
        {
            return None;
        }
        let pnode = view.get(parent_id)?;
        match &pnode.data {
            NodeData::Element { name, .. } => {
                if matches!(
                    name.local.as_str(),
                    "select" | "optgroup" | "script" | "style"
                ) {
                    return None;
                }
            }
            NodeData::DocumentFragment => {}
            _ => return None,
        }
        let fnode = view.get(frag_id)?;
        if !matches!(fnode.data, NodeData::DocumentFragment) {
            return None;
        }
        let parent_conn = view.is_connected(parent_id);
        if parent_conn && host.is_some_and(|h| h.csp_meta(None)) {
            return None;
        }
        let ce_active = custom_elements_active(core);
        let cap = view.node_slot_count();
        let mut parent_ancestors = Vec::with_capacity(16);
        let mut anc = Some(parent_id);
        let mut anc_steps = 0usize;
        while let Some(a) = anc {
            if a == frag_id || (has_sh && view.shadow_host(a).is_some()) {
                return None;
            }
            parent_ancestors.push(a);
            anc_steps += 1;
            if anc_steps > cap {
                return None;
            }
            anc = view.get(a).and_then(|n| n.parent);
        }
        let Some(first_kid) = fnode.first_child else {
            return Some(DomBulkInsertResult {
                conn: parent_conn,
                promote_nids: Vec::new(),
                nd: Vec::new(),
                moved_any: false,
            });
        };
        let mut kids = Vec::new();
        let mut promote_nids = Vec::new();
        let mut stack = Vec::new();
        let mut has_named = false;
        let mut cur_kid = Some(first_kid);
        let mut total_visited = 0usize;
        while let Some(kid) = cur_kid {
            let knode = view.get(kid)?;
            match &knode.data {
                NodeData::Element { .. }
                | NodeData::Text { .. }
                | NodeData::Comment { .. }
                | NodeData::ProcessingInstruction { .. } => {}
                _ => return None,
            }
            if parent_ancestors.contains(&kid) {
                return None;
            }
            kids.push(kid);
            stack.push(kid);
            while let Some(nid) = stack.pop() {
                total_visited += 1;
                if total_visited > cap {
                    return None;
                }
                let node = view.get(nid)?;
                if has_sh && view.shadow_root(nid).is_some() {
                    return None;
                }
                if parent_conn {
                    promote_nids.push(nid.raw() as i32);
                }
                if let NodeData::Element {
                    name,
                    attrs,
                    template_contents,
                    ..
                } = &node.data
                {
                    if has_tm && template_contents.is_some() {
                        return None;
                    }
                    let local = name.local.as_str();
                    if matches!(
                        local,
                        "script"
                            | "link"
                            | "style"
                            | "iframe"
                            | "frame"
                            | "base"
                            | "details"
                            | "template"
                    ) || local.contains('-')
                    {
                        return None;
                    }
                    if local == "input"
                        && attrs.iter().any(|a| {
                            a.name.ns.is_empty()
                                && (a.name.local.as_str() == "form"
                                    || (a.name.local.as_str() == "type"
                                        && a.value.eq_ignore_ascii_case("radio")))
                        })
                    {
                        return None;
                    }
                    if ce_active && attrs.iter().any(|a| a.name.local.as_str() == "is") {
                        return None;
                    }
                    if parent_conn && !has_named {
                        for a in attrs {
                            let an = a.name.local.as_str();
                            if (an == "id" || an == "name") && !a.value.is_empty() {
                                has_named = true;
                                break;
                            }
                        }
                    }
                }
                if let Some(last) = node.last_child {
                    let mut c = Some(last);
                    let mut c_steps = 0usize;
                    while let Some(cid) = c {
                        stack.push(cid);
                        c_steps += 1;
                        if c_steps > cap {
                            return None;
                        }
                        c = view.get(cid).and_then(|n| n.prev_sibling);
                    }
                }
            }
            cur_kid = knode.next_sibling;
        }
        (parent_conn, kids, promote_nids, has_named)
    };

    if let Some(h) = host
        && h.has_layout_observers()
    {
        h.invalidate_layout(parent_conn);
    }
    if parent_conn && has_named {
        // Prime BEFORE splicing so newly appended fragment elements are not
        // already counted during initial prime (which would suppress deltas).
        core.named_reg.borrow_mut().ensure_primed(dom);
    }
    if !dom.splice_fragment_children(parent_id, frag_id) {
        return None;
    }
    let nd_touched = if parent_conn && has_named {
        let mut reg = core.named_reg.borrow_mut();
        let mut nd = NamedDelta::default();
        for &k in &kids {
            nd.merge(reg.register_subtree(dom, k));
        }
        nd.touched
    } else {
        Vec::new()
    };
    core.bump_mutation_epoch();
    Some(DomBulkInsertResult {
        conn: parent_conn,
        promote_nids,
        nd: nd_touched,
        moved_any: true,
    })
}
