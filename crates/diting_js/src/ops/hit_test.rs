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
use super::hit_stacking::{
    build_stacking_chain, compare_stacking_chains, creates_stacking_context, css_paint_phase,
    is_positioned_style, is_pseudo_stacking_context, is_svg_element, nearest_stacking_context,
    HitCand, StackStep,
};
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
        if styles
            .get(&id)
            .is_some_and(|st| st.creates_fixed_containing_block())
        {
            return false;
        }
        cur = flat_parent(dom, id);
    }
    true
}

#[cfg(feature = "screenshot")]
pub(crate) fn is_in_viewport_fixed_subtree_root(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    node: NodeId,
    root: NodeId,
) -> bool {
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

#[cfg(feature = "screenshot")]
pub(crate) fn is_in_viewport_fixed_subtree(
    dom: &DomTree,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    node: NodeId,
) -> bool {
    is_in_viewport_fixed_subtree_root(dom, styles, node, dom.document())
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
    let tag = dom
        .with_node(id, |n| {
            n.as_element()
                .map(|e| e.local.to_ascii_lowercase().to_string())
        })
        .flatten();
    if tag.as_deref() == Some("input") {
        return true;
    }
    if !(s.clips_descendants() && s.effective_overflow() != diting_css::Overflow::Clip) {
        return false;
    }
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
            if !scroller_source {
                if let Some(st) = styles.get(&p) {
                    if st.position == Some(PositionMode::Fixed)
                        || st.effective_transform().is_some()
                    {
                        gated = true;
                        break;
                    }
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
        let scroller_is_pos_cb = !covers_self
            && styles.get(&nid).is_some_and(|st| {
                !matches!(st.position, None | Some(diting_css::PositionMode::Static))
                    || st.creates_fixed_containing_block()
            });
        let scroller_is_fixed_cb = !covers_self
            && styles
                .get(&nid)
                .is_some_and(|st| st.creates_fixed_containing_block());
        let oof_escapes_scroller = |cur: NodeId| -> bool {
            if covers_self {
                return false;
            }
            let Some(cst) = styles.get(&cur) else {
                return false;
            };
            let is_fixed = cst.position == Some(diting_css::PositionMode::Fixed);
            let is_abs = cst.position == Some(diting_css::PositionMode::Absolute);
            if !is_fixed && !is_abs {
                return false;
            }
            let mut a = dom.get_node(cur).and_then(|n| n.parent);
            while let Some(anc) = a {
                if anc == nid {
                    return if is_fixed {
                        !scroller_is_fixed_cb
                    } else {
                        !scroller_is_pos_cb
                    };
                }
                if let Some(ast) = styles.get(&anc) {
                    let xf_cb = ast.creates_fixed_containing_block();
                    if is_fixed && xf_cb {
                        return false;
                    }
                    if is_abs
                        && (xf_cb
                            || !matches!(
                                ast.position,
                                None | Some(diting_css::PositionMode::Static)
                            ))
                    {
                        return false;
                    }
                }
                a = dom.get_node(anc).and_then(|n| n.parent);
            }
            true
        };
        let mut stack = if covers_self {
            vec![nid]
        } else {
            dom.children(nid)
        };
        while let Some(cur) = stack.pop() {
            if oof_escapes_scroller(cur) {
                continue;
            }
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
fn hit_point_clipped_from(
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
    mut cur: Option<NodeId>,
    mut need_transform_cb: bool,
    mut need_positioned: bool,
) -> bool {
    use diting_css::{Overflow, PositionMode};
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
    use diting_css::PositionMode;
    let st = styles.get(&nid);
    let need_transform_cb = st.is_some_and(|s| s.position == Some(PositionMode::Fixed));
    let need_positioned = st.is_some_and(|s| s.position == Some(PositionMode::Absolute));
    hit_point_clipped_from(
        dom,
        rects,
        styles,
        shifts,
        doc_el,
        doc_body,
        sx,
        sy,
        x,
        y,
        flat_parent(dom, nid),
        need_transform_cb,
        need_positioned,
    )
}

#[cfg(feature = "screenshot")]
fn point_in_rounded_box(st: &diting_css::ComputedStyle, px: f32, py: f32, w: f32, h: f32) -> bool {
    let Some(corners) = st.corner_radii.as_ref() else {
        return true;
    };
    let res = |l: &diting_css::Length, base: f32| match l {
        diting_css::Length::Px(v) if v.is_finite() => (*v).max(0.0),
        diting_css::Length::Percent(p) if p.is_finite() => (p * base / 100.0).max(0.0),
        diting_css::Length::Calc { percent, px } => (percent * base / 100.0 + px).max(0.0),
        _ => 0.0,
    };
    let mut r = [
        (res(&corners[0].0, w), res(&corners[0].1, h)),
        (res(&corners[1].0, w), res(&corners[1].1, h)),
        (res(&corners[2].0, w), res(&corners[2].1, h)),
        (res(&corners[3].0, w), res(&corners[3].1, h)),
    ];
    if r.iter().all(|&(rx, ry)| rx <= 0.0 || ry <= 0.0) {
        return true;
    }
    let mut f = 1.0f32;
    let top_sum = r[0].0 + r[1].0;
    if top_sum > w && top_sum > 0.0 {
        f = f.min(w / top_sum);
    }
    let bot_sum = r[3].0 + r[2].0;
    if bot_sum > w && bot_sum > 0.0 {
        f = f.min(w / bot_sum);
    }
    let left_sum = r[0].1 + r[3].1;
    if left_sum > h && left_sum > 0.0 {
        f = f.min(h / left_sum);
    }
    let right_sum = r[1].1 + r[2].1;
    if right_sum > h && right_sum > 0.0 {
        f = f.min(h / right_sum);
    }
    if f < 1.0 {
        for c in &mut r {
            c.0 *= f;
            c.1 *= f;
        }
    }
    // TL, TR, BR, BL corner ellipse checks.
    if px < r[0].0 && py < r[0].1 && r[0].0 > 0.0 && r[0].1 > 0.0 {
        let dx = (r[0].0 - px) / r[0].0;
        let dy = (r[0].1 - py) / r[0].1;
        if dx * dx + dy * dy > 1.0 {
            return false;
        }
    }
    if px > w - r[1].0 && py < r[1].1 && r[1].0 > 0.0 && r[1].1 > 0.0 {
        let dx = (px - (w - r[1].0)) / r[1].0;
        let dy = (r[1].1 - py) / r[1].1;
        if dx * dx + dy * dy > 1.0 {
            return false;
        }
    }
    if px > w - r[2].0 && py > h - r[2].1 && r[2].0 > 0.0 && r[2].1 > 0.0 {
        let dx = (px - (w - r[2].0)) / r[2].0;
        let dy = (py - (h - r[2].1)) / r[2].1;
        if dx * dx + dy * dy > 1.0 {
            return false;
        }
    }
    if px < r[3].0 && py > h - r[3].1 && r[3].0 > 0.0 && r[3].1 > 0.0 {
        let dx = (r[3].0 - px) / r[3].0;
        let dy = (py - (h - r[3].1)) / r[3].1;
        if dx * dx + dy * dy > 1.0 {
            return false;
        }
    }
    true
}

/// HTML §4.8.14 image-map hit test: if `img_nid` carries `usemap="#name"`,
/// return the first matching `<area>` inside `<map name="...">` at image-local
/// `(lx, ly)`.
#[cfg(feature = "screenshot")]
fn hit_test_image_map(dom: &DomTree, img_nid: NodeId, lx: f32, ly: f32) -> Option<NodeId> {
    let raw = dom
        .with_node(img_nid, |n| {
            n.as_element()
                .filter(|e| e.local.as_str().eq_ignore_ascii_case("img"))
                .and_then(|_| n.get_attribute("usemap").map(str::to_string))
        })
        .flatten()?;
    let map_name = raw.trim().strip_prefix('#')?;
    if map_name.is_empty() {
        return None;
    }
    let mut stack = vec![dom.document()];
    let mut map_nid = None;
    while let Some(id) = stack.pop() {
        let matched = dom
            .with_node(id, |n| {
                n.as_element()
                    .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("map"))
                    && (n
                        .get_attribute("name")
                        .is_some_and(|v| v.eq_ignore_ascii_case(map_name))
                        || n.get_attribute("id") == Some(map_name))
            })
            .unwrap_or(false);
        if matched {
            map_nid = Some(id);
            break;
        }
        for c in dom.children(id).into_iter().rev() {
            stack.push(c);
        }
    }
    let map_nid = map_nid?;
    let mut areas = Vec::new();
    let mut astack = vec![map_nid];
    while let Some(id) = astack.pop() {
        let is_area = dom
            .with_node(id, |n| {
                n.as_element()
                    .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("area"))
            })
            .unwrap_or(false);
        if is_area {
            areas.push(id);
        }
        for c in dom.children(id).into_iter().rev() {
            astack.push(c);
        }
    }
    for area in areas {
        let (shape, coords_raw) = dom
            .with_node(area, |n| {
                (
                    n.get_attribute("shape")
                        .unwrap_or("rect")
                        .trim()
                        .to_ascii_lowercase(),
                    n.get_attribute("coords").unwrap_or("").to_string(),
                )
            })
            .unwrap_or_default();
        let nums: Vec<f32> = coords_raw
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
            .filter_map(|s| s.parse::<f32>().ok().filter(|v| v.is_finite()))
            .collect();
        let hit = match shape.as_str() {
            "default" => true,
            "rect" | "rectangle" | "" => {
                if nums.len() >= 4 {
                    let x0 = nums[0].min(nums[2]);
                    let x1 = nums[0].max(nums[2]);
                    let y0 = nums[1].min(nums[3]);
                    let y1 = nums[1].max(nums[3]);
                    lx >= x0 && lx < x1 && ly >= y0 && ly < y1
                } else {
                    false
                }
            }
            "circle" | "circ" => {
                if nums.len() >= 3 && nums[2] >= 0.0 {
                    let dx = lx - nums[0];
                    let dy = ly - nums[1];
                    dx * dx + dy * dy <= nums[2] * nums[2]
                } else {
                    false
                }
            }
            "poly" | "polygon" => {
                let n = nums.len() / 2;
                if n >= 3 {
                    let mut inside = false;
                    let mut j = n - 1;
                    for i in 0..n {
                        let (xi, yi) = (nums[2 * i], nums[2 * i + 1]);
                        let (xj, yj) = (nums[2 * j], nums[2 * j + 1]);
                        if ((yi > ly) != (yj > ly)) && (lx < (xj - xi) * (ly - yi) / (yj - yi) + xi)
                        {
                            inside = !inside;
                        }
                        j = i;
                    }
                    inside
                } else {
                    false
                }
            }
            _ => false,
        };
        if hit {
            return Some(area);
        }
    }
    None
}

/// Native Rust hit-test over the cached layout run (`rects` + `sticky_shifts` +
/// `local_geom` transform inverse check + CSS 2.1 Appendix E stacking order)
/// with strict half-open viewport `[0, vw) × [0, vh)` and box `[left, right)` bounds.
#[cfg(all(test, feature = "screenshot"))]
pub(super) fn hit_test_point_impl(gs: &JsState, dom: &DomTree, x: f32, y: f32) -> Option<Vec<i32>> {
    hit_test_point_mode_impl(gs, dom, x, y, false)
}

#[cfg(feature = "screenshot")]
pub(super) fn hit_test_point_mode_impl(
    gs: &JsState,
    dom: &DomTree,
    x: f32,
    y: f32,
    plural: bool,
) -> Option<Vec<i32>> {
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
    if !gs.layout_paint_ready.get() {
        // Only trigger the full paint/RGBA layout pass when the hit point
        // actually intersects an SVG element's bounding box; an unrelated
        // `<svg>` icon elsewhere on the page must not force full-page RGBA
        // image decoding during `elementFromPoint`.
        let hits_any_svg = gs
            .layout_cache
            .borrow()
            .as_ref()
            .filter(|(e, _)| *e == epoch)
            .is_some_and(|(_, (rects, _, styles, ..))| {
                rects.iter().any(|(&id, &[rx, ry, rw, rh])| {
                    if rw <= 0.0 || rh <= 0.0 {
                        return false;
                    }
                    let is_svg = dom
                        .with_node(id, |n| {
                            n.as_element().is_some_and(|e| {
                                e.ns == diting_html5ever::ns!(svg)
                                    || e.local.as_str().eq_ignore_ascii_case("svg")
                            })
                        })
                        .unwrap_or(false);
                    if !is_svg {
                        return false;
                    }
                    let (eff_sx, eff_sy) = if is_in_viewport_fixed_subtree(dom, styles, id) {
                        (0.0, 0.0)
                    } else {
                        (sx, sy)
                    };
                    let sh = shifts.get(&id).copied().unwrap_or([0.0, 0.0]);
                    let left = rx + sh[0] - eff_sx;
                    let top = ry + sh[1] - eff_sy;
                    x >= left && x < left + rw && y >= top && y < top + rh
                })
            });
        if hits_any_svg {
            super::layout_run::ensure_paint_layout_run(gs, dom, epoch);
        }
    }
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
    let (_, (rects, order, styles, items, local_geom, _, _)) =
        guard.as_ref().filter(|(e, _)| *e == epoch)?;
    let rank_map: HashMap<NodeId, usize> =
        order.iter().enumerate().map(|(i, &id)| (id, i)).collect();
    let rank_key = |nid: NodeId| -> usize {
        let mut cur = Some(nid);
        while let Some(id) = cur {
            if let Some(&pos) = rank_map.get(&id) {
                return pos * 2 + 1;
            }
            cur = flat_parent(dom, id);
        }
        0
    };
    let mut cands: Vec<HitCand> = Vec::new();
    let mut neg_z_scs: Vec<NodeId> = Vec::new();
    for (&nid, &[rx, ry, rw, rh]) in rects.iter() {
        if Some(nid) == doc_el {
            continue;
        }
        // CSS Quirks Mode §3.3 ("The body element fills the html element quirk"):
        // in BackCompat mode, an auto-height <body> spans the viewport minus margins.
        let mut ry = ry;
        let mut rh = rh;
        if Some(nid) == doc_body && dom.is_quirks() {
            let is_auto_h = styles
                .get(&nid)
                .is_none_or(|s| matches!(s.height, None | Some(diting_css::Length::Auto)));
            if is_auto_h {
                let mt = styles
                    .get(&nid)
                    .map(|s| match s.margin.top {
                        Some(diting_css::Length::Px(v)) => v.max(0.0),
                        _ => 0.0,
                    })
                    .unwrap_or(0.0);
                let mb = styles
                    .get(&nid)
                    .map(|s| match s.margin.bottom {
                        Some(diting_css::Length::Px(v)) => v.max(0.0),
                        _ => 0.0,
                    })
                    .unwrap_or(0.0);
                if ry > mt {
                    rh += ry - mt;
                    ry = mt;
                }
                rh = rh.max((vh - ry - mb).max(0.0));
            }
        }
        if rw <= 0.0 || rh <= 0.0 {
            continue;
        }
        let st = styles.get(&nid);
        if st.is_some_and(|s| {
            s.display_contents
                || s.pointer_events_none
                || matches!(
                    s.visibility,
                    Some(diting_css::Visibility::Hidden | diting_css::Visibility::Collapse)
                )
        }) {
            continue;
        }
        let pe_bbox = st.is_some_and(|s| s.pointer_events_bounding_box);
        let (is_svg_el, tag_lc) = dom
            .with_node(nid, |n| {
                n.as_element().map(|e| {
                    (
                        e.ns == diting_html5ever::ns!(svg),
                        e.local.as_str().to_ascii_lowercase(),
                    )
                })
            })
            .flatten()
            .unwrap_or((false, String::new()));
        // CSSOM-View / table hit-testing: table rows (`<tr>` / `display: table-row`)
        // and row groups (`<thead>`/`<tbody>`/`<tfoot>`) are not returned as hit
        // targets; their cells (`<td>`/`<th>`) and owning `<table>` own hit rects.
        if !is_svg_el {
            if st.and_then(|s| s.display) == Some(diting_css::Display::TableRow) {
                continue;
            }
            if matches!(tag_lc.as_str(), "thead" | "tbody" | "tfoot") {
                let in_table = flat_parent(dom, nid)
                    .and_then(|p| styles.get(&p))
                    .is_some_and(|ps| ps.display == Some(diting_css::Display::Table));
                if in_table {
                    continue;
                }
            }
        }
        if is_svg_el && !pe_bbox {
            if tag_lc == "g" {
                continue;
            }
            if tag_lc == "svg" {
                let nested_svg = dom
                    .get_node(nid)
                    .and_then(|n| n.parent)
                    .and_then(|p| {
                        dom.with_node(p, |pn| {
                            pn.as_element()
                                .is_some_and(|e| e.ns == diting_html5ever::ns!(svg))
                        })
                    })
                    .unwrap_or(false);
                if nested_svg {
                    continue;
                }
            }
            if tag_lc == "text" {
                let has_direct_text = dom.children(nid).into_iter().any(|c| {
                    dom.with_node(c, |cn| {
                        cn.text_content_of_text_node()
                            .is_some_and(|t| !t.trim().is_empty())
                    })
                    .unwrap_or(false)
                });
                if !has_direct_text {
                    continue;
                }
            }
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
        let in_box = x >= left && x < left + rw && y >= top && y < top + rh;
        let in_outside_marker = if !in_box
            && !is_svg_el
            && tag_lc == "li"
            && y >= top
            && y < top + rh
            && st.is_some_and(|s| {
                matches!(s.display, Some(diting_css::Display::Block))
                    && s.list_style_type != Some(diting_css::ListStyleType::None)
                    && s.list_style_position_inside != Some(true)
            }) {
            let fs = st.and_then(|s| s.font_size).unwrap_or(16.0);
            let pad = (fs * 1.6).max(18.0);
            let rtl =
                st.is_some_and(|s| matches!(s.direction, Some(diting_css::TextDirection::Rtl)));
            if rtl {
                x >= left + rw && x < left + rw + pad
            } else {
                x >= left - pad && x < left
            }
        } else {
            false
        };
        if !in_box && !in_outside_marker {
            continue;
        }
        if in_box {
            if let Some(s) = st {
                if !point_in_rounded_box(s, x - left, y - top, rw, rh) {
                    continue;
                }
            }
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
        if is_svg_el && !pe_bbox {
            let mut rejected_stroke = false;
            // Track accumulated ancestor `SetXf` affine brackets so SVG stroke
            // hit-testing transforms the pointer into the `<svg>`'s local space.
            let mut xf_stack: Vec<[f32; 6]> = vec![[1.0, 0.0, 0.0, 1.0, 0.0, 0.0]];
            for item in items.iter() {
                match item {
                    diting_layout::PaintItem::SetXf { xf } => {
                        let [a1, b1, c1, d1, e1, f1] = *xf_stack.last().unwrap();
                        let [a2, b2, c2, d2, e2, f2] = *xf;
                        xf_stack.push([
                            a1 * a2 + c1 * b2,
                            b1 * a2 + d1 * b2,
                            a1 * c2 + c1 * d2,
                            b1 * c2 + d1 * d2,
                            a1 * e2 + c1 * f2 + e1,
                            b1 * e2 + d1 * f2 + f1,
                        ]);
                    }
                    diting_layout::PaintItem::SetXfCanvas => {
                        xf_stack.push([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]);
                    }
                    diting_layout::PaintItem::ClearXf => {
                        if xf_stack.len() > 1 {
                            xf_stack.pop();
                        }
                    }
                    diting_layout::PaintItem::Svg { rect, render, .. } => {
                        if let Some((polys, sw)) = render.stroke_paths.get(&nid) {
                            let (s, vbx, vby, ox, oy) = match render.view_box {
                                Some((vx, vy, vw, vh)) if vw > 0.0 && vh > 0.0 => {
                                    let sc = (rect.width / vw).min(rect.height / vh);
                                    (
                                        sc,
                                        vx,
                                        vy,
                                        rect.x + (rect.width - vw * sc) / 2.0,
                                        rect.y + (rect.height - vh * sc) / 2.0,
                                    )
                                }
                                _ => (render.user_scale, 0.0, 0.0, rect.x, rect.y),
                            };
                            if s > 0.0 {
                                let gx0 = gx - sh[0];
                                let gy0 = gy - sh[1];
                                let [a, b, c, d, e, f] = *xf_stack.last().unwrap();
                                let det = a * d - b * c;
                                let (px, py) = if det.abs() > 1e-12 {
                                    (
                                        (d * (gx0 - e) - c * (gy0 - f)) / det,
                                        (a * (gy0 - f) - b * (gx0 - e)) / det,
                                    )
                                } else {
                                    (gx0, gy0)
                                };
                                let ux = (px - ox) / s + vbx;
                                let uy = (py - oy) / s + vby;
                                let hw = (*sw * 0.5).max(1.0 / s);
                                if !diting_layout::svg::point_near_polylines(polys, ux, uy, hw) {
                                    rejected_stroke = true;
                                }
                            }
                            break;
                        }
                    }
                    _ => {}
                }
            }
            if rejected_stroke {
                continue;
            }
        }
        if hit_point_clipped_by_ancestors(
            dom, rects, styles, &shifts, doc_el, doc_body, sx, sy, x, y, nid,
        ) {
            continue;
        }
        if st.is_some_and(|s| is_positioned_style(s) && s.z_index.is_some_and(|z| z < 0)) {
            if let Some(sc) = nearest_stacking_context(dom, styles, doc_el, nid) {
                if !neg_z_scs.contains(&sc) {
                    neg_z_scs.push(sc);
                }
            }
        }
        cands.push(HitCand {
            dom_id: nid,
            pseudo: None,
            paint_key: rank_key(nid),
            first_line_owner: false,
        });
    }
    // Include generated pseudo-element (`::before`/`::after`) hit boxes at
    // their own paint order and stacking level, resolving to their host element.
    let pseudo_hits = gs
        .geometry_cache
        .borrow()
        .as_ref()
        .map(|(_, solved, _)| solved.pseudo_hits())
        .unwrap_or_default();
    for ph in pseudo_hits {
        if ph.rect.width <= 0.0 || ph.rect.height <= 0.0 {
            continue;
        }
        let Some(ps) = styles
            .get(&ph.host)
            .and_then(|s| s.pseudos.as_deref())
            .and_then(|p| {
                if ph.before {
                    p.before.as_ref()
                } else {
                    p.after.as_ref()
                }
            })
        else {
            continue;
        };
        if ps.pointer_events_none
            || matches!(
                ps.visibility,
                Some(diting_css::Visibility::Hidden | diting_css::Visibility::Collapse)
            )
        {
            continue;
        }
        let is_fixed = ps.position == Some(diting_css::PositionMode::Fixed)
            || is_in_viewport_fixed_subtree(dom, styles, ph.host);
        let (eff_sx, eff_sy) = if is_fixed { (0.0, 0.0) } else { (sx, sy) };
        let sh = shifts.get(&ph.host).copied().unwrap_or([0.0, 0.0]);
        let left = ph.rect.x + sh[0] - eff_sx;
        let top = ph.rect.y + sh[1] - eff_sy;
        if !(x >= left && x < left + ph.rect.width && y >= top && y < top + ph.rect.height) {
            continue;
        }
        if !point_in_rounded_box(ps, x - left, y - top, ph.rect.width, ph.rect.height) {
            continue;
        }
        if hit_point_clipped_from(
            dom,
            rects,
            styles,
            &shifts,
            doc_el,
            doc_body,
            sx,
            sy,
            x,
            y,
            Some(ph.host),
            ps.position == Some(diting_css::PositionMode::Fixed),
            ps.position == Some(diting_css::PositionMode::Absolute),
        ) {
            continue;
        }
        cands.push(HitCand {
            dom_id: ph.host,
            pseudo: Some(ph.before),
            paint_key: ph.paint_rank * 2,
            first_line_owner: false,
        });
    }
    // CSS 2.1 Appendix E step 6: a stacking context's `::first-line` background
    // paints above its negative z-index children. Only probe `::first-line` when
    // a negative z-index candidate actually hit inside `sc`.
    for sc in neg_z_scs {
        if Some(sc) == doc_el {
            continue;
        }
        let Some(sc_style) = styles.get(&sc) else {
            continue;
        };
        if !cands.iter().any(|c| c.dom_id == sc && c.pseudo.is_none()) {
            continue;
        }
        let fl = super::first_pseudo::resolve_first_pseudo_style(
            gs,
            dom,
            sc,
            sc_style,
            "::first-line",
            gs.viewport,
        );
        let has_fl_bg = fl.background_color.is_some_and(|c| c.3 > 0)
            && fl.background_color != sc_style.background_color;
        if has_fl_bg {
            cands.push(HitCand {
                dom_id: sc,
                pseudo: None,
                paint_key: rank_key(sc) + 1,
                first_line_owner: true,
            });
        }
    }
    let ordered_cands: Vec<HitCand> = if cands.len() > 1 {
        let mut ranked: Vec<(Vec<StackStep>, HitCand)> = cands
            .into_iter()
            .map(|c| (build_stacking_chain(dom, styles, doc_el, &rank_key, c), c))
            .collect();
        ranked.sort_by(|(ca, a), (cb, b)| compare_stacking_chains(dom, cb, *b, ca, *a));
        ranked.into_iter().map(|(_, c)| c).collect()
    } else {
        cands
    };
    let mut ordered: Vec<NodeId> = Vec::with_capacity(ordered_cands.len());
    for c in ordered_cands {
        if ordered.last().copied() != Some(c.dom_id) {
            ordered.push(c.dom_id);
        }
    }
    // CSS 2.1 Appendix E step 6 (`elementFromPoint` only): in-flow foreground
    // text of an ancestor paints above non-positioned in-flow block children
    // (step 4, e.g. negative-margin block overlapping its parent's text).
    if !plural {
        let top_is_static_block = ordered.first().is_some_and(|&top_id| {
            let st = styles.get(&top_id);
            css_paint_phase(st, is_svg_element(dom, top_id), false) == (2, 0)
        });
        if top_is_static_block {
            let top_id = ordered[0];
            let top_sc = nearest_stacking_context(dom, styles, doc_el, top_id);
            let mut text_owners: Vec<NodeId> = Vec::new();
            let mut cur = flat_parent(dom, top_id);
            while let Some(anc) = cur {
                if anc == dom.document() || Some(anc) == doc_el {
                    break;
                }
                let has_direct_text = dom.children(anc).into_iter().any(|ch| {
                    dom.with_node(ch, |n| {
                        n.text_content_of_text_node()
                            .is_some_and(|t| !t.trim().is_empty())
                    })
                    .unwrap_or(false)
                });
                if has_direct_text
                    && ordered.contains(&anc)
                    && styles.get(&anc).is_none_or(|s| {
                        !s.pointer_events_none
                            && !matches!(
                                s.visibility,
                                Some(
                                    diting_css::Visibility::Hidden
                                        | diting_css::Visibility::Collapse
                                )
                            )
                    })
                {
                    text_owners.push(anc);
                }
                if Some(anc) == top_sc
                    || styles.get(&anc).is_some_and(|s| {
                        creates_stacking_context(s) || is_pseudo_stacking_context(s)
                    })
                {
                    break;
                }
                cur = flat_parent(dom, anc);
            }
            if !text_owners.is_empty() {
                drop(guard);
                if !gs.layout_paint_ready.get() {
                    super::layout_run::ensure_paint_layout_run(gs, dom, epoch);
                }
                let guard2 = gs.layout_cache.borrow();
                if let Some((_, (_, _, styles2, items2, _, _, _))) =
                    guard2.as_ref().filter(|(e, _)| *e == epoch)
                {
                    let mut fg_owner: Option<NodeId> = None;
                    for item in items2.iter().rev() {
                        let diting_layout::PaintItem::Text {
                            text,
                            font_size,
                            line_height,
                            x: tx,
                            y: ty,
                            wrap_at,
                            src: Some(segs),
                            ..
                        } = item
                        else {
                            continue;
                        };
                        for &(tnid, _, _) in segs.iter() {
                            let Some(parent) = dom.get_node(tnid).and_then(|n| n.parent) else {
                                continue;
                            };
                            if !text_owners.contains(&parent) {
                                continue;
                            }
                            let (eff_sx, eff_sy) =
                                if is_in_viewport_fixed_subtree(dom, styles2, parent) {
                                    (0.0, 0.0)
                                } else {
                                    (sx, sy)
                                };
                            let sh = shifts.get(&parent).copied().unwrap_or([0.0, 0.0]);
                            let lx = *tx + sh[0] - eff_sx;
                            let ly = *ty + sh[1] - eff_sy;
                            let est_w = (text.chars().count() as f32 * *font_size * 0.6)
                                .min(*wrap_at)
                                .max(*font_size * 0.5);
                            let lh = (*line_height).max(*font_size);
                            if x >= lx && x < lx + est_w && y >= ly && y < ly + lh {
                                fg_owner = Some(parent);
                                break;
                            }
                        }
                        if fg_owner.is_some() {
                            break;
                        }
                    }
                    if let Some(owner) = fg_owner {
                        ordered.retain(|&id| id != owner);
                        ordered.insert(0, owner);
                    }
                }
                let guard3 = gs.layout_cache.borrow();
                let (_, (rects3, _, styles3, _, _, _, _)) =
                    guard3.as_ref().filter(|(e, _)| *e == epoch)?;
                let mut out_ids = Vec::with_capacity(ordered.len());
                for id in ordered {
                    let mut resolved = id;
                    if let Some(&[rx, ry, _, _]) = rects3.get(&id) {
                        let (eff_sx, eff_sy) = if is_in_viewport_fixed_subtree(dom, styles3, id) {
                            (0.0, 0.0)
                        } else {
                            (sx, sy)
                        };
                        let sh = shifts.get(&id).copied().unwrap_or([0.0, 0.0]);
                        let lx = x - (rx + sh[0] - eff_sx);
                        let ly = y - (ry + sh[1] - eff_sy);
                        if let Some(area) = hit_test_image_map(dom, id, lx, ly) {
                            resolved = area;
                        }
                    }
                    out_ids.push(resolved.raw() as i32);
                }
                return Some(out_ids);
            }
        }
    }
    let mut out_ids = Vec::with_capacity(ordered.len());
    for id in ordered {
        let mut resolved = id;
        if let Some(&[rx, ry, _, _]) = rects.get(&id) {
            let (eff_sx, eff_sy) = if is_in_viewport_fixed_subtree(dom, styles, id) {
                (0.0, 0.0)
            } else {
                (sx, sy)
            };
            let sh = shifts.get(&id).copied().unwrap_or([0.0, 0.0]);
            let lx = x - (rx + sh[0] - eff_sx);
            let ly = y - (ry + sh[1] - eff_sy);
            if let Some(area) = hit_test_image_map(dom, id, lx, ly) {
                resolved = area;
            }
        }
        out_ids.push(resolved.raw() as i32);
    }
    Some(out_ids)
}
