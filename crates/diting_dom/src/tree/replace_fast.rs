//! Fast single-borrow `Element.prototype.replaceChildren(...nodes)` path and
//! stack-buffered subtree safety validator.
//!
//! Extracted from `fragment.rs` to keep both modules well below the 1,500-line
//! god-file cap and optimized for `TodoMVC-JavaScript-ES5`'s repeated
//! `DOMParser.parseFromString` -> `ul.replaceChildren(...body.childNodes)` loop.

use diting_html5ever::local_name;
use rustc_hash::FxHashSet;

use super::super::{
    DIRTY_LAYOUT_DESCENDANT, DIRTY_LAYOUT_SELF, DIRTY_STYLE_DESCENDANT, DIRTY_STYLE_SELF,
    DIRTY_STYLE_SUBTREE, DomTree, DomTreeInner, NodeData, NodeId, bulk_free, dirty_bits, id_index,
    shadow, state, style_epoch,
};

#[inline]
fn is_special_replace_tag(local: &str) -> bool {
    matches!(
        local,
        "iframe"
            | "frame"
            | "script"
            | "style"
            | "link"
            | "details"
            | "select"
            | "option"
            | "optgroup"
            | "object"
            | "embed"
            | "dialog"
            | "base"
            | "form"
            | "slot"
            | "template"
            | "img"
            | "video"
            | "audio"
            | "source"
            | "track"
            | "picture"
            | "meta"
            | "textarea"
            | "fieldset"
    )
}

#[inline(always)]
fn is_fast_safe_non_input_tag(local: &diting_html5ever::LocalName) -> bool {
    matches!(
        *local,
        local_name!("li")
            | local_name!("div")
            | local_name!("span")
            | local_name!("label")
            | local_name!("button")
            | local_name!("a")
            | local_name!("p")
            | local_name!("ul")
            | local_name!("ol")
            | local_name!("strong")
            | local_name!("em")
            | local_name!("b")
            | local_name!("i")
            | local_name!("small")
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
            | local_name!("tr")
            | local_name!("td")
            | local_name!("th")
            | local_name!("br")
            | local_name!("svg")
            | local_name!("path")
            | local_name!("g")
    )
}

#[inline(always)]
fn push_scan_node(
    nid: NodeId,
    stack_buf: &mut [NodeId; 64],
    sp: &mut usize,
    overflow: &mut Vec<NodeId>,
) {
    if *sp < stack_buf.len() {
        stack_buf[*sp] = nid;
        *sp += 1;
    } else {
        overflow.push(nid);
    }
}

#[inline(always)]
fn pop_scan_node(
    stack_buf: &[NodeId; 64],
    sp: &mut usize,
    overflow: &mut Vec<NodeId>,
) -> Option<NodeId> {
    if let Some(n) = overflow.pop() {
        Some(n)
    } else if *sp > 0 {
        *sp -= 1;
        Some(stack_buf[*sp])
    } else {
        None
    }
}

#[allow(clippy::too_many_arguments)]
fn scan_subtrees_safe_impl<
    const CHECK_FORB: bool,
    const CHECK_SHADOW: bool,
    const COUNT_INLINE: bool,
    const BAIL_ON_ID: bool,
>(
    inner: &DomTreeInner,
    roots: &[NodeId],
    forbidden_descendants: Option<&FxHashSet<NodeId>>,
    forbidden_slice: &[NodeId],
    forbidden_root: NodeId,
    check_roots_against_forbidden: bool,
) -> Option<(usize, bool)> {
    if roots.is_empty() {
        return Some((0, false));
    }
    let nodes = inner.nodes.as_slice();
    let cap = nodes.len().saturating_add(16);
    let mut inline_styles = 0usize;
    let mut has_id = false;
    let mut steps = 0usize;
    let mut stack_buf = [NodeId::new(0); 64];
    let mut sp = 0usize;
    let mut overflow: Vec<NodeId> = Vec::new();

    for &root in roots {
        let mut cur = root;
        let mut is_top_root = true;
        loop {
            steps += 1;
            if steps > cap || cur == forbidden_root {
                return None;
            }
            if CHECK_FORB && (!is_top_root || check_roots_against_forbidden) {
                let hit = match forbidden_descendants {
                    Some(set) => set.contains(&cur),
                    None => !forbidden_slice.is_empty() && forbidden_slice.contains(&cur),
                };
                if hit {
                    return None;
                }
            }
            let node = nodes.get(cur.index()).and_then(Option::as_ref)?;
            match &node.data {
                NodeData::Text { .. } | NodeData::Comment { .. } => {
                    if !is_top_root && let Some(next) = node.next_sibling {
                        if next == cur {
                            return None;
                        }
                        cur = next;
                        continue;
                    }
                }
                NodeData::Element {
                    name,
                    attrs,
                    template_contents,
                    ..
                } => {
                    if CHECK_SHADOW && inner.shadow_roots_by_host.contains_key(&cur) {
                        return None;
                    }
                    if template_contents.is_some() {
                        return None;
                    }
                    let is_input = if is_fast_safe_non_input_tag(&name.local) {
                        false
                    } else if name.local == local_name!("input") {
                        true
                    } else {
                        let local = name.local.as_str();
                        if is_special_replace_tag(local) || local.as_bytes().contains(&b'-') {
                            return None;
                        }
                        false
                    };
                    for a in attrs {
                        if !a.name.ns.is_empty() {
                            continue;
                        }
                        let al = &a.name.local;
                        if *al == local_name!("class") {
                            continue;
                        }
                        if *al == local_name!("style") {
                            if COUNT_INLINE {
                                inline_styles += 1;
                            }
                        } else if *al == local_name!("id") {
                            if !a.value.is_empty() {
                                if BAIL_ON_ID {
                                    return None;
                                }
                                has_id = true;
                            }
                        } else if (is_input
                            && (*al == local_name!("form")
                                || (*al == local_name!("type")
                                    && a.value.eq_ignore_ascii_case("radio"))))
                            || matches!(al.as_str(), "is" | "nonce" | "popover" | "autofocus")
                        {
                            return None;
                        }
                    }
                    if let Some(child) = node.first_child {
                        if child == cur {
                            return None;
                        }
                        if !is_top_root && let Some(next) = node.next_sibling {
                            if next == cur {
                                return None;
                            }
                            push_scan_node(next, &mut stack_buf, &mut sp, &mut overflow);
                        }
                        cur = child;
                        is_top_root = false;
                        continue;
                    }
                    if !is_top_root && let Some(next) = node.next_sibling {
                        if next == cur {
                            return None;
                        }
                        cur = next;
                        continue;
                    }
                }
                _ => {
                    if CHECK_SHADOW && inner.shadow_roots_by_host.contains_key(&cur) {
                        return None;
                    }
                    if let Some(child) = node.first_child {
                        if child == cur {
                            return None;
                        }
                        if !is_top_root && let Some(next) = node.next_sibling {
                            if next == cur {
                                return None;
                            }
                            push_scan_node(next, &mut stack_buf, &mut sp, &mut overflow);
                        }
                        cur = child;
                        is_top_root = false;
                        continue;
                    }
                    if !is_top_root && let Some(next) = node.next_sibling {
                        if next == cur {
                            return None;
                        }
                        cur = next;
                        continue;
                    }
                }
            }
            let Some(next) = pop_scan_node(&stack_buf, &mut sp, &mut overflow) else {
                break;
            };
            cur = next;
            is_top_root = false;
        }
    }
    Some((inline_styles, has_id))
}

#[allow(clippy::too_many_arguments)]
#[inline]
fn scan_subtrees_safe(
    inner: &DomTreeInner,
    roots: &[NodeId],
    forbidden_descendants: Option<&FxHashSet<NodeId>>,
    forbidden_slice: &[NodeId],
    forbidden_root: NodeId,
    check_roots_against_forbidden: bool,
    check_forb: bool,
    check_shadow: bool,
    count_inline: bool,
    bail_on_id: bool,
) -> Option<(usize, bool)> {
    match (check_forb, check_shadow, count_inline, bail_on_id) {
        (false, false, false, false) => scan_subtrees_safe_impl::<false, false, false, false>(
            inner,
            roots,
            forbidden_descendants,
            forbidden_slice,
            forbidden_root,
            check_roots_against_forbidden,
        ),
        (false, false, false, true) => scan_subtrees_safe_impl::<false, false, false, true>(
            inner,
            roots,
            forbidden_descendants,
            forbidden_slice,
            forbidden_root,
            check_roots_against_forbidden,
        ),
        (false, false, true, true) => scan_subtrees_safe_impl::<false, false, true, true>(
            inner,
            roots,
            forbidden_descendants,
            forbidden_slice,
            forbidden_root,
            check_roots_against_forbidden,
        ),
        (false, false, true, false) => scan_subtrees_safe_impl::<false, false, true, false>(
            inner,
            roots,
            forbidden_descendants,
            forbidden_slice,
            forbidden_root,
            check_roots_against_forbidden,
        ),
        (true, false, _, _) => {
            if bail_on_id {
                scan_subtrees_safe_impl::<true, false, true, true>(
                    inner,
                    roots,
                    forbidden_descendants,
                    forbidden_slice,
                    forbidden_root,
                    check_roots_against_forbidden,
                )
            } else {
                scan_subtrees_safe_impl::<true, false, false, false>(
                    inner,
                    roots,
                    forbidden_descendants,
                    forbidden_slice,
                    forbidden_root,
                    check_roots_against_forbidden,
                )
            }
        }
        (false, true, _, _) => {
            if bail_on_id {
                scan_subtrees_safe_impl::<false, true, true, true>(
                    inner,
                    roots,
                    forbidden_descendants,
                    forbidden_slice,
                    forbidden_root,
                    check_roots_against_forbidden,
                )
            } else {
                scan_subtrees_safe_impl::<false, true, false, false>(
                    inner,
                    roots,
                    forbidden_descendants,
                    forbidden_slice,
                    forbidden_root,
                    check_roots_against_forbidden,
                )
            }
        }
        (true, true, _, _) => {
            if bail_on_id {
                scan_subtrees_safe_impl::<true, true, true, true>(
                    inner,
                    roots,
                    forbidden_descendants,
                    forbidden_slice,
                    forbidden_root,
                    check_roots_against_forbidden,
                )
            } else {
                scan_subtrees_safe_impl::<true, true, false, false>(
                    inner,
                    roots,
                    forbidden_descendants,
                    forbidden_slice,
                    forbidden_root,
                    check_roots_against_forbidden,
                )
            }
        }
    }
}

/// Fast path check: all `new_children` are distinct contiguous forward siblings
/// under one detached prior parent `op` whose tree root is disjoint from
/// `p_root`. Proves zero duplicates in O(1)/node without allocating a
/// `FxHashSet` (`cid != first && cn.prev_sibling == Some(prev)`).
fn try_validate_contiguous_single_prior(
    inner: &DomTreeInner,
    parent_id: NodeId,
    p_root: NodeId,
    new_children: &[NodeId],
) -> Option<(NodeId, NodeId)> {
    let &first = new_children.first()?;
    if first == parent_id
        || inner.generations.get(first.index()).copied() != Some(first.generation())
    {
        return None;
    }
    let fn0 = inner.nodes.get(first.index()).and_then(Option::as_ref)?;
    let op = fn0.parent?;
    if op == parent_id
        || !matches!(
            fn0.data,
            NodeData::Element { .. } | NodeData::Text { .. } | NodeData::Comment { .. }
        )
    {
        return None;
    }
    if !inner.shadow_roots.is_empty()
        && (inner.shadow_roots.contains_key(&op) || inner.shadow_roots_by_host.contains_key(&op))
    {
        return None;
    }
    let op_anc = style_epoch::ancestor_info_inner(inner, op);
    if op_anc.connected || op_anc.inside_style || op_anc.crossed_shadow {
        return None;
    }
    // Walk `op` to its light root (typically 1-2 hops: `body -> html`) and
    // verify it is strictly disjoint from `parent_id`'s root.
    let mut op_root = op;
    let mut hops = 0usize;
    let cap = inner.nodes.len();
    while let Some(p) = inner
        .nodes
        .get(op_root.index())
        .and_then(Option::as_ref)
        .and_then(|n| n.parent)
    {
        hops += 1;
        if hops > cap {
            return None;
        }
        op_root = p;
    }
    if op_root == p_root {
        return None;
    }
    let gens = inner.generations.as_slice();
    let nodes = inner.nodes.as_slice();
    let mut prev = first;
    for &cid in &new_children[1..] {
        if cid == first || gens.get(cid.index()).copied() != Some(cid.generation()) {
            return None;
        }
        let cn = nodes.get(cid.index()).and_then(Option::as_ref)?;
        if cn.parent != Some(op) || cn.prev_sibling != Some(prev) {
            return None;
        }
        if !matches!(
            cn.data,
            NodeData::Element { .. } | NodeData::Text { .. } | NodeData::Comment { .. }
        ) {
            return None;
        }
        prev = cid;
    }
    Some((op, op_root))
}

impl DomTree {
    /// Single-borrow fast path for `Element.prototype.replaceChildren(...nodes)`.
    ///
    /// Atomically validates all preconditions, detaches all existing children of
    /// `parent_id`, unlinks each `new_children` node from its prior parent, and
    /// links `new_children` under `parent_id` in order — updating epochs, style
    /// counters, and incremental match stamps once.
    ///
    /// Returns `None` without mutating if any edge case is present (duplicates,
    /// ancestor/descendant overlap, shadow hosts, templates, special side-effect
    /// elements, connected elements carrying `id`s, or parser form owners) so the
    /// caller can fall back to the full spec path.
    /// On success returns `Some((old_children, parent_is_connected))`.
    pub fn replace_children_fast(
        &self,
        parent_id: NodeId,
        new_children: &[NodeId],
    ) -> Option<(Vec<NodeId>, bool)> {
        let mut inner = self.inner.borrow_mut();
        if !inner.parser_form_owners.is_empty()
            || inner.generations.get(parent_id.index()).copied() != Some(parent_id.generation())
            || (!inner.shadow_roots.is_empty()
                && (inner.shadow_roots.contains_key(&parent_id)
                    || inner.shadow_roots_by_host.contains_key(&parent_id)))
        {
            return None;
        }
        let parent_first_child = {
            let p = inner
                .nodes
                .get(parent_id.index())
                .and_then(Option::as_ref)?;
            if !inner.shadow_roots_by_host.is_empty()
                && p.parent
                    .is_some_and(|gp| inner.shadow_roots_by_host.contains_key(&gp))
            {
                return None;
            }
            match &p.data {
                NodeData::Element {
                    name,
                    template_contents: None,
                    ..
                } => {
                    if !is_fast_safe_non_input_tag(&name.local) {
                        let local = name.local.as_str();
                        if is_special_replace_tag(local)
                            || matches!(local, "head" | "html")
                            || local.contains('-')
                        {
                            return None;
                        }
                    }
                    p.first_child
                }
                _ => return None,
            }
        };

        let anc = style_epoch::ancestor_info_inner(&inner, parent_id);
        if anc.inside_style || anc.crossed_shadow {
            return None;
        }

        if parent_first_child.is_none() && new_children.is_empty() {
            return Some((Vec::new(), anc.connected));
        }

        // O(1) ShadowAncestorsCache check on `parent_id`: since `parent_id` is
        // not a shadow host, `sac_subtree_has_shadow_roots(parent_id)` being
        // true proves an existing descendant is a shadow host (so the fast path
        // must bail anyway), and being false proves ZERO shadow hosts exist in
        // `old_children` (eliminating per-node shadow hash lookups!).
        let has_any_shadow_hosts = !inner.shadow_roots_by_host.is_empty();
        if has_any_shadow_hosts
            && parent_first_child.is_some()
            && shadow::sac_subtree_has_shadow_roots(&inner, parent_id)
        {
            return None;
        }

        // Collect ancestor chain of `parent_id` into a stack buffer when
        // incoming nodes exist.
        let mut anc_buf = [NodeId::new(0); 32];
        let mut anc_len = 0usize;
        let mut anc_overflow: Vec<NodeId> = Vec::new();
        let mut p_root = parent_id;
        let mut new_set: Option<FxHashSet<NodeId>> = None;
        let mut prior_parents: Vec<NodeId> = Vec::new();
        let mut contiguous_single_prior: Option<(NodeId, NodeId)> = None;
        let mut all_new_parentless = true;
        let mut need_forb_check = false;
        let mut new_check_shadow = has_any_shadow_hosts;

        if !new_children.is_empty() {
            let mut cur = Some(parent_id);
            let mut hops = 0usize;
            while let Some(aid) = cur {
                hops += 1;
                if hops > inner.nodes.len() {
                    return None;
                }
                p_root = aid;
                if anc_len < anc_buf.len() {
                    anc_buf[anc_len] = aid;
                    anc_len += 1;
                } else {
                    anc_overflow.push(aid);
                }
                cur = inner
                    .nodes
                    .get(aid.index())
                    .and_then(Option::as_ref)
                    .and_then(|n| n.parent);
            }

            if let Some((op, op_root)) =
                try_validate_contiguous_single_prior(&inner, parent_id, p_root, new_children)
            {
                contiguous_single_prior = Some((op, op_root));
                need_forb_check = false;
                if has_any_shadow_hosts && !shadow::sac_subtree_has_shadow_roots(&inner, op) {
                    new_check_shadow = false;
                }
            } else {
                let anc_contains = |id: NodeId| -> bool {
                    anc_buf[..anc_len].contains(&id)
                        || (!anc_overflow.is_empty() && anc_overflow.contains(&id))
                };
                if new_children.len() > 4 {
                    new_set = Some(FxHashSet::with_capacity_and_hasher(
                        new_children.len(),
                        Default::default(),
                    ));
                }
                let has_shadow_roots = !inner.shadow_roots.is_empty();
                let has_tmpl = !inner.template_hosts_by_contents.is_empty();
                for (idx, &cid) in new_children.iter().enumerate() {
                    let dup = if let Some(ref mut set) = new_set {
                        !set.insert(cid)
                    } else {
                        new_children[..idx].contains(&cid)
                    };
                    if cid == parent_id
                        || inner.generations.get(cid.index()).copied() != Some(cid.generation())
                        || (has_shadow_roots && inner.shadow_roots.contains_key(&cid))
                        || (has_tmpl && inner.template_hosts_by_contents.contains_key(&cid))
                        || anc_contains(cid)
                        || dup
                    {
                        return None;
                    }
                    let cn = inner.nodes.get(cid.index()).and_then(Option::as_ref)?;
                    if !matches!(
                        cn.data,
                        NodeData::Element { .. } | NodeData::Text { .. } | NodeData::Comment { .. }
                    ) {
                        return None;
                    }
                    if let Some(op) = cn.parent {
                        all_new_parentless = false;
                        if op == parent_id {
                            return None;
                        }
                        if !prior_parents.contains(&op) {
                            prior_parents.push(op);
                        }
                    }
                }
                for &op in &prior_parents {
                    if has_shadow_roots
                        && (inner.shadow_roots.contains_key(&op)
                            || inner.shadow_roots_by_host.contains_key(&op))
                    {
                        return None;
                    }
                    let op_anc = style_epoch::ancestor_info_inner(&inner, op);
                    if op_anc.connected || op_anc.inside_style || op_anc.crossed_shadow {
                        return None;
                    }
                }
                let disjoint_single_prior = !all_new_parentless && prior_parents.len() == 1 && {
                    let mut cur = prior_parents[0];
                    let mut hops = 0usize;
                    let mut ok = true;
                    while let Some(p) = inner
                        .nodes
                        .get(cur.index())
                        .and_then(Option::as_ref)
                        .and_then(|n| n.parent)
                    {
                        hops += 1;
                        if hops > inner.nodes.len() {
                            ok = false;
                            break;
                        }
                        cur = p;
                    }
                    ok && cur != p_root
                };
                need_forb_check = !all_new_parentless && !disjoint_single_prior;
                if has_any_shadow_hosts
                    && prior_parents.len() == 1
                    && !all_new_parentless
                    && !shadow::sac_subtree_has_shadow_roots(&inner, prior_parents[0])
                {
                    new_check_shadow = false;
                }
            }
        }

        // Collect existing children of `parent_id`.
        let mut old_children = if parent_first_child.is_some() {
            let cap_hint = inner.nodes[parent_id.index()]
                .as_ref()
                .map_or(0, |p| p.child_count as usize);
            Vec::with_capacity(cap_hint)
        } else {
            Vec::new()
        };
        {
            let mut cur = parent_first_child;
            let cap = inner.nodes.len();
            while let Some(oid) = cur {
                if old_children.len() >= cap {
                    return None;
                }
                if need_forb_check {
                    let hit = match new_set.as_ref() {
                        Some(set) => set.contains(&oid),
                        None => new_children.contains(&oid),
                    };
                    if hit {
                        return None;
                    }
                }
                let on = inner.nodes.get(oid.index()).and_then(Option::as_ref)?;
                old_children.push(oid);
                cur = on.next_sibling;
            }
        }

        // Validate both old and new subtrees before mutating anything.
        let (old_inline_styles, old_has_id) = scan_subtrees_safe(
            &inner,
            &old_children,
            new_set.as_ref(),
            new_children,
            parent_id,
            need_forb_check,
            need_forb_check,
            false,
            anc.connected && inner.inline_style_count > 0,
            anc.connected,
        )?;
        let (new_inline_styles, new_has_id) = scan_subtrees_safe(
            &inner,
            new_children,
            new_set.as_ref(),
            new_children,
            parent_id,
            false,
            need_forb_check,
            new_check_shadow,
            anc.connected,
            anc.connected,
        )?;
        if anc.connected && (old_has_id || new_has_id) {
            return None;
        }

        let has_match_cache = inner.has_any_match_cache();
        if has_match_cache {
            if !old_children.is_empty() {
                dirty_bits::preserve_state_ancestors_on_unlink(
                    &mut inner, parent_id, parent_id, true,
                );
            }
            if let Some((op_id, _)) = contiguous_single_prior {
                dirty_bits::preserve_state_ancestors_on_unlink(&mut inner, op_id, op_id, true);
            } else {
                for &op_id in &prior_parents {
                    dirty_bits::preserve_state_ancestors_on_unlink(&mut inner, op_id, op_id, true);
                }
            }
        }
        let has_any_state = inner.hovered_node.is_some()
            || inner.focused_node.is_some()
            || inner.active_node.is_some();
        let mut has_state_anchor = false;
        if has_match_cache && has_any_state {
            for &oid in &old_children {
                if state::state_anchor_within(&inner, oid) {
                    has_state_anchor = true;
                    break;
                }
            }
            if !has_state_anchor {
                for &cid in new_children {
                    if state::state_anchor_within(&inner, cid) {
                        has_state_anchor = true;
                        break;
                    }
                }
            }
        }

        // 1-3. Mutate links & realm bookkeeping.
        if let Some((op_id, op_root)) = contiguous_single_prior {
            // Fast path: unlink the contiguous slice `first..=last` from `op_id`
            // in O(1), detach `old_children` with batched root-realm adds, and
            // move `new_children` under `parent_id` preserving internal sibling
            // links and skipping redundant `root_default_realms` churn when
            // `op_rid == dst_rid`.
            let first = new_children[0];
            let last = *new_children.last().expect("non-empty");
            let has_realms = !inner.fast_aux.root_default_realms.is_empty();
            let dst_root_aux = if !anc.connected || has_realms {
                bulk_free::aux_root_of_pub(&inner, p_root)
            } else {
                inner.document
            };
            let dst_rid = if has_realms {
                inner.fast_aux.root_default_realm_fast(dst_root_aux)
            } else {
                0
            };
            let op_rid = if has_realms {
                let op_root_aux = bulk_free::aux_root_of_pub(&inner, op_root);
                inner.fast_aux.root_default_realm_fast(op_root_aux)
            } else {
                0
            };

            let prev_before = inner.nodes[first.index()]
                .as_ref()
                .and_then(|n| n.prev_sibling);
            let next_after = inner.nodes[last.index()]
                .as_ref()
                .and_then(|n| n.next_sibling);
            if let Some(p) = prev_before
                && let Some(Some(pn)) = inner.nodes.get_mut(p.index())
            {
                pn.next_sibling = next_after;
            }
            if let Some(nx) = next_after
                && let Some(Some(nn)) = inner.nodes.get_mut(nx.index())
            {
                nn.prev_sibling = prev_before;
            }
            if let Some(Some(opn)) = inner.nodes.get_mut(op_id.index()) {
                if prev_before.is_none() {
                    opn.first_child = next_after;
                }
                if next_after.is_none() {
                    opn.last_child = prev_before;
                }
                opn.child_count = opn.child_count.saturating_sub(new_children.len() as u32);
            }

            if !old_children.is_empty() {
                if dst_rid != 0 {
                    inner.fast_aux.reserve_root_realms(old_children.len());
                    let mut added = 0u32;
                    for &oid in &old_children {
                        if inner.fast_aux.set_root_realm_no_ref(oid, dst_rid) {
                            added = added.saturating_add(1);
                        }
                    }
                    inner.fast_aux.finish_root_realm_adds(dst_rid, added);
                }
                for &oid in &old_children {
                    if let Some(Some(on)) = inner.nodes.get_mut(oid.index()) {
                        on.parent = None;
                        on.prev_sibling = None;
                        on.next_sibling = None;
                    }
                }
            }

            for &cid in new_children {
                if let Some(Some(cn)) = inner.nodes.get_mut(cid.index()) {
                    cn.parent = Some(parent_id);
                }
            }
            if let Some(Some(fn0)) = inner.nodes.get_mut(first.index()) {
                fn0.prev_sibling = None;
            }
            if let Some(Some(ln)) = inner.nodes.get_mut(last.index()) {
                ln.next_sibling = None;
            }
            if let Some(Some(p)) = inner.nodes.get_mut(parent_id.index()) {
                p.first_child = Some(first);
                p.last_child = Some(last);
                p.child_count = new_children.len() as u32;
            }
            if !anc.connected
                && dst_root_aux != inner.document
                && inner.fast_aux.should_bump_orphan_attach(dst_root_aux)
                && !inner.subdoc_roots.contains(&dst_root_aux)
            {
                inner.fast_aux.detached_orphan_attach_gen =
                    inner.fast_aux.detached_orphan_attach_gen.wrapping_add(1);
            }
            if op_rid != dst_rid {
                for &cid in new_children {
                    bulk_free::materialize_cross_realm_subtree_pub(
                        &mut inner, cid, op_rid, dst_rid,
                    );
                }
            }
        } else {
            // General path: unlink each incoming node from its prior parent,
            // detach existing children, and link `new_children`.
            for &cid in new_children {
                let (op, prev, next) = match inner.nodes.get(cid.index()).and_then(Option::as_ref) {
                    Some(n) => (n.parent, n.prev_sibling, n.next_sibling),
                    None => continue,
                };
                if let Some(op_id) = op {
                    bulk_free::on_node_detached(&mut inner, cid, op_id);
                    if let Some(p) = prev
                        && let Some(Some(pn)) = inner.nodes.get_mut(p.index())
                    {
                        pn.next_sibling = next;
                    }
                    if let Some(nx) = next
                        && let Some(Some(nn)) = inner.nodes.get_mut(nx.index())
                    {
                        nn.prev_sibling = prev;
                    }
                    if let Some(Some(opn)) = inner.nodes.get_mut(op_id.index()) {
                        if prev.is_none() {
                            opn.first_child = next;
                        }
                        if next.is_none() {
                            opn.last_child = prev;
                        }
                        opn.child_count = opn.child_count.saturating_sub(1);
                    }
                }
            }

            if !old_children.is_empty() {
                bulk_free::on_nodes_detached(&mut inner, &old_children, parent_id);
                for &oid in &old_children {
                    if let Some(Some(on)) = inner.nodes.get_mut(oid.index()) {
                        on.parent = None;
                        on.prev_sibling = None;
                        on.next_sibling = None;
                    }
                }
            }

            for (idx, &cid) in new_children.iter().enumerate() {
                let prev = idx.checked_sub(1).map(|i| new_children[i]);
                let next = new_children.get(idx + 1).copied();
                if let Some(Some(cn)) = inner.nodes.get_mut(cid.index()) {
                    cn.parent = Some(parent_id);
                    cn.prev_sibling = prev;
                    cn.next_sibling = next;
                }
            }
            if let Some(Some(p)) = inner.nodes.get_mut(parent_id.index()) {
                p.first_child = new_children.first().copied();
                p.last_child = new_children.last().copied();
                p.child_count = new_children.len() as u32;
            }
            bulk_free::on_nodes_attached(&mut inner, parent_id, new_children, anc.connected);
        }

        // 4. Update counters, dirty bits, incremental match stamps, and epochs once.
        inner.fast_aux.bump_link_topo();
        dirty_bits::mark_dirty_inner(
            &mut inner,
            parent_id,
            DIRTY_STYLE_SELF
                | DIRTY_LAYOUT_SELF
                | if new_children.is_empty() {
                    0
                } else {
                    DIRTY_STYLE_DESCENDANT | DIRTY_LAYOUT_DESCENDANT
                },
        );
        if !new_children.is_empty() {
            let child_flags = DIRTY_STYLE_SELF | DIRTY_STYLE_SUBTREE | DIRTY_LAYOUT_SELF;
            let dirty_len = inner.dirty_bits.len();
            for &cid in new_children {
                let idx = cid.index();
                if idx < dirty_len {
                    inner.dirty_bits[idx] |= child_flags;
                } else {
                    dirty_bits::mark_dirty_inner(&mut inner, cid, child_flags);
                }
            }
        }
        if anc.connected {
            inner.inline_style_count = inner
                .inline_style_count
                .saturating_sub(old_inline_styles)
                .saturating_add(new_inline_styles);
            inner.bump_main_layout_epoch();
            inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
            id_index::invalidate_detached_cache_if_connected_light(&mut inner);
        } else {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            if old_has_id || new_has_id {
                inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
            }
        }
        if (contiguous_single_prior.is_some() || !prior_parents.is_empty()) && anc.connected {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            if new_has_id {
                inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
            }
        }
        if has_match_cache {
            inner.stamp_match_dirty(|d| {
                if has_state_anchor {
                    d.state = true;
                }
                if let Some((op, _)) = contiguous_single_prior {
                    d.parent_zone(op);
                } else {
                    for &op in &prior_parents {
                        d.parent_zone(op);
                    }
                }
                d.parent_zone(parent_id);
                for &oid in &old_children {
                    d.detached(oid);
                }
                for &cid in new_children {
                    d.detached(cid);
                    d.inserted(cid);
                }
            });
        }
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        id_index::maybe_invalidate_exact_attr_on_insert_slice(&mut inner, new_children);
        Some((old_children, anc.connected))
    }
}
