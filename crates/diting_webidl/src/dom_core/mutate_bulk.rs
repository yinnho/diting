//! Bulk `DocumentFragment` append fast path for `DomCore`.
//!
//! Extracted from `mutate.rs` so single-node mutations and bulk fragment
//! splicing stay in cohesive, bounded modules.

use diting_dom::{DomTree, NodeData, NodeId};

use super::DomCore;
use super::mo::{MoKindMask, mo_emit, mo_may_watch_node, tree_scope_root};
use super::mutate::custom_elements_active;
use super::named_reg::NamedDelta;
use crate::layout_host::{DomBulkInsertResult, LayoutStyleHost};

pub(crate) struct BulkFragInsertConfig {
    pub(crate) check_ce: bool,
    pub(crate) check_is: bool,
    pub(crate) need_promote_nids: bool,
    pub(crate) emit_mo: bool,
}

pub(crate) struct BulkFragInsertOutcome {
    pub(crate) moved_any: bool,
    pub(crate) all_conn: bool,
    pub(crate) promote_nids: Vec<i32>,
    pub(crate) kids_meta: Vec<(i32, bool)>,
    pub(crate) ce_kid_nids: Vec<i32>,
    pub(crate) radio_input_nids: Vec<i32>,
    pub(crate) has_doc_named: bool,
    pub(crate) nd: Vec<String>,
    pub(crate) mo_armed: bool,
}

pub(crate) fn append_fragment_bulk(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    parent: i32,
    frag: i32,
) -> Option<DomBulkInsertResult> {
    if parent < 0 || frag < 0 || parent == frag {
        return None;
    }
    let parent_id = NodeId::new(parent as u32);
    let frag_id = NodeId::new(frag as u32);
    let (parent_conn, kids, promote_nids, has_named) = {
        let view = dom.read_view();
        if core.has_mo.get()
            && (mo_may_watch_node(core, &view, parent_id, MoKindMask::ChildList)
                || mo_may_watch_node(core, &view, frag_id, MoKindMask::ChildList))
        {
            return None;
        }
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

/// Blink-style single-validation-borrow bulk `ContainerNode::InsertBefore(DocumentFragment)`
/// supporting both `insertBefore(frag, ref)` and `appendChild(frag)` on plain
/// `Element`s, `DocumentFragment`s, and `ShadowRoot`s (including elements inside
/// `ShadowRoot`s and iframes).
///
/// Validates hierarchy & acyclicity, checks per-TreeScope MO interest, classifies
/// custom elements / radio inputs / named bearers / promote NIDs in ONE
/// `DomReadView` borrow, then splices all fragment children and emits any
/// required `MutationObserver` records directly in Rust without per-child
/// `run_scan_op_native` or JS `notify_frag_insert`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn bulk_insert_fragment_before(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    parent: i32,
    frag: i32,
    ref_nid: Option<i32>,
    cfg: BulkFragInsertConfig,
) -> Option<BulkFragInsertOutcome> {
    if parent < 0 || frag < 0 || parent == frag {
        return None;
    }
    let ref_id = match ref_nid {
        Some(r) if r < 0 || r == frag => return None,
        Some(r) => Some(NodeId::new(r as u32)),
        None => None,
    };
    let parent_id = NodeId::new(parent as u32);
    let frag_id = NodeId::new(frag as u32);

    let (
        parent_conn,
        parent_in_doc,
        parent_is_sr,
        mo_watches_parent,
        mo_watches_frag,
        kids,
        kids_meta,
        promote_nids,
        ce_kid_nids,
        radio_input_nids,
        has_doc_named,
        has_main_named,
    ) = {
        let view = dom.read_view();
        let has_sh = view.has_shadow_roots();
        let has_tm = view.has_template_hosts();
        if (has_sh
            && (view.shadow_root(parent_id).is_some() || view.shadow_host(frag_id).is_some()))
            || (has_tm && view.template_host(frag_id).is_some())
        {
            return None;
        }
        let parent_is_sr = has_sh && view.shadow_host(parent_id).is_some();
        let pnode = view.get(parent_id)?;
        match &pnode.data {
            NodeData::Element { name, .. } => {
                if matches!(
                    name.local.as_str(),
                    "select" | "optgroup" | "script" | "style" | "head"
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
        if let Some(r_id) = ref_id
            && view.get(r_id).and_then(|n| n.parent) != Some(parent_id)
        {
            return None;
        }
        let parent_conn = view.is_connected(parent_id);
        let Some(first_kid) = fnode.first_child else {
            return Some(BulkFragInsertOutcome {
                moved_any: false,
                all_conn: parent_conn,
                promote_nids: Vec::new(),
                kids_meta: Vec::new(),
                ce_kid_nids: Vec::new(),
                radio_input_nids: Vec::new(),
                has_doc_named: false,
                nd: Vec::new(),
                mo_armed: false,
            });
        };
        if parent_conn && host.is_some_and(|h| h.csp_meta(None)) {
            return None;
        }
        let cap = view.node_slot_count();
        // Host-including inclusive ancestor check: since every child `k` of `frag_id`
        // has `parent == Some(frag_id)`, `k` is a host-including inclusive ancestor
        // of `parent_id` iff walking `parent`/`shadow_host`/`template_host` from
        // `parent_id` reaches `frag_id`.
        let mut anc = parent_id;
        for _ in 0..cap.min(65_536) {
            let next = view
                .get(anc)
                .and_then(|n| n.parent)
                .or_else(|| has_sh.then(|| view.shadow_host(anc)).flatten())
                .or_else(|| has_tm.then(|| view.template_host(anc)).flatten());
            match next {
                Some(p) if p == frag_id => return None,
                Some(p) if p != anc => anc = p,
                _ => break,
            }
        }
        let parent_in_doc =
            parent_conn && !parent_is_sr && tree_scope_root(&view, parent_id) == view.document();
        let mo_watches_parent =
            core.has_mo.get() && mo_may_watch_node(core, &view, parent_id, MoKindMask::ChildList);
        let mo_watches_frag =
            core.has_mo.get() && mo_may_watch_node(core, &view, frag_id, MoKindMask::ChildList);
        if (mo_watches_parent || mo_watches_frag) && !cfg.emit_mo {
            return None;
        }

        let ce_active_main = parent_conn && custom_elements_active(core);
        let need_promote = parent_conn || cfg.need_promote_nids;
        let mut kids = Vec::new();
        let mut kids_meta = Vec::new();
        let mut promote_nids = Vec::new();
        let mut ce_kid_nids = Vec::new();
        let mut radio_input_nids = Vec::new();
        let mut has_doc_named = false;
        let mut has_main_named = false;
        let mut inline_stack = [NodeId::new(0); 32];
        let mut inline_len;
        let mut overflow: Vec<NodeId> = Vec::new();
        let mut cur_kid = Some(first_kid);
        let mut total_visited = 0usize;

        while let Some(kid) = cur_kid {
            let knode = view.get(kid)?;
            let is_elem = match &knode.data {
                NodeData::Element { .. } => true,
                NodeData::Text { .. }
                | NodeData::Comment { .. }
                | NodeData::ProcessingInstruction { .. } => false,
                _ => return None,
            };
            kids.push(kid);
            kids_meta.push((kid.raw() as i32, is_elem));
            let mut kid_has_ce = false;
            inline_stack[0] = kid;
            inline_len = 1;
            overflow.clear();
            loop {
                let nid = if let Some(v) = overflow.pop() {
                    v
                } else if inline_len > 0 {
                    inline_len -= 1;
                    inline_stack[inline_len]
                } else {
                    break;
                };
                total_visited += 1;
                if total_visited > cap {
                    return None;
                }
                let node = view.get(nid)?;
                if has_sh && view.shadow_root(nid).is_some() {
                    return None;
                }
                if need_promote {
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
                            | "slot"
                            | "object"
                            | "embed"
                            | "select"
                            | "optgroup"
                            | "option"
                    ) || (parent_conn && local == "meta")
                    {
                        return None;
                    }
                    if local.contains('-') {
                        if parent_conn {
                            return None;
                        }
                        if cfg.check_ce {
                            kid_has_ce = true;
                        }
                    }
                    let is_html_input =
                        local == "input" && name.ns == diting_dom::diting_html5ever::ns!(html);
                    let mut is_radio = false;
                    let mut has_is_attr = false;
                    let mut has_id_or_name = false;
                    for a in attrs {
                        if !a.name.ns.is_empty() {
                            continue;
                        }
                        let an = a.name.local.as_str();
                        if parent_conn && an == "nonce" && !a.value.is_empty() {
                            return None;
                        }
                        if an == "is" {
                            has_is_attr = true;
                        } else if (an == "id" || an == "name") && !a.value.is_empty() {
                            has_id_or_name = true;
                        } else if is_html_input
                            && an == "type"
                            && a.value.trim().eq_ignore_ascii_case("radio")
                        {
                            is_radio = true;
                        }
                    }
                    if has_is_attr {
                        if ce_active_main {
                            return None;
                        }
                        if !parent_conn && cfg.check_ce && cfg.check_is {
                            kid_has_ce = true;
                        }
                    }
                    if is_radio {
                        radio_input_nids.push(nid.raw() as i32);
                    }
                    if has_id_or_name {
                        if parent_in_doc {
                            has_main_named = true;
                        }
                        if !has_doc_named && matches!(local, "form" | "img") {
                            has_doc_named = true;
                        }
                    }
                }
                if let Some(last) = node.last_child {
                    let mut c = Some(last);
                    let mut c_steps = 0usize;
                    while let Some(cid) = c {
                        if overflow.is_empty() && inline_len < inline_stack.len() {
                            inline_stack[inline_len] = cid;
                            inline_len += 1;
                        } else {
                            overflow.push(cid);
                        }
                        c_steps += 1;
                        if c_steps > cap {
                            return None;
                        }
                        c = view.get(cid).and_then(|n| n.prev_sibling);
                    }
                }
            }
            if kid_has_ce {
                ce_kid_nids.push(kid.raw() as i32);
            }
            cur_kid = knode.next_sibling;
        }
        (
            parent_conn,
            parent_in_doc,
            parent_is_sr,
            mo_watches_parent,
            mo_watches_frag,
            kids,
            kids_meta,
            promote_nids,
            ce_kid_nids,
            radio_input_nids,
            has_doc_named,
            has_main_named,
        )
    };

    if let Some(h) = host
        && h.has_layout_observers()
    {
        h.invalidate_layout(parent_conn);
    }
    if parent_in_doc && has_main_named {
        core.named_reg.borrow_mut().ensure_primed(dom);
    }
    let (prev_sib_before, next_sib_before) = if mo_watches_parent {
        if let Some(r_id) = ref_id {
            (
                dom.with_node(r_id, |n| n.prev_sibling).flatten(),
                Some(r_id),
            )
        } else {
            (dom.with_node(parent_id, |n| n.last_child).flatten(), None)
        }
    } else {
        (None, None)
    };

    if ref_id.is_none() && !parent_is_sr {
        if !dom.splice_fragment_children(parent_id, frag_id) {
            return None;
        }
    } else if let Some(r_id) = ref_id {
        for &kid in &kids {
            dom.insert_before(r_id, kid);
        }
    } else {
        for &kid in &kids {
            dom.append_child(parent_id, kid);
        }
    }

    let nd_touched = if parent_in_doc && has_main_named {
        let mut reg = core.named_reg.borrow_mut();
        let mut nd = NamedDelta::default();
        for &k in &kids {
            nd.merge(reg.register_subtree(dom, k));
        }
        nd.touched
    } else {
        Vec::new()
    };

    let mut mo_armed = false;
    if mo_watches_frag {
        mo_armed |= mo_emit(
            core,
            dom,
            "childList",
            frag_id,
            &[],
            &kids,
            None,
            None,
            None,
            None,
        );
    }
    if mo_watches_parent {
        mo_armed |= mo_emit(
            core,
            dom,
            "childList",
            parent_id,
            &kids,
            &[],
            None,
            None,
            prev_sib_before,
            next_sib_before,
        );
    }

    core.bump_mutation_epoch();
    Some(BulkFragInsertOutcome {
        moved_any: true,
        all_conn: parent_conn,
        promote_nids,
        kids_meta,
        ce_kid_nids,
        radio_input_nids,
        has_doc_named,
        nd: nd_touched,
        mo_armed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom_core::mo::{mo_observe, mo_take_records};
    use crate::layout_host::DomMoObserve;
    use diting_dom::diting_html5ever::local_name;

    #[test]
    fn wave25d_bulk_insert_fragment_before_shadow_marker_and_per_root_mo() {
        let core = DomCore::new();
        let dom = diting_dom::parse_html("<html><body><div id='host'></div></body></html>");
        let doc = dom.document();
        let host = dom.query_selector("#host").unwrap().unwrap();
        let sr = dom
            .attach_shadow_root(host, diting_dom::ShadowRootMode::Open)
            .unwrap();
        let before = dom.new_node(NodeData::Comment {
            contents: "start".to_string(),
        });
        let marker = dom.new_node(NodeData::Comment {
            contents: "end".to_string(),
        });
        dom.append_child(sr, before);
        dom.append_child(sr, marker);

        // Outer document MO must NOT fire on ShadowRoot bulk insertBefore.
        mo_observe(
            &core,
            1,
            doc.raw(),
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

        let frag = dom.new_node(NodeData::DocumentFragment);
        let li1 = dom.new_plain_html_element(local_name!("li"), false);
        let radio = dom.new_plain_html_element(local_name!("input"), false);
        dom.set_attribute_fast(radio, "type", "radio", false, false);
        let text = dom.new_plain_html_element(local_name!("input"), false);
        dom.set_attribute_fast(text, "type", "text", false, false);
        dom.append_child(frag, li1);
        dom.append_child(frag, radio);
        dom.append_child(frag, text);

        let out = bulk_insert_fragment_before(
            &core,
            &dom,
            None,
            sr.raw() as i32,
            frag.raw() as i32,
            Some(marker.raw() as i32),
            BulkFragInsertConfig {
                check_ce: false,
                check_is: false,
                need_promote_nids: true,
                emit_mo: true,
            },
        )
        .expect("bulk insertBefore into ShadowRoot before marker must succeed");

        assert!(out.moved_any);
        assert!(out.all_conn);
        assert!(!out.mo_armed, "outer doc MO must not arm on ShadowRoot");
        assert!(mo_take_records(&core, 1).is_empty());
        assert_eq!(out.radio_input_nids, vec![radio.raw() as i32]);
        assert!(dom.children(frag).is_empty());
        assert_eq!(dom.children(sr), vec![before, li1, radio, text, marker]);

        // Now observe the ShadowRoot itself and insert another fragment before `marker`.
        mo_observe(
            &core,
            2,
            sr.raw(),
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
        let frag2 = dom.new_node(NodeData::DocumentFragment);
        let span = dom.new_plain_html_element(local_name!("span"), false);
        dom.append_child(frag2, span);
        let out2 = bulk_insert_fragment_before(
            &core,
            &dom,
            None,
            sr.raw() as i32,
            frag2.raw() as i32,
            Some(marker.raw() as i32),
            BulkFragInsertConfig {
                check_ce: false,
                check_is: false,
                need_promote_nids: false,
                emit_mo: true,
            },
        )
        .expect("watched ShadowRoot bulk insertBefore must succeed");
        assert!(out2.mo_armed);
        let recs = mo_take_records(&core, 2);
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].target, sr.raw() as i32);
        assert_eq!(recs[0].added, vec![span.raw() as i32]);
        assert_eq!(recs[0].prev, Some(text.raw() as i32));
        assert_eq!(recs[0].next, Some(marker.raw() as i32));
        assert!(mo_take_records(&core, 1).is_empty());
    }
}
