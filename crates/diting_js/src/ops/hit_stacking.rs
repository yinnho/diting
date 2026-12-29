//! CSS 2.1 Appendix E stacking-context ordering and DOM tree-order helpers
//! for native hit-testing (`hit_test.rs`).

use diting_dom::{DomTree, NodeId};

use super::hit_test::flat_parent;

pub(super) fn is_positioned_style(s: &diting_css::ComputedStyle) -> bool {
    matches!(
        s.position,
        Some(
            diting_css::PositionMode::Relative
                | diting_css::PositionMode::Absolute
                | diting_css::PositionMode::Fixed
                | diting_css::PositionMode::Sticky
        )
    )
}

pub(super) fn creates_stacking_context(s: &diting_css::ComputedStyle) -> bool {
    (is_positioned_style(s) && s.z_index.is_some())
        || s.effective_transform().is_some()
        || s.opacity.is_some_and(|o| o < 1.0)
        || s.backdrop_blur.is_some_and(|b| b > 0.0)
        || s.mix_blend_mode
            .is_some_and(|m| m != diting_css::MixBlendMode::Normal)
}

pub(super) fn is_pseudo_stacking_context(s: &diting_css::ComputedStyle) -> bool {
    is_positioned_style(s)
        || s.float_side.is_some()
        || matches!(s.display, Some(diting_css::Display::InlineBlock))
        || s.display_inline_flex
        || s.display_inline_grid
        || s.display_inline_table
}

pub(super) fn css_paint_phase(
    st: Option<&diting_css::ComputedStyle>,
    is_svg_el: bool,
    first_line_owner: bool,
) -> (i8, i32) {
    if first_line_owner {
        return (4, 0);
    }
    let Some(s) = st else {
        return (2, 0);
    };
    if is_positioned_style(s) {
        return match s.z_index {
            Some(z) if z < 0 => (1, z),
            Some(z) if z > 0 => (6, z),
            _ => (5, 0),
        };
    }
    if creates_stacking_context(s) {
        return (5, 0);
    }
    if is_svg_el {
        return (2, 0);
    }
    if s.float_side.is_some() {
        return (3, 0);
    }
    if matches!(
        s.display,
        Some(diting_css::Display::Inline | diting_css::Display::InlineBlock)
    ) || s.display_inline_flex
        || s.display_inline_grid
        || s.display_inline_table
    {
        return (4, 0);
    }
    (2, 0)
}

#[derive(Clone, Copy)]
pub(super) struct HitCand {
    pub(super) dom_id: NodeId,
    pub(super) pseudo: Option<bool>,
    pub(super) paint_key: usize,
    pub(super) first_line_owner: bool,
}

#[derive(Clone, Copy)]
pub(super) struct StackStep {
    pub(super) dom_id: NodeId,
    pub(super) pseudo: Option<bool>,
    pub(super) phase: i8,
    pub(super) z: i32,
    pub(super) paint_key: usize,
}

pub(super) fn is_svg_element(dom: &DomTree, nid: NodeId) -> bool {
    dom.with_node(nid, |n| {
        n.as_element()
            .is_some_and(|e| e.ns == diting_html5ever::ns!(svg))
    })
    .unwrap_or(false)
}

pub(super) fn is_blockified_inline(
    dom: &DomTree,
    styles: &diting_layout::SharedStyleMap,
    nid: NodeId,
) -> bool {
    if styles.get(&nid).and_then(|s| s.display) != Some(diting_css::Display::Inline) {
        return false;
    }
    dom.children(nid).into_iter().any(|c| {
        styles.get(&c).is_some_and(|cs| {
            !cs.display_contents
                && matches!(
                    cs.display,
                    Some(
                        diting_css::Display::Block
                            | diting_css::Display::Flex
                            | diting_css::Display::Grid
                            | diting_css::Display::Table
                    ) | None
                )
                && !matches!(
                    cs.position,
                    Some(diting_css::PositionMode::Absolute | diting_css::PositionMode::Fixed)
                )
                && cs.float_side.is_none()
        })
    })
}

pub(super) fn build_stacking_chain(
    dom: &DomTree,
    styles: &diting_layout::SharedStyleMap,
    doc_el: Option<NodeId>,
    rank_key: &impl Fn(NodeId) -> usize,
    cand: HitCand,
) -> Vec<StackStep> {
    let own_st: Option<&diting_css::ComputedStyle> = match cand.pseudo {
        Some(before) => styles
            .get(&cand.dom_id)
            .and_then(|s| s.pseudos.as_deref())
            .and_then(|p| {
                if before {
                    p.before.as_ref()
                } else {
                    p.after.as_ref()
                }
            }),
        None => styles.get(&cand.dom_id).map(std::sync::Arc::as_ref),
    };
    let mut chain = Vec::with_capacity(8);
    let mut escaping_to_true_sc;
    let mut cur;
    if cand.first_line_owner {
        chain.push(StackStep {
            dom_id: cand.dom_id,
            pseudo: None,
            phase: 4,
            z: 0,
            paint_key: cand.paint_key,
        });
        escaping_to_true_sc = false;
        cur = Some(cand.dom_id);
    } else {
        let is_svg = cand.pseudo.is_none() && is_svg_element(dom, cand.dom_id);
        let (mut ph, z) = css_paint_phase(own_st, is_svg, false);
        if ph == 4 && cand.pseudo.is_none() && is_blockified_inline(dom, styles, cand.dom_id) {
            ph = 2;
        }
        let own_is_sc = own_st.is_some_and(creates_stacking_context);
        let own_is_pseudo_sc = !own_is_sc && own_st.is_some_and(is_pseudo_stacking_context);
        if own_is_sc || own_is_pseudo_sc {
            chain.push(StackStep {
                dom_id: cand.dom_id,
                pseudo: cand.pseudo,
                phase: 0,
                z: 0,
                paint_key: cand.paint_key,
            });
        }
        chain.push(StackStep {
            dom_id: cand.dom_id,
            pseudo: cand.pseudo,
            phase: ph,
            z,
            paint_key: cand.paint_key,
        });
        escaping_to_true_sc =
            own_st.is_some_and(|s| is_positioned_style(s) || creates_stacking_context(s));
        cur = if cand.pseudo.is_some() {
            Some(cand.dom_id)
        } else {
            flat_parent(dom, cand.dom_id)
        };
    }
    let mut steps = 0usize;
    while let Some(anc) = cur {
        if steps >= 512 || anc == dom.document() || Some(anc) == doc_el {
            break;
        }
        steps += 1;
        let ast = styles.get(&anc).map(std::sync::Arc::as_ref);
        let is_true_sc = ast.is_some_and(creates_stacking_context);
        let is_pseudo = !is_true_sc && ast.is_some_and(is_pseudo_stacking_context);
        if is_true_sc || (!escaping_to_true_sc && is_pseudo) {
            let (aph, az) = css_paint_phase(ast, is_svg_element(dom, anc), false);
            chain.push(StackStep {
                dom_id: anc,
                pseudo: None,
                phase: aph,
                z: az,
                paint_key: rank_key(anc),
            });
            escaping_to_true_sc =
                ast.is_some_and(|s| is_positioned_style(s) || creates_stacking_context(s));
        }
        cur = flat_parent(dom, anc);
    }
    chain.reverse();
    chain
}

pub(super) fn compare_stacking_chains(
    dom: &DomTree,
    ca: &[StackStep],
    a: HitCand,
    cb: &[StackStep],
    b: HitCand,
) -> std::cmp::Ordering {
    for (sa, sb) in ca.iter().zip(cb.iter()) {
        if sa.dom_id == sb.dom_id && sa.pseudo == sb.pseudo && sa.phase == sb.phase && sa.z == sb.z
        {
            continue;
        }
        return sa
            .phase
            .cmp(&sb.phase)
            .then_with(|| sa.z.cmp(&sb.z))
            .then_with(|| sa.paint_key.cmp(&sb.paint_key))
            .then_with(|| compare_dom_tree_order(dom, sa.dom_id, sb.dom_id))
            .then_with(|| sa.pseudo.is_some().cmp(&sb.pseudo.is_some()));
    }
    ca.len()
        .cmp(&cb.len())
        .then_with(|| a.paint_key.cmp(&b.paint_key))
        .then_with(|| compare_dom_tree_order(dom, a.dom_id, b.dom_id))
        .then_with(|| a.pseudo.is_some().cmp(&b.pseudo.is_some()))
}

pub(super) fn nearest_stacking_context(
    dom: &DomTree,
    styles: &diting_layout::SharedStyleMap,
    doc_el: Option<NodeId>,
    nid: NodeId,
) -> Option<NodeId> {
    let mut cur = flat_parent(dom, nid);
    while let Some(anc) = cur {
        if anc == dom.document() {
            return doc_el;
        }
        if Some(anc) == doc_el
            || styles
                .get(&anc)
                .is_some_and(|s| creates_stacking_context(s))
        {
            return Some(anc);
        }
        cur = flat_parent(dom, anc);
    }
    doc_el
}

pub(super) fn compare_dom_tree_order(dom: &DomTree, a: NodeId, b: NodeId) -> std::cmp::Ordering {
    if a == b {
        return std::cmp::Ordering::Equal;
    }
    let lineage = |start: NodeId| -> Vec<NodeId> {
        let mut chain = Vec::with_capacity(16);
        let mut cur = Some(start);
        let mut steps = 0usize;
        while let Some(id) = cur {
            if steps >= 4096 {
                break;
            }
            steps += 1;
            chain.push(id);
            cur = flat_parent(dom, id);
        }
        chain.reverse();
        chain
    };
    let la = lineage(a);
    let lb = lineage(b);
    let common = la.iter().zip(lb.iter()).take_while(|(x, y)| x == y).count();
    if common == la.len() {
        return std::cmp::Ordering::Less;
    }
    if common == lb.len() {
        return std::cmp::Ordering::Greater;
    }
    if common > 0 {
        let parent = la[common - 1];
        let ca = la[common];
        let cb = lb[common];
        let mut kids = dom.children(parent);
        if let Some(sr) = dom.shadow_root(parent) {
            kids.extend(dom.children(sr));
        }
        let pa = kids.iter().position(|&k| k == ca);
        let pb = kids.iter().position(|&k| k == cb);
        if let (Some(ia), Some(ib)) = (pa, pb) {
            return ia.cmp(&ib);
        }
    }
    a.raw().cmp(&b.raw())
}
