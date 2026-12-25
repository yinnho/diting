//! Pure-DOM mutation & scan pipelines running directly on [`DomTree`] + [`DomCore`],
//! calling [`LayoutStyleHost`] ONLY for layout invalidation, `<style>` CSSOM invalidation,
//! or `<meta http-equiv="Content-Security-Policy">` registration.

use diting_dom::{DomTree, NodeData, NodeId};

use crate::layout_host::{
    DomAttrWrite, DomBulkInsertResult, DomCeAttrRecord, DomDetachedHtmlResult, DomHtmlWrite,
    DomScanPayload, LayoutStyleHost,
};

use super::mo::{mo_emit, mo_emit_with_ns};
use super::named_reg::NamedDelta;
use super::scan::{
    diff_shadow_slots, scan_families, scan_insertion, scan_removal, shadow_conn,
    snapshot_affected_shadow_slots,
};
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

fn script_nodes_including_template_contents(dom: &DomTree, root: NodeId) -> Vec<NodeId> {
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

fn invalidate_style_elem_cssom(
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
    if let Some(h) = host {
        if h.has_layout_observers() && is_null_ns {
            h.invalidate_attr_layout(nid, name, Some(value), ns_opt);
        }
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
    let track_slots = is_null_ns && (name == "slot" || name == "name") && dom.has_shadow_roots();
    let slot_roots = if track_slots {
        let mut r = vec![node_id];
        if let Some(p) = dom.with_node(node_id, |n| n.parent).flatten() {
            r.push(p);
        }
        r
    } else {
        Vec::new()
    };
    let slot_before = if track_slots {
        snapshot_affected_shadow_slots(dom, &slot_roots)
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
    if track_slots {
        let sc = diff_shadow_slots(dom, slot_before, &slot_roots);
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
    if let Some(h) = host {
        if h.has_layout_observers() && is_null_ns {
            h.invalidate_attr_layout(nid, name, None, has_ns.then_some(ns));
        }
    }
    let old = dom.get_node(node_id).and_then(|n| {
        if has_ns {
            n.get_attribute_ns(ns_opt.unwrap_or(""), name)
                .map(|s| s.to_string())
        } else {
            n.get_attribute(name).map(|s| s.to_string())
        }
    });
    let track_slots =
        !has_ns && (name == "slot" || name == "name") && dom.read_view().has_shadow_roots();
    let slot_roots = if track_slots {
        let mut r = vec![node_id];
        if let Some(p) = dom.with_node(node_id, |n| n.parent).flatten() {
            r.push(p);
        }
        r
    } else {
        Vec::new()
    };
    let slot_before = if track_slots {
        snapshot_affected_shadow_slots(dom, &slot_roots)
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
    let sc = if track_slots {
        diff_shadow_slots(dom, slot_before, &slot_roots)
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
    if let Some(h) = host {
        if h.has_layout_observers() {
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

pub(crate) fn set_element_text_fast_checked(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    nid: i32,
    text: &str,
    is_live: &dyn Fn(i32) -> bool,
) -> bool {
    if nid < 0 || core.has_mo.get() {
        return false;
    }
    let id = NodeId::new(nid as u32);
    let had_children = dom.with_node(id, |n| n.first_child).flatten().is_some();
    let Some(connected) = dom.set_element_text_single_borrow(id, text, is_live) else {
        return false;
    };
    if had_children || !text.is_empty() {
        invalidate_style_elem_cssom(core, dom, host, id);
    }
    if let Some(h) = host {
        if h.has_layout_observers() {
            h.invalidate_layout(connected);
        }
    }
    core.bump_mutation_epoch();
    true
}

pub(crate) fn set_inner_html_impl(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    target: NodeId,
    html: &str,
    allow_dsd: bool,
    contextual_ctx: Option<Option<NodeId>>,
) -> DomHtmlWrite {
    let is_contextual = contextual_ctx.is_some();
    if let Some(h) = host {
        h.invalidate_layout(dom.is_connected(target));
    }
    let children = dom.children(target);
    let mut nd = {
        let mut reg = core.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        let mut d = NamedDelta::default();
        for child in &children {
            d.merge(reg.unregister_subtree(dom, *child));
        }
        d
    };
    let slot_before = snapshot_affected_shadow_slots(dom, &[target]);
    let had_children = !children.is_empty();
    for child in children {
        dom.detach(child);
    }
    if had_children || !html.is_empty() {
        invalidate_style_elem_cssom(core, dom, host, target);
    }
    let is_html_elem = !is_contextual
        && dom
            .with_node(target, |node| match &node.data {
                NodeData::Element { name, .. } => {
                    name.local.as_str().eq_ignore_ascii_case("html")
                        && &*name.ns == "http://www.w3.org/1999/xhtml"
                }
                _ => false,
            })
            .unwrap_or(false);
    if !html.is_empty() || is_html_elem {
        let fragment = if let Some(ctx_nid) = contextual_ctx {
            let ctx_name = ctx_nid.and_then(|cid| {
                dom.with_node(cid, |node| match &node.data {
                    NodeData::Element { name, .. }
                        if !name.local.as_str().eq_ignore_ascii_case("html") =>
                    {
                        Some(name.clone())
                    }
                    _ => None,
                })
                .flatten()
            });
            match ctx_name {
                Some(name) => diting_dom::parse_fragment_without_dsd_with_context(html, name),
                None => diting_dom::parse_fragment_without_dsd(html),
            }
        } else {
            let target_context = dom.with_node(target, |node| match &node.data {
                NodeData::Element { name, .. } => Some(Ok(name.clone())),
                NodeData::DocumentFragment => Some(Err(())),
                _ => None,
            });
            match (target_context.flatten(), allow_dsd) {
                (Some(Ok(name)), true) => diting_dom::parse_fragment_with_context(html, name),
                (Some(Ok(name)), false) => {
                    diting_dom::parse_fragment_without_dsd_with_context(html, name)
                }
                (Some(Err(())), true) => diting_dom::parse_template_fragment(html),
                (Some(Err(())), false) => diting_dom::parse_template_fragment_without_dsd(html),
                (None, true) => diting_dom::parse_fragment(html),
                (None, false) => diting_dom::parse_fragment_without_dsd(html),
            }
        };
        let import_root = fragment.fragment_root();
        dom.import_children_from(target, &fragment, import_root);
        for child in dom.children(target) {
            if !is_contextual {
                mark_script_subtree_started(core, dom, child);
            } else {
                let eof_scripts: Vec<NodeId> = script_nodes_including_template_contents(dom, child)
                    .into_iter()
                    .filter(|&id| dom.is_eof_unclosed_script(id))
                    .collect();
                core.already_started_scripts
                    .borrow_mut()
                    .extend(eof_scripts);
            }
        }
    }
    {
        let mut reg = core.named_reg.borrow_mut();
        for child in dom.children(target) {
            nd.merge(reg.register_subtree(dom, child));
        }
    }
    let sc = diff_shadow_slots(dom, slot_before, &[target]);
    core.bump_mutation_epoch();
    DomHtmlWrite { nd: nd.touched, sc }
}

fn unwrap_contextual_xhtml_shells(frag: &DomTree, parent: NodeId) {
    for child in frag.children(parent) {
        let is_xhtml_shell = frag
            .with_node(child, |n| match &n.data {
                NodeData::Element { name, .. } => {
                    &*name.ns == "http://www.w3.org/1999/xhtml"
                        && matches!(name.local.as_str(), "html" | "head" | "body")
                }
                _ => false,
            })
            .unwrap_or(false);
        if is_xhtml_shell {
            unwrap_contextual_xhtml_shells(frag, child);
            for gk in frag.children(child) {
                frag.detach(gk);
                frag.insert_before(child, gk);
            }
            frag.detach(child);
        }
    }
}

pub(crate) fn set_xml_fragment_impl(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    target: NodeId,
    ctx: Option<NodeId>,
    xml: &str,
    is_contextual: bool,
) -> Result<DomHtmlWrite, String> {
    let in_scope_ns = ctx
        .map(|cid| diting_dom::collect_in_scope_xml_ns(dom, cid))
        .unwrap_or_default();
    let fragment =
        diting_dom::parse_xml_fragment_strict(xml, in_scope_ns).map_err(|e| e.message)?;
    if is_contextual {
        unwrap_contextual_xhtml_shells(&fragment, fragment.document());
    }
    if let Some(h) = host {
        h.invalidate_layout(dom.is_connected(target));
    }
    let children = dom.children(target);
    let mut nd = {
        let mut reg = core.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        let mut d = NamedDelta::default();
        for child in &children {
            d.merge(reg.unregister_subtree(dom, *child));
        }
        d
    };
    let slot_before = snapshot_affected_shadow_slots(dom, &[target]);
    let had_children = !children.is_empty();
    for child in children {
        dom.detach(child);
    }
    if had_children
        || fragment
            .with_node(fragment.document(), |n| n.first_child)
            .flatten()
            .is_some()
    {
        invalidate_style_elem_cssom(core, dom, host, target);
    }
    dom.import_children_from(target, &fragment, fragment.document());
    if !is_contextual {
        for child in dom.children(target) {
            mark_script_subtree_started(core, dom, child);
        }
    }
    {
        let mut reg = core.named_reg.borrow_mut();
        for child in dom.children(target) {
            nd.merge(reg.register_subtree(dom, child));
        }
    }
    let sc = diff_shadow_slots(dom, slot_before, &[target]);
    core.bump_mutation_epoch();
    Ok(DomHtmlWrite { nd: nd.touched, sc })
}

pub(crate) fn parse_detached_html(
    core: &DomCore,
    dom: &DomTree,
    target: NodeId,
    html: &str,
    allow_dsd: bool,
) -> DomDetachedHtmlResult {
    for child in dom.children(target) {
        dom.detach(child);
    }
    let parsed = diting_dom::parse_html_with_options(html, false, allow_dsd);
    let mut doctype_info: Option<[String; 3]> = None;
    let mut parsed_html: Option<NodeId> = None;
    for child in parsed.children(parsed.document()) {
        parsed.with_node(child, |n| match &n.data {
            NodeData::Doctype {
                name,
                public_id,
                system_id,
            } if doctype_info.is_none() => {
                doctype_info = Some([name.clone(), public_id.clone(), system_id.clone()]);
            }
            NodeData::Element { name, .. }
                if parsed_html.is_none() && name.local.as_str().eq_ignore_ascii_case("html") =>
            {
                parsed_html = Some(child);
            }
            _ => {}
        });
    }
    if let Some(src_html) = parsed_html {
        let src_attrs = parsed
            .with_node(src_html, |n| match &n.data {
                NodeData::Element { attrs, .. } => attrs.clone(),
                _ => Vec::new(),
            })
            .unwrap_or_default();
        dom.with_node_mut(target, |n| {
            if let NodeData::Element { attrs, .. } = &mut n.data {
                *attrs = src_attrs;
            }
        });
        dom.import_children_from(target, &parsed, src_html);
        mark_script_subtree_started(core, dom, target);
    }
    DomDetachedHtmlResult {
        dt: doctype_info,
        quirks: parsed.is_quirks(),
    }
}

pub(crate) fn parse_detached_xml(
    core: &DomCore,
    dom: &DomTree,
    xml: &str,
) -> Result<crate::layout_host::DomDetachedXmlResult, String> {
    let parsed = diting_dom::parse_xml_strict(xml).map_err(|e| e.message)?;
    let mut doctype_info: Option<[String; 3]> = None;
    let mut parsed_root: Option<NodeId> = None;
    for child in parsed.children(parsed.document()) {
        parsed.with_node(child, |n| match &n.data {
            NodeData::Doctype {
                name,
                public_id,
                system_id,
            } if doctype_info.is_none() => {
                doctype_info = Some([name.clone(), public_id.clone(), system_id.clone()]);
            }
            NodeData::Element { .. } if parsed_root.is_none() => {
                parsed_root = Some(child);
            }
            _ => {}
        });
    }
    let src_root = parsed_root
        .ok_or_else(|| "error on line 1: document must have a root element".to_string())?;
    let root_id = dom
        .import_detached_subtree_from(&parsed, src_root)
        .ok_or_else(|| "error while importing parsed XML tree".to_string())?;
    mark_script_subtree_started(core, dom, root_id);
    Ok(crate::layout_host::DomDetachedXmlResult {
        root_id: root_id.raw() as i32,
        dt: doctype_info,
    })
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

fn move_removal_context(
    dom: &DomTree,
    nid: NodeId,
) -> Option<(NodeId, Option<NodeId>, Option<NodeId>)> {
    dom.get_node(nid).and_then(|n| {
        n.parent
            .map(|old_parent| (old_parent, n.prev_sibling, n.next_sibling))
    })
}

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
        .get_node(child)
        .map(|n| (n.prev_sibling, n.next_sibling))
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

fn is_select_or_optgroup(dom: &DomTree, nid: NodeId) -> bool {
    dom.with_node(nid, |n| {
        n.as_element()
            .is_some_and(|el| matches!(el.local.as_str(), "select" | "optgroup"))
    })
    .unwrap_or(false)
}

fn is_base_el(dom: &DomTree, nid: NodeId) -> bool {
    dom.with_node(nid, |n| {
        n.as_element().is_some_and(|el| el.local.as_str() == "base")
    })
    .unwrap_or(false)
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

pub(crate) fn scan_append(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    parent: i32,
    child: i32,
    batch: bool,
) -> DomScanPayload {
    core.bump_mutation_epoch();
    let parent_id = NodeId::new(parent.max(0) as u32);
    let child_id = NodeId::new(child.max(0) as u32);
    if let Some(h) = host {
        if h.has_layout_observers() {
            h.invalidate_layout(dom.is_connected(parent_id) || dom.is_connected(child_id));
        }
    }
    let has_shadow_roots = dom.read_view().has_shadow_roots();
    let (moved_conn, parent_conn) = if has_shadow_roots {
        (shadow_conn(dom, child_id), shadow_conn(dom, parent_id))
    } else {
        (dom.is_connected(child_id), dom.is_connected(parent_id))
    };
    let watching = core.has_mo.get();
    let deep_scan = parent_conn || moved_conn || watching || custom_elements_active(core);
    let mv = move_removal_context(dom, child_id);
    let mut nd = if (mv.is_some() && moved_conn) || parent_conn {
        let mut reg = core.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        if mv.is_some() && moved_conn {
            reg.unregister_subtree(dom, child_id)
        } else {
            NamedDelta::default()
        }
    } else {
        NamedDelta::default()
    };
    let slot_before = if has_shadow_roots {
        let mut slot_roots = vec![parent_id, child_id];
        if let Some((old_p, _, _)) = mv {
            slot_roots.push(old_p);
        }
        snapshot_affected_shadow_slots(dom, &slot_roots)
    } else {
        Vec::new()
    };
    dom.append_child(parent_id, child_id);
    let sc = if has_shadow_roots {
        diff_shadow_slots(dom, slot_before, &[parent_id, child_id])
    } else {
        Vec::new()
    };
    let (parent_is_style, select_parent) = dom
        .with_node(parent_id, |n| {
            n.as_element().map_or((false, false), |el| {
                let l = el.local.as_str();
                (l == "style", matches!(l, "select" | "optgroup"))
            })
        })
        .unwrap_or((false, false));
    if parent_is_style {
        invalidate_style_elem_cssom(core, dom, host, parent_id);
    }
    if parent_conn {
        nd.merge(core.named_reg.borrow_mut().register_subtree(dom, child_id));
        if !moved_conn {
            register_connected_meta_csp(dom, host, parent_id, child_id);
        }
    }
    let mo = !batch && watching && mo_emit_insertion(core, dom, parent_id, child_id, mv);
    let mut payload = if deep_scan {
        scan_insertion(
            dom,
            parent_id,
            child_id,
            moved_conn,
            &nd,
            &core.ce_state.borrow(),
        )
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
    if !payload.has_base {
        payload.has_base = is_base_el(dom, child_id);
    }
    if parent_conn {
        payload.has_csp = host.is_some_and(|h| h.csp_meta(None));
    }
    payload
}

pub(crate) fn scan_insert_before(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    new_node: i32,
    ref_node: i32,
    batch: bool,
) -> DomScanPayload {
    core.bump_mutation_epoch();
    let new_id = NodeId::new(new_node.max(0) as u32);
    let ref_id = NodeId::new(ref_node.max(0) as u32);
    if let Some(h) = host {
        if h.has_layout_observers() {
            h.invalidate_layout(dom.is_connected(ref_id) || dom.is_connected(new_id));
        }
    }
    let moved_conn = shadow_conn(dom, new_id);
    let parent = dom
        .with_node(ref_id, |n| n.parent)
        .flatten()
        .unwrap_or(ref_id);
    let parent_conn = shadow_conn(dom, parent);
    let deep_scan = parent_conn || moved_conn || core.has_mo.get() || custom_elements_active(core);
    let mv = move_removal_context(dom, new_id);
    let mut nd = {
        let mut reg = core.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        if mv.is_some() && moved_conn {
            reg.unregister_subtree(dom, new_id)
        } else {
            NamedDelta::default()
        }
    };
    let mut slot_roots = vec![parent, new_id];
    if let Some((old_p, _, _)) = mv {
        slot_roots.push(old_p);
    }
    let slot_before = snapshot_affected_shadow_slots(dom, &slot_roots);
    dom.insert_before(ref_id, new_id);
    let sc = diff_shadow_slots(dom, slot_before, &[parent, new_id]);
    invalidate_style_elem_cssom(core, dom, host, parent);
    if parent_conn {
        nd.merge(core.named_reg.borrow_mut().register_subtree(dom, new_id));
        if !moved_conn {
            register_connected_meta_csp(dom, host, parent, new_id);
        }
    }
    let mo = !batch && mo_emit_insertion(core, dom, parent, new_id, mv);
    let mut payload = if deep_scan {
        scan_insertion(
            dom,
            parent,
            new_id,
            moved_conn,
            &nd,
            &core.ce_state.borrow(),
        )
    } else {
        let mut p = detached_scan_payload(moved_conn, &nd);
        p.has_details = subtree_has_details(dom, new_id);
        p
    };
    payload.mo = mo;
    payload.sc = sc;
    payload.select_parent = is_select_or_optgroup(dom, parent);
    if !payload.has_base {
        payload.has_base = is_base_el(dom, new_id);
    }
    if parent_conn {
        payload.has_csp = host.is_some_and(|h| h.csp_meta(None));
    }
    payload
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
    if expected_parent >= 0 {
        let actual_p = dom.with_node(child_id, |n| n.parent).flatten();
        if actual_p != Some(NodeId::new(expected_parent as u32)) {
            return None;
        }
    }
    if let Some(h) = host {
        if h.has_layout_observers() {
            h.invalidate_layout(dom.is_connected(child_id));
        }
    }
    let watching = core.has_mo.get();
    let (rm_parent, rm_prev, rm_next) = if watching {
        dom.get_node(child_id)
            .map(|n| (n.parent, n.prev_sibling, n.next_sibling))
            .unwrap_or((None, None, None))
    } else {
        (None, None, None)
    };
    {
        let mut reg = core.named_reg.borrow_mut();
        reg.ensure_primed(dom);
    }
    let parent_before = dom.with_node(child_id, |n| n.parent).flatten();
    let mut slot_roots = vec![child_id];
    if let Some(p) = parent_before {
        slot_roots.push(p);
    }
    let slot_before = snapshot_affected_shadow_slots(dom, &slot_roots);
    dom.remove_child(child_id);
    let sc = diff_shadow_slots(dom, slot_before, &slot_roots);
    if let Some(p) = parent_before {
        invalidate_style_elem_cssom(core, dom, host, p);
    }
    let mo = watching
        && !batch
        && rm_parent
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
    let nd = core
        .named_reg
        .borrow_mut()
        .unregister_subtree(dom, child_id);
    let mut payload = scan_removal(dom, child_id, &nd, &core.ce_state.borrow());
    payload.mo = mo;
    payload.sc = sc;
    payload.select_parent = parent_before.is_some_and(|p| is_select_or_optgroup(dom, p));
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
                            | "input"
                            | "template"
                    ) || local.contains('-')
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

    if let Some(h) = host {
        if h.has_layout_observers() {
            h.invalidate_layout(parent_conn);
        }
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
    if let Some(h) = host {
        if h.has_layout_observers() {
            h.invalidate_layout(false);
        }
    }
    core.bump_mutation_epoch();
    true
}
