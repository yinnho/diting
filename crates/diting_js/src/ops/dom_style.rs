// dom_cmd 样式三族：sheets/geometry/scroll_style + style 写路径判定 — split out of the god file (ratchet, #75).

#[cfg(feature = "screenshot")]
use std::collections::HashMap;

#[cfg(feature = "screenshot")]
use diting_dom::DomTree;
use diting_dom::NodeId;

#[cfg(feature = "screenshot")]
use super::cssom_value;
#[cfg(feature = "screenshot")]
use super::dom::parse_nid;
#[cfg(feature = "screenshot")]
pub(super) use super::hit_test::hit_test_point_impl;
#[cfg(feature = "screenshot")]
use super::layout_run::{
    ensure_layout_run, ensure_paint_layout_run, iframe_layout_run, is_element_scroller,
    is_in_viewport_fixed_subtree, is_viewport_fixed, parse_iframe_viewport, sticky_shifts,
};
use super::JsState;

#[cfg(feature = "screenshot")]
pub(super) fn border_sides_px(style: &diting_css::ComputedStyle) -> [f32; 4] {
    if style.border_style.is_none() {
        return [0.0; 4];
    }
    let side = |l: Option<diting_css::Length>| match l {
        Some(diting_css::Length::Px(v)) => v.max(0.0),
        _ => 0.0,
    };
    [
        side(style.border_width.top),
        side(style.border_width.right),
        side(style.border_width.bottom),
        side(style.border_width.left),
    ]
}

#[cfg(feature = "screenshot")]
fn padding_sides_px(style: &diting_css::ComputedStyle) -> [f32; 4] {
    let side = |l: Option<diting_css::Length>| match l {
        Some(diting_css::Length::Px(v)) => v.max(0.0),
        _ => 0.0,
    };
    [
        side(style.padding.top),
        side(style.padding.right),
        side(style.padding.bottom),
        side(style.padding.left),
    ]
}

#[cfg(feature = "screenshot")]
pub(super) fn is_non_replaced_inline(
    dom: &DomTree,
    nid: NodeId,
    style: &diting_css::ComputedStyle,
) -> bool {
    if style.display != Some(diting_css::Display::Inline)
        || style.display_contents
        || style.display_inline_list_item
        || matches!(
            style.position,
            Some(diting_css::PositionMode::Absolute | diting_css::PositionMode::Fixed)
        )
        || style.float_side.is_some()
        || style.parent_blockifies
    {
        return false;
    }
    let tag = dom
        .with_node(nid, |n| {
            n.as_element()
                .map(|e| e.local.to_ascii_lowercase().to_string())
        })
        .flatten();
    let Some(t) = tag.as_deref() else {
        return false;
    };
    if style.display_from_ua && cssom_value::ua_display_cssom(Some(t)).is_some() {
        return false;
    }
    !matches!(
        t,
        "img"
            | "input"
            | "button"
            | "select"
            | "textarea"
            | "canvas"
            | "video"
            | "iframe"
            | "object"
            | "embed"
            | "svg"
            | "audio"
            | "progress"
            | "meter"
    )
}

#[cfg(feature = "screenshot")]
pub(super) fn root_html_node(
    dom: &DomTree,
    root: NodeId,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
) -> Option<NodeId> {
    if styles.contains_key(&root) {
        Some(root)
    } else {
        dom.children(root)
            .into_iter()
            .find(|c| styles.contains_key(c))
    }
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
pub(super) fn compute_client_offset_box(
    dom: &DomTree,
    nid: NodeId,
    box_rect: [f32; 4],
    rects: &HashMap<NodeId, [f32; 4]>,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    local_geom: &HashMap<NodeId, ([f32; 4], [f32; 6])>,
    op_arg: &str,
    inv_z: f32,
    shift_of: &dyn Fn(NodeId) -> [f32; 2],
) -> [i32; 6] {
    let [bx, by, bw, bh] = box_rect;
    let sh = shift_of(nid);
    let (lx, ly) = (bx + sh[0], by + sh[1]);
    let (ct, cl, cw, ch) = match styles.get(&nid) {
        Some(st) if is_non_replaced_inline(dom, nid, st) => (0, 0, 0, 0),
        Some(st) => {
            let [bt, br, bb, bl] = border_sides_px(st);
            let [ut, ur, ub, ul] = st
                .used_scrollbar
                .map_or([0.0; 4], |u| [u.top, u.right, u.bottom, u.left]);
            (
                ((bt + ut) * inv_z).round() as i32,
                ((bl + ul) * inv_z).round() as i32,
                ((bw - bl - br - ul - ur).max(0.0) * inv_z).round() as i32,
                ((bh - bt - bb - ut - ub).max(0.0) * inv_z).round() as i32,
            )
        }
        None => (
            0,
            0,
            (bw.max(0.0) * inv_z).round() as i32,
            (bh.max(0.0) * inv_z).round() as i32,
        ),
    };
    let mut ox = 0.0f32;
    let mut oy = 0.0f32;
    if let Some(op_nid) = parse_nid(op_arg) {
        let is_body = dom
            .with_node(op_nid, |n| {
                n.as_element()
                    .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("body"))
            })
            .unwrap_or(false);
        let op_pos = styles.get(&op_nid).and_then(|s| s.position);
        let is_static_body =
            is_body && matches!(op_pos, None | Some(diting_css::PositionMode::Static));
        if !is_static_body {
            if let Some([px, py, _, _]) = local_geom
                .get(&op_nid)
                .map(|(r, _)| *r)
                .or_else(|| rects.get(&op_nid).copied())
            {
                let psh = shift_of(op_nid);
                if is_body {
                    ox = px + psh[0];
                    oy = py + psh[1];
                } else {
                    let [pbt, _, _, pbl] =
                        styles.get(&op_nid).map(border_sides_px).unwrap_or([0.0; 4]);
                    ox = px + psh[0] + pbl;
                    oy = py + psh[1] + pbt;
                }
            }
        }
    }
    let ot = ((ly - oy) * inv_z).round() as i32;
    let ol = ((lx - ox) * inv_z).round() as i32;
    [ct, cl, cw, ch, ot, ol]
}

#[cfg(feature = "screenshot")]
pub(super) fn compute_scroll_extent(
    dom: &DomTree,
    nid: NodeId,
    root: NodeId,
    rects: &HashMap<NodeId, [f32; 4]>,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    viewport: (f32, f32),
    ink_extent: impl FnOnce() -> (f32, f32),
) -> Option<(f32, f32)> {
    let &[ox, oy, ow, oh] = rects.get(&nid)?;
    let is_root = dom
        .with_node(nid, |n| {
            n.as_element()
                .map(|e| matches!(e.local.to_ascii_lowercase().as_str(), "html" | "body"))
        })
        .flatten()
        .unwrap_or(false);
    let [bt, br, bb, bl] = if !is_root {
        styles.get(&nid).map(border_sides_px).unwrap_or([0.0; 4])
    } else {
        [0.0; 4]
    };
    let reserved = styles
        .get(&nid)
        .and_then(|st| st.used_scrollbar)
        .filter(|_| !is_root)
        .unwrap_or_default();
    let origin_x = ox + bl + reserved.left;
    let origin_y = oy + bt + reserved.top;
    let mut max_w = (ow - bl - br - reserved.left - reserved.right).max(0.0);
    let mut max_h = (oh - bt - bb - reserved.top - reserved.bottom).max(0.0);
    let mut stack = dom.children(nid);
    while let Some(cur) = stack.pop() {
        if is_viewport_fixed(dom, styles, cur, nid) {
            continue;
        }
        stack.extend(dom.children(cur));
        if let Some(&[x, y, w, h]) = rects.get(&cur) {
            max_w = max_w.max((x + w - origin_x).max(0.0));
            max_h = max_h.max((y + h - origin_y).max(0.0));
        }
    }
    if is_root {
        let (mut min_w, mut min_h) = viewport;
        if let Some(u) = root_html_node(dom, root, styles)
            .and_then(|h| styles.get(&h))
            .and_then(|st| st.used_scrollbar)
        {
            min_w = (min_w - u.left - u.right).max(0.0);
            min_h = (min_h - u.top - u.bottom).max(0.0);
        }
        max_w = max_w.max(min_w);
        max_h = max_h.max(min_h);
        let (ink_w, ink_h) = ink_extent();
        max_w = max_w.max(ink_w);
        max_h = max_h.max(ink_h);
    }
    Some((max_w, max_h))
}

pub(crate) fn ext_sheet_put_impl(gs: &JsState, key: &str, value: &str) {
    const MAX_EXT_SHEETS: usize = 2048;
    const MAX_EXT_SHEET_BYTES: usize = 8 * 1024 * 1024;
    const MAX_EXT_SHEETS_TOTAL_BYTES: usize = 64 * 1024 * 1024;
    if let Some(rest) = key.strip_prefix("\u{0}link_unclaim:") {
        if let Ok(raw) = rest.parse::<u32>() {
            gs.sheet_link_claims.borrow_mut().remove(&NodeId::new(raw));
        }
        return;
    }
    if value.is_empty()
        && (key.starts_with("\u{0}adopted_shadow:")
            || key.starts_with("\u{0}style:")
            || key.starts_with("\u{0}link:")
            || key.starts_with("\u{0}link_en:"))
    {
        gs.ext_sheets.borrow_mut().remove(key);
    } else if value.len() <= MAX_EXT_SHEET_BYTES {
        let mut map = gs.ext_sheets.borrow_mut();
        let existing_len = map.get(key).map_or(0, String::len);
        let total_bytes: usize = map.values().map(String::len).sum();
        let new_total = total_bytes.saturating_sub(existing_len) + value.len();
        let within_count = existing_len > 0 || map.contains_key(key) || map.len() < MAX_EXT_SHEETS;
        if within_count && new_total <= MAX_EXT_SHEETS_TOTAL_BYTES {
            map.insert(key.to_string(), value.to_string());
        }
    }
    #[cfg(feature = "screenshot")]
    {
        gs.drop_layout();
    }
}

#[cfg(feature = "screenshot")]
fn is_svg_descendant(dom: &DomTree, nid: NodeId) -> bool {
    dom.with_node(nid, |n| {
        n.as_element().is_some_and(|e| {
            e.ns == diting_html5ever::ns!(svg) && !str::eq_ignore_ascii_case(&e.local, "svg")
        })
    })
    .unwrap_or(false)
}

#[cfg(feature = "screenshot")]
pub(super) fn layout_rect_vals(gs: &JsState, dom: &DomTree, nid: NodeId) -> Option<[f32; 4]> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    let read_rect = || {
        gs.layout_cache
            .borrow()
            .as_ref()
            .map(|(e, (m, _, styles, ..))| {
                if *e == epoch {
                    let r = m.get(&nid).copied();
                    let missing_borrowed = r.is_none()
                        && gs.layout_burst_borrowed.get()
                        && !styles.contains_key(&nid)
                        && dom.is_connected(nid);
                    (r, true, missing_borrowed)
                } else {
                    (None, false, false)
                }
            })
            .unwrap_or((None, false, false))
    };
    let (mut rect, mut has_epoch, mut missing_in_borrowed) = read_rect();
    // SVG descendant bounding boxes (`<rect>`, `<circle>`, `<path>`, …)
    // are populated by SVG compilation during paint collect — upgrade
    // lazily only when JS explicitly measures an SVG child.
    if rect.is_none() && !gs.layout_paint_ready.get() && is_svg_descendant(dom, nid) {
        ensure_paint_layout_run(gs, dom, epoch);
        (rect, has_epoch, missing_in_borrowed) = read_rect();
    }
    match rect {
        // Sticky v1: the border-box rect carries the scroll-dependent
        // shift so gBCR/offsetTop track the visual position (the
        // same in-flow + sticky pairing the paint side applies).
        // Plain elements read a zero entry — bytes unchanged.
        Some([x, y, w, h]) => {
            let sh = *sticky_shifts(gs, dom).get(&nid).unwrap_or(&[0.0, 0.0]);
            Some([x + sh[0], y + sh[1], w, h])
        }
        // A valid layout run for this epoch says the element has NO box
        // (display:none, detached, or composed-tree-hidden: an unslotted
        // light child / a slot element) — Chrome answers an all-zero DOMRect.
        // None stays reserved for an invalid nid, a failed layout run, or a
        // connected node inserted during a borrowed burst cooldown, where the
        // JS side falls back to the mock/CSS box estimator.
        None if has_epoch && !missing_in_borrowed => Some([0.0, 0.0, 0.0, 0.0]),
        None => None,
    }
}

#[cfg(feature = "screenshot")]
pub(super) fn local_geom_vals(gs: &JsState, dom: &DomTree, nid: NodeId) -> Option<[f64; 10]> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    let mut geom = gs.layout_cache.borrow().as_ref().and_then(|(e, run)| {
        if *e == epoch {
            run.4.get(&nid).copied()
        } else {
            None
        }
    });
    if geom.is_none() && !gs.layout_paint_ready.get() && is_svg_descendant(dom, nid) {
        ensure_paint_layout_run(gs, dom, epoch);
        geom = gs.layout_cache.borrow().as_ref().and_then(|(e, run)| {
            if *e == epoch {
                run.4.get(&nid).copied()
            } else {
                None
            }
        });
    }
    geom.map(|([x, y, w, h], [a, b, c, d, e, f])| {
        let sh = *sticky_shifts(gs, dom).get(&nid).unwrap_or(&[0.0, 0.0]);
        [
            f64::from(x + sh[0]),
            f64::from(y + sh[1]),
            f64::from(w),
            f64::from(h),
            f64::from(a),
            f64::from(b),
            f64::from(c),
            f64::from(d),
            f64::from(e + sh[0]),
            f64::from(f + sh[1]),
        ]
    })
}

#[cfg(feature = "screenshot")]
pub(super) fn paint_order_vals(gs: &JsState, dom: &DomTree) -> Vec<i32> {
    if !gs.layout_policy.uses_real_layout() {
        return Vec::new();
    }
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    gs.layout_cache
        .borrow()
        .as_ref()
        .filter(|(e, _)| *e == epoch)
        .map(|(_, (_, o, ..))| o.iter().map(|id| id.raw() as i32).collect())
        .unwrap_or_default()
}

#[cfg(feature = "screenshot")]
pub(super) fn iframe_layout_rect_vals(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    vw: f32,
    vh: f32,
) -> Option<[f64; 4]> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let mut root = nid;
    while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
        root = p;
    }
    if root == dom.document() {
        return None;
    }
    let run = iframe_layout_run(gs, dom, root, vw, vh);
    Some(match run.0.get(&nid) {
        Some(&[x, y, w, h]) => [f64::from(x), f64::from(y), f64::from(w), f64::from(h)],
        None => [0.0; 4],
    })
}

#[cfg(feature = "screenshot")]
pub(super) fn iframe_local_geom_vals(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    vw: f32,
    vh: f32,
) -> Option<[f64; 10]> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let mut root = nid;
    while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
        root = p;
    }
    if root == dom.document() {
        return None;
    }
    let run = iframe_layout_run(gs, dom, root, vw, vh);
    run.4.get(&nid).map(|&([x, y, w, h], [a, b, c, d, e, f])| {
        [
            f64::from(x),
            f64::from(y),
            f64::from(w),
            f64::from(h),
            f64::from(a),
            f64::from(b),
            f64::from(c),
            f64::from(d),
            f64::from(e),
            f64::from(f),
        ]
    })
}

#[cfg(feature = "screenshot")]
pub(super) fn iframe_host_geom_vals(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    parent_vp: &str,
) -> Option<[f64; 15]> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let mut root = nid;
    while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
        root = p;
    }
    let extract =
        |run: &super::layout_run::LayoutRun, sh: [f32; 2], fixed: f32| -> Option<[f64; 15]> {
            let (box_rect, mat) = match run.4.get(&nid) {
                Some(&(r, m)) => (r, m),
                None => (*run.0.get(&nid)?, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
            };
            let [bx, by, bw, bh] = box_rect;
            let [bt, br, bb, bl] = run.2.get(&nid).map(border_sides_px).unwrap_or([0.0; 4]);
            let [pt, pr, pb, pl] = run.2.get(&nid).map(padding_sides_px).unwrap_or([0.0; 4]);
            let cw = (bw - bl - br - pl - pr).max(0.0);
            let ch = (bh - bt - bb - pt - pb).max(0.0);
            let [a, b, c, d, ex, ey] = mat;
            let f = |v: f32| if v.is_finite() { f64::from(v) } else { 0.0 };
            Some([
                f(bx),
                f(by),
                f(cw),
                f(ch),
                f(a),
                f(b),
                f(c),
                f(d),
                f(ex),
                f(ey),
                f(sh[0]),
                f(sh[1]),
                f(bl + pl),
                f(bt + pt),
                f(fixed),
            ])
        };
    if root == dom.document() {
        let epoch = dom.layout_epoch();
        ensure_layout_run(gs, dom, epoch);
        let sh = *sticky_shifts(gs, dom).get(&nid).unwrap_or(&[0.0, 0.0]);
        let guard = gs.layout_cache.borrow();
        let (_, run) = guard.as_ref().filter(|(e, _)| *e == epoch)?;
        let fixed = if is_in_viewport_fixed_subtree(dom, &run.2, nid) {
            1.0
        } else {
            0.0
        };
        extract(run, sh, fixed)
    } else {
        let (pw, ph) = parse_iframe_viewport(parent_vp);
        let run = iframe_layout_run(gs, dom, root, pw, ph);
        extract(&run, [0.0, 0.0], 0.0)
    }
}

#[cfg(feature = "screenshot")]
pub(super) fn event_offset_vals(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    px: f32,
    py: f32,
) -> Option<[f64; 2]> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    let guard = gs.layout_cache.borrow();
    let (_, run) = guard.as_ref().filter(|(e, _)| *e == epoch)?;
    let &([bx, by, _, _], [a, b, c, d, ex, ey]) = run.4.get(&nid)?;
    let det = a * d - b * c;
    if det.abs() < 1e-9 {
        return None;
    }
    let lx = (d * (px - ex) - c * (py - ey)) / det;
    let ly = (a * (py - ey) - b * (px - ex)) / det;
    if !lx.is_finite() || !ly.is_finite() {
        return None;
    }
    let edge = |len: &Option<diting_css::Length>| match len {
        Some(diting_css::Length::Px(v)) => *v,
        _ => 0.0,
    };
    if let Some(style) = run.2.get(&nid) {
        let ox = lx - bx - edge(&style.border_width.left) - edge(&style.padding.left);
        let oy = ly - by - edge(&style.border_width.top) - edge(&style.padding.top);
        Some([f64::from(ox), f64::from(oy)])
    } else {
        Some([f64::from(lx - bx), f64::from(ly - by)])
    }
}

#[cfg(feature = "screenshot")]
pub(super) fn is_viewport_fixed_val(gs: &JsState, dom: &DomTree, nid: NodeId) -> bool {
    if !gs.layout_policy.uses_real_layout() {
        return false;
    }
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    gs.layout_cache
        .borrow()
        .as_ref()
        .filter(|(e, _)| *e == epoch)
        .is_some_and(|(_, run)| is_in_viewport_fixed_subtree(dom, &run.2, nid))
}

#[cfg(feature = "screenshot")]
pub(super) fn is_scroll_container_val(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    iframe_vp: &str,
) -> bool {
    if !gs.layout_policy.uses_real_layout() {
        return false;
    }
    let mut root = nid;
    while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
        root = p;
    }
    if root != dom.document() && !iframe_vp.is_empty() {
        let (vw, vh) = parse_iframe_viewport(iframe_vp);
        let run = iframe_layout_run(gs, dom, root, vw, vh);
        return is_element_scroller(dom, &run.0, &run.2, nid);
    }
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    let guard = gs.layout_cache.borrow();
    let Some((_, (rects, _, styles, _, _, _, _))) = guard.as_ref().filter(|(e, _)| *e == epoch)
    else {
        return false;
    };
    is_element_scroller(dom, rects, styles, nid)
}

#[cfg(feature = "screenshot")]
fn parse_json_f64_array<const N: usize>(raw: &str) -> Option<[f64; N]> {
    let s = raw.trim().strip_prefix('[')?.strip_suffix(']')?;
    let mut out = [0.0f64; N];
    let mut count = 0usize;
    for part in s.split(',') {
        if count >= N {
            return None;
        }
        let v = part.trim().parse::<f64>().ok()?;
        if !v.is_finite() {
            return None;
        }
        out[count] = v;
        count += 1;
    }
    (count == N).then_some(out)
}

#[cfg(feature = "screenshot")]
pub(super) fn client_offset_geom_vals(
    gs: &JsState,
    dom: &DomTree,
    nid: Option<NodeId>,
    arg2: &str,
) -> Option<[f64; 6]> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let nid = nid?;
    if let Some((op_s, ivp_s)) = arg2.split_once('@') {
        let raw = super::scrollbar_items::iframe_client_offset_geom(gs, dom, nid, op_s, ivp_s);
        return parse_json_f64_array::<6>(&raw);
    }
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    let shifts = sticky_shifts(gs, dom);
    let guard = gs.layout_cache.borrow();
    let (_, run) = guard.as_ref().filter(|(e, _)| *e == epoch)?;
    let box_rect = run
        .4
        .get(&nid)
        .map(|(r, _)| *r)
        .or_else(|| run.0.get(&nid).copied());
    let Some([bx, by, bw, bh]) = box_rect else {
        if gs.layout_burst_borrowed.get() && !run.2.contains_key(&nid) && dom.is_connected(nid) {
            return None;
        }
        return Some([0.0; 6]);
    };
    let scrolls = dom.scroll_offsets();
    let unscrolled_shift = |id: NodeId| -> [f32; 2] {
        let mut sh = shifts.get(&id).copied().unwrap_or([0.0, 0.0]);
        if !scrolls.is_empty() {
            let gated = {
                let mut g = false;
                let mut c = Some(id);
                while let Some(a) = c {
                    if run.2.get(&a).is_some_and(|s| {
                        s.position == Some(diting_css::PositionMode::Fixed)
                            || s.effective_transform().is_some()
                    }) {
                        g = true;
                        break;
                    }
                    c = dom.get_node(a).and_then(|nd| nd.parent);
                }
                g
            };
            if !gated {
                let mut cur = dom.get_node(id).and_then(|nd| nd.parent);
                while let Some(anc) = cur {
                    if let Some(o) = scrolls.get(&anc) {
                        if (o[0] != 0.0 || o[1] != 0.0)
                            && is_element_scroller(dom, &run.0, &run.2, anc)
                        {
                            sh[0] += o[0];
                            sh[1] += o[1];
                        }
                    }
                    cur = dom.get_node(anc).and_then(|nd| nd.parent);
                }
            }
        }
        sh
    };
    let style = run.2.get(&nid);
    let zoom = style
        .map(|s| s.zoom_accum)
        .filter(|z| z.is_finite() && *z > 0.0)
        .unwrap_or(1.0);
    let inv_z = if (zoom - 1.0).abs() > 1e-6 {
        1.0 / zoom
    } else {
        1.0
    };
    let [ct, cl, cw, ch, ot, ol] = compute_client_offset_box(
        dom,
        nid,
        [bx, by, bw, bh],
        &run.0,
        &run.2,
        &run.4,
        arg2,
        inv_z,
        &unscrolled_shift,
    );
    Some([
        f64::from(ct),
        f64::from(cl),
        f64::from(cw),
        f64::from(ch),
        f64::from(ot),
        f64::from(ol),
    ])
}

#[cfg(feature = "screenshot")]
pub(super) fn scroll_extent_vals(
    gs: &JsState,
    dom: &DomTree,
    nid: Option<NodeId>,
    arg2: &str,
) -> Option<[f64; 2]> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let nid = nid?;
    let mut root = nid;
    while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
        root = p;
    }
    if root != dom.document() && !arg2.is_empty() {
        let raw = super::scrollbar_items::iframe_scroll_extent(gs, dom, nid, root, arg2);
        return parse_json_f64_array::<2>(&raw);
    }
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    let guard = gs.layout_cache.borrow();
    let (_, (rects, _, styles, _items, _, _, _)) = guard.as_ref().filter(|(e, _)| *e == epoch)?;
    let (max_w, max_h) =
        compute_scroll_extent(dom, nid, dom.document(), rects, styles, gs.viewport, || {
            gs.layout_text_ink_extent.get()
        })?;
    Some([f64::from(max_w), f64::from(max_h)])
}

#[cfg(feature = "screenshot")]
pub(super) fn viewport_bars_vals(
    gs: &JsState,
    dom: &DomTree,
    nid: Option<NodeId>,
    arg2: &str,
) -> Option<[f64; 6]> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let nid = nid?;
    if gs.scrollbars_hidden.get() {
        return Some([0.0; 6]);
    }
    let mut root = nid;
    while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
        root = p;
    }
    let pack = |html: Option<NodeId>, styles: &HashMap<NodeId, diting_css::ComputedStyle>| {
        let u = html
            .and_then(|h| styles.get(&h))
            .and_then(|s| s.used_scrollbar)
            .unwrap_or_default();
        [
            f64::from(if u.vertical { u.thickness } else { 0.0 }),
            f64::from(if u.horizontal { u.thickness } else { 0.0 }),
            f64::from(u.left),
            f64::from(u.right),
            f64::from(u.top),
            f64::from(u.bottom),
        ]
    };
    let html_of =
        |styles: &HashMap<NodeId, diting_css::ComputedStyle>| root_html_node(dom, root, styles);
    if root != dom.document() && !arg2.is_empty() {
        let (vw, vh) = parse_iframe_viewport(arg2);
        let run = iframe_layout_run(gs, dom, root, vw, vh);
        return Some(pack(html_of(&run.2), &run.2));
    }
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    let guard = gs.layout_cache.borrow();
    let (_, run) = guard.as_ref().filter(|(e, _)| *e == epoch)?;
    Some(pack(html_of(&run.2), &run.2))
}

#[cfg(feature = "screenshot")]
pub(super) fn implicit_root_viewport_vals(gs: &JsState, dom: &DomTree) -> Option<(f64, f64)> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let (vw, vh) = gs.viewport;
    if !(vw.is_finite() && vw > 0.0 && vh.is_finite() && vh > 0.0) {
        return None;
    }
    let html_nid = dom.children(dom.document()).into_iter().find(|&c| {
        dom.with_node(c, |n| {
            n.as_element()
                .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("html"))
        })
        .unwrap_or(false)
    })?;
    let bars = viewport_bars_vals(gs, dom, Some(html_nid), "")?;
    Some((
        (f64::from(vw) - bars[0]).max(0.0),
        (f64::from(vh) - bars[1]).max(0.0),
    ))
}

/// Inline style string as an effective property map (lowercased names,
/// trimmed values, last declaration wins; colon-less garbage stays raw).
#[cfg(feature = "screenshot")]
pub(super) fn style_property_map(style: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for decl in diting_webidl::webidl::css_rules_parse_d1m::split_css_decls(style) {
        let (n, v) = decl.split_once(':').unwrap_or((decl.as_str(), ""));
        let n = n.trim().to_ascii_lowercase();
        if !n.is_empty() {
            map.insert(n, v.trim().to_string());
        }
    }
    map
}

/// Is a style-attribute write paint-only — every property whose effective
/// declaration differs (added, removed, or VALUE-changed) sits inside the
/// paint-only set {transform, opacity, translate, rotate, scale}? Those
/// feed no layout input, so the solve survives and only the collect half
/// re-runs. Anything else (padding, width, …) feeds the solve: a same-name
/// value rewrite used to pass a name-set diff vacuously and served the
/// stale solve (#220's two-rounds-different-heights); a missing side gets
/// the full drop.
#[cfg(feature = "screenshot")]
pub(crate) fn style_write_is_paint_only(old: Option<&str>, new: Option<&str>) -> bool {
    const PAINT_ONLY: [&str; 5] = ["transform", "opacity", "translate", "rotate", "scale"];
    let (Some(old), Some(new)) = (old, new) else {
        return false;
    };
    let old = style_property_map(old);
    let new = style_property_map(new);
    old.keys()
        .chain(new.keys())
        .all(|n| old.get(n) == new.get(n) || PAINT_ONLY.contains(&n.as_str()))
}

/// Can an attribute write never change computed style or layout on its own?
/// The inert set is focus/a11y/script hooks (obscura#983); the escape hatch
/// is the rule pool — a stylesheet selecting on the name (`[data-x]`)
/// disqualifies it. `None` for the pool means no layout run has happened
/// yet, so no cache exists to invalidate and skipping is free.
#[cfg(feature = "screenshot")]
pub(crate) fn attr_write_is_layout_inert(
    name: &str,
    selector_names: Option<&std::collections::HashSet<String>>,
) -> bool {
    let n = name.to_ascii_lowercase();
    let inert = matches!(
        n.as_str(),
        "tabindex" | "title" | "role" | "accesskey" | "draggable" | "spellcheck"
    ) || n.starts_with("data-")
        || n.starts_with("aria-");
    inert && !selector_names.is_some_and(|s| s.contains(n.as_str()))
}

#[cfg(feature = "screenshot")]
fn parse_custom_arg2(arg2: &str) -> (u8, Option<&str>) {
    let rest = arg2.strip_suffix("|style_only").unwrap_or(arg2);
    let (pseudo_raw, vp_override) = match rest.split_once("|vp=") {
        Some((p, vp)) => (p, Some(vp)),
        None => (rest, None),
    };
    let pseudo_kind = match pseudo_raw.trim().to_ascii_lowercase().as_str() {
        "" => 0u8,
        "::before" | ":before" => 1,
        "::after" | ":after" => 2,
        _ => 3,
    };
    (pseudo_kind, vp_override)
}

#[cfg(feature = "screenshot")]
fn with_style_for_custom_direct<R>(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    vp_override: Option<&str>,
    f: impl Fn(&diting_css::ComputedStyle, (f32, f32), bool) -> R,
) -> Option<R> {
    let mut tree_root = nid;
    while let Some(p) = dom.get_node(tree_root).and_then(|n| n.parent) {
        tree_root = p;
    }
    let is_iframe = vp_override.is_some() && !dom.is_connected(nid) && tree_root != dom.document();
    if is_iframe {
        let (vw, vh) = vp_override
            .map(parse_iframe_viewport)
            .unwrap_or((300.0, 150.0));
        let run = iframe_layout_run(gs, dom, tree_root, vw, vh);
        let style = run.2.get(&nid)?;
        return Some(f(style, (vw, vh), true));
    }
    let epoch = dom.layout_epoch();
    super::layout_run::ensure_styles_needed(gs, dom, epoch, Some(nid));
    let vp = gs.viewport;
    let layout_hit = {
        let lg = gs.layout_cache.borrow();
        lg.as_ref()
            .filter(|(e, _)| *e == epoch)
            .and_then(|(_, run)| run.2.get(&nid).map(|s| f(s, vp, false)))
    };
    if layout_hit.is_some() {
        return layout_hit;
    }
    let sg = gs.style_cache.borrow();
    sg.as_ref()
        .filter(|(e, _)| *e == epoch)
        .and_then(|(_, styles)| styles.get(&nid).map(|s| f(s, vp, false)))
}

#[cfg(feature = "screenshot")]
fn custom_font_ctx(
    s: &diting_css::ComputedStyle,
    fs: Option<f32>,
    vp: (f32, f32),
) -> diting_css::FontCtx {
    let z = if s.zoom_accum.is_finite() && s.zoom_accum > 0.0 {
        s.zoom_accum
    } else {
        1.0
    };
    let inv_z = if (z - 1.0).abs() > 1e-6 { 1.0 / z } else { 1.0 };
    diting_css::FontCtx {
        own: fs.map_or(16.0, |v| v * inv_z),
        root: 16.0,
        viewport_w: vp.0,
        viewport_h: vp.1,
    }
}

#[cfg(feature = "screenshot")]
pub(super) fn dom_custom_prop_for_impl(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    arg2: &str,
    prop: &str,
) -> String {
    if !prop.starts_with("--") || !dom.has_node(nid) {
        return String::new();
    }
    let (pseudo_kind, vp_override) = parse_custom_arg2(arg2);
    with_style_for_custom_direct(gs, dom, nid, vp_override, |s, vp, is_iframe| {
        let (custom, fs) = match pseudo_kind {
            1 => s
                .pseudos
                .as_ref()
                .and_then(|p| p.before.as_ref())
                .map_or((None, None), |ps| (Some(&ps.custom), ps.font_size)),
            2 => s
                .pseudos
                .as_ref()
                .and_then(|p| p.after.as_ref())
                .map_or((None, None), |ps| (Some(&ps.custom), ps.font_size)),
            0 => (Some(&s.custom), s.font_size),
            _ => (None, None),
        };
        if let Some(v) = custom.and_then(|c| c.get(prop)) {
            return v.clone();
        }
        if is_iframe {
            return String::new();
        }
        let fctx = custom_font_ctx(s, fs, vp);
        let sheet_guard = gs.sheet_parse_cache.borrow();
        let sheet_snap = sheet_guard.as_ref().map(|(_, p)| &p.3);
        let reg_guard = gs.registered_props.borrow();
        let _guard = diting_css::props::PropsScopeGuard::enter(sheet_snap, &reg_guard);
        diting_css::props::initial_with_fonts(prop, &fctx).unwrap_or_default()
    })
    .unwrap_or_default()
}

#[cfg(feature = "screenshot")]
pub(super) fn dom_custom_props_all_for_impl(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    arg2: &str,
) -> Vec<(String, String)> {
    if !dom.has_node(nid) {
        return Vec::new();
    }
    let (pseudo_kind, vp_override) = parse_custom_arg2(arg2);
    with_style_for_custom_direct(gs, dom, nid, vp_override, |s, vp, is_iframe| {
        let (custom_opt, fs) = match pseudo_kind {
            1 => s
                .pseudos
                .as_ref()
                .and_then(|p| p.before.as_ref())
                .map_or((None, None), |ps| (Some(&ps.custom), ps.font_size)),
            2 => s
                .pseudos
                .as_ref()
                .and_then(|p| p.after.as_ref())
                .map_or((None, None), |ps| (Some(&ps.custom), ps.font_size)),
            0 => (Some(&s.custom), s.font_size),
            _ => (None, None),
        };
        let mut out = Vec::with_capacity(custom_opt.map_or(0, |c| c.len()));
        if let Some(custom) = custom_opt {
            for (k, v) in custom.iter() {
                out.push((k.clone(), v.clone()));
            }
        }
        if !is_iframe {
            let fctx = custom_font_ctx(s, fs, vp);
            let sheet_guard = gs.sheet_parse_cache.borrow();
            let sheet_snap = sheet_guard.as_ref().map(|(_, p)| &p.3);
            let reg_guard = gs.registered_props.borrow();
            let _guard = diting_css::props::PropsScopeGuard::enter(sheet_snap, &reg_guard);
            let empty_custom;
            let custom_ref = match custom_opt {
                Some(c) => c,
                None => {
                    empty_custom = diting_css::CustomProps::new();
                    &empty_custom
                }
            };
            for (k, v) in diting_css::props::missing_initials_with_fonts(custom_ref, &fctx) {
                out.push((k, v));
            }
        }
        out
    })
    .unwrap_or_default()
}

fn session_props_snapshot(
    gs: &JsState,
) -> (
    Option<diting_css::props::RegistrySnapshot>,
    Vec<super::state::RegisteredPropEntry>,
) {
    #[cfg(feature = "screenshot")]
    let sheet_snap = {
        if let Some(dom) = gs.dom.as_ref() {
            let epoch = dom.layout_epoch();
            super::layout_run::ensure_styles_needed(gs, dom, epoch, None);
        }
        gs.sheet_parse_cache
            .borrow()
            .as_ref()
            .map(|(_, parsed)| parsed.3.clone())
    };
    #[cfg(not(feature = "screenshot"))]
    let sheet_snap: Option<diting_css::props::RegistrySnapshot> = None;
    let reg_props = gs.registered_props.borrow().clone();
    (sheet_snap, reg_props)
}

pub(super) fn registered_prop_info_impl(
    gs: &JsState,
    name: &str,
) -> Option<(String, bool, String)> {
    let (sheet_snap, reg_props) = session_props_snapshot(gs);
    let _guard = diting_css::props::PropsScopeGuard::enter(sheet_snap.as_ref(), &reg_props);
    diting_css::props::registered_info(name)
        .map(|(syntax, inherits, initial)| (syntax, inherits, initial.unwrap_or_default()))
}

pub(super) fn registered_prop_names_impl(gs: &JsState) -> Vec<String> {
    let (sheet_snap, reg_props) = session_props_snapshot(gs);
    let _guard = diting_css::props::PropsScopeGuard::enter(sheet_snap.as_ref(), &reg_props);
    diting_css::props::registered_prop_names()
}

/// Compact layout/scroll/viewport stamp for internal IO/RO recheck gating.
/// Empty when layout is burst-borrowed or screenshot layout state is absent
/// (callers treat empty as "always re-evaluate").
pub(super) fn observer_geom_stamp(st: &JsState) -> String {
    #[cfg(feature = "screenshot")]
    {
        st.geom_stamp_observed.set(true);
        if st.layout_burst_borrowed.get() {
            return String::new();
        }
        let (le, sg) = st
            .dom
            .as_ref()
            .map(|d| (d.layout_epoch(), d.scroll_gen()))
            .unwrap_or((0, 0));
        let lr = st.layout_rev.get();
        let (sx, sy) = st.scroll_offset;
        let (vw, vh) = st.viewport;
        format!(
            "{le}:{lr}:{sg}:{}:{}:{}:{}",
            sx.to_bits(),
            sy.to_bits(),
            vw.to_bits(),
            vh.to_bits()
        )
    }
    #[cfg(not(feature = "screenshot"))]
    {
        let _ = st;
        String::new()
    }
}

#[cfg(all(test, feature = "screenshot"))]
mod observer_geom_stamp_tests {
    use super::*;

    #[test]
    fn observer_geom_stamp_tracks_layout_paint_scroll_and_burst() {
        let dom = diting_dom::parse_html("<html><body><div id='a'></div></body></html>");
        let div = dom.query_selector("#a").unwrap().unwrap();
        let mut gs = JsState::new();
        gs.dom = Some(dom);

        let s0 = observer_geom_stamp(&gs);
        assert!(!s0.is_empty());

        let detached = gs
            .dom
            .as_ref()
            .unwrap()
            .new_node(diting_dom::NodeData::Text {
                contents: "x".into(),
            });
        assert_eq!(observer_geom_stamp(&gs), s0);

        gs.dom.as_ref().unwrap().append_child(div, detached);
        let s1 = observer_geom_stamp(&gs);
        assert_ne!(s1, s0);

        gs.drop_paint_only();
        let s2 = observer_geom_stamp(&gs);
        assert_ne!(s2, s1);

        gs.dom.as_ref().unwrap().set_node_scroll(div, 0.0, 42.0);
        let s3 = observer_geom_stamp(&gs);
        assert_ne!(s3, s2);

        gs.layout_burst_borrowed.set(true);
        assert!(observer_geom_stamp(&gs).is_empty());
    }
}
