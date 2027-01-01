//! Incremental & cold shared-style geometry collect walk
//! (`collect_geometry_shared`), split from `collect/mod.rs` to keep both files
//! focused and well below the layering god-file cap.

use diting_css::PositionMode;
use diting_dom::tree::NodeId;

use super::element_box::{
    collect_word_leaf_shared, f32_pair_eq, is_positioned_style, is_table_row_group,
    opt_f32_pair_eq, pseudo_leaf_style_shared, resolve_t_len, shared_style, xf_arr_eq,
};
use super::{MAX_COLLECT_DEPTH, Xf};
use crate::Rect;
use crate::layout_collect::{
    SharedGeomCtx, SharedGeomOut, SharedPosSlot, SharedZEscape, SubtreeCollectEntry,
};
use crate::sticky::{PseudoHit, establishes_stacking_context_with_xf};
use crate::text_run::TextLeaf;

#[allow(clippy::too_many_arguments)]
pub(crate) fn collect_geometry_shared(
    cx: &SharedGeomCtx<'_>,
    out: &mut SharedGeomOut<'_>,
    escaped: &mut Vec<SharedZEscape>,
    node: diting_taffy::tree::NodeId,
    offset: (f32, f32),
    raw_offset: (f32, f32),
    xf: Xf,
    in_order_delta: i32,
    in_pseudo_delta: i32,
    depth: usize,
) {
    collect_geometry_shared_inner(
        cx,
        out,
        escaped,
        node,
        offset,
        raw_offset,
        xf,
        in_order_delta,
        in_pseudo_delta,
        depth,
        cx.viewport_width,
        None,
    );
}

#[inline]
fn fold_text_ink(
    out_ink: &mut (f32, f32),
    xf: Xf,
    abs: (f32, f32),
    est_em: f32,
    fs: f32,
    lh: f32,
    wrap: f32,
) {
    let mapped = if xf.is_diagonal() {
        let wrap_at = if wrap.is_finite() {
            (wrap * xf.a).max(1.0)
        } else {
            f32::INFINITY
        };
        let est = est_em * (fs * xf.d);
        let lines = (est / wrap_at).ceil().max(1.0);
        Rect {
            x: abs.0 * xf.a + xf.e,
            y: abs.1 * xf.d + xf.f,
            width: est.min(wrap_at),
            height: lines * (lh * xf.d),
        }
    } else {
        let wrap_at = wrap.max(1.0);
        let est = est_em * fs;
        let lines = (est / wrap_at).ceil().max(1.0);
        xf.map_rect(Rect {
            x: abs.0,
            y: abs.1,
            width: est.min(wrap_at),
            height: lines * lh,
        })
    };
    out_ink.0 = out_ink.0.max(mapped.x + mapped.width);
    out_ink.1 = out_ink.1.max(mapped.y + mapped.height);
}

#[allow(clippy::too_many_arguments)]
fn collect_geometry_shared_inner<'a>(
    cx: &SharedGeomCtx<'a>,
    out: &mut SharedGeomOut<'_>,
    escaped: &mut Vec<SharedZEscape>,
    node: diting_taffy::tree::NodeId,
    offset: (f32, f32),
    raw_offset: (f32, f32),
    xf: Xf,
    in_order_delta: i32,
    in_pseudo_delta: i32,
    depth: usize,
    parent_content_w: f32,
    prefetched: Option<(Option<NodeId>, Option<&'a diting_css::ComputedStyle>)>,
) {
    if depth >= MAX_COLLECT_DEPTH {
        return;
    }
    let Some(snap) = cx.taffy_tree.collect_node_snapshot(node) else {
        return;
    };
    let (layout, ul, node_ctx, children, is_word) = (
        snap.layout,
        snap.unrounded,
        snap.ctx,
        snap.children,
        snap.is_word,
    );
    let (loc, size) = (
        (layout.location.x, layout.location.y),
        (layout.size.width, layout.size.height),
    );
    let (ul_loc, ul_size) = (
        (ul.location.x, ul.location.y),
        (ul.size.width, ul.size.height),
    );
    if is_word {
        collect_word_leaf_shared(
            cx, out, node, loc, size, ul_loc, ul_size, node_ctx, offset, raw_offset, xf,
        );
        return;
    }
    let xf_arr = xf.to_array();

    let dy = if cx.baseline_shifts.is_empty() {
        0.0
    } else {
        cx.baseline_shifts.get(&node).copied().unwrap_or(0.0)
    };
    let mut dom_opt_cache: Option<Option<NodeId>> = prefetched.map(|(d, _)| d);
    let may_have_spos = !cx.static_pos.is_empty()
        && (!cx.has_static_pos_bits || out.cache.has_static_pos_node(node));
    let spos = if !may_have_spos {
        None
    } else {
        let d = dom_opt_cache.unwrap_or_else(|| {
            let found = cx.node_map.get(&node).copied();
            dom_opt_cache = Some(found);
            found
        });
        d.and_then(|id| cx.static_pos.get(&id).copied())
    };

    let mut prev_pending: Option<(i32, i32)> = None;
    let entry_gen = out.cache.entry_gen;
    if let Some(dirty_set) = cx.dirty_taffy
        && let Some(e) = out
            .cache
            .entries
            .get_mut(usize::from(node))
            .filter(|e| e.entry_gen == entry_gen)
    {
        if !dirty_set.contains(&node)
            && e.baseline_shift.to_bits() == dy.to_bits()
            && opt_f32_pair_eq(e.static_pos, spos)
            && f32_pair_eq(e.in_offset, offset)
            && f32_pair_eq(e.in_raw_offset, raw_offset)
            && xf_arr_eq(e.in_xf, xf_arr)
            && f32_pair_eq(e.loc, loc)
            && f32_pair_eq(e.size, size)
            && f32_pair_eq(e.ul_loc, ul_loc)
            && f32_pair_eq(e.ul_size, ul_size)
        {
            let prev_order_start = (e.order_start as isize + in_order_delta as isize) as usize;
            let order_len = e.order_len as usize;
            let new_order_start = out.paint_order.len();
            out.paint_order.extend_from_slice(
                &out.cache.prev_paint_order[prev_order_start..prev_order_start + order_len],
            );
            let new_pseudo_start = out.pseudo_hits.len();
            let pseudo_len = e.pseudo_len as usize;
            if pseudo_len > 0 {
                let prev_pseudo_start =
                    (e.pseudo_start as isize + in_pseudo_delta as isize) as usize;
                let rank_shift = new_order_start as isize - prev_order_start as isize;
                out.pseudo_hits.reserve(pseudo_len);
                for h in
                    &out.cache.prev_pseudo_hits[prev_pseudo_start..prev_pseudo_start + pseudo_len]
                {
                    out.pseudo_hits.push(PseudoHit {
                        host: h.host,
                        before: h.before,
                        rect: h.rect,
                        paint_rank: (h.paint_rank as isize + rank_shift) as usize,
                    });
                }
            }
            let old_stored_order = e.order_start as i32;
            e.order_start = new_order_start as u32;
            e.pending_order_delta += new_order_start as i32 - old_stored_order;
            let old_stored_pseudo = e.pseudo_start as i32;
            e.pseudo_start = new_pseudo_start as u32;
            e.pending_pseudo_delta += new_pseudo_start as i32 - old_stored_pseudo;
            out.text_ink_extent.0 = out.text_ink_extent.0.max(e.ink_extent.0);
            out.text_ink_extent.1 = out.text_ink_extent.1.max(e.ink_extent.1);
            return;
        }
        prev_pending = Some((e.pending_order_delta, e.pending_pseudo_delta));
    }

    let dom_opt = dom_opt_cache.unwrap_or_else(|| cx.node_map.get(&node).copied());
    let (child_order_delta, child_pseudo_delta) = match prev_pending {
        Some((od, pd)) => (in_order_delta + od, in_pseudo_delta + pd),
        None => (in_order_delta, in_pseudo_delta),
    };

    let (order_start, esc_start, pseudo_start) =
        (out.paint_order.len(), escaped.len(), out.pseudo_hits.len());
    let saved_ink = out.text_ink_extent;
    out.text_ink_extent = (0.0, 0.0);

    if let Some(dom_id) = dom_opt {
        out.paint_order.push(dom_id);
    }

    let (mut cur_offset, mut cur_raw_offset) = (offset, raw_offset);
    let mut t_lin = (1.0f32, 0.0f32, 0.0f32, 1.0f32);
    let mut t_tr = (0.0f32, 0.0f32);
    let mut has_xf = false;
    let mut has_eff_xf = false;
    let dom_style = match prefetched {
        Some((_, s)) => s,
        None => dom_opt.and_then(|d| shared_style(cx.styles, &d)),
    };
    if let Some(t) = dom_style.and_then(|s| s.effective_transform()) {
        has_eff_xf = true;
        t_tr = (resolve_t_len(t.tx, size.0), resolve_t_len(t.ty, size.1));
        t_lin = (t.a, t.b, t.c, t.d);
        has_xf = t_lin != (1.0f32, 0.0, 0.0, 1.0) || t_tr != (0.0f32, 0.0);
    }
    if dy != 0.0 {
        cur_offset.1 += dy;
        cur_raw_offset.1 += dy;
    }
    let strut_pad = match node_ctx {
        Some(TextLeaf::Replaced { strut_descent }) => *strut_descent,
        _ => 0.0,
    };
    let mut abs = (cur_offset.0 + loc.0, cur_offset.1 + loc.1);
    let mut raw_abs = (cur_raw_offset.0 + ul_loc.0, cur_raw_offset.1 + ul_loc.1);
    if let Some((sx, sy)) = spos {
        if dom_style.is_none_or(|s| s.left.is_none() && s.right.is_none()) {
            abs.0 = cur_offset.0 + sx;
            raw_abs.0 = cur_raw_offset.0 + sx;
        }
        if dom_style.is_none_or(|s| s.top.is_none() && s.bottom.is_none()) {
            abs.1 = cur_offset.1 + sy;
            raw_abs.1 = cur_raw_offset.1 + sy;
        }
    }

    let mut child_xf = xf;
    if cx.record_abs_by_node && out.cache.is_flattened_kid(node) {
        let h_raw = match node_ctx {
            Some(TextLeaf::EmptyInline { content_h, .. })
                if !cx.baseline_shifts.is_empty() && cx.baseline_shifts.contains_key(&node) =>
            {
                *content_h
            }
            _ => ul_size.1 - strut_pad,
        };
        let mapped_abs = xf.map_rect(Rect {
            x: raw_abs.0,
            y: raw_abs.1,
            width: ul_size.0,
            height: h_raw,
        });
        out.cache.abs_by_node.insert(node, mapped_abs);
        if let Some(ref mut touched) = out.touched_abs_nodes {
            touched.push(node);
        }
    }

    if let Some(dom_id) = dom_opt {
        let rect = Rect {
            x: abs.0,
            y: abs.1,
            width: size.0,
            height: size.1 - strut_pad,
        };
        if has_xf {
            let origin = |l: diting_css::Length, basis: f32| match l {
                diting_css::Length::Px(v) => v,
                diting_css::Length::Percent(p) => p / 100.0 * basis,
                diting_css::Length::Calc { percent, .. } => percent / 100.0 * basis,
                _ => 0.0,
            };
            let (ox, oy) = match dom_style.and_then(|s| s.transform_origin) {
                Some((lx, ly, _)) => (origin(lx, rect.width), origin(ly, rect.height)),
                None => (rect.width / 2.0, rect.height / 2.0),
            };
            let (rcx, rcy) = (rect.x + ox, rect.y + oy);
            child_xf = Xf::compose(
                xf,
                Xf {
                    a: t_lin.0,
                    b: t_lin.1,
                    c: t_lin.2,
                    d: t_lin.3,
                    e: rcx - (t_lin.0 * rcx + t_lin.2 * rcy) + t_tr.0,
                    f: rcy - (t_lin.1 * rcx + t_lin.3 * rcy) + t_tr.1,
                },
            );
        }
        let raw_rect = Rect {
            x: raw_abs.0,
            y: raw_abs.1,
            width: ul_size.0,
            height: ul_size.1 - strut_pad,
        };
        let mapped = child_xf.map_rect(raw_rect);
        let prev = out.rects.insert(dom_id, mapped);
        if prev != Some(mapped)
            || (!cx.dirty_paint_dom.is_empty() && cx.dirty_paint_dom.contains(&dom_id))
        {
            if let Some(old_r) = prev
                && old_r != mapped
                && (old_r.width > 0.0 || old_r.height > 0.0)
            {
                out.dirty_visual_rects.push(old_r);
            }
            if mapped.width > 0.0 || mapped.height > 0.0 {
                out.dirty_visual_rects.push(mapped);
            }
        }
        let child_xf_arr = if has_xf { child_xf.to_array() } else { xf_arr };
        out.local_geom.insert(dom_id, (raw_rect, child_xf_arr));
    } else if let Some(&TextLeaf::Pseudo { host, before }) = node_ctx
        && let Some(ps) = pseudo_leaf_style_shared(cx.taffy_tree, cx.styles, node)
    {
        let raw_rect = Rect {
            x: raw_abs.0,
            y: raw_abs.1,
            width: ul_size.0,
            height: ul_size.1,
        };
        let mut p_xf = xf;
        if let Some(t) = ps.effective_transform() {
            let (tx, ty) = (
                resolve_t_len(t.tx, raw_rect.width),
                resolve_t_len(t.ty, raw_rect.height),
            );
            let (rcx, rcy) = (
                raw_rect.x + raw_rect.width / 2.0,
                raw_rect.y + raw_rect.height / 2.0,
            );
            p_xf = Xf::compose(
                xf,
                Xf {
                    a: t.a,
                    b: t.b,
                    c: t.c,
                    d: t.d,
                    e: rcx - (t.a * rcx + t.c * rcy) + tx,
                    f: rcy - (t.b * rcx + t.d * rcy) + ty,
                },
            );
        }
        let mapped = p_xf.map_rect(raw_rect);
        if !cx.dirty_paint_dom.is_empty()
            && cx.dirty_paint_dom.contains(&host)
            && (mapped.width > 0.0 || mapped.height > 0.0)
        {
            out.dirty_visual_rects.push(mapped);
        }
        out.pseudo_hits.push(PseudoHit {
            host,
            before,
            rect: mapped,
            paint_rank: out.paint_order.len(),
        });
    }

    if cx.compute_ink && node_ctx.is_some() {
        match node_ctx {
            Some(TextLeaf::Run {
                text,
                font_size,
                line_height,
                ws,
                tokens,
                ..
            }) => {
                let wrap = if ws.no_soft_wrap() {
                    f32::INFINITY
                } else {
                    parent_content_w
                };
                let est_em = match tokens.borrow().as_deref() {
                    Some(shaped) => shaped.est_em(text),
                    None => crate::paint::est_em(text),
                };
                fold_text_ink(
                    &mut out.text_ink_extent,
                    xf,
                    abs,
                    est_em,
                    *font_size,
                    *line_height,
                    wrap,
                );
            }
            Some(TextLeaf::Word {
                text,
                font_size,
                line_height,
                ..
            }) => {
                fold_text_ink(
                    &mut out.text_ink_extent,
                    xf,
                    abs,
                    crate::paint::est_em(text),
                    *font_size,
                    *line_height,
                    size.0,
                );
            }
            _ => {}
        }
    }

    if !children.is_empty() {
        let my_content_w = layout.content_box_width();
        let barrier = match dom_style {
            None => true,
            Some(s) => {
                establishes_stacking_context_with_xf(s, has_eff_xf)
                    || s.clips_descendants()
                    || s.position == Some(PositionMode::Sticky)
            }
        } || (cx.has_any_table
            && dom_opt.is_some_and(|d| is_table_row_group(cx.dom_view, d)));

        let visit_child_pre =
            |out: &mut SharedGeomOut<'_>,
             esc: &mut Vec<SharedZEscape>,
             ch,
             pre: Option<(Option<NodeId>, Option<&'a diting_css::ComputedStyle>)>| {
                collect_geometry_shared_inner(
                    cx,
                    out,
                    esc,
                    ch,
                    abs,
                    raw_abs,
                    child_xf,
                    child_order_delta,
                    child_pseudo_delta,
                    depth + 1,
                    my_content_w,
                    pre,
                );
            };
        let visit_esc =
            |out: &mut SharedGeomOut<'_>, esc: &mut Vec<SharedZEscape>, e: SharedZEscape| {
                let esc_parent_w = cx
                    .taffy_tree
                    .parent(e.child)
                    .and_then(|p| cx.taffy_tree.layout(p).ok())
                    .map(|l| l.content_box_width())
                    .unwrap_or(cx.viewport_width);
                collect_geometry_shared_inner(
                    cx,
                    out,
                    esc,
                    e.child,
                    e.offset,
                    e.raw_offset,
                    e.xf,
                    e.order_delta,
                    e.pseudo_delta,
                    depth + 1,
                    esc_parent_w,
                    None,
                );
            };

        // Zero-buffer fast path for single-child containers (most wrapper divs).
        if children.len() == 1 {
            let child = children[0];
            if barrier {
                let below_base = escaped.len();
                visit_child_pre(out, escaped, child, None);
                if escaped.len() > below_base {
                    let esc_base = out.cache.scratch_esc.len();
                    out.cache
                        .scratch_esc
                        .extend_from_slice(&escaped[below_base..]);
                    escaped.truncate(below_base);
                    let esc_end = out.cache.scratch_esc.len();
                    if esc_end - esc_base > 1 {
                        out.cache.scratch_esc[esc_base..esc_end].sort_by_key(|e| e.z);
                    }
                    for k in esc_base..esc_end {
                        let e = out.cache.scratch_esc[k];
                        visit_esc(out, escaped, e);
                    }
                    escaped.truncate(below_base);
                    out.cache.scratch_esc.truncate(esc_base);
                }
            } else if cx.taffy_tree.is_word(child)
                || cx.dirty_taffy.is_some_and(|dirty_set| {
                    !dirty_set.contains(&child)
                        && out
                            .cache
                            .get_entry_ref(child)
                            .is_some_and(|ce| ce.paint_kind < 3)
                })
            {
                visit_child_pre(out, escaped, child, None);
            } else {
                let child_dom = cx.node_map.get(&child).copied();
                let (child_style, dom_style_pref) = match child_dom {
                    Some(d) => {
                        let s = shared_style(cx.styles, &d);
                        (s, s)
                    }
                    None => (
                        pseudo_leaf_style_shared(cx.taffy_tree, cx.styles, child),
                        None,
                    ),
                };
                let is_row_group = cx.has_any_table
                    && child_dom.is_some_and(|d| is_table_row_group(cx.dom_view, d));
                let z = if !is_row_group && child_style.is_some_and(is_positioned_style) {
                    child_style.and_then(|s| s.z_index).unwrap_or(0)
                } else if is_row_group {
                    let mut max_z = 0i32;
                    for &m in cx.taffy_tree.children_slice(child) {
                        if let Some(s) =
                            cx.node_map.get(&m).and_then(|d| shared_style(cx.styles, d))
                            && is_positioned_style(s)
                        {
                            max_z = max_z.max(s.z_index.unwrap_or(0));
                        }
                    }
                    max_z
                } else {
                    0
                };
                if z > 0 {
                    escaped.push(SharedZEscape {
                        z,
                        child,
                        offset: abs,
                        raw_offset: raw_abs,
                        xf: child_xf,
                        order_delta: child_order_delta,
                        pseudo_delta: child_pseudo_delta,
                    });
                } else {
                    visit_child_pre(out, escaped, child, Some((child_dom, dom_style_pref)));
                }
            }
        } else {
            // Fast path: scan for non-zero z-index, table-row-group, or out-of-order
            // paint levels (plain=0, floated=1, z=0 positioned=2). Cache up to 64
            // scanned children in uninitialized stack storage (zero memset).
            type PrefetchSlot<'b> = (Option<NodeId>, Option<&'b diting_css::ComputedStyle>);
            let mut first_special: Option<(usize, u8)> = None;
            let mut prefetch_buf: [std::mem::MaybeUninit<PrefetchSlot<'a>>; 64] =
                [const { std::mem::MaybeUninit::uninit() }; 64];
            let mut prefetched_mask = 0u64;
            let mut max_lvl = 0u8;
            for (i, &child) in children.iter().enumerate() {
                if cx.taffy_tree.is_word(child) {
                    if i < 64 {
                        prefetch_buf[i].write((None, None));
                        prefetched_mask |= 1u64 << i;
                    }
                    if max_lvl > 0 {
                        first_special = Some((i, max_lvl));
                        break;
                    }
                    continue;
                }
                if let Some(dirty_set) = cx.dirty_taffy
                    && !dirty_set.contains(&child)
                    && let Some(ce) = out.cache.get_entry_ref(child)
                    && ce.paint_kind < 3
                {
                    let lvl = ce.paint_kind;
                    if lvl < max_lvl {
                        first_special = Some((i, max_lvl));
                        break;
                    }
                    max_lvl = lvl;
                    continue;
                }
                let child_dom = cx.node_map.get(&child).copied();
                let (child_style, dom_style_pref) = match child_dom {
                    Some(d) => {
                        let s = shared_style(cx.styles, &d);
                        (s, s)
                    }
                    None => (
                        pseudo_leaf_style_shared(cx.taffy_tree, cx.styles, child),
                        None,
                    ),
                };
                if i < 64 {
                    prefetch_buf[i].write((child_dom, dom_style_pref));
                    prefetched_mask |= 1u64 << i;
                }
                if cx.has_any_table && child_dom.is_some_and(|d| is_table_row_group(cx.dom_view, d))
                {
                    first_special = Some((i, max_lvl));
                    break;
                }
                let positioned = child_style.is_some_and(is_positioned_style);
                if positioned && child_style.and_then(|s| s.z_index).unwrap_or(0) != 0 {
                    first_special = Some((i, max_lvl));
                    break;
                }
                let lvl = if positioned {
                    2
                } else if child_style.is_some_and(|s| s.float_side.is_some()) {
                    1
                } else {
                    0
                };
                if lvl < max_lvl {
                    first_special = Some((i, max_lvl));
                    break;
                }
                max_lvl = lvl;
            }
            let get_pre = |i: usize| -> Option<PrefetchSlot<'a>> {
                if i < 64 && (prefetched_mask & (1u64 << i)) != 0 {
                    // SAFETY: bit `i` in `prefetched_mask` is set iff `prefetch_buf[i]`
                    // was written in the scan loop above.
                    Some(unsafe { prefetch_buf[i].assume_init() })
                } else {
                    None
                }
            };
            if let Some((split_at, prev_max)) = first_special {
                let neg_base = out.cache.scratch_neg.len();
                let mid_base = out.cache.scratch_mid.len();
                let pos_base = out.cache.scratch_pos.len();
                let scan_from = if prev_max == 0 {
                    out.cache.scratch_mid.reserve(children.len());
                    for i in 0..split_at {
                        out.cache.scratch_mid.push((0, i));
                    }
                    split_at
                } else {
                    out.cache.scratch_mid.reserve(children.len());
                    0
                };
                for (i, &child) in children.iter().enumerate().skip(scan_from) {
                    let (child_dom, child_style) = if let Some((dom_p, style_p)) = get_pre(i) {
                        let st = style_p
                            .or_else(|| pseudo_leaf_style_shared(cx.taffy_tree, cx.styles, child));
                        (dom_p, st)
                    } else {
                        let d = cx.node_map.get(&child).copied();
                        let st = d
                            .and_then(|id| shared_style(cx.styles, &id))
                            .or_else(|| pseudo_leaf_style_shared(cx.taffy_tree, cx.styles, child));
                        (d, st)
                    };
                    let mut positioned = child_style.is_some_and(is_positioned_style);
                    let mut member_z_override: Option<i32> = None;
                    if !positioned
                        && cx.has_any_table
                        && child_dom.is_some_and(|d| is_table_row_group(cx.dom_view, d))
                    {
                        let (mut any_pos, mut max_z, mut min_z) = (false, 0i32, 0i32);
                        for &m in cx.taffy_tree.children_slice(child) {
                            if let Some(s) =
                                cx.node_map.get(&m).and_then(|d| shared_style(cx.styles, d))
                                && is_positioned_style(s)
                            {
                                any_pos = true;
                                let mz = s.z_index.unwrap_or(0);
                                max_z = max_z.max(mz);
                                min_z = min_z.min(mz);
                            }
                        }
                        if any_pos {
                            positioned = true;
                            member_z_override = (max_z > 0)
                                .then_some(max_z)
                                .or((min_z < 0).then_some(min_z));
                        }
                    }
                    let floated = child_style.is_some_and(|s| s.float_side.is_some());
                    let z = member_z_override
                        .unwrap_or_else(|| child_style.and_then(|s| s.z_index).unwrap_or(0));
                    if z != 0 && positioned {
                        if z < 0 {
                            out.cache.scratch_neg.push((z, i));
                        } else if barrier {
                            out.cache.scratch_pos.push((z, i));
                        } else {
                            escaped.push(SharedZEscape {
                                z,
                                child,
                                offset: abs,
                                raw_offset: raw_abs,
                                xf: child_xf,
                                order_delta: child_order_delta,
                                pseudo_delta: child_pseudo_delta,
                            });
                        }
                    } else {
                        out.cache.scratch_mid.push((
                            if positioned {
                                2
                            } else if floated {
                                1
                            } else {
                                0
                            },
                            i,
                        ));
                    }
                }
                let neg_end = out.cache.scratch_neg.len();
                let mid_end = out.cache.scratch_mid.len();
                let pos_end = out.cache.scratch_pos.len();
                if neg_end - neg_base > 1 {
                    out.cache.scratch_neg[neg_base..neg_end].sort_by_key(|(z, _)| *z);
                }
                if mid_end - mid_base > 1 {
                    let first_lvl = out.cache.scratch_mid[mid_base].0;
                    if out.cache.scratch_mid[mid_base + 1..mid_end]
                        .iter()
                        .any(|(lvl, _)| *lvl != first_lvl)
                    {
                        out.cache.scratch_mid[mid_base..mid_end].sort_by_key(|(lvl, _)| *lvl);
                    }
                }
                if pos_end - pos_base > 1 {
                    out.cache.scratch_pos[pos_base..pos_end].sort_by_key(|(z, _)| *z);
                }
                let below_base = escaped.len();
                for k in neg_base..neg_end {
                    let i = out.cache.scratch_neg[k].1;
                    visit_child_pre(out, escaped, children[i], get_pre(i));
                }
                for k in mid_base..mid_end {
                    let i = out.cache.scratch_mid[k].1;
                    visit_child_pre(out, escaped, children[i], get_pre(i));
                }
                out.cache.scratch_neg.truncate(neg_base);
                out.cache.scratch_mid.truncate(mid_base);
                if barrier && (pos_end > pos_base || escaped.len() > below_base) {
                    let seq_base = out.cache.scratch_seq.len();
                    let extra = (pos_end - pos_base) + (escaped.len() - below_base);
                    out.cache.scratch_seq.reserve(extra);
                    for k in pos_base..pos_end {
                        let (z, i) = out.cache.scratch_pos[k];
                        out.cache.scratch_seq.push((z, SharedPosSlot::Own(i)));
                    }
                    out.cache.scratch_pos.truncate(pos_base);
                    for &e in &escaped[below_base..] {
                        out.cache.scratch_seq.push((e.z, SharedPosSlot::Up(e)));
                    }
                    escaped.truncate(below_base);
                    let seq_end = out.cache.scratch_seq.len();
                    if seq_end - seq_base > 1 {
                        out.cache.scratch_seq[seq_base..seq_end].sort_by_key(|(z, _)| *z);
                    }
                    for k in seq_base..seq_end {
                        match out.cache.scratch_seq[k].1 {
                            SharedPosSlot::Own(i) => {
                                visit_child_pre(out, escaped, children[i], get_pre(i));
                            }
                            SharedPosSlot::Up(e) => visit_esc(out, escaped, e),
                        }
                    }
                    escaped.truncate(below_base);
                    out.cache.scratch_seq.truncate(seq_base);
                } else {
                    out.cache.scratch_pos.truncate(pos_base);
                }
            } else if !barrier {
                for (i, &child) in children.iter().enumerate() {
                    visit_child_pre(out, escaped, child, get_pre(i));
                }
            } else {
                let below_base = escaped.len();
                for (i, &child) in children.iter().enumerate() {
                    visit_child_pre(out, escaped, child, get_pre(i));
                }
                if escaped.len() > below_base {
                    let esc_base = out.cache.scratch_esc.len();
                    out.cache
                        .scratch_esc
                        .extend_from_slice(&escaped[below_base..]);
                    escaped.truncate(below_base);
                    let esc_end = out.cache.scratch_esc.len();
                    if esc_end - esc_base > 1 {
                        out.cache.scratch_esc[esc_base..esc_end].sort_by_key(|e| e.z);
                    }
                    for k in esc_base..esc_end {
                        let e = out.cache.scratch_esc[k];
                        visit_esc(out, escaped, e);
                    }
                    escaped.truncate(below_base);
                    out.cache.scratch_esc.truncate(esc_base);
                }
            }
        }
    }

    let subtree_ink = out.text_ink_extent;
    out.text_ink_extent = (
        saved_ink.0.max(subtree_ink.0),
        saved_ink.1.max(subtree_ink.1),
    );
    let can_skip = escaped.len() == esc_start;
    if can_skip {
        let paint_kind = if dom_opt.is_none() {
            if matches!(node_ctx, Some(TextLeaf::Pseudo { .. })) {
                3
            } else {
                0
            }
        } else if cx.has_any_table && dom_opt.is_some_and(|d| is_table_row_group(cx.dom_view, d)) {
            3
        } else if let Some(s) = dom_style {
            if is_positioned_style(s) {
                if s.z_index.unwrap_or(0) != 0 { 3 } else { 2 }
            } else if s.float_side.is_some() {
                1
            } else {
                0
            }
        } else {
            0
        };
        out.cache.put_entry(
            node,
            SubtreeCollectEntry {
                in_offset: offset,
                in_raw_offset: raw_offset,
                in_xf: xf_arr,
                loc,
                size,
                ul_loc,
                ul_size,
                baseline_shift: dy,
                static_pos: spos,
                order_start: order_start as u32,
                order_len: (out.paint_order.len() - order_start) as u32,
                pending_order_delta: 0,
                pseudo_start: pseudo_start as u32,
                pseudo_len: (out.pseudo_hits.len() - pseudo_start) as u32,
                pending_pseudo_delta: 0,
                ink_extent: subtree_ink,
                entry_gen: 0,
                paint_kind,
            },
        );
    } else {
        out.cache.remove_entry(node);
    }
}
