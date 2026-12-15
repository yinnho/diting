//! Hit-testing, sticky/scroller shift calculation, and viewport-fixed /
//! flat-tree helpers split out of `layout_run.rs` and `dom_style.rs`
//! (god-file ratchet).

#[cfg(feature = "screenshot")]
use std::collections::HashMap;

#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeData, NodeId};

#[cfg(feature = "screenshot")]
use super::dom_style::border_sides_px;
#[cfg(feature = "screenshot")]
use super::layout_run::ensure_layout_run;
#[cfg(feature = "screenshot")]
use super::JsState;

#[cfg(feature = "screenshot")]
pub(crate) fn flat_parent(dom: &DomTree, id: NodeId) -> Option<NodeId> {
    if let Some(slot) = dom.assigned_slot(id) {
        return Some(slot);
    }
    match dom.get_node(id).and_then(|n| n.parent) {
        Some(p) => Some(dom.shadow_host(p).unwrap_or(p)),
        None => dom.shadow_host(id),
    }
}

/// Whether `node` is a position:fixed box whose containing block is the
/// VIEWPORT — no ancestor between it and `root` carries a transform.
#[cfg(feature = "screenshot")]
pub(crate) fn is_viewport_fixed(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    node: NodeId,
    root: NodeId,
) -> bool {
    if !styles
        .get(&node)
        .is_some_and(|st| st.position == Some(diting_css::PositionMode::Fixed))
    {
        return false;
    }
    let mut cur = flat_parent(dom, node);
    while let Some(id) = cur {
        if id == root {
            return true;
        }
        if styles.get(&id).is_some_and(|st| {
            st.effective_transform().is_some() || st.filter.is_some() || st.perspective.is_some()
        }) {
            return false;
        }
        cur = flat_parent(dom, id);
    }
    true
}

#[cfg(feature = "screenshot")]
pub(crate) fn is_in_viewport_fixed_subtree(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    node: NodeId,
) -> bool {
    let root = dom.document();
    let mut cur = Some(node);
    while let Some(id) = cur {
        if id == root {
            break;
        }
        if is_viewport_fixed(dom, styles, id, root) {
            return true;
        }
        cur = flat_parent(dom, id);
    }
    false
}

/// A real element scroll container for sticky v2: boxed, clipping, scrollable
/// used overflow, and not one the viewport owns by propagation.
#[cfg(feature = "screenshot")]
pub(crate) fn is_element_scroller(
    dom: &DomTree,
    rects: &HashMap<NodeId, [f32; 4]>,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    id: NodeId,
) -> bool {
    if !rects.contains_key(&id) {
        return false;
    }
    let Some(s) = styles.get(&id) else {
        return false;
    };
    if !(s.clips_descendants() && s.effective_overflow() != diting_css::Overflow::Clip) {
        return false;
    }
    let tag = dom
        .with_node(id, |n| {
            n.as_element()
                .map(|e| e.local.to_ascii_lowercase().to_string())
        })
        .flatten();
    match tag.as_deref() {
        Some("html") => false,
        Some("body") => {
            !diting_layout::body_overflow_propagates(dom, styles, id, |x| rects.contains_key(&x))
        }
        _ => true,
    }
}

#[cfg(feature = "screenshot")]
fn px_len(l: &Option<diting_css::Length>) -> f32 {
    match l {
        Some(diting_css::Length::Px(v)) => *v,
        _ => 0.0,
    }
}

/// Content box of an element scroller, in the same space as `rects`.
#[cfg(feature = "screenshot")]
fn scrollport_content(
    dom: &DomTree,
    rects: &HashMap<NodeId, [f32; 4]>,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    id: NodeId,
) -> Option<[f32; 4]> {
    use diting_css::Length;
    let st = styles.get(&id)?;
    let &[x, y, w, h] = rects.get(&id)?;
    let (bt, br, bb, bl) = if st.border_style.is_some() {
        (
            px_len(&st.border_width.top),
            px_len(&st.border_width.right),
            px_len(&st.border_width.bottom),
            px_len(&st.border_width.left),
        )
    } else {
        (0.0, 0.0, 0.0, 0.0)
    };
    let cb_w = super::cssom_value::cb_inline_for(dom, rects, styles, id, 8).unwrap_or(w);
    let pad = |l: &Option<Length>| match l {
        Some(Length::Px(v)) => *v,
        Some(Length::Percent(p)) => p * cb_w / 100.0,
        Some(Length::Calc { percent, px }) => percent * cb_w / 100.0 + px,
        _ => 0.0,
    };
    let pl = pad(&st.padding.left);
    let pr = pad(&st.padding.right);
    let pt = pad(&st.padding.top);
    let pb = pad(&st.padding.bottom);
    Some([
        x + bl + pl,
        y + bt + pt,
        (w - bl - br - pl - pr).max(0.0),
        (h - bt - bb - pt - pb).max(0.0),
    ])
}

/// Content-box size of the nearest element scrollport.
#[cfg(feature = "screenshot")]
pub(crate) fn sticky_scrollport(
    dom: &DomTree,
    rects: &HashMap<NodeId, [f32; 4]>,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    viewport: (f32, f32),
) -> (f32, f32) {
    let mut cur = dom.get_node(nid).and_then(|nd| nd.parent);
    while let Some(p) = cur {
        if is_element_scroller(dom, rects, styles, p) {
            if let Some(b) = scrollport_content(dom, rects, styles, p) {
                return (b[2], b[3]);
            }
        }
        cur = dom.get_node(p).and_then(|nd| nd.parent);
    }
    viewport
}

/// The sticky shift map for the CURRENT read (sticky v2): one `[dx, dy]` per
/// node inside a shifted subtree — sticky boxes AND element-scroller contents.
#[cfg(feature = "screenshot")]
pub(crate) fn sticky_shifts(gs: &JsState, dom: &DomTree) -> std::rc::Rc<HashMap<NodeId, [f32; 2]>> {
    use diting_css::{Length, PositionMode};

    let epoch = dom.layout_epoch();
    let (sx, sy) = gs.scroll_offset;
    let (vw, vh) = gs.viewport;
    let key = (epoch, gs.layout_rev.get(), sx, sy, vw, vh, dom.scroll_gen());
    if let Some((k, v)) = gs.sticky_shift_cache.borrow().as_ref() {
        if *k == key {
            return std::rc::Rc::clone(v);
        }
    }
    ensure_layout_run(gs, dom, epoch);
    let guard = gs.layout_cache.borrow();
    let empty = std::rc::Rc::new(HashMap::new());
    let Some((_, (rects, _, styles, _, _, _, _))) = guard.as_ref().filter(|(e, _)| *e == epoch)
    else {
        return empty;
    };

    let scrolls = dom.scroll_offsets();
    let mut sources: Vec<(NodeId, bool)> = styles
        .iter()
        .filter(|(_, s)| s.position == Some(PositionMode::Sticky))
        .map(|(n, _)| (*n, false))
        .filter(|(n, _)| rects.contains_key(n))
        .collect();
    sources.extend(
        scrolls
            .iter()
            .filter(|(_n, o)| o[0] != 0.0 || o[1] != 0.0)
            .map(|(n, _)| (*n, true))
            .filter(|(n, _)| is_element_scroller(dom, rects, styles, *n)),
    );
    sources.sort_by_key(|(n, _)| {
        let mut d = 0usize;
        let mut cur = dom.get_node(*n).and_then(|nd| nd.parent);
        while let Some(p) = cur {
            d += 1;
            cur = dom.get_node(p).and_then(|nd| nd.parent);
        }
        d
    });

    let resolve =
        |l: &Option<Length>, port: f32| l.as_ref().map(|l| diting_layout::sticky_inset_px(l, port));

    let mut out: HashMap<NodeId, [f32; 2]> = HashMap::new();
    for (nid, scroller_source) in sources {
        let mut gated = false;
        let mut cb: Option<(NodeId, [f32; 4])> = None;
        let mut port: Option<([f32; 4], [f32; 2])> = None;
        let mut cur = dom.get_node(nid).and_then(|nd| nd.parent);
        while let Some(p) = cur {
            if let Some(st) = styles.get(&p) {
                if st.position == Some(PositionMode::Fixed) || st.effective_transform().is_some() {
                    gated = true;
                    break;
                }
            }
            if cb.is_none() {
                let table_internal =
                    styles.get(&p).and_then(|st| st.display) == Some(diting_css::Display::TableRow);
                if !table_internal {
                    if let Some(&r) = rects.get(&p) {
                        cb = Some((p, r));
                    }
                }
            }
            if port.is_none() && is_element_scroller(dom, rects, styles, p) {
                if let Some(b) = scrollport_content(dom, rects, styles, p) {
                    port = Some((b, scrolls.get(&p).copied().unwrap_or([0.0, 0.0])));
                }
            }
            cur = dom.get_node(p).and_then(|nd| nd.parent);
        }
        if gated {
            continue;
        }
        if let Some((cb_node, cb_rect)) = cb.as_mut() {
            if is_element_scroller(dom, rects, styles, *cb_node) {
                let [bx, by, _, _] = *cb_rect;
                let mut stack = dom.children(*cb_node);
                while let Some(c) = stack.pop() {
                    if let Some(&[rx, ry, rw, rh]) = rects.get(&c) {
                        cb_rect[2] = cb_rect[2].max(rx + rw - bx);
                        cb_rect[3] = cb_rect[3].max(ry + rh - by);
                    }
                    stack.extend(dom.children(c));
                }
            }
        }
        let base = out.get(&nid).copied().unwrap_or([0.0, 0.0]);
        let (own, covers_self) = if scroller_source {
            let o = scrolls.get(&nid).copied().unwrap_or([0.0, 0.0]);
            ([-o[0], -o[1]], false)
        } else {
            let Some(&[x, y, w, h]) = rects.get(&nid) else {
                continue;
            };
            let Some((_, [cx, cy, cw, ch])) = cb else {
                continue;
            };
            let st = &styles[&nid];
            let (dy, dx) = if let Some(([px, py, pw, ph], [ox, oy])) = port {
                (
                    diting_layout::sticky_axis_shift(
                        y,
                        h,
                        resolve(&st.top, ph),
                        resolve(&st.bottom, ph),
                        py + oy,
                        ph,
                        cy,
                        cy + ch,
                    ),
                    diting_layout::sticky_axis_shift(
                        x,
                        w,
                        resolve(&st.left, pw),
                        resolve(&st.right, pw),
                        px + ox,
                        pw,
                        cx,
                        cx + cw,
                    ),
                )
            } else {
                (
                    diting_layout::sticky_axis_shift(
                        y,
                        h,
                        resolve(&st.top, vh),
                        resolve(&st.bottom, vh),
                        sy,
                        vh,
                        cy,
                        cy + ch,
                    ),
                    diting_layout::sticky_axis_shift(
                        x,
                        w,
                        resolve(&st.left, vw),
                        resolve(&st.right, vw),
                        sx,
                        vw,
                        cx,
                        cx + cw,
                    ),
                )
            };
            if dx == 0.0 && dy == 0.0 {
                continue;
            }
            ([dx, dy], true)
        };
        let total = [own[0] + base[0], own[1] + base[1]];
        let mut stack = if covers_self {
            vec![nid]
        } else {
            dom.children(nid)
        };
        while let Some(cur) = stack.pop() {
            out.insert(cur, total);
            stack.extend(dom.children(cur));
        }
    }
    drop(guard);
    let rc = std::rc::Rc::new(out);
    *gs.sticky_shift_cache.borrow_mut() = Some((key, std::rc::Rc::clone(&rc)));
    rc
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
fn hit_point_clipped_by_ancestors(
    dom: &DomTree,
    rects: &HashMap<NodeId, [f32; 4]>,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    shifts: &HashMap<NodeId, [f32; 2]>,
    doc_el: Option<NodeId>,
    doc_body: Option<NodeId>,
    sx: f32,
    sy: f32,
    x: f32,
    y: f32,
    nid: NodeId,
) -> bool {
    use diting_css::{Overflow, PositionMode};
    let mut need_transform_cb = false;
    let mut need_positioned = false;
    if let Some(st) = styles.get(&nid) {
        match st.position {
            Some(PositionMode::Fixed) => need_transform_cb = true,
            Some(PositionMode::Absolute) => need_positioned = true,
            _ => {}
        }
    }
    let mut cur = flat_parent(dom, nid);
    while let Some(anc) = cur {
        if anc == dom.document() || Some(anc) == doc_el {
            break;
        }
        let Some(ast) = styles.get(&anc) else {
            cur = flat_parent(dom, anc);
            continue;
        };
        let is_xf_cb = ast.effective_transform().is_some()
            || ast.filter.is_some()
            || ast.perspective.is_some();
        let is_pos_cb = is_xf_cb || !matches!(ast.position, None | Some(PositionMode::Static));
        if need_transform_cb && !is_xf_cb {
            cur = flat_parent(dom, anc);
            continue;
        }
        if need_positioned && !is_pos_cb {
            cur = flat_parent(dom, anc);
            continue;
        }
        need_transform_cb = false;
        need_positioned = false;
        match ast.position {
            Some(PositionMode::Fixed) => need_transform_cb = true,
            Some(PositionMode::Absolute) => need_positioned = true,
            _ => {}
        }
        let body_prop = Some(anc) == doc_body
            && diting_layout::body_overflow_propagates(dom, styles, anc, |id| {
                rects.contains_key(&id)
            });
        if !body_prop && ast.clips_descendants() {
            if let Some(&[ax, ay, aw, ah]) = rects.get(&anc) {
                let (anc_sx, anc_sy) = if is_in_viewport_fixed_subtree(dom, styles, anc) {
                    (0.0, 0.0)
                } else {
                    (sx, sy)
                };
                let ash = shifts.get(&anc).copied().unwrap_or([0.0, 0.0]);
                let [bt, br, bb, bl] = border_sides_px(ast);
                let u = ast.used_scrollbar.unwrap_or_default();
                let cx0 = ax + ash[0] - anc_sx + bl + u.left;
                let cx1 = (ax + ash[0] - anc_sx + aw - br - u.right).max(cx0);
                let cy0 = ay + ash[1] - anc_sy + bt + u.top;
                let cy1 = (ay + ash[1] - anc_sy + ah - bb - u.bottom).max(cy0);
                let (ox, oy) = ast.resolved_overflow();
                if ox != Overflow::Visible && (x < cx0 || x >= cx1) {
                    return true;
                }
                if oy != Overflow::Visible && (y < cy0 || y >= cy1) {
                    return true;
                }
            }
        }
        cur = flat_parent(dom, anc);
    }
    false
}

/// Native Rust hit-test over the cached layout run (`rects` + `sticky_shifts` +
/// `local_geom` transform inverse check + `paint_order` ranking) with strict
/// half-open viewport `[0, vw) × [0, vh)` and box `[left, right)` bounds.
#[cfg(feature = "screenshot")]
pub(super) fn hit_test_point_impl(gs: &JsState, dom: &DomTree, x: f32, y: f32) -> Option<Vec<i32>> {
    if !x.is_finite() || !y.is_finite() {
        return Some(Vec::new());
    }
    let (vw, vh) = gs.viewport;
    if x < 0.0 || y < 0.0 || x >= vw || y >= vh {
        return Some(Vec::new());
    }
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    let (sx, sy) = gs.scroll_offset;
    let shifts = sticky_shifts(gs, dom);
    let doc_el = dom.children(dom.document()).into_iter().find(|id| {
        dom.with_node(*id, |n| n.as_element().is_some())
            .unwrap_or(false)
    });
    let doc_body = doc_el.and_then(|html| {
        dom.children(html).into_iter().find(|id| {
            dom.with_node(*id, |n| match &n.data {
                NodeData::Element { name, .. } => {
                    name.ns == diting_html5ever::ns!(html)
                        && (name.local.as_str() == "body" || name.local.as_str() == "frameset")
                }
                _ => false,
            })
            .unwrap_or(false)
        })
    });
    let guard = gs.layout_cache.borrow();
    let (_, (rects, order, styles, _, local_geom, _, _)) =
        guard.as_ref().filter(|(e, _)| *e == epoch)?;
    let mut cands: Vec<NodeId> = Vec::new();
    for (&nid, &[rx, ry, rw, rh]) in rects.iter() {
        if Some(nid) == doc_el || Some(nid) == doc_body {
            continue;
        }
        if rw <= 0.0 || rh <= 0.0 {
            continue;
        }
        if styles.get(&nid).is_some_and(|s| {
            s.pointer_events_none
                || matches!(
                    s.visibility,
                    Some(diting_css::Visibility::Hidden | diting_css::Visibility::Collapse)
                )
        }) {
            continue;
        }
        let (eff_sx, eff_sy) = if is_in_viewport_fixed_subtree(dom, styles, nid) {
            (0.0, 0.0)
        } else {
            (sx, sy)
        };
        let gx = x + eff_sx;
        let gy = y + eff_sy;
        let sh = shifts.get(&nid).copied().unwrap_or([0.0, 0.0]);
        let left = rx + sh[0] - eff_sx;
        let top = ry + sh[1] - eff_sy;
        if !(x >= left && x < left + rw && y >= top && y < top + rh) {
            continue;
        }
        if let Some(([lx0, ly0, lw, lh], [a, b, c, d, e, f])) = local_geom.get(&nid).copied() {
            if b != 0.0 || c != 0.0 {
                let det = a * d - b * c;
                if det != 0.0 {
                    let tx = e + sh[0];
                    let ty = f + sh[1];
                    let lx = (d * (gx - tx) - c * (gy - ty)) / det;
                    let ly = (a * (gy - ty) - b * (gx - tx)) / det;
                    if !(lx >= lx0 && lx < lx0 + lw && ly >= ly0 && ly < ly0 + lh) {
                        continue;
                    }
                }
            }
        }
        if hit_point_clipped_by_ancestors(
            dom, rects, styles, &shifts, doc_el, doc_body, sx, sy, x, y, nid,
        ) {
            continue;
        }
        cands.push(nid);
    }
    if cands.len() > 1 {
        let rank_of = |nid: NodeId| -> i32 {
            let mut cur = Some(nid);
            while let Some(id) = cur {
                if let Some(pos) = order.iter().position(|&o| o == id) {
                    return pos as i32;
                }
                cur = flat_parent(dom, id);
            }
            -1
        };
        let mut ranked: Vec<(i32, NodeId)> =
            cands.into_iter().map(|id| (rank_of(id), id)).collect();
        ranked.sort_by(|(ra, a), (rb, b)| rb.cmp(ra).then_with(|| b.raw().cmp(&a.raw())));
        return Some(ranked.into_iter().map(|(_, id)| id.raw() as i32).collect());
    }
    Some(cands.into_iter().map(|id| id.raw() as i32).collect())
}
