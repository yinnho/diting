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

#[inline(always)]
fn is_style_or_link_local(local: &diting_dom::diting_html5ever::LocalName) -> bool {
    use diting_dom::diting_html5ever::local_name;
    match *local {
        local_name!("style") | local_name!("link") => true,
        local_name!("div")
        | local_name!("li")
        | local_name!("input")
        | local_name!("label")
        | local_name!("button")
        | local_name!("span")
        | local_name!("a")
        | local_name!("p")
        | local_name!("ul")
        | local_name!("tr")
        | local_name!("td") => false,
        _ => {
            let b = local.as_bytes();
            (b.len() == 5 && (b[0] | 0x20) == b's' && b.eq_ignore_ascii_case(b"style"))
                || (b.len() == 4 && (b[0] | 0x20) == b'l' && b.eq_ignore_ascii_case(b"link"))
        }
    }
}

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
    let mut stack = [std::mem::MaybeUninit::<NodeId>::uninit(); 64];
    let mut spill: Vec<NodeId> = Vec::new();
    let mut old_inline = 0usize;
    let mut old_ss = 0usize;
    let mut old_has_id = false;
    let mut touched_shadow = false;
    let mut steps = 0usize;
    let mut truncated = false;

    // Single preorder walk over the light-tree roots using a fixed stack
    // (zero parent re-fetches, zero spill allocation for depth <= 64).
    for &root in roots {
        let mut sp = 0usize;
        spill.clear();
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
                if is_style_or_link_local(&name.local) {
                    old_ss += 1;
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
            let fc = cur_node.first_child.filter(|&c| c != cur);
            let ns = if cur == root {
                None
            } else {
                cur_node.next_sibling.filter(|&s| s != cur)
            };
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
        let mut sp = 0usize;
        spill.clear();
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
            let fc = cur_node.first_child.filter(|&c| c != cur);
            let ns = if cur == root {
                None
            } else {
                cur_node.next_sibling.filter(|&s| s != cur)
            };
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

    let summary = (!touched_shadow && !truncated).then_some((old_inline, old_ss, old_has_id));
    (out, summary)
}

/// Fused single-pass direct-child collection + detached subtree stats scan for
/// the hot `innerHTML` path where per-descendant `detached: Vec<i32>` is not
/// needed (no nested iframes under `target`). Visits every node at most once
/// with a fixed stack (zero heap allocations beyond `det_roots`) and skips
/// touching `attrs` completely when neither inline styles nor `id` scans are
/// required.
fn collect_direct_roots_and_stats_view(
    view: &DomReadView<'_>,
    first_child: NodeId,
    est_children: usize,
    need_inline: bool,
    need_ss: bool,
    need_id: bool,
    stop_on_first_ss: bool,
) -> (Vec<i32>, Option<(usize, usize, bool)>) {
    let cap = view.node_slot_count().min(200_000);
    let mut det_roots = Vec::with_capacity(est_children.min(cap));
    let walk_descendants = need_inline || need_ss || need_id;
    let mut top = Some(first_child);
    if !walk_descendants {
        let nodes = view.raw_nodes_slice();
        while let Some(root) = top {
            if det_roots.len() >= cap {
                break;
            }
            det_roots.push(root.raw() as i32);
            top = nodes
                .get(root.index())
                .and_then(|o| o.as_ref()?.next_sibling);
        }
        return (det_roots, Some((0, 0, true)));
    }
    let has_shadow = view.has_shadow_roots();
    let shadow_single = if has_shadow {
        view.shadow_host_single()
    } else {
        None
    };

    let mut stack = [std::mem::MaybeUninit::<NodeId>::uninit(); 64];
    let mut spill: Vec<NodeId> = Vec::new();
    let mut old_inline = 0usize;
    let mut old_ss = 0usize;
    let mut old_has_id = false;
    let mut touched_shadow = false;
    let mut truncated = false;
    let mut done_stats = false;
    let mut steps = 0usize;
    if !need_inline && !need_id && !has_shadow && need_ss {
        // Ultra-tight hot path for detached/iframe `innerHTML` (e.g. TodoMVC-jQuery):
        // never touches `attrs` or shadow tables; skips leaf Text/Comment nodes
        // directly; stops scanning descendants on the first `<style>`/`<link>` tag.
        while let Some(root) = top {
            if det_roots.len() >= cap {
                break;
            }
            det_roots.push(root.raw() as i32);
            let Some(root_node) = view.get(root) else {
                break;
            };
            top = root_node.next_sibling;
            if done_stats {
                continue;
            }
            if let NodeData::Element { name, .. } = &root_node.data {
                steps += 1;
                if steps > cap {
                    truncated = true;
                    done_stats = true;
                    continue;
                }
                if is_style_or_link_local(&name.local) {
                    old_ss += 1;
                    if stop_on_first_ss {
                        done_stats = true;
                        continue;
                    }
                }
            } else {
                continue;
            }
            let Some(first_ch) = root_node.first_child.filter(|&c| c != root) else {
                continue;
            };
            let mut sp = 0usize;
            if !spill.is_empty() {
                spill.clear();
            }
            let mut cur = first_ch;
            loop {
                steps += 1;
                if steps > cap {
                    truncated = true;
                    done_stats = true;
                    break;
                }
                let Some(cur_node) = view.get(cur) else {
                    break;
                };
                let ns = cur_node.next_sibling.filter(|&s| s != cur);
                if let NodeData::Element { name, .. } = &cur_node.data {
                    if is_style_or_link_local(&name.local) {
                        old_ss += 1;
                        if stop_on_first_ss {
                            done_stats = true;
                            break;
                        }
                    }
                    if let Some(child) = cur_node.first_child.filter(|&c| c != cur) {
                        if let Some(sib) = ns {
                            if sp < stack.len() {
                                stack[sp].write(sib);
                                sp += 1;
                            } else {
                                spill.push(sib);
                            }
                        }
                        cur = child;
                        continue;
                    }
                }
                if let Some(sib) = ns {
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
        let summary = (!truncated).then_some((0, old_ss, true));
        return (det_roots, summary);
    }

    while let Some(root) = top {
        if det_roots.len() >= cap {
            break;
        }
        det_roots.push(root.raw() as i32);
        let Some(root_node) = view.get(root) else {
            break;
        };
        top = root_node.next_sibling;
        if done_stats {
            continue;
        }
        // Fast skip for leaf Text/Comment direct children (e.g. template whitespace).
        if root_node.first_child.is_none() && !root_node.is_element() {
            continue;
        }

        let mut sp = 0usize;
        if !spill.is_empty() {
            spill.clear();
        }
        let mut cur = root;
        let mut cur_node_opt = Some(root_node);
        loop {
            steps += 1;
            if steps > cap {
                truncated = true;
                done_stats = true;
                break;
            }
            let Some(cur_node) = cur_node_opt.take().or_else(|| view.get(cur)) else {
                break;
            };
            if let NodeData::Element { name, attrs, .. } = &cur_node.data {
                if need_ss && is_style_or_link_local(&name.local) {
                    old_ss += 1;
                    if stop_on_first_ss && !has_shadow {
                        done_stats = true;
                        break;
                    }
                }
                if (need_inline || (need_id && !old_has_id)) && !attrs.is_empty() {
                    let mut elem_has_style = false;
                    for a in attrs {
                        if !a.name.ns.is_empty() {
                            continue;
                        }
                        if need_inline
                            && !elem_has_style
                            && a.name.local == diting_dom::diting_html5ever::local_name!("style")
                        {
                            elem_has_style = true;
                            old_inline += 1;
                            if !need_id || old_has_id {
                                break;
                            }
                        } else if need_id
                            && !old_has_id
                            && a.name.local == diting_dom::diting_html5ever::local_name!("id")
                            && !a.value.is_empty()
                        {
                            old_has_id = true;
                            if !need_inline || elem_has_style {
                                break;
                            }
                        }
                    }
                }
                if has_shadow
                    && match shadow_single {
                        Some(sh) => cur == sh && view.shadow_root(cur).is_some(),
                        None => view.shadow_root(cur).is_some(),
                    }
                {
                    touched_shadow = true;
                    done_stats = true;
                    break;
                }
            }
            let fc = cur_node.first_child.filter(|&c| c != cur);
            let ns = if cur == root {
                None
            } else {
                cur_node.next_sibling.filter(|&s| s != cur)
            };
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

    let summary = (!touched_shadow && !truncated).then_some((
        old_inline,
        old_ss,
        if need_id { old_has_id } else { true },
    ));
    (det_roots, summary)
}

#[inline]
fn collect_detached_subtree_nids(dom: &DomTree, roots: &[NodeId]) -> Vec<i32> {
    if roots.is_empty() {
        return Vec::new();
    }
    let view = dom.read_view();
    collect_detached_subtree_nids_and_stats_view(&view, roots, false).0
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn set_inner_html_impl(
    core: &DomCore,
    dom: &DomTree,
    host: Option<&dyn LayoutStyleHost>,
    target: NodeId,
    html: &str,
    allow_dsd: bool,
    contextual_ctx: Option<Option<NodeId>>,
    collect_detached_nids: bool,
) -> DomHtmlWrite {
    let is_contextual = contextual_ctx.is_some();
    let (
        tree_id,
        is_xml,
        skip_detached_ss_scan,
        target_connected,
        is_html_elem,
        is_style_elem,
        safe_fast_ctx,
        has_shadow_before,
        detached,
        mut detached_roots,
        mut old_style_summary,
    ) = {
        let view = dom.read_view();
        let (
            raw_has_inline,
            raw_has_ss,
            raw_can_skip_old_id,
            tree_id,
            within_ss_ep,
            main_ss_ep,
            is_xml,
        ) = view.inner_html_scan_meta();
        let (dom_has_inline, dom_has_ss, can_skip_old_id) = if !collect_detached_nids {
            (raw_has_inline, raw_has_ss, raw_can_skip_old_id)
        } else {
            (true, true, false)
        };
        let skip_detached_ss_scan = !collect_detached_nids
            && core.no_ss_target_matches(tree_id, target, within_ss_ep, main_ss_ep)
            && !view.subtree_has_shadow_roots(target);
        let target_connected = view.is_connected(target);
        let has_shadow_before = view.has_shadow_roots();
        let target_node = view.get(target);
        let (is_html_elem, is_style_elem, safe_fast_ctx) =
            target_node.map_or((false, false, false), |node| {
                let (ih, is) = match &node.data {
                    NodeData::Element { name, .. } => {
                        use diting_dom::diting_html5ever::{local_name, ns};
                        let ih = !is_contextual
                            && name.ns == ns!(html)
                            && (name.local == local_name!("html")
                                || (name.local.len() == 4
                                    && name.local.as_str().eq_ignore_ascii_case("html")));
                        let is = name.local == local_name!("style")
                            || (name.local.len() == 5
                                && name.local.as_str().eq_ignore_ascii_case("style"));
                        (ih, is)
                    }
                    _ => (false, false),
                };
                (
                    ih,
                    is,
                    super::fast_html_parse::is_safe_fast_context_node(node),
                )
            });
        if let Some(tn) = target_node
            && let Some(first_child) = tn.first_child
        {
            if !collect_detached_nids {
                let need_inline = target_connected && dom_has_inline;
                let need_ss = if !target_connected {
                    !skip_detached_ss_scan
                } else {
                    dom_has_ss
                };
                let need_id = !target_connected && !can_skip_old_id;
                let stop_on_first_ss = !target_connected && !need_id;
                let (det_roots, summary) = collect_direct_roots_and_stats_view(
                    &view,
                    first_child,
                    tn.child_count as usize,
                    need_inline,
                    need_ss,
                    need_id,
                    stop_on_first_ss,
                );
                (
                    tree_id,
                    is_xml,
                    skip_detached_ss_scan,
                    target_connected,
                    is_html_elem,
                    is_style_elem,
                    safe_fast_ctx,
                    has_shadow_before,
                    Vec::new(),
                    det_roots,
                    summary,
                )
            } else {
                let cap = view.node_slot_count();
                let est = (tn.child_count as usize).min(cap);
                let mut children = Vec::with_capacity(est);
                let mut det_roots = Vec::with_capacity(est);
                let mut cur = Some(first_child);
                while let Some(cid) = cur {
                    if children.len() >= cap {
                        break;
                    }
                    children.push(cid);
                    det_roots.push(cid.raw() as i32);
                    cur = view.get(cid).and_then(|cn| cn.next_sibling);
                }
                let (det, summary) = collect_detached_subtree_nids_and_stats_view(
                    &view,
                    &children,
                    target_connected,
                );
                (
                    tree_id,
                    is_xml,
                    skip_detached_ss_scan,
                    target_connected,
                    is_html_elem,
                    is_style_elem,
                    safe_fast_ctx,
                    has_shadow_before,
                    det,
                    det_roots,
                    summary,
                )
            }
        } else {
            (
                tree_id,
                is_xml,
                skip_detached_ss_scan,
                target_connected,
                is_html_elem,
                is_style_elem,
                safe_fast_ctx,
                has_shadow_before,
                Vec::new(),
                Vec::new(),
                Some((0, 0, false)),
            )
        }
    };
    if let Some(h) = host {
        h.invalidate_layout(target_connected);
    }
    let had_children = !detached_roots.is_empty();
    let mut nd = if had_children && target_connected {
        let mut reg = core.named_reg.borrow_mut();
        reg.ensure_primed(dom);
        let mut d = NamedDelta::default();
        for &raw in &detached_roots {
            d.merge(reg.unregister_subtree(dom, NodeId::new(raw as u32)));
        }
        d
    } else {
        NamedDelta::default()
    };
    let slot_before = if has_shadow_before {
        snapshot_affected_shadow_slots(dom, &[target])
    } else {
        Vec::new()
    };
    let mut had_children_for_fast = had_children;
    if !allow_dsd
        && !is_contextual
        && !is_html_elem
        && !is_xml
        && safe_fast_ctx
        && !collect_detached_nids
        && !core.has_mo.get()
        && !has_shadow_before
        && crate::dom_wrapper::try_reclaim_wrapperless_children_before_parse(
            dom,
            target,
            &mut detached_roots,
            &mut old_style_summary,
        )
    {
        had_children_for_fast = false;
    }
    let mut need_named_register = true;
    let fast_res = if !allow_dsd && !is_contextual && !is_html_elem && !is_xml && safe_fast_ctx {
        super::fast_html_parse::try_fast_replace_fragment_into_with_old_summary(
            Some(&core.fast_parse_scratch),
            dom,
            target,
            html,
            had_children_for_fast,
            old_style_summary,
            true,
        )
    } else {
        None
    };
    let fast_html_flags = if let Some(stats) = fast_res {
        if is_style_elem && (had_children || !html.is_empty()) {
            invalidate_style_elem_cssom(core, dom, host, target);
        }
        if !target_connected && (stats.html_flags & crate::dom_wrapper::HTML_HAS_STYLE) == 0 {
            if !skip_detached_ss_scan {
                core.record_no_ss_target(
                    tree_id,
                    target,
                    dom.within_stylesheet_epoch(),
                    dom.stylesheet_epoch(),
                );
            }
        } else {
            core.clear_no_ss_target(tree_id, target);
        }
        // Fast parser rejects `<script>` and `<template>`, so skip script walk
        // and skip `NamedRegistry` walk when no `id`/`name` attributes were parsed.
        need_named_register = stats.has_named_attr;
        Some((stats.html_flags, stats.has_is_attr))
    } else {
        core.clear_no_ss_target(tree_id, target);
        if had_children_for_fast && dom.replace_children_fast(target, &[]).is_none() {
            for &raw in &detached_roots {
                dom.detach(NodeId::new(raw as u32));
            }
        }
        if is_style_elem && (had_children || !html.is_empty()) {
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
    let sc = if has_shadow_before || fast_html_flags.is_none() {
        diff_shadow_slots(dom, slot_before, &[target])
    } else {
        Vec::new()
    };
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

#[inline]
fn bytes_has_details_tag_fast(bytes: &[u8]) -> bool {
    let mut i = 0usize;
    while i + 8 <= bytes.len() {
        let Some(off) = bytes[i..].iter().position(|&b| b == b'<') else {
            return false;
        };
        i += off;
        if i + 8 <= bytes.len() && bytes[i + 1..i + 8].eq_ignore_ascii_case(b"details") {
            return true;
        }
        i += 1;
    }
    false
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
        && let Some(mut fast) = super::fast_html_parse::try_fast_parse_detached_html(
            Some(&core.fast_parse_scratch),
            dom,
            target,
            html,
            Vec::new(),
        )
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
        has_details: bytes_has_details_tag_fast(html.as_bytes()),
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

#[cfg(test)]
mod tests {
    use diting_dom::diting_html5ever::{LocalName, QualName, ns};
    use diting_dom::tree::Attribute;
    use diting_dom::{DomTree, NodeData, NodeId};

    use super::DomCore;

    fn mk_el(tree: &DomTree, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
        let converted = attrs
            .iter()
            .map(|(k, v)| Attribute {
                name: QualName::new(None, ns!(), LocalName::from(*k)),
                value: (*v).to_string(),
            })
            .collect();
        tree.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from(tag)),
            attrs: converted,
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        })
    }

    #[test]
    fn set_inner_html_opts_skips_detached_vec_and_preserves_iframe_id_and_ss_epochs() {
        let core = DomCore::new();
        let dom = DomTree::new();
        let iframe_root = mk_el(&dom, "html", &[]);
        let body = mk_el(&dom, "body", &[]);
        let ul = mk_el(&dom, "ul", &[("id", "todo-list")]);
        let footer = mk_el(&dom, "footer", &[("id", "footer")]);
        dom.append_child(iframe_root, body);
        dom.append_child(body, ul);
        dom.append_child(body, footer);
        dom.set_subdoc_root(iframe_root, true);

        // Warm within_id_cache on iframe_root.
        assert_eq!(
            dom.get_element_by_id_within(iframe_root, "todo-list"),
            Some(ul)
        );

        let ul_html = r#"
            <li class="completed" data-id="1"><div class="view"><input class="toggle" type="checkbox"><label>One</label><button class="destroy"></button></div></li>
            <li class="" data-id="2"><div class="view"><input class="toggle" type="checkbox"><label>Two</label><button class="destroy"></button></div></li>
        "#;
        let hw1 = core.set_inner_html_opts(&dom, None, ul.raw() as i32, ul_html, false, false);
        assert!(hw1.detached.is_empty());
        assert!(hw1.detached_roots.is_empty());

        let ss_before = dom.within_stylesheet_epoch();
        // Second render replaces existing <li> children without allocating `detached`.
        let hw2 = core.set_inner_html_opts(&dom, None, ul.raw() as i32, ul_html, false, false);
        assert!(
            hw2.detached.is_empty(),
            "collect_detached_nids=false must skip populating hw.detached"
        );
        assert!(!hw2.detached_roots.is_empty());
        assert_eq!(
            dom.within_stylesheet_epoch(),
            ss_before,
            "replacing plain <li> subtrees must not bump within_stylesheet_epoch"
        );

        // Footer innerHTML replaces IDs in place while keeping within_id_cache exact.
        let footer_html1 = r#"<span id="todo-count"><strong>1</strong> left</span><button id="clear-completed">Clear</button>"#;
        let _ =
            core.set_inner_html_opts(&dom, None, footer.raw() as i32, footer_html1, false, false);
        let cnt1 = dom
            .get_element_by_id_within(iframe_root, "todo-count")
            .unwrap();
        assert!(
            dom.get_element_by_id_within(iframe_root, "clear-completed")
                .is_some()
        );

        let footer_html2 = r#"<span id="todo-count"><strong>0</strong> left</span>"#;
        let hw_f =
            core.set_inner_html_opts(&dom, None, footer.raw() as i32, footer_html2, false, false);
        assert!(hw_f.detached.is_empty());
        assert_eq!(hw_f.detached_roots.len(), 2);
        let cnt2 = dom
            .get_element_by_id_within(iframe_root, "todo-count")
            .unwrap();
        assert_ne!(cnt1, cnt2);
        assert_eq!(
            dom.get_element_by_id_within(iframe_root, "clear-completed"),
            None
        );

        // Removing a detached <style> via collect_detached_nids=false MUST bump within_stylesheet_epoch.
        let style_el = mk_el(&dom, "style", &[]);
        dom.append_child(ul, style_el);
        let ss_with_style = dom.within_stylesheet_epoch();
        let _ =
            core.set_inner_html_opts(&dom, None, ul.raw() as i32, "<li>fresh</li>", false, false);
        assert!(
            dom.within_stylesheet_epoch() > ss_with_style,
            "detaching <style> must bump within_stylesheet_epoch"
        );
    }

    #[test]
    fn set_inner_html_opts_connected_tracks_inline_styles_and_stylesheets_without_detached_vec() {
        let core = DomCore::new();
        let dom = diting_dom::parse_html(
            "<html><body><div id='host'><span style='color:red'>a</span><style>.x{}</style></div></body></html>",
        );
        let host = dom.get_element_by_id("host").unwrap();
        assert_eq!(dom.inline_style_count(), 1);
        let ss0 = dom.stylesheet_epoch();

        let hw = core.set_inner_html_opts(
            &dom,
            None,
            host.raw() as i32,
            "<p style='opacity:0.5'>b</p><p style='opacity:1'>c</p>",
            false,
            false,
        );
        assert!(hw.detached.is_empty());
        assert_eq!(hw.detached_roots.len(), 2);
        assert_eq!(dom.inline_style_count(), 2);
        assert!(dom.stylesheet_epoch() > ss0);

        // When collect_detached_nids=true, detached includes all descendants.
        let hw_full = core.set_inner_html_opts(
            &dom,
            None,
            host.raw() as i32,
            "<div><span>x</span></div>",
            false,
            true,
        );
        assert_eq!(hw_full.detached_roots.len(), 2);
        assert_eq!(hw_full.detached.len(), 4);
    }

    #[test]
    fn wave19c_no_ss_target_cache_hits_and_invalidates_on_descendant_style_or_shadow() {
        let core = DomCore::new();
        let dom = DomTree::new();
        let iframe_root = mk_el(&dom, "html", &[]);
        let body = mk_el(&dom, "body", &[]);
        let ul = mk_el(&dom, "ul", &[]);
        dom.append_child(iframe_root, body);
        dom.append_child(body, ul);
        dom.set_subdoc_root(iframe_root, true);

        let html = "<li><div><label>one</label></div></li>";
        let _ = core.set_inner_html_opts(&dom, None, ul.raw() as i32, html, false, false);
        assert!(core.no_ss_target_matches(
            dom.tree_id(),
            ul,
            dom.within_stylesheet_epoch(),
            dom.stylesheet_epoch()
        ));

        // Inserting `<style>` into a nested descendant `<li>` bumps `within_stylesheet_epoch`
        // and MUST invalidate the cache so the next `ul.innerHTML` bumps it again on removal.
        let li = dom.children(ul)[0];
        let _ = core.set_inner_html_opts(
            &dom,
            None,
            li.raw() as i32,
            "<style>.x{color:red}</style>",
            false,
            false,
        );
        assert!(!core.no_ss_target_matches(
            dom.tree_id(),
            ul,
            dom.within_stylesheet_epoch(),
            dom.stylesheet_epoch()
        ));
        let ss_with_style = dom.within_stylesheet_epoch();
        let _ = core.set_inner_html_opts(&dom, None, ul.raw() as i32, html, false, false);
        assert!(
            dom.within_stylesheet_epoch() > ss_with_style,
            "removing nested <style> via ul.innerHTML must still bump within_stylesheet_epoch"
        );

        // Fresh fast write re-arms the cache; attaching a shadow root under `ul` invalidates.
        assert!(core.no_ss_target_matches(
            dom.tree_id(),
            ul,
            dom.within_stylesheet_epoch(),
            dom.stylesheet_epoch()
        ));
        let li2 = dom.children(ul)[0];
        let sr = dom
            .attach_shadow_root(li2, diting_dom::ShadowRootMode::Open)
            .unwrap();
        dom.append_child(sr, mk_el(&dom, "style", &[]));
        assert!(!core.no_ss_target_matches(
            dom.tree_id(),
            ul,
            dom.within_stylesheet_epoch(),
            dom.stylesheet_epoch()
        ));
    }

    #[test]
    fn wave25e1_inner_html_pool_recycling_zero_cold_allocs_and_predrain_ordering() {
        use super::super::fast_html_parse::{cold_alloc_counts, reset_cold_alloc_counts};
        use crate::dom_wrapper::{ActiveHtmlPoolGuard, PooledV8Str, sync_isolate_fast_ptrs};
        use diting_runtime::vm::Vm;

        // Build a 100-item TodoMVC-jQuery-like template exercising str_32,
        // str_64 (36-byte UUID `data-id`), attrs_2, attrs_3 (`checked`), and
        // whitespace Text children.
        let mut tpl = String::with_capacity(28_000);
        for i in 0..100usize {
            tpl.push_str(&format!(
                "\n\t\t\t<li class=\"completed\" data-id=\"da727230-2bc8-4f73-b0df-bfe6697a{i:04}\">\
                <div class=\"view\">\
                <input class=\"toggle\" type=\"checkbox\" checked>\
                <label>Something to do {i}</label>\
                <button class=\"destroy\"></button>\
                </div>\
                <input class=\"edit\" value=\"Something to do {i}\">\
                </li>"
            ));
        }

        let mut vm = Vm::new();
        let dom = DomTree::new();
        let ihtml = mk_el(&dom, "html", &[]);
        let ibody = mk_el(&dom, "body", &[]);
        let ul = mk_el(&dom, "ul", &[]);
        dom.append_child(ihtml, ibody);
        dom.append_child(ibody, ul);
        dom.set_subdoc_root(ihtml, true);
        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));

        vm.with_scope(|scope| {
            sync_isolate_fast_ptrs(scope);
            let core = DomCore::new();

            // Render #1 warms the buffers from cold allocator.
            let _guard = ActiveHtmlPoolGuard::enter(scope);
            let hw1 = core.set_inner_html_opts(&dom, None, ul.raw() as i32, &tpl, false, false);
            assert!(hw1.fast_html_flags.is_some());
            assert_eq!(dom.children(ul).len(), 200);

            // Steady-state renders #2..#8: wrapperless old children are immediately
            // recycled straight into `DomNodeBufPool` BEFORE `parse_into_scratch_fast`,
            // achieving 0 cold string allocations and 0 cold attrs allocations!
            reset_cold_alloc_counts();
            for _ in 0..7 {
                let hw = core.set_inner_html_opts(&dom, None, ul.raw() as i32, &tpl, false, false);
                assert!(hw.fast_html_flags.is_some());
                assert!(
                    hw.detached_roots.is_empty(),
                    "all wrapperless old children must be reclaimed before parse"
                );
            }
            let (cold_str, cold_attrs) = cold_alloc_counts();
            assert_eq!(
                (cold_str, cold_attrs),
                (0, 0),
                "steady-state innerHTML must hit 100% ParseBufPool reuse (got cold_str={cold_str}, cold_attrs={cold_attrs})"
            );
            drop(_guard);

            // Verify `PooledV8Str::read` pre-drains queued `pending_gc` roots into
            // `DomNodeBufPool` BEFORE `set_inner_html_opts` parses the replacement.
            let old_children = dom.children(ul);
            let old_nids: Vec<i32> = old_children.iter().map(|c| c.raw() as i32).collect();
            assert!(dom.replace_children_fast(ul, &[]).is_some());
            crate::dom_wrapper::queue_detached_roots_for_gc(scope, &old_nids);
            // Clear pool first so only pre-drained buffers can satisfy the next parse.
            let (mut s32, mut s64, mut a2, mut a3) =
                (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            dom.take_node_buf_pool(&mut s32, &mut s64, &mut a2, &mut a3);
            drop((s32, s64, a2, a3));
            assert_eq!(dom.node_buf_pool_lens(), (0, 0, 0, 0));

            let v8_html = v8::String::new(scope, &tpl).unwrap();
            reset_cold_alloc_counts();
            {
                let pooled = PooledV8Str::read(scope, v8_html);
                // Pre-drain inside `PooledV8Str::read` must already have replenished the pool!
                let lens = dom.node_buf_pool_lens();
                assert!(
                    lens.0 >= 800 && lens.1 >= 100 && lens.2 >= 400 && lens.3 >= 100,
                    "PooledV8Str::read must pre-drain ready pending_gc into DomNodeBufPool before parse (got {lens:?})"
                );
                let hw = core.set_inner_html_opts(&dom, None, ul.raw() as i32, &pooled, false, false);
                assert!(hw.fast_html_flags.is_some());
            }
            let (cold_str2, cold_attrs2) = cold_alloc_counts();
            assert_eq!(
                (cold_str2, cold_attrs2),
                (0, 0),
                "pre-drained pool must satisfy replacement innerHTML with zero cold allocs"
            );
        });
    }

    #[test]
    fn wave25e1_inner_html_mixed_wrapped_and_unwrapped_identity_and_gc_reclaim() {
        use crate::dom_wrapper::{
            ActiveHtmlPoolGuard, drain_pending_gc, sync_isolate_fast_ptrs,
            wrapper_demote_and_reclaim_subtrees, wrapper_get_fast, wrapper_insert_strong,
        };
        use diting_runtime::vm::Vm;

        let mut vm = Vm::new();
        let dom = DomTree::new();
        let ihtml = mk_el(&dom, "html", &[]);
        let ibody = mk_el(&dom, "body", &[]);
        let ul = mk_el(&dom, "ul", &[]);
        dom.append_child(ihtml, ibody);
        dom.append_child(ibody, ul);
        dom.set_subdoc_root(ihtml, true);
        crate::realm_state::set_dom_tree(&mut vm, Some(dom.clone()));

        let (li_a, li_c, span_c) = vm.with_scope(|scope| {
            sync_isolate_fast_ptrs(scope);
            let core = DomCore::new();

            let html_v1 = " <li class=\"a\"><span class=\"inner\">one</span></li> \
                <li class=\"b\"><span class=\"inner\">two</span></li> \
                <li class=\"c\"><span class=\"inner\">three</span></li> ";
            let _ = core.set_inner_html_opts(&dom, None, ul.raw() as i32, html_v1, false, false);
            let kids = dom.children(ul);
            // [txt0, li_a, txt1, li_b, txt2, li_c, txt3]
            assert_eq!(kids.len(), 7);
            let (txt0, li_a, txt1, li_b, txt2, li_c, txt3) = (
                kids[0], kids[1], kids[2], kids[3], kids[4], kids[5], kids[6],
            );
            let span_c = dom.children(li_c)[0];

            // Wrap `li_a` directly, leave `li_b` and all whitespace `txt*` completely
            // unwrapped, and wrap only a DESCENDANT (`span_c`) inside `li_c`.
            let w_li_a = v8::Object::new(scope);
            let w_span_c = v8::Object::new(scope);
            wrapper_insert_strong(scope, li_a.raw() as i32, w_li_a);
            wrapper_insert_strong(scope, span_c.raw() as i32, w_span_c);
            let g_li_a = v8::Global::new(scope, w_li_a);
            let g_span_c = v8::Global::new(scope, w_span_c);

            // Replace innerHTML under ActiveHtmlPoolGuard.
            let html_v2 = "<li class=\"new\">fresh</li>";
            let hw = {
                let _guard = ActiveHtmlPoolGuard::enter(scope);
                core.set_inner_html_opts(&dom, None, ul.raw() as i32, html_v2, false, false)
            };
            assert!(hw.fast_html_flags.is_some());

            // Unwrapped `txt0..txt3` and `li_b` must have been reclaimed immediately before parse!
            assert_eq!(
                hw.detached_roots,
                vec![li_a.raw() as i32, li_c.raw() as i32],
                "only subtrees containing live JS wrappers may remain in detached_roots"
            );
            for freed in [txt0, txt1, txt2, txt3, li_b] {
                assert!(
                    dom.with_node(freed, |_| ()).is_none(),
                    "wrapperless old node {freed:?} must be freed immediately"
                );
            }
            // Both `li_a` and `li_c` (via `span_c`) MUST remain alive with intact JS identity!
            assert!(dom.with_node(li_a, |_| ()).is_some());
            assert!(dom.with_node(li_c, |_| ()).is_some());
            assert!(dom.with_node(span_c, |_| ()).is_some());

            // Demote the remaining detached roots; while JS holds `g_li_a` & `g_span_c`,
            // GC drain must keep them alive and preserve strict wrapper identity.
            wrapper_demote_and_reclaim_subtrees(scope, &hw.detached_roots);
            scope.low_memory_notification();
            let _ = drain_pending_gc(scope);
            assert!(dom.with_node(li_a, |_| ()).is_some());
            assert!(dom.with_node(li_c, |_| ()).is_some());
            assert!(dom.with_node(span_c, |_| ()).is_some());
            let hit_a = wrapper_get_fast(scope, li_a.raw() as i32).expect("li_a identity");
            let hit_sc = wrapper_get_fast(scope, span_c.raw() as i32).expect("span_c identity");
            assert!(hit_a.strict_equals(v8::Local::new(scope, &g_li_a).into()));
            assert!(hit_sc.strict_equals(v8::Local::new(scope, &g_span_c).into()));

            // Drop strong JS handles + run GC -> detached subtrees reclaim cleanly!
            drop(g_li_a);
            drop(g_span_c);
            (li_a, li_c, span_c)
        });
        // Run GC in a fresh scope so local handles from the prior scope are released.
        vm.with_scope(|scope| {
            scope.low_memory_notification();
            scope.low_memory_notification();
            let _ = drain_pending_gc(scope);
        });
        assert!(
            dom.with_node(li_a, |_| ()).is_none()
                && dom.with_node(li_c, |_| ()).is_none()
                && dom.with_node(span_c, |_| ()).is_none(),
            "detached wrapped subtrees must reclaim after JS drops them"
        );
    }
}
