//! Containing-block width/height definiteness resolution for replaced boxes
//! and `%`/`calc()` height sizing (split from `replaced.rs`).

use diting_css::{
    AlignMode, Display as CssDisplay, FlexDirection as CssFlexDirection, FlexWrapMode, GridTrack,
    Length, PositionMode, TrackSize,
};
use diting_dom::tree::{DomReadView, DomTree, NodeId};
use rustc_hash::FxHashMap;

use crate::solve_fixup::StyleLookup;

fn is_fixed_px_track(t: &GridTrack) -> bool {
    match t {
        GridTrack::Px(_) => true,
        GridTrack::MinMax {
            min: TrackSize::Px(a),
            max: TrackSize::Px(b),
        } => (a - b).abs() < f32::EPSILON,
        _ => false,
    }
}

fn is_definite_or_fr_track(t: &GridTrack) -> bool {
    match t {
        GridTrack::Px(_)
        | GridTrack::Percent(_)
        | GridTrack::Fr(_)
        | GridTrack::Calc { .. }
        | GridTrack::Math { .. } => true,
        GridTrack::MinMax { max, .. } => matches!(
            max,
            TrackSize::Px(_)
                | TrackSize::Percent(_)
                | TrackSize::Fr(_)
                | TrackSize::Calc { .. }
                | TrackSize::Math { .. }
        ),
        _ => false,
    }
}

fn auto_rows_has_fixed_px(spec: Option<&str>) -> bool {
    let Some(s) = spec.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    s.split_whitespace().all(|tok| {
        tok.strip_suffix("px")
            .and_then(|n| n.trim().parse::<f32>().ok())
            .is_some_and(|v| v.is_finite() && v > 0.0)
    })
}

/// Whether `id`'s containing block has a definite inline width (not
/// shrink-to-fit): document root, explicit `px`, normal-flow block chain,
/// stretched/flexed flex item, or explicit-column grid item.
pub(crate) fn cb_width_definite<S: StyleLookup>(tree: &DomTree, styles: &S, id: NodeId) -> bool {
    let view = tree.read_view();
    cb_width_definite_view(&view, styles, id, None)
}

pub(crate) fn cb_width_definite_view<S: StyleLookup>(
    view: &DomReadView<'_>,
    styles: &S,
    id: NodeId,
    cache: Option<&mut FxHashMap<NodeId, bool>>,
) -> bool {
    let first_parent = view.get(id).and_then(|n| n.parent);
    if let (Some(pid), Some(c)) = (first_parent, cache.as_deref())
        && let Some(&hit) = c.get(&pid)
    {
        return hit;
    }
    let mut cur = first_parent;
    let mut res = false;
    while let Some(nid) = cur {
        let parent = view.get(nid).and_then(|n| n.parent);
        if parent.is_none() {
            res = true;
            break;
        }
        let Some(s) = styles.get_style(&nid) else {
            break;
        };
        match s.width {
            Some(Length::Px(_)) => {
                res = true;
                break;
            }
            Some(Length::Percent(_)) | Some(Length::Calc { .. }) => {
                if matches!(
                    s.position,
                    Some(PositionMode::Absolute | PositionMode::Fixed)
                ) {
                    res = true;
                    break;
                }
                cur = parent;
                continue;
            }
            _ => {}
        }
        if matches!(
            s.position,
            Some(PositionMode::Absolute | PositionMode::Fixed)
        ) {
            res = s.left.is_some_and(|l| !matches!(l, Length::Auto))
                && s.right.is_some_and(|l| !matches!(l, Length::Auto));
            break;
        }
        if s.float_side.is_some()
            || matches!(
                s.display,
                Some(
                    CssDisplay::Inline
                        | CssDisplay::InlineBlock
                        | CssDisplay::Table
                        | CssDisplay::TableCell
                )
            )
        {
            break;
        }
        if let Some(pid) = parent
            && let Some(ps) = styles.get_style(&pid)
        {
            match ps.display {
                Some(CssDisplay::Flex) => {
                    let col = matches!(
                        ps.flex_direction,
                        Some(CssFlexDirection::Column | CssFlexDirection::ColumnReverse)
                    );
                    if col {
                        let stretches = matches!(s.align_self, Some(AlignMode::Stretch))
                            || (s.align_self.is_none()
                                && matches!(ps.align_items, None | Some(AlignMode::Stretch)));
                        let no_auto_hmargin = !matches!(s.margin.left, Some(Length::Auto))
                            && !matches!(s.margin.right, Some(Length::Auto));
                        if stretches && no_auto_hmargin {
                            cur = Some(pid);
                            continue;
                        }
                        break;
                    }
                    let grow = s.flex_grow.unwrap_or(0.0);
                    let shrink = s.flex_shrink.unwrap_or(1.0);
                    if matches!(s.flex_basis, Some(Length::Px(_))) && grow == 0.0 && shrink == 0.0 {
                        res = true;
                        break;
                    }
                    if grow > 0.0
                        || matches!(
                            s.flex_basis,
                            Some(Length::Px(_) | Length::Percent(_) | Length::Calc { .. })
                        )
                    {
                        cur = Some(pid);
                        continue;
                    }
                    break;
                }
                Some(CssDisplay::Grid) => {
                    if let Some(cols) = ps.grid_template_columns.as_deref()
                        && !cols.is_empty()
                    {
                        if cols.iter().all(is_fixed_px_track) {
                            res = true;
                            break;
                        }
                        cur = Some(pid);
                        continue;
                    }
                    if ps
                        .grid_cols_specified
                        .as_deref()
                        .is_some_and(|g| !g.trim().is_empty())
                    {
                        cur = Some(pid);
                        continue;
                    }
                    break;
                }
                _ => {}
            }
        }
        cur = parent;
    }
    if let (Some(pid), Some(c)) = (first_parent, cache) {
        c.insert(pid, res);
    }
    res
}

/// CSS 2.1 §10.5, CSS Sizing 4 §5.2, CSS Flexbox §9.8 & CSS Grid §11: a
/// percentage height resolves when the containing block has a definite block
/// size.
pub(crate) fn cb_height_definite<S: StyleLookup>(tree: &DomTree, styles: &S, id: NodeId) -> bool {
    let view = tree.read_view();
    cb_height_definite_view(&view, styles, id, None, None)
}

pub(crate) fn cb_height_definite_view<S: StyleLookup>(
    view: &DomReadView<'_>,
    styles: &S,
    id: NodeId,
    h_cache: Option<&mut FxHashMap<NodeId, bool>>,
    mut w_cache: Option<&mut FxHashMap<NodeId, bool>>,
) -> bool {
    let first_parent = view.get(id).and_then(|n| n.parent);
    if let (Some(pid), Some(c)) = (first_parent, h_cache.as_deref())
        && let Some(&hit) = c.get(&pid)
    {
        return hit;
    }
    let mut cur = first_parent;
    let mut res = false;
    while let Some(nid) = cur {
        let parent = view.get(nid).and_then(|n| n.parent);
        if parent.is_none() {
            res = true;
            break;
        }
        let Some(s) = styles.get_style(&nid) else {
            break;
        };
        let abspos = matches!(
            s.position,
            Some(PositionMode::Absolute | PositionMode::Fixed)
        );
        match s.height {
            Some(Length::Px(_)) => {
                res = true;
                break;
            }
            Some(Length::Percent(_)) | Some(Length::Calc { .. }) => {
                if abspos {
                    res = true;
                    break;
                }
                cur = parent;
                continue;
            }
            _ => {}
        }
        if abspos
            && s.top.is_some_and(|l| !matches!(l, Length::Auto))
            && s.bottom.is_some_and(|l| !matches!(l, Length::Auto))
        {
            res = true;
            break;
        }
        if s.aspect_ratio.is_some_and(|ar| ar.is_finite() && ar > 0.0)
            && (matches!(s.width, Some(Length::Px(_)))
                || (matches!(s.width, Some(Length::Percent(_) | Length::Calc { .. }))
                    && cb_width_definite_view(view, styles, nid, w_cache.as_deref_mut())))
        {
            res = true;
            break;
        }
        if !abspos
            && let Some(pid) = parent
            && let Some(ps) = styles.get_style(&pid)
        {
            match ps.display {
                Some(CssDisplay::Flex) => {
                    let col = matches!(
                        ps.flex_direction,
                        Some(CssFlexDirection::Column | CssFlexDirection::ColumnReverse)
                    );
                    if col {
                        let grow = s.flex_grow.unwrap_or(0.0);
                        let shrink = s.flex_shrink.unwrap_or(1.0);
                        if matches!(s.flex_basis, Some(Length::Px(_)))
                            && grow == 0.0
                            && shrink == 0.0
                        {
                            res = true;
                            break;
                        }
                        if grow > 0.0
                            || matches!(
                                s.flex_basis,
                                Some(Length::Px(_) | Length::Percent(_) | Length::Calc { .. })
                            )
                        {
                            cur = Some(pid);
                            continue;
                        }
                    } else {
                        let single_line = ps.flex_wrap != Some(FlexWrapMode::Wrap);
                        let stretches = matches!(s.align_self, Some(AlignMode::Stretch))
                            || (s.align_self.is_none()
                                && matches!(ps.align_items, None | Some(AlignMode::Stretch)));
                        let no_auto_vmargin = !matches!(s.margin.top, Some(Length::Auto))
                            && !matches!(s.margin.bottom, Some(Length::Auto));
                        if single_line && stretches && no_auto_vmargin {
                            cur = Some(pid);
                            continue;
                        }
                    }
                }
                Some(CssDisplay::Grid) => {
                    let stretches = matches!(s.align_self, Some(AlignMode::Stretch))
                        || (s.align_self.is_none()
                            && matches!(ps.align_items, None | Some(AlignMode::Stretch)));
                    if stretches {
                        if let Some(rows) = ps.grid_template_rows.as_deref()
                            && !rows.is_empty()
                        {
                            if rows.iter().all(is_fixed_px_track) {
                                res = true;
                                break;
                            }
                            if rows.iter().any(is_definite_or_fr_track) {
                                cur = Some(pid);
                                continue;
                            }
                        } else if auto_rows_has_fixed_px(ps.grid_auto_rows_specified.as_deref()) {
                            res = true;
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
        break;
    }
    if let (Some(pid), Some(c)) = (first_parent, h_cache) {
        c.insert(pid, res);
    }
    res
}

/// Whether `height: <percent>` on element `id` resolves, or folds to `auto`
/// per CSS 2.1 §10.5.
pub(crate) fn pct_height_resolves<S: StyleLookup>(tree: &DomTree, styles: &S, id: NodeId) -> bool {
    let view = tree.read_view();
    pct_height_resolves_view(&view, styles, id, None)
}

pub(crate) fn pct_height_resolves_view<S: StyleLookup>(
    view: &DomReadView<'_>,
    styles: &S,
    id: NodeId,
    cache: Option<&mut crate::element_build::TaffyStyleCache>,
) -> bool {
    let Some(s) = styles.get_style(&id) else {
        return false;
    };
    if !matches!(
        s.height,
        Some(diting_css::Length::Percent(_) | diting_css::Length::Calc { .. })
    ) {
        return false;
    }
    if matches!(
        s.position,
        Some(PositionMode::Absolute | PositionMode::Fixed)
    ) {
        return true;
    }
    match cache {
        Some(sc) => cb_height_definite_view(
            view,
            styles,
            id,
            Some(&mut sc.cb_height_cache),
            Some(&mut sc.cb_width_cache),
        ),
        None => cb_height_definite_view(view, styles, id, None, None),
    }
}
