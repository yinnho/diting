//! HTML/XML fragment and detached document parsing mutations split out of
//! `dom_core/mutate.rs` to stay well below the 1,500-line cap and return
//! detached child subtree `NodeId`s for `DomWrapperTable` demotion.

use diting_dom::tree::DomReadView;
use diting_dom::{DomTree, NodeData, NodeId};

use crate::layout_host::{
    DomDetachedHtmlResult, DomDetachedXmlResult, DomHtmlWrite, LayoutStyleHost,
};

use super::DomCore;
use super::mutate::{
    invalidate_style_elem_cssom, mark_script_subtree_started,
    script_nodes_including_template_contents,
};
use super::named_reg::NamedDelta;
use super::scan::{diff_shadow_slots, snapshot_affected_shadow_slots};

fn collect_detached_subtree_nids_and_stats_view(
    view: &DomReadView<'_>,
    roots: &[NodeId],
    count_inline_styles: bool,
) -> (Vec<i32>, Option<(usize, usize, bool)>) {
    if roots.is_empty() {
        return (Vec::new(), Some((0, 0, false)));
    }
    let has_shadow = view.has_shadow_roots();
    let shadow_single = if has_shadow {
        view.shadow_host_single()
    } else {
        None
    };
    let has_tpl = view.has_template_hosts();
    let cap = view.node_slot_count().min(200_000);
    let mut out = Vec::with_capacity(roots.len().saturating_mul(8).min(cap));
    let mut extra_roots: Vec<NodeId> = Vec::new();
    let mut old_inline = 0usize;
    let mut old_ss = 0usize;
    let mut old_has_id = false;
    let mut touched_shadow = false;
    let mut steps = 0usize;
    let mut truncated = false;

    // Single stackless preorder walk over the light-tree roots. Counts inline
    // styles, `<style>`/`<link>` elements, and non-empty null-ns `id`
    // attributes in the same pass, while lazily collecting any shadow roots or
    // inert `<template>` contents actually hit inside `roots` into
    // `extra_roots` (zero allocation when none are encountered).
    for &root in roots {
        let mut cur = root;
        loop {
            steps += 1;
            if steps > cap {
                truncated = true;
                break;
            }
            out.push(cur.raw() as i32);
            let Some(cur_node) = view.get(cur) else {
                break;
            };
            if let NodeData::Element {
                name,
                attrs,
                template_contents,
                ..
            } = &cur_node.data
            {
                if name.local == diting_dom::diting_html5ever::local_name!("style")
                    || name.local == diting_dom::diting_html5ever::local_name!("link")
                {
                    old_ss += 1;
                } else {
                    let b = name.local.as_bytes();
                    if (b.len() == 5 && (b[0] | 0x20) == b's' && b.eq_ignore_ascii_case(b"style"))
                        || (b.len() == 4
                            && (b[0] | 0x20) == b'l'
                            && b.eq_ignore_ascii_case(b"link"))
                    {
                        old_ss += 1;
                    }
                }
                if !count_inline_styles {
                    if !old_has_id && !attrs.is_empty() {
                        for a in attrs {
                            if a.name.local == diting_dom::diting_html5ever::local_name!("id")
                                && a.name.ns.is_empty()
                                && !a.value.is_empty()
                            {
                                old_has_id = true;
                                break;
                            }
                        }
                    }
                } else if !attrs.is_empty() {
                    let mut elem_has_style = false;
                    for a in attrs {
                        if !a.name.ns.is_empty() {
                            continue;
                        }
                        if !elem_has_style
                            && a.name.local == diting_dom::diting_html5ever::local_name!("style")
                        {
                            elem_has_style = true;
                            old_inline += 1;
                            if old_has_id {
                                break;
                            }
                        } else if !old_has_id
                            && a.name.local == diting_dom::diting_html5ever::local_name!("id")
                            && !a.value.is_empty()
                        {
                            old_has_id = true;
                            if elem_has_style {
                                break;
                            }
                        }
                    }
                }
                if has_tpl && let Some(tc) = *template_contents {
                    extra_roots.push(tc);
                }
                if has_shadow
                    && let Some(sr) = match shadow_single {
                        Some(sh) => (cur == sh).then(|| view.shadow_root(cur)).flatten(),
                        None => view.shadow_root(cur),
                    }
                {
                    touched_shadow = true;
                    extra_roots.push(sr);
                }
            }
            if let Some(child) = cur_node.first_child
                && child != cur
            {
                cur = child;
                continue;
            }
            if cur == root {
                break;
            }
            if let Some(next) = cur_node.next_sibling
                && next != cur
            {
                cur = next;
                continue;
            }
            let mut parent = cur_node.parent;
            loop {
                let Some(p) = parent else {
                    cur = root;
                    break;
                };
                if p == root {
                    cur = root;
                    break;
                }
                let Some(pnode) = view.get(p) else {
                    cur = root;
                    break;
                };
                if let Some(next) = pnode.next_sibling
                    && next != p
                {
                    cur = next;
                    break;
                }
                parent = pnode.parent.filter(|&gp| gp != p);
            }
            if cur == root {
                break;
            }
        }
        if truncated {
            break;
        }
    }

    // Drain any shadow-root or inert `<template>` subtrees hit above solely to
    // demote their wrappers. Inert template contents never contribute to
    // style/id summaries, and any shadow hit already cleared the summary via
    // `touched_shadow`.
    while let Some(root) = extra_roots.pop() {
        if truncated {
            break;
        }
        let mut cur = root;
        loop {
            steps += 1;
            if steps > cap {
                truncated = true;
                break;
            }
            out.push(cur.raw() as i32);
            let Some(cur_node) = view.get(cur) else {
                break;
            };
            if let NodeData::Element {
                template_contents, ..
            } = &cur_node.data
            {
                if has_tpl && let Some(tc) = *template_contents {
                    extra_roots.push(tc);
                }
                if has_shadow && let Some(sr) = view.shadow_root(cur) {
                    extra_roots.push(sr);
                }
            }
            if let Some(child) = cur_node.first_child
                && child != cur
            {
                cur = child;
                continue;
            }
            if cur == root {
                break;
            }
            if let Some(next) = cur_node.next_sibling
                && next != cur
            {
                cur = next;
                continue;
            }
            let mut parent = cur_node.parent;
            loop {
                let Some(p) = parent else {
                    cur = root;
                    break;
                };
                if p == root {
                    cur = root;
                    break;
                }
                let Some(pnode) = view.get(p) else {
                    cur = root;
                    break;
                };
                if let Some(next) = pnode.next_sibling
                    && next != p
                {
                    cur = next;
                    break;
                }
                parent = pnode.parent.filter(|&gp| gp != p);
            }
            if cur == root {
                break;
            }
        }
    }

    let summary = (!touched_shadow && !truncated).then_some((old_inline, old_ss, old_has_id));
    (out, summary)
}

#[inline]
fn collect_detached_subtree_nids(dom: &DomTree, roots: &[NodeId]) -> Vec<i32> {
    if roots.is_empty() {
        return Vec::new();
    }
    let view = dom.read_view();
    collect_detached_subtree_nids_and_stats_view(&view, roots, false).0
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
    let (target_connected, is_html_elem, children, detached, detached_roots, old_style_summary) = {
        let view = dom.read_view();
        let target_connected = view.is_connected(target);
        let target_node = view.get(target);
        let is_html_elem = !is_contextual
            && target_node.is_some_and(|node| match &node.data {
                NodeData::Element { name, .. } => {
                    name.local.as_str().eq_ignore_ascii_case("html")
                        && &*name.ns == "http://www.w3.org/1999/xhtml"
                }
                _ => false,
            });
        let mut children = Vec::new();
        let mut det_roots = Vec::new();
        if let Some(tn) = target_node
            && tn.first_child.is_some()
        {
            let cap = view.node_slot_count();
            let est = (tn.child_count as usize).min(cap);
            children.reserve(est);
            det_roots.reserve(est);
            let mut cur = tn.first_child;
            while let Some(cid) = cur {
                if children.len() >= cap {
                    break;
                }
                children.push(cid);
                det_roots.push(cid.raw() as i32);
                cur = view.get(cid).and_then(|cn| cn.next_sibling);
            }
        }
        if !children.is_empty() {
            let (det, summary) =
                collect_detached_subtree_nids_and_stats_view(&view, &children, target_connected);
            (
                target_connected,
                is_html_elem,
                children,
                det,
                det_roots,
                summary,
            )
        } else {
            (
                target_connected,
                is_html_elem,
                children,
                Vec::new(),
                det_roots,
                Some((0, 0, false)),
            )
        }
    };
    if let Some(h) = host {
        h.invalidate_layout(target_connected);
    }
    let had_children = !children.is_empty();
    let mut nd = if had_children && target_connected {
        let mut reg = core.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        let mut d = NamedDelta::default();
        for child in &children {
            d.merge(reg.unregister_subtree(dom, *child));
        }
        d
    } else {
        NamedDelta::default()
    };
    let slot_before = snapshot_affected_shadow_slots(dom, &[target]);
    let mut need_named_register = true;
    let fast_res = if !allow_dsd && !is_contextual && !is_html_elem && !html.is_empty() {
        super::fast_html_parse::try_fast_replace_fragment_into_with_old_summary(
            dom,
            target,
            html,
            had_children,
            old_style_summary,
        )
    } else {
        None
    };
    let fast_html_flags = if let Some(stats) = fast_res {
        if had_children || !html.is_empty() {
            invalidate_style_elem_cssom(core, dom, host, target);
        }
        // Fast parser rejects `<script>` and `<template>`, so skip script walk
        // and skip `NamedRegistry` walk when no `id`/`name` attributes were parsed.
        need_named_register = stats.has_named_attr;
        Some((stats.html_flags, stats.has_is_attr))
    } else {
        if had_children && dom.replace_children_fast(target, &[]).is_none() {
            for child in children {
                dom.detach(child);
            }
        }
        if had_children || !html.is_empty() {
            invalidate_style_elem_cssom(core, dom, host, target);
        }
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
            dom.note_orphan_attach_if_needed(target);
            for child in dom.children(target) {
                if !is_contextual {
                    mark_script_subtree_started(core, dom, child);
                } else {
                    let eof_scripts: Vec<NodeId> =
                        script_nodes_including_template_contents(dom, child)
                            .into_iter()
                            .filter(|&id| dom.is_eof_unclosed_script(id))
                            .collect();
                    core.already_started_scripts
                        .borrow_mut()
                        .extend(eof_scripts);
                }
            }
        } else {
            need_named_register = false;
        }
        None
    };
    if need_named_register && target_connected {
        let mut reg = core.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        for child in dom.children(target) {
            nd.merge(reg.register_subtree(dom, child));
        }
    }
    let sc = diff_shadow_slots(dom, slot_before, &[target]);
    core.bump_mutation_epoch();
    DomHtmlWrite {
        nd: nd.touched,
        sc,
        detached,
        detached_roots,
        fast_html_flags,
    }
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
    let detached = collect_detached_subtree_nids(dom, &children);
    let detached_roots: Vec<i32> = children.iter().map(|c| c.raw() as i32).collect();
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
    dom.note_orphan_attach_if_needed(target);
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
    Ok(DomHtmlWrite {
        nd: nd.touched,
        sc,
        detached,
        detached_roots,
        fast_html_flags: None,
    })
}

pub(crate) fn parse_detached_html(
    core: &DomCore,
    dom: &DomTree,
    target: NodeId,
    html: &str,
    allow_dsd: bool,
) -> DomDetachedHtmlResult {
    let detached = if dom
        .with_node(target, |n| n.first_child.is_some())
        .unwrap_or(false)
    {
        let children = dom.children(target);
        let det = collect_detached_subtree_nids(dom, &children);
        if dom.replace_children_fast(target, &[]).is_none() {
            for child in children {
                dom.detach(child);
            }
        }
        det
    } else {
        Vec::new()
    };
    if !allow_dsd
        && let Some(mut fast) =
            super::fast_html_parse::try_fast_parse_detached_html(dom, target, html, Vec::new())
    {
        fast.detached = detached;
        return fast;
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
        dom.note_orphan_attach_if_needed(target);
        mark_script_subtree_started(core, dom, target);
    }
    DomDetachedHtmlResult {
        dt: doctype_info,
        quirks: parsed.is_quirks(),
        detached,
    }
}

pub(crate) fn parse_detached_xml(
    core: &DomCore,
    dom: &DomTree,
    xml: &str,
) -> Result<DomDetachedXmlResult, String> {
    crate::dom_wrapper::mark_tree_detached_xml(dom.tree_id());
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
    Ok(DomDetachedXmlResult {
        root_id: root_id.raw() as i32,
        dt: doctype_info,
    })
}
