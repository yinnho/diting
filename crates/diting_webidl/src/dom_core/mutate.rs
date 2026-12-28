//! Pure-DOM mutation & scan pipelines running directly on [`DomTree`] + [`DomCore`],
//! calling [`LayoutStyleHost`] ONLY for layout invalidation, `<style>` CSSOM invalidation,
//! or `<meta http-equiv="Content-Security-Policy">` registration.

use diting_dom::{DomTree, NodeData, NodeId};

use crate::layout_host::{
    DomAttrWrite, DomBulkInsertResult, DomCeAttrRecord, DomScanPayload, LayoutStyleHost,
};

use super::mo::{mo_emit, mo_emit_with_ns};
use super::named_reg::NamedDelta;
use super::scan::{scan_families, scan_insertion, scan_removal, shadow_conn};
use super::{CeNodeState, DomCore};

pub fn node_is_script(dom: &DomTree, node_id: NodeId) -> bool {
    dom.with_node(node_id, |node| {
        node.as_element()
            .and_then(|name| name.local.as_str().rsplit(':').next())
            .map(|local| local.eq_ignore_ascii_case("script"))
            .unwrap_or(false)
    })
    .unwrap_or(false)
}

pub(super) fn script_nodes_including_template_contents(dom: &DomTree, root: NodeId) -> Vec<NodeId> {
    let mut scripts = Vec::new();
    let mut stack = vec![root];
    while let Some(node_id) = stack.pop() {
        if node_is_script(dom, node_id) {
            scripts.push(node_id);
        }
        let template_contents = dom
            .with_node(node_id, |node| match &node.data {
                NodeData::Element {
                    template_contents, ..
                } => *template_contents,
                _ => None,
            })
            .flatten();
        if let Some(contents) = template_contents {
            stack.push(contents);
        }
        let children = dom.children(node_id);
        for child in children.into_iter().rev() {
            stack.push(child);
        }
    }
    scripts
}

pub fn mark_script_subtree_started(core: &DomCore, dom: &DomTree, root: NodeId) {
    let scripts = script_nodes_including_template_contents(dom, root);
    core.already_started_scripts.borrow_mut().extend(scripts);
}

pub fn propagate_script_start_state(
    core: &DomCore,
    dom: &DomTree,
    source_root: NodeId,
    cloned_root: NodeId,
) {
    let mut pairs = vec![(source_root, cloned_root)];
    let mut additions = Vec::new();
    let current = core.already_started_scripts.borrow();
    while let Some((source, cloned)) = pairs.pop() {
        if current.contains(&source) {
            additions.push(cloned);
        }
        let source_template = dom
            .with_node(source, |node| match &node.data {
                NodeData::Element {
                    template_contents, ..
                } => *template_contents,
                _ => None,
            })
            .flatten();
        let cloned_template = dom
            .with_node(cloned, |node| match &node.data {
                NodeData::Element {
                    template_contents, ..
                } => *template_contents,
                _ => None,
            })
            .flatten();
        if let (Some(sc), Some(cc)) = (source_template, cloned_template) {
            pairs.push((sc, cc));
        }
        let source_children = dom.children(source);
        let cloned_children = dom.children(cloned);
        for pair in source_children.into_iter().zip(cloned_children).rev() {
            pairs.push(pair);
        }
    }
    drop(current);
    core.already_started_scripts.borrow_mut().extend(additions);
}

pub(super) fn invalidate_style_elem_cssom(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    elem_nid: NodeId,
) {
    let is_style = dom
        .with_node(elem_nid, |n| {
            n.as_element()
                .is_some_and(|e| str::eq_ignore_ascii_case(&e.local, "style"))
        })
        .unwrap_or(false);
    if is_style {
        core.bump_mutation_epoch();
        core.ext_sheets
            .borrow_mut()
            .remove(&format!("\u{0}style:{}", elem_nid.raw()));
        if let Some(h) = host {
            h.invalidate_layout(true);
        }
    }
}

fn ce_attr_reaction(
    core: &DomCore,
    dom: &DomTree,
    nid: NodeId,
    qname: &str,
    old: Option<&str>,
    new: Option<&str>,
    ns: Option<&str>,
) -> Option<DomCeAttrRecord> {
    let st = core.ce_state.borrow().get(&nid).copied()?;
    if !st.upgraded || st.registry == 0 {
        return None;
    }
    let tag = dom.with_node(nid, |node| match &node.data {
        NodeData::Element { name, .. } => Some(name.local.to_string()),
        _ => None,
    })??;
    let local = qname
        .rsplit_once(':')
        .map(|(_, local)| local)
        .unwrap_or(qname);
    let hit = core
        .ce_observed
        .borrow()
        .get(&st.registry)
        .and_then(|defs| defs.get(&tag))
        .is_some_and(|observed| observed.iter().any(|name| name == local));
    hit.then(|| DomCeAttrRecord {
        nid: nid.raw() as i32,
        local: local.to_string(),
        old: old.map(str::to_string),
        new: new.map(str::to_string),
        ns: ns.map(str::to_string),
    })
}

pub(crate) fn set_attribute(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    nid: i32,
    name: &str,
    value: &str,
    ns: &str,
) -> DomAttrWrite {
    set_attribute_impl(core, dom, host, nid, name, value, !ns.is_empty(), ns, false)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn set_attribute_ns_strict(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    nid: i32,
    name: &str,
    value: &str,
    ns: &str,
    replace_prefix: bool,
) -> DomAttrWrite {
    set_attribute_impl(core, dom, host, nid, name, value, true, ns, replace_prefix)
}

#[allow(clippy::too_many_arguments)]
fn set_attribute_impl(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    nid: i32,
    name: &str,
    value: &str,
    has_ns: bool,
    ns: &str,
    replace_prefix: bool,
) -> DomAttrWrite {
    core.bump_mutation_epoch();
    let node_id = NodeId::new(nid.max(0) as u32);
    let ns_opt = (!ns.is_empty()).then_some(ns);
    let is_null_ns = ns_opt.is_none();
    if is_null_ns && (name == "id" || name == "name") {
        // Prime BEFORE mutating so `refresh_attr` sees the pre-mutation bearer
        // name and emits removal deltas for replaced/cleared names.
        core.named_reg.borrow_mut().ensure_primed(dom);
    }
    if let Some(h) = host
        && h.has_layout_observers()
        && is_null_ns
    {
        h.invalidate_attr_layout(nid, name, Some(value), ns_opt);
    }
    let mut out = DomAttrWrite::default();
    let has_mo = core.has_mo.get();
    let has_ce = core.has_ce.get();
    let is_id = is_null_ns && name == "id";
    let is_class_or_style = is_null_ns
        && (name == "class"
            || name == "style"
            || name.eq_ignore_ascii_case("class")
            || name.eq_ignore_ascii_case("style"));
    let slot_before = if is_null_ns && (name == "slot" || name == "name") {
        dom.snapshot_shadow_slots_for_attr(node_id, name)
    } else {
        Vec::new()
    };
    let (old, fast_conn) = if has_ns {
        let ns_str = ns_opt.unwrap_or("");
        let old = if replace_prefix {
            dom.replace_attribute_node_ns_noted(node_id, ns_str, name, value)
        } else {
            dom.set_attribute_ns_noted(node_id, ns_str, name, value)
        };
        (old, false)
    } else {
        let need_old = has_mo || has_ce || is_id;
        dom.set_attribute_fast(node_id, name, value, need_old, is_class_or_style)
    };
    if !slot_before.is_empty() {
        let sc = dom.diff_shadow_root_slots(slot_before);
        if !sc.is_empty() {
            out.sc = sc;
        }
    }
    if is_id {
        dom.update_id_index(node_id, old.as_deref(), Some(value));
    }
    if has_ce {
        out.ce = ce_attr_reaction(
            core,
            dom,
            node_id,
            name,
            old.as_deref(),
            Some(value),
            ns_opt,
        );
    }
    if has_mo {
        let mo_ns = ns_opt;
        let mo_local = if has_ns {
            name.split_once(':').map(|(_, l)| l).unwrap_or(name)
        } else {
            name
        };
        out.mo = mo_emit_with_ns(
            core,
            dom,
            "attributes",
            node_id,
            &[],
            &[],
            Some(mo_local),
            mo_ns,
            old,
            None,
            None,
        );
    }
    if is_null_ns && (name == "id" || name == "name") {
        let mut reg = core.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        let nd = reg.refresh_attr(dom, node_id);
        if !nd.is_empty() {
            out.nd = Some(nd.touched);
        }
    }
    if is_null_ns && (name == "href" || name == "rel") && shadow_conn(dom, node_id) {
        let is_link = dom
            .with_node(node_id, |n| {
                matches!(&n.data, NodeData::Element { name, .. } if name.local.as_str() == "link")
            })
            .unwrap_or(false);
        if is_link {
            out.sh = true;
        }
    }
    if is_class_or_style {
        out.conn = if !has_ns {
            fast_conn
        } else {
            shadow_conn(dom, node_id)
        };
    }
    out
}

pub(crate) fn remove_attribute(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    nid: i32,
    name: &str,
    has_ns: bool,
    ns: &str,
) -> DomAttrWrite {
    core.bump_mutation_epoch();
    let node_id = NodeId::new(nid.max(0) as u32);
    let ns_opt = (!ns.is_empty()).then_some(ns);
    let is_null_ns = !has_ns || ns_opt.is_none();
    if is_null_ns && (name == "id" || name == "name") {
        // Prime BEFORE removing the attribute so `refresh_attr` records the
        // removed name in its delta.
        core.named_reg.borrow_mut().ensure_primed(dom);
    }
    if let Some(h) = host
        && h.has_layout_observers()
        && is_null_ns
    {
        h.invalidate_attr_layout(nid, name, None, has_ns.then_some(ns));
    }
    let old = dom.get_node(node_id).and_then(|n| {
        if has_ns {
            n.get_attribute_ns(ns_opt.unwrap_or(""), name)
                .map(|s| s.to_string())
        } else {
            n.get_attribute(name).map(|s| s.to_string())
        }
    });
    let slot_before = if !has_ns && (name == "slot" || name == "name") {
        dom.snapshot_shadow_slots_for_attr(node_id, name)
    } else {
        Vec::new()
    };
    let mut removed_plain_id = false;
    dom.with_node_mut(node_id, |n| {
        if let NodeData::Element { attrs, .. } = &mut n.data {
            if has_ns {
                let want_ns = ns_opt.unwrap_or("");
                if let Some(pos) = attrs
                    .iter()
                    .position(|a| a.name.local.as_str() == name && a.name.ns.as_str() == want_ns)
                {
                    if want_ns.is_empty() && name == "id" {
                        removed_plain_id = true;
                    }
                    attrs.remove(pos);
                }
            } else if let Some(pos) = attrs.iter().position(|a| a.qualified_name_eq(name)) {
                if attrs[pos].name.ns.is_empty() && attrs[pos].name.local.as_str() == "id" {
                    removed_plain_id = true;
                }
                attrs.remove(pos);
            }
        }
    });
    if removed_plain_id {
        dom.update_id_index(node_id, old.as_deref(), None);
    }
    let sc = if !slot_before.is_empty() {
        dom.diff_shadow_root_slots(slot_before)
    } else {
        Vec::new()
    };
    dom.note_attr_change(node_id, name, Some(old.as_deref().unwrap_or("")), None);
    let ce = old
        .is_some()
        .then(|| ce_attr_reaction(core, dom, node_id, name, old.as_deref(), None, ns_opt))
        .flatten();
    let mo = old.is_some()
        && mo_emit_with_ns(
            core,
            dom,
            "attributes",
            node_id,
            &[],
            &[],
            Some(name),
            ns_opt,
            old,
            None,
            None,
        );
    let mut nd_out = None;
    if is_null_ns && (name == "id" || name == "name") {
        let mut reg = core.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        let nd = reg.refresh_attr(dom, node_id);
        if !nd.is_empty() {
            nd_out = Some(nd.touched);
        }
    }
    let conn = is_null_ns
        && (name.eq_ignore_ascii_case("class") || name.eq_ignore_ascii_case("style"))
        && shadow_conn(dom, node_id);
    DomAttrWrite {
        nd: nd_out,
        ce,
        sh: false,
        mo,
        sc,
        conn,
    }
}

pub(crate) fn set_text_content(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    nid: i32,
    text: &str,
) -> bool {
    core.bump_mutation_epoch();
    let node_id = NodeId::new(nid.max(0) as u32);
    if let Some(h) = host
        && h.has_layout_observers()
    {
        let connected = dom.is_connected(node_id);
        if !connected {
            h.invalidate_layout(false);
        } else {
            let same = dom
                .with_node(node_id, |n| match &n.data {
                    NodeData::Text { contents } => contents == text,
                    _ => false,
                })
                .unwrap_or(false);
            if !same {
                h.invalidate_layout(true);
            }
        }
    }
    let watching = core.has_mo.get();
    let old_text = if watching {
        dom.get_node(node_id).and_then(|n| match &n.data {
            NodeData::Text { contents } => Some(contents.clone()),
            NodeData::Comment { contents } => Some(contents.clone()),
            NodeData::ProcessingInstruction { data, .. } => Some(data.clone()),
            _ => None,
        })
    } else {
        None
    };
    dom.with_node_mut(node_id, |n| match &mut n.data {
        NodeData::Text { contents } => {
            *contents = text.to_string();
        }
        NodeData::Comment { contents } => {
            *contents = text.to_string();
        }
        NodeData::ProcessingInstruction { data, .. } => {
            *data = text.to_string();
        }
        _ => {}
    });
    dom.note_text_change(node_id);
    if let Some(parent) = dom.with_node(node_id, |n| n.parent).flatten() {
        invalidate_style_elem_cssom(core, dom, host, parent);
    }
    watching
        && old_text.is_some()
        && mo_emit(
            core,
            dom,
            "characterData",
            node_id,
            &[],
            &[],
            None,
            old_text,
            None,
            None,
        )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn set_element_text_fast_checked(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    nid: i32,
    text: &str,
    is_live: &dyn Fn(i32) -> bool,
    can_detach_live: bool,
    detached_out: &mut Vec<i32>,
) -> bool {
    if nid < 0 || core.has_mo.get() {
        return false;
    }
    let id = NodeId::new(nid as u32);
    let had_children = dom.with_node(id, |n| n.first_child).flatten().is_some();
    let Some(connected) =
        dom.set_element_text_single_borrow(id, text, is_live, can_detach_live, detached_out)
    else {
        return false;
    };
    if had_children || !text.is_empty() {
        invalidate_style_elem_cssom(core, dom, host, id);
    }
    if let Some(h) = host
        && h.has_layout_observers()
    {
        h.invalidate_layout(connected);
    }
    core.bump_mutation_epoch();
    true
}

pub(crate) fn ce_mark(
    core: &DomCore,
    dom: &DomTree,
    id: NodeId,
    upgraded: bool,
    connected: bool,
    rid: Option<u32>,
) {
    dom.set_custom_element_defined(id, upgraded);
    let mut states = core.ce_state.borrow_mut();
    if !upgraded && !connected {
        states.remove(&id);
    } else {
        let old = states.get(&id).copied().unwrap_or_default();
        states.insert(
            id,
            CeNodeState {
                upgraded,
                connected,
                registry: rid.unwrap_or(old.registry),
            },
        );
    }
    core.has_ce.set(!states.is_empty());
    core.bump_mutation_epoch();
}

pub(crate) fn ce_upgrade_attrs(
    core: &DomCore,
    dom: &DomTree,
    nid: NodeId,
) -> Vec<(String, String, Option<String>)> {
    let Some(st) = core.ce_state.borrow().get(&nid).copied() else {
        return Vec::new();
    };
    if !st.upgraded || st.registry == 0 {
        return Vec::new();
    }
    dom.with_node(nid, |node| {
        if let NodeData::Element { name, attrs, .. } = &node.data {
            let obs = core
                .ce_observed
                .borrow()
                .get(&st.registry)
                .and_then(|defs| defs.get(name.local.as_str()))
                .cloned();
            obs.map(|list| {
                attrs
                    .iter()
                    .filter(|at| list.iter().any(|o| o == at.name.local.as_str()))
                    .map(|at| {
                        let ns = at.name.ns.as_str();
                        (
                            at.name.local.as_str().to_string(),
                            at.value.clone(),
                            (!ns.is_empty()).then(|| ns.to_string()),
                        )
                    })
                    .collect()
            })
        } else {
            None
        }
    })
    .flatten()
    .unwrap_or_default()
}

// ---- Tree mutation scans (append / insertBefore / remove / subtree / bulk) --

fn mo_emit_insertion(
    core: &DomCore,
    dom: &DomTree,
    parent: NodeId,
    child: NodeId,
    mv: Option<(NodeId, Option<NodeId>, Option<NodeId>)>,
) -> bool {
    if !core.has_mo.get() {
        return false;
    }
    let mut matched = false;
    if let Some((old_parent, mv_prev, mv_next)) = mv {
        matched |= mo_emit(
            core,
            dom,
            "childList",
            old_parent,
            &[],
            &[child],
            None,
            None,
            mv_prev,
            mv_next,
        );
    }
    let (prev, next) = dom
        .with_node(child, |n| (n.prev_sibling, n.next_sibling))
        .unwrap_or((None, None));
    matched |= mo_emit(
        core,
        dom,
        "childList",
        parent,
        &[child],
        &[],
        None,
        None,
        prev,
        next,
    );
    matched
}

fn custom_elements_active(core: &DomCore) -> bool {
    core.ce_observed
        .borrow()
        .values()
        .any(|names| !names.is_empty())
}

fn detached_scan_payload(moved_conn: bool, nd: &NamedDelta) -> DomScanPayload {
    DomScanPayload {
        conn: false,
        moved_conn,
        nd: nd.touched.clone(),
        ..DomScanPayload::default()
    }
}

fn register_connected_meta_csp(
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    parent: NodeId,
    inserted: NodeId,
) {
    let Some(h) = host else {
        return;
    };
    let parent_is_head = dom
        .with_node(parent, |n| {
            n.as_element()
                .is_some_and(|name| name.local.as_str().eq_ignore_ascii_case("head"))
        })
        .unwrap_or(false);
    let inserted_is_head_or_frag = dom
        .with_node(inserted, |n| match &n.data {
            NodeData::DocumentFragment => true,
            NodeData::Element { name, .. } => name.local.as_str().eq_ignore_ascii_case("head"),
            _ => false,
        })
        .unwrap_or(false);
    if !parent_is_head && !inserted_is_head_or_frag {
        return;
    }
    for nid in dom.descendants(inserted) {
        let content_opt = dom
            .with_node(nid, |n| {
                let name = n.as_element()?;
                if !name.local.as_str().eq_ignore_ascii_case("meta") {
                    return None;
                }
                let he = n.get_attribute("http-equiv")?;
                if !he.trim().eq_ignore_ascii_case("content-security-policy") {
                    return None;
                }
                n.get_attribute("content")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .flatten();
        if let Some(content) = content_opt {
            let mut in_head = parent_is_head;
            if !in_head {
                let mut cur = dom.with_node(nid, |n| n.parent).flatten();
                while let Some(anc) = cur {
                    if dom
                        .with_node(anc, |n| {
                            n.as_element()
                                .is_some_and(|el| el.local.as_str().eq_ignore_ascii_case("head"))
                        })
                        .unwrap_or(false)
                    {
                        in_head = true;
                        break;
                    }
                    cur = dom.with_node(anc, |n| n.parent).flatten();
                }
            }
            if in_head {
                let _ = h.csp_meta(Some(&content));
            }
        }
    }
}

fn subtree_has_details(dom: &DomTree, root: NodeId) -> bool {
    for nid in std::iter::once(root).chain(dom.descendants_iter(root)) {
        if dom
            .with_node(nid, |n| {
                n.as_element()
                    .is_some_and(|el| el.local.as_str() == "details")
            })
            .unwrap_or(false)
        {
            return true;
        }
    }
    false
}

#[allow(clippy::too_many_arguments)]
fn scan_insert_impl(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    parent_or_ref: NodeId,
    child_id: NodeId,
    is_insert_before: bool,
    batch: bool,
) -> DomScanPayload {
    core.bump_mutation_epoch();
    let (parent_id, mv, flags, leaf_kind, slot_before) =
        dom.probe_child_insert(parent_or_ref, child_id, is_insert_before);
    let parent_conn = (flags & DomTree::MUT_FLAG_PARENT_CONN) != 0;
    let moved_conn = (flags & DomTree::MUT_FLAG_MOVED_CONN) != 0;
    let parent_in_doc = (flags & DomTree::MUT_FLAG_PARENT_IN_DOC_ORDER) != 0;
    let old_in_doc = (flags & DomTree::MUT_FLAG_OLD_IN_DOC_ORDER) != 0;
    let parent_is_style = (flags & DomTree::MUT_FLAG_PARENT_IS_STYLE) != 0;
    let parent_is_head = (flags & DomTree::MUT_FLAG_PARENT_IS_HEAD) != 0;
    let select_parent = (flags & DomTree::MUT_FLAG_SELECT_PARENT) != 0;
    let child_is_head_or_frag = (flags & DomTree::MUT_FLAG_CHILD_IS_HEAD_OR_FRAG) != 0;
    let child_may_bear_name = (flags & DomTree::MUT_FLAG_CHILD_MAY_BEAR_NAME) != 0;

    if let Some(h) = host
        && h.has_layout_observers()
    {
        h.invalidate_layout(parent_conn || moved_conn);
    }
    let watching = core.has_mo.get();
    let deep_scan = parent_conn || moved_conn || watching || custom_elements_active(core);
    let need_unreg = mv.is_some() && old_in_doc && child_may_bear_name;
    let need_reg = parent_in_doc && child_may_bear_name;
    let mut nd = if need_unreg || need_reg {
        let mut reg = core.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        if need_unreg {
            reg.unregister_subtree(dom, child_id)
        } else {
            NamedDelta::default()
        }
    } else {
        NamedDelta::default()
    };
    if is_insert_before {
        dom.insert_before(parent_or_ref, child_id);
    } else {
        dom.append_child(parent_id, child_id);
    }
    let sc = if !slot_before.is_empty() {
        dom.diff_shadow_root_slots(slot_before)
    } else {
        Vec::new()
    };
    if parent_is_style {
        invalidate_style_elem_cssom(core, dom, host, parent_id);
    }
    if need_reg {
        nd.merge(core.named_reg.borrow_mut().register_subtree(dom, child_id));
    }
    if parent_conn && !moved_conn && (parent_is_head || child_is_head_or_frag) {
        register_connected_meta_csp(dom, host, parent_id, child_id);
    }
    let mo = !batch && watching && mo_emit_insertion(core, dom, parent_id, child_id, mv);
    let mut payload = if deep_scan {
        if leaf_kind != DomTree::MUTATION_LEAF_COMPLEX {
            DomScanPayload {
                conn: parent_conn,
                moved_conn,
                a: vec![child_id.raw() as i32],
                nd: nd.touched,
                ..DomScanPayload::default()
            }
        } else {
            scan_insertion(
                dom,
                parent_id,
                child_id,
                moved_conn,
                &nd,
                &core.ce_state.borrow(),
            )
        }
    } else if leaf_kind != DomTree::MUTATION_LEAF_COMPLEX {
        detached_scan_payload(moved_conn, &nd)
    } else {
        let mut p = detached_scan_payload(moved_conn, &nd);
        let (child_has_kids, child_is_details, child_is_base) = dom
            .with_node(child_id, |n| {
                let has_kids = n.first_child.is_some();
                let (det, base) = n.as_element().map_or((false, false), |el| {
                    let l = el.local.as_str();
                    (l == "details", l == "base")
                });
                (has_kids, det, base)
            })
            .unwrap_or((false, false, false));
        p.has_details = child_is_details || (child_has_kids && subtree_has_details(dom, child_id));
        p.has_base = child_is_base;
        p
    };
    payload.mo = mo;
    payload.sc = sc;
    payload.select_parent = select_parent;
    if parent_conn {
        payload.has_csp = host.is_some_and(|h| h.csp_meta(None));
    }
    payload
}

pub(crate) fn scan_append(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    parent: i32,
    child: i32,
    batch: bool,
) -> DomScanPayload {
    scan_insert_impl(
        core,
        dom,
        host,
        NodeId::new(parent.max(0) as u32),
        NodeId::new(child.max(0) as u32),
        false,
        batch,
    )
}

pub(crate) fn scan_insert_before(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    new_node: i32,
    ref_node: i32,
    batch: bool,
) -> DomScanPayload {
    scan_insert_impl(
        core,
        dom,
        host,
        NodeId::new(ref_node.max(0) as u32),
        NodeId::new(new_node.max(0) as u32),
        true,
        batch,
    )
}

pub(crate) fn scan_remove(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    child: i32,
    expected_parent: i32,
    batch: bool,
) -> Option<DomScanPayload> {
    let child_id = NodeId::new(child.max(0) as u32);
    let expected_opt = (expected_parent >= 0).then(|| NodeId::new(expected_parent as u32));
    let (parent_before, rm_prev, rm_next, flags, leaf_kind, slot_before) =
        dom.probe_child_remove(child_id, expected_opt)?;
    let child_conn = (flags & DomTree::MUT_FLAG_MOVED_CONN) != 0;
    let child_in_doc = (flags & DomTree::MUT_FLAG_OLD_IN_DOC_ORDER) != 0;
    let parent_is_style = (flags & DomTree::MUT_FLAG_PARENT_IS_STYLE) != 0;
    let select_parent = (flags & DomTree::MUT_FLAG_SELECT_PARENT) != 0;
    let child_may_bear_name = (flags & DomTree::MUT_FLAG_CHILD_MAY_BEAR_NAME) != 0;

    if let Some(h) = host
        && h.has_layout_observers()
    {
        h.invalidate_layout(child_conn);
    }
    let watching = core.has_mo.get();
    let need_unreg = child_in_doc && child_may_bear_name;
    if need_unreg {
        core.named_reg.borrow_mut().ensure_primed(dom);
    }
    dom.remove_child(child_id);
    let sc = if !slot_before.is_empty() {
        dom.diff_shadow_root_slots(slot_before)
    } else {
        Vec::new()
    };
    if parent_is_style && let Some(p) = parent_before {
        invalidate_style_elem_cssom(core, dom, host, p);
    }
    let mo = watching
        && !batch
        && parent_before
            .map(|p| {
                mo_emit(
                    core,
                    dom,
                    "childList",
                    p,
                    &[],
                    &[child_id],
                    None,
                    None,
                    rm_prev,
                    rm_next,
                )
            })
            .unwrap_or(false);
    let nd = if need_unreg {
        core.named_reg
            .borrow_mut()
            .unregister_subtree(dom, child_id)
    } else {
        NamedDelta::default()
    };
    let mut payload = match leaf_kind {
        DomTree::MUTATION_LEAF_TEXT_OR_COMMENT => DomScanPayload {
            a: vec![child_id.raw() as i32],
            nd: nd.touched,
            ..DomScanPayload::default()
        },
        DomTree::MUTATION_LEAF_PLAIN_ELEMENT => {
            let raw = child_id.raw() as i32;
            DomScanPayload {
                e: vec![raw],
                a: vec![raw],
                nd: nd.touched,
                ..DomScanPayload::default()
            }
        }
        _ => scan_removal(dom, child_id, &nd, &core.ce_state.borrow()),
    };
    payload.mo = mo;
    payload.sc = sc;
    payload.select_parent = select_parent;
    core.bump_mutation_epoch();
    Some(payload)
}

pub(crate) fn scan_subtree(core: &DomCore, dom: &DomTree, nid: i32) -> DomScanPayload {
    let id = NodeId::new(nid.max(0) as u32);
    let conn = dom
        .shadow_including_root(id)
        .is_some_and(|r| r == dom.document());
    let ce_states = core.ce_state.borrow();
    scan_families(dom, id, conn, false, &NamedDelta::default(), &ce_states)
}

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
        if view.has_shadow_roots() || view.has_template_hosts() {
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
            if a == frag_id {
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
                if parent_conn {
                    promote_nids.push(nid.raw() as i32);
                }
                if let NodeData::Element { name, attrs, .. } = &node.data {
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

pub(crate) fn append_child_detached_fast(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    parent: i32,
    child: i32,
    allow_reparent: bool,
) -> bool {
    if parent < 0 || child < 0 || parent == child || core.has_mo.get() {
        return false;
    }
    let parent_id = NodeId::new(parent as u32);
    let child_id = NodeId::new(child as u32);
    if !dom.append_child_detached_fast(parent_id, child_id, allow_reparent) {
        return false;
    }
    if let Some(h) = host
        && h.has_layout_observers()
    {
        h.invalidate_layout(false);
    }
    core.bump_mutation_epoch();
    true
}

// ---- Zero-TLS IsolateFastPtrs DOM / V8 fast-path bridge helpers -------------

/// Zero-TLS `DomTree` read borrow via `IsolateFastPtrs` (`isolate.get_data(0)`),
/// falling back to `with_dom_tree_ref` in multi-realm / unentered scopes.
#[inline(always)]
pub(crate) fn with_dom_tree_fast<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(crate::dom_direct::DirectDom<'_>) -> R,
) -> Option<R> {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let ptr = fp.realm_state.get();
        if !ptr.is_null() {
            let dom_g = unsafe { &*ptr }.dom_tree.borrow();
            return dom_g.as_ref().map(|d| f(crate::dom_direct::DirectDom(d)));
        }
    }
    crate::dom_direct::with_dom_tree_ref(scope, f)
}

/// Zero-TLS `(DomCore, DomTree, Option<&dyn LayoutStyleHost>)` borrow via
/// `IsolateFastPtrs`, falling back to `with_dom_core_tree_host` when inactive.
#[inline(always)]
pub(crate) fn with_dom_core_tree_host_fast<R>(
    scope: &v8::PinScope<'_, '_>,
    f: impl FnOnce(&DomCore, &DomTree, Option<&dyn LayoutStyleHost>) -> R,
) -> Option<R> {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let ptr = fp.realm_state.get();
        if !ptr.is_null() {
            let st = unsafe { &*ptr };
            let dom_g = st.dom_tree.borrow();
            let dom = dom_g.as_ref()?;
            let core_g = st.dom_core.borrow();
            let host_g = st.layout_host.borrow();
            return Some(f(core_g.as_ref(), dom, host_g.as_deref()));
        }
    }
    super::with_dom_core_tree_host(scope, f)
}

#[inline]
pub(crate) fn subtree_root_in_view(view: &diting_dom::DomReadView<'_>, nid: i32) -> i32 {
    if nid < 0 {
        return nid;
    }
    let has_shadow = view.has_shadow_roots();
    let has_tmpl = view.has_template_hosts();
    let mut cur = NodeId::new(nid as u32);
    for _ in 0..100_000 {
        if let Some(p) = view.get(cur).and_then(|n| n.parent) {
            cur = p;
            continue;
        }
        if has_shadow && let Some(host) = view.shadow_host(cur) {
            cur = host;
            continue;
        }
        if has_tmpl && let Some(thost) = view.template_host(cur) {
            cur = thost;
            continue;
        }
        break;
    }
    cur.raw() as i32
}

/// Zero-TLS live-iframe wrapper promotion check for `!payload.conn` inserts.
/// Returns `true` when `anchor_nid` belongs to a live iframe document and
/// `child_nid`'s subtree was promoted (using an allocation-free `&[child_nid]`
/// slice for leaf nodes).
#[inline]
pub(crate) fn promote_if_live_iframe_fast(
    scope: &mut v8::PinScope<'_, '_>,
    anchor_nid: i32,
    child_nid: i32,
    payload: &DomScanPayload,
    hint_node: Option<(i32, v8::Local<'_, v8::Object>)>,
) -> bool {
    if anchor_nid < 0 || child_nid < 0 {
        return false;
    }
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope) {
        let ptr = fp.realm_state.get();
        if !ptr.is_null() {
            let st = unsafe { &*ptr };
            if !st.dom_wrappers.borrow().has_iframe_roots() {
                return false;
            }
            let (root, child_is_leaf) = {
                let dom_g = st.dom_tree.borrow();
                let Some(dom) = dom_g.as_ref() else {
                    return false;
                };
                let view = dom.read_view();
                let cid = NodeId::new(child_nid as u32);
                let is_leaf = view.get(cid).is_some_and(|n| {
                    n.first_child.is_none()
                        && (!view.has_shadow_roots() || view.shadow_root(cid).is_none())
                        && !matches!(
                            n.data,
                            NodeData::Element {
                                template_contents: Some(_),
                                ..
                            }
                        )
                });
                (subtree_root_in_view(&view, anchor_nid), is_leaf)
            };
            if !st.dom_wrappers.borrow().is_iframe_root(root) {
                return false;
            }
            if child_is_leaf {
                st.dom_wrappers
                    .borrow_mut()
                    .promote_nids(scope, &[child_nid], hint_node);
            } else if !payload.a.is_empty() {
                st.dom_wrappers
                    .borrow_mut()
                    .promote_nids(scope, &payload.a, hint_node);
            } else {
                crate::dom_wrapper::wrapper_promote_subtree(scope, child_nid, hint_node);
            }
            return true;
        }
    }
    if crate::dom_wrapper::wrapper_is_in_live_iframe(scope, anchor_nid) {
        crate::dom_wrapper::wrapper_promote_subtree(scope, child_nid, hint_node);
        return true;
    }
    false
}

/// Zero-TLS detached-append iframe guard for `foreign_doc_state == 1`: returns
/// `Some(has_pending_gc)` iff neither `pnid` nor `cnid` is in a live iframe
/// document and `cnid` is not a document root.
#[inline]
pub(crate) fn check_detached_iframe_fast(
    scope: &v8::PinScope<'_, '_>,
    pnid: i32,
    cnid: i32,
) -> Option<bool> {
    if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(scope)
        && !fp.realm_state.get().is_null()
    {
        let st = unsafe { &*fp.realm_state.get() };
        let (is_doc_root, has_iframes, has_gc) = {
            let tbl = st.dom_wrappers.borrow();
            (
                tbl.is_doc_root_nid(cnid),
                tbl.has_iframe_roots(),
                tbl.has_pending_gc(),
            )
        };
        if is_doc_root {
            return None;
        }
        if has_iframes {
            let (rp, rc) = {
                let dom_g = st.dom_tree.borrow();
                let view = dom_g.as_ref()?.read_view();
                (
                    subtree_root_in_view(&view, pnid),
                    subtree_root_in_view(&view, cnid),
                )
            };
            let tbl = st.dom_wrappers.borrow();
            if tbl.is_iframe_root(rp) || tbl.is_iframe_root(rc) {
                return None;
            }
        }
        return Some(has_gc);
    }
    if crate::dom_wrapper::is_doc_root_nid(scope, cnid)
        || crate::dom_wrapper::wrapper_is_in_live_iframe(scope, pnid)
        || crate::dom_wrapper::wrapper_is_in_live_iframe(scope, cnid)
    {
        return None;
    }
    Some(true)
}

#[inline]
pub(crate) fn fmt_i32_ascii(n: i32, buf: &mut [u8; 16]) -> &str {
    let neg = n < 0;
    let mut mag = if neg {
        n.wrapping_neg() as u32
    } else {
        n as u32
    };
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (mag % 10) as u8;
        mag /= 10;
        if mag == 0 {
            break;
        }
    }
    if neg {
        i -= 1;
        buf[i] = b'-';
    }
    std::str::from_utf8(&buf[i..]).unwrap_or("0")
}

#[inline(never)]
fn with_v8_str_large<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    s: v8::Local<'_, v8::String>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>, &str) -> R,
) -> R {
    let mut med = [0u8; 2048];
    if let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut med) {
        return f(scope, a);
    }
    let mut buf = [std::mem::MaybeUninit::<u8>::uninit(); 256];
    let cow = s.to_rust_cow_lossy(scope, &mut buf);
    f(scope, &cow)
}

/// Tiered zero-heap V8 string reader: `""` for empty, 128-byte stack buffer
/// for short ASCII values, and cold 2KB/UTF-8 fallback for larger strings.
#[inline]
pub(crate) fn with_v8_str_fast<'s, 'i, R>(
    scope: &mut v8::PinScope<'s, 'i>,
    s: v8::Local<'_, v8::String>,
    f: impl FnOnce(&mut v8::PinScope<'s, 'i>, &str) -> R,
) -> R {
    let len = s.length();
    if len == 0 {
        return f(scope, "");
    }
    if len <= 128 && s.is_onebyte() {
        let mut small = [0u8; 128];
        if let Some(a) = crate::dom_wrapper::v8_str_ascii_fast(scope, s, &mut small) {
            return f(scope, a);
        }
    }
    with_v8_str_large(scope, s, f)
}

#[inline]
fn try_fast_set_attr_str(
    isolate: &v8::Isolate,
    nid: i32,
    n_s: &str,
    val_str: &str,
    any_surr: bool,
) -> Option<(bool, DomAttrWrite)> {
    let has_surr_or_cr = if let Some(fp) = crate::dom_wrapper::fast_ptrs_from_iso(isolate) {
        let w = fp.wrappers.get();
        w.is_null() || unsafe { &*w }.borrow().has_surrogate_or_creation_realm(nid)
    } else {
        let addr = diting_runtime::isolate_identity(isolate);
        (any_surr && crate::dom_wrapper::has_surrogate_attrs_by_addr(addr))
            || crate::dom_wrapper::needs_attr_realm_slow_path_by_addr(addr, nid)
    };
    if has_surr_or_cr
        && any_surr
        && crate::dom_wrapper::has_surrogate_attrs_by_addr(diting_runtime::isolate_identity(
            isolate,
        ))
    {
        return None;
    }
    crate::dom_wrapper::with_fast_dom_core_tree(isolate, |c, dom, h| {
        let existed = !has_surr_or_cr
            || dom
                .with_node(NodeId::new(nid as u32), |n| n.get_attribute(n_s).is_some())
                .unwrap_or(false);
        (
            existed,
            c.set_attribute(dom, Some(h), nid, n_s, val_str, ""),
        )
    })
}

/// Zero-TLS V8 Fast API `Element.prototype.setAttribute` writer supporting
/// tiered ASCII string buffers and `v8::Int32` values.
#[inline]
pub(crate) fn try_fast_set_attr_exec(
    isolate: &v8::Isolate,
    nid: i32,
    n_s: &str,
    val: v8::Local<v8::Value>,
    any_surr: bool,
) -> Option<(bool, DomAttrWrite)> {
    if let Ok(val_s) = v8::Local::<v8::String>::try_from(val) {
        if !val_s.is_onebyte() {
            return None;
        }
        let len = val_s.length();
        if len == 0 {
            return try_fast_set_attr_str(isolate, nid, n_s, "", any_surr);
        }
        if len <= 128 {
            let mut small = [0u8; 128];
            let s = crate::dom_wrapper::v8_str_ascii_fast(isolate, val_s, &mut small)?;
            return try_fast_set_attr_str(isolate, nid, n_s, s, any_surr);
        }
        if len <= 2048 {
            let mut med = [0u8; 2048];
            let s = crate::dom_wrapper::v8_str_ascii_fast(isolate, val_s, &mut med)?;
            return try_fast_set_attr_str(isolate, nid, n_s, s, any_surr);
        }
        let mut heap = vec![0u8; len];
        let s = crate::dom_wrapper::v8_str_ascii_fast(isolate, val_s, &mut heap)?;
        return try_fast_set_attr_str(isolate, nid, n_s, s, any_surr);
    }
    let val_i = v8::Local::<v8::Int32>::try_from(val).ok()?;
    let mut ibuf = [0u8; 16];
    try_fast_set_attr_str(
        isolate,
        nid,
        n_s,
        fmt_i32_ascii(val_i.value(), &mut ibuf),
        any_surr,
    )
}
