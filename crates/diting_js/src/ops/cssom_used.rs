//! Used-geometry helpers for `getComputedStyle` (containing-block resolution,
//! inset sides, and `transform-origin` pixel folding). Split from
//! `cssom_value.rs` to keep modules well below the 1,500-line ceiling.

#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeId};

#[cfg(feature = "screenshot")]
use super::cssom_value::format_number;

/// The initial containing block's inline size: html spans the viewport, so
/// take the topmost ancestor that laid out (skips #document, which has no
/// rect).
#[cfg(feature = "screenshot")]
pub(super) fn icb_inline(
    dom: &DomTree,
    rects: &std::collections::HashMap<NodeId, [f32; 4]>,
    nid: NodeId,
) -> Option<f32> {
    let mut cur = dom.with_node(nid, |n| n.parent).flatten();
    let mut html = None;
    while let Some(p) = cur {
        if rects.contains_key(&p) {
            html = Some(p);
        }
        cur = dom.with_node(p, |n| n.parent).flatten();
    }
    Some(rects.get(&html?)?[2])
}

/// CSS Transforms / Filter Effects / Backdrop Filter: an ancestor establishing
/// a containing block for BOTH `position: absolute` and `position: fixed`.
#[cfg(feature = "screenshot")]
fn is_fixed_cb_ancestor(st: &diting_css::ComputedStyle) -> bool {
    st.creates_fixed_containing_block()
}

/// True when `st` is a non-replaced inline or `display: contents` box that
/// cannot act as the containing block for an in-flow block descendant.
#[cfg(feature = "screenshot")]
fn is_non_block_container(dom: &DomTree, nid: NodeId, st: &diting_css::ComputedStyle) -> bool {
    if st.display_contents {
        return true;
    }
    if st.display == Some(diting_css::Display::Inline)
        && !st.display_inline_flex
        && !st.display_inline_grid
        && !st.display_inline_table
    {
        let replaced = dom
            .with_node(nid, |n| {
                n.as_element()
                    .is_some_and(|e| is_replaced_tag(Some(e.local.as_str())))
            })
            .unwrap_or(false);
        return !replaced;
    }
    false
}

/// Walk up from `nid` to its nearest block-container ancestor (skipping
/// `display: contents` and non-replaced `display: inline` boxes like `<span>`
/// in an IB-split).
#[cfg(feature = "screenshot")]
fn block_container_parent(
    dom: &DomTree,
    styles: &std::collections::HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
) -> Option<NodeId> {
    let mut cur = dom.with_node(nid, |n| n.parent).flatten();
    while let Some(p) = cur {
        if let Some(st) = styles.get(&p) {
            if !is_non_block_container(dom, p, st) {
                return Some(p);
            }
        }
        cur = dom.with_node(p, |n| n.parent).flatten();
    }
    dom.with_node(nid, |n| n.parent).flatten()
}

/// #242: the inline size of `nid`'s containing block, per CSS box rules:
/// in-flow boxes (static/relative/sticky) measure the nearest block-container
/// ancestor's content box; absolutely positioned boxes measure the nearest
/// positioned or transform/filter/perspective ancestor's padding box; fixed
/// boxes measure the nearest transform/filter/perspective ancestor's padding
/// box, or the initial containing block.
#[cfg(feature = "screenshot")]
pub(crate) fn cb_inline_for(
    dom: &DomTree,
    rects: &std::collections::HashMap<NodeId, [f32; 4]>,
    styles: &std::collections::HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    depth: u8,
) -> Option<f32> {
    use diting_css::PositionMode;
    if depth == 0 {
        return None;
    }
    let own = styles.get(&nid)?;
    match own.position {
        Some(PositionMode::Fixed) => {
            let mut cur = dom.with_node(nid, |n| n.parent).flatten();
            while let Some(p) = cur {
                if let Some(st) = styles.get(&p) {
                    if is_fixed_cb_ancestor(st) {
                        let w = rects.get(&p)?[2];
                        let border_lr = if st.border_style.is_some() {
                            used_px(&st.border_width.left) + used_px(&st.border_width.right)
                        } else {
                            0.0
                        };
                        return Some(w - border_lr);
                    }
                }
                cur = dom.with_node(p, |n| n.parent).flatten();
            }
            icb_inline(dom, rects, nid)
        }
        Some(PositionMode::Absolute) => {
            let mut cur = dom.with_node(nid, |n| n.parent).flatten();
            while let Some(p) = cur {
                if let Some(st) = styles.get(&p) {
                    if is_fixed_cb_ancestor(st)
                        || matches!(
                            st.position,
                            Some(PositionMode::Relative)
                                | Some(PositionMode::Absolute)
                                | Some(PositionMode::Fixed)
                                | Some(PositionMode::Sticky)
                        )
                    {
                        // Padding box: subtract the border, keep the padding.
                        let w = rects.get(&p)?[2];
                        let border_lr = if st.border_style.is_some() {
                            used_px(&st.border_width.left) + used_px(&st.border_width.right)
                        } else {
                            0.0
                        };
                        return Some(w - border_lr);
                    }
                }
                cur = dom.with_node(p, |n| n.parent).flatten();
            }
            // No positioned ancestor: the ICB, same as fixed.
            icb_inline(dom, rects, nid)
        }
        _ => {
            let p = block_container_parent(dom, styles, nid)?;
            content_inline_for(dom, rects, styles, p, depth)
        }
    }
}

/// The content-box inline size of `nid` (border box minus border minus
/// padding, percentage insets resolved against nid's own containing block).
#[cfg(feature = "screenshot")]
pub(super) fn content_inline_for(
    dom: &DomTree,
    rects: &std::collections::HashMap<NodeId, [f32; 4]>,
    styles: &std::collections::HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    depth: u8,
) -> Option<f32> {
    let st = styles.get(&nid)?;
    let w = rects.get(&nid)?[2];
    let border_lr = if st.border_style.is_some() {
        used_px(&st.border_width.left) + used_px(&st.border_width.right)
    } else {
        0.0
    };
    // nid's own percentage padding resolves against ITS containing block;
    // at the top of the tree that CB is the ICB ≈ the element's own width
    // (html spans the viewport), so the recursion's None collapses to w.
    let cb = cb_inline_for(dom, rects, styles, nid, depth - 1).unwrap_or(w);
    let side = |l: &Option<diting_css::Length>| match l {
        Some(diting_css::Length::Px(v)) => *v,
        Some(diting_css::Length::Percent(p)) => p * cb / 100.0,
        Some(diting_css::Length::Calc { percent, px }) => percent * cb / 100.0 + px,
        _ => 0.0,
    };
    Some(w - border_lr - side(&st.padding.left) - side(&st.padding.right))
}

/// Content-box block size of `nid`'s parent: the containing block height
/// for a relative element's top/bottom percentages. Padding percentages
/// resolve against the parent's inline containing block, same as CSS.
#[cfg(feature = "screenshot")]
pub(crate) fn content_block_for(
    dom: &DomTree,
    rects: &std::collections::HashMap<NodeId, [f32; 4]>,
    styles: &std::collections::HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    depth: u8,
) -> Option<f32> {
    use diting_css::Length;
    let p = block_container_parent(dom, styles, nid)?;
    let st = styles.get(&p)?;
    let h = rects.get(&p)?[3];
    let border_tb = if st.border_style.is_some() {
        used_px(&st.border_width.top) + used_px(&st.border_width.bottom)
    } else {
        0.0
    };
    let cb_w = cb_inline_for(dom, rects, styles, p, depth).unwrap_or(rects.get(&p)?[2]);
    let side = |l: &Option<Length>| match l {
        Some(Length::Px(v)) => *v,
        Some(Length::Percent(pct)) => pct * cb_w / 100.0,
        Some(Length::Calc { percent, px }) => percent * cb_w / 100.0 + px,
        _ => 0.0,
    };
    Some((h - border_tb - side(&st.padding.top) - side(&st.padding.bottom)).max(0.0))
}

/// Laid-out border box plus the containing block's padding box, both in
/// the same coordinate space. Absolute and fixed insets are the distance
/// between those edges.
#[cfg(feature = "screenshot")]
pub(crate) struct PlacedBox {
    pub border: [f32; 4],
    pub cb: [f32; 4],
    /// When the containing block's horizontal start edge is physical right
    /// (`horizontal-tb` + `rtl`, or `vertical-rl` / `sideways-rl`), distance
    /// from the CB's right padding edge to the element's static position.
    pub static_from_right: Option<f32>,
    /// When the containing block's vertical start edge is physical bottom
    /// (`vertical-*` + `rtl`, or `sideways-lr` + `ltr`), distance from the
    /// CB's bottom padding edge to the element's static position.
    pub static_from_bottom: Option<f32>,
    /// True when the containing block is an explicit grid area (auto static
    /// positions start at the grid area's start edge).
    pub is_grid_area: bool,
}

#[cfg(feature = "screenshot")]
impl PlacedBox {
    pub(crate) fn scale(&self, inv_z: f32) -> Self {
        Self {
            border: [
                self.border[0] * inv_z,
                self.border[1] * inv_z,
                self.border[2] * inv_z,
                self.border[3] * inv_z,
            ],
            cb: [
                self.cb[0] * inv_z,
                self.cb[1] * inv_z,
                self.cb[2] * inv_z,
                self.cb[3] * inv_z,
            ],
            static_from_right: self.static_from_right.map(|v| v * inv_z),
            static_from_bottom: self.static_from_bottom.map(|v| v * inv_z),
            is_grid_area: self.is_grid_area,
        }
    }
}

/// Used `transform-origin` and the four insets. `transform_origin` is `Some`
/// only with a border box. Percentages resolve against that box; a zero z
/// is omitted.
#[cfg(feature = "screenshot")]
pub(crate) struct UsedGeometry {
    pub transform_origin: Option<String>,
    pub left: String,
    pub top: String,
    pub right: String,
    pub bottom: String,
}

#[cfg(feature = "screenshot")]
pub(crate) fn used_geometry(
    s: &diting_css::ComputedStyle,
    cb_inline: Option<f32>,
    cb_block: Option<f32>,
    origin_box: Option<(f32, f32)>,
    placed: Option<&PlacedBox>,
    sticky_port: (f32, f32),
) -> UsedGeometry {
    use diting_css::Length;
    let transform_origin = origin_box.map(|(w, h)| {
        let (x, y, z) = s.transform_origin.unwrap_or((
            Length::Percent(50.0),
            Length::Percent(50.0),
            Length::Px(0.0),
        ));
        let px = |l: &Length, basis: f32| match l {
            Length::Px(v) => *v,
            Length::Percent(p) => p / 100.0 * basis,
            Length::Calc { percent, px } => percent / 100.0 * basis + px,
            _ => basis / 2.0,
        };
        diting_css::append_origin_z(
            format!(
                "{}px {}px",
                format_number(px(&x, w)),
                format_number(px(&y, h))
            ),
            &z,
        )
    });
    let (left, top, right, bottom) = inset_sides(s, cb_inline, cb_block, placed, sticky_port);
    UsedGeometry {
        transform_origin,
        left,
        top,
        right,
        bottom,
    }
}

#[cfg(feature = "screenshot")]
fn len_against(l: &diting_css::Length, basis: f32) -> f32 {
    use diting_css::Length;
    match l {
        Length::Px(v) => *v,
        Length::Percent(p) => p / 100.0 * basis,
        Length::Calc { percent, px } => percent / 100.0 * basis + px,
        _ => 0.0,
    }
}

#[cfg(feature = "screenshot")]
fn px_spell(v: f32) -> String {
    format!("{}px", format_number(v))
}

#[cfg(feature = "screenshot")]
pub(crate) fn format_calc_pct_px(percent: f32, px: f32) -> String {
    if px < 0.0 {
        format!(
            "calc({}% - {}px)",
            format_number(percent),
            format_number(-px)
        )
    } else {
        format!(
            "calc({}% + {}px)",
            format_number(percent),
            format_number(px)
        )
    }
}

/// Static (and the no-geometry fallback): the specified value. A percentage
/// stays a percentage — it does not resolve against a box. Unset is `auto`.
#[cfg(feature = "screenshot")]
fn spell_specified(l: &Option<diting_css::Length>) -> String {
    use diting_css::Length;
    match l {
        None | Some(Length::Auto) => "auto".to_string(),
        Some(Length::Px(v)) => px_spell(*v),
        Some(Length::Percent(p)) => format!("{}%", format_number(*p)),
        Some(Length::Calc { percent, px }) => format_calc_pct_px(*percent, *px),
        Some(Length::MinContent | Length::MaxContent | Length::FitContent) => "auto".to_string(),
    }
}

/// One axis of a relative element. Both auto → 0px. One auto → the negation
/// of the other side's used px. Both specified → each used px (Chrome keeps
/// both; it does not drop the overconstrained side).
#[cfg(feature = "screenshot")]
fn relative_axis(
    start: &Option<diting_css::Length>,
    end: &Option<diting_css::Length>,
    basis: f32,
) -> (String, String) {
    let used = |l: &diting_css::Length| len_against(l, basis);
    match (start, end) {
        (None, None) => (px_spell(0.0), px_spell(0.0)),
        (Some(a), None) => {
            let u = used(a);
            (px_spell(u), px_spell(-u))
        }
        (None, Some(b)) => {
            let u = used(b);
            (px_spell(-u), px_spell(u))
        }
        (Some(a), Some(b)) => (px_spell(used(a)), px_spell(used(b))),
    }
}

#[cfg(feature = "screenshot")]
fn inset_sides(
    s: &diting_css::ComputedStyle,
    cb_inline: Option<f32>,
    cb_block: Option<f32>,
    placed: Option<&PlacedBox>,
    sticky_port: (f32, f32),
) -> (String, String, String, String) {
    use diting_css::PositionMode;
    match s.position {
        None | Some(PositionMode::Static) => (
            spell_specified(&s.left),
            spell_specified(&s.top),
            spell_specified(&s.right),
            spell_specified(&s.bottom),
        ),
        // Scrollport content box: width for left/right, height for top/bottom.
        Some(PositionMode::Sticky) => {
            let (pw, ph) = sticky_port;
            let one = |l: &Option<diting_css::Length>, basis: f32| match l {
                None => "auto".to_string(),
                Some(v) => px_spell(len_against(v, basis)),
            };
            (
                one(&s.left, pw),
                one(&s.top, ph),
                one(&s.right, pw),
                one(&s.bottom, ph),
            )
        }
        Some(PositionMode::Relative) => {
            // Percentages: inline size for left/right, the parent's content
            // block size for top/bottom (Chrome uses the laid-out height
            // even when that height is auto).
            let (left, right) = relative_axis(&s.left, &s.right, cb_inline.unwrap_or(0.0));
            let (top, bottom) = relative_axis(&s.top, &s.bottom, cb_block.unwrap_or(0.0));
            (left, top, right, bottom)
        }
        Some(PositionMode::Absolute | PositionMode::Fixed) => {
            let Some(p) = placed else {
                return (
                    spell_specified(&s.left),
                    spell_specified(&s.top),
                    spell_specified(&s.right),
                    spell_specified(&s.bottom),
                );
            };
            let cb_w = p.cb[2];
            let cb_h = p.cb[3];
            let margin = |l: &Option<diting_css::Length>| {
                l.as_ref().map(|v| len_against(v, cb_w)).unwrap_or(0.0)
            };
            let ml = margin(&s.margin.left);
            let mr = margin(&s.margin.right);
            let mt = margin(&s.margin.top);
            let mb = margin(&s.margin.bottom);
            let resolve_axis = |start_l: &Option<diting_css::Length>,
                                end_l: &Option<diting_css::Length>,
                                basis: f32,
                                m_start: f32,
                                m_end: f32,
                                box_pos: f32,
                                box_size: f32,
                                cb_pos: f32,
                                static_from_end: Option<f32>|
             -> (f32, f32) {
                let s_auto = matches!(start_l, None | Some(diting_css::Length::Auto));
                let e_auto = matches!(end_l, None | Some(diting_css::Length::Auto));
                match (s_auto, e_auto) {
                    (false, false) => (
                        len_against(start_l.as_ref().unwrap(), basis),
                        len_against(end_l.as_ref().unwrap(), basis),
                    ),
                    (false, true) => {
                        let s_val = len_against(start_l.as_ref().unwrap(), basis);
                        (s_val, basis - s_val - m_start - box_size - m_end)
                    }
                    (true, false) => {
                        let e_val = len_against(end_l.as_ref().unwrap(), basis);
                        (basis - e_val - m_start - box_size - m_end, e_val)
                    }
                    (true, true) => {
                        if let Some(sfe) = static_from_end {
                            (basis - sfe - m_start - box_size - m_end, sfe)
                        } else if p.is_grid_area {
                            (0.0, basis - m_start - box_size - m_end)
                        } else {
                            (
                                box_pos - m_start - cb_pos,
                                cb_pos + basis - (box_pos + box_size) - m_end,
                            )
                        }
                    }
                }
            };
            let (left_val, right_val) = resolve_axis(
                &s.left,
                &s.right,
                cb_w,
                ml,
                mr,
                p.border[0],
                p.border[2],
                p.cb[0],
                p.static_from_right,
            );
            let (top_val, bottom_val) = resolve_axis(
                &s.top,
                &s.bottom,
                cb_h,
                mt,
                mb,
                p.border[1],
                p.border[3],
                p.cb[1],
                p.static_from_bottom,
            );
            (
                px_spell(left_val),
                px_spell(top_val),
                px_spell(right_val),
                px_spell(bottom_val),
            )
        }
    }
}

#[cfg(feature = "screenshot")]
fn find_cb_node_and_box(
    dom: &DomTree,
    rects: &std::collections::HashMap<NodeId, [f32; 4]>,
    styles: &std::collections::HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    viewport: (f32, f32),
) -> Option<(Option<NodeId>, [f32; 4], bool)> {
    use diting_css::{Display, PositionMode};
    let icb = [0.0, 0.0, viewport.0, viewport.1];
    let own = styles.get(&nid)?;
    let pad_of = |p: NodeId, st: &diting_css::ComputedStyle| -> Option<[f32; 4]> {
        let rect = rects.get(&p)?;
        let (bl, br, bt, bb) = if st.border_style.is_some() {
            (
                used_px(&st.border_width.left),
                used_px(&st.border_width.right),
                used_px(&st.border_width.top),
                used_px(&st.border_width.bottom),
            )
        } else {
            (0.0, 0.0, 0.0, 0.0)
        };
        Some([
            rect[0] + bl,
            rect[1] + bt,
            rect[2] - bl - br,
            rect[3] - bt - bb,
        ])
    };
    let cb_node = match own.position {
        Some(PositionMode::Fixed) => {
            let mut cur = dom.with_node(nid, |n| n.parent).flatten();
            let mut found = None;
            while let Some(p) = cur {
                if styles.get(&p).is_some_and(is_fixed_cb_ancestor) {
                    found = Some(p);
                    break;
                }
                cur = dom.with_node(p, |n| n.parent).flatten();
            }
            found
        }
        Some(PositionMode::Absolute) => {
            let mut cur = dom.with_node(nid, |n| n.parent).flatten();
            let mut found = None;
            while let Some(p) = cur {
                if let Some(st) = styles.get(&p) {
                    if is_fixed_cb_ancestor(st)
                        || matches!(
                            st.position,
                            Some(PositionMode::Relative)
                                | Some(PositionMode::Absolute)
                                | Some(PositionMode::Fixed)
                                | Some(PositionMode::Sticky)
                        )
                    {
                        found = Some(p);
                        break;
                    }
                }
                cur = dom.with_node(p, |n| n.parent).flatten();
            }
            found
        }
        _ => return None,
    };
    let Some(p) = cb_node else {
        return Some((None, icb, false));
    };
    let st = styles.get(&p)?;
    let pad = pad_of(p, st)?;
    if st.display == Some(Display::Grid)
        && dom.with_node(nid, |n| n.parent).flatten() == Some(p)
        && (own.grid_column_start.is_some()
            || own.grid_column_end.is_some()
            || own.grid_row_start.is_some()
            || own.grid_row_end.is_some())
    {
        return Some((
            Some(p),
            super::cssom_grid_cb::resolve_grid_area_cb(st, own, pad),
            true,
        ));
    }
    Some((Some(p), pad, false))
}

#[cfg(feature = "screenshot")]
pub(crate) fn placed_box_for(
    dom: &DomTree,
    rects: &std::collections::HashMap<NodeId, [f32; 4]>,
    styles: &std::collections::HashMap<NodeId, diting_css::ComputedStyle>,
    local_geom: &LocalGeomMap,
    nid: NodeId,
    viewport: (f32, f32),
) -> Option<PlacedBox> {
    let border = local_geom.get(&nid).map(|(b, _)| *b)?;
    let (cb_node, cb, is_grid_area) = find_cb_node_and_box(dom, rects, styles, nid, viewport)?;
    let (mut static_from_right, mut static_from_bottom) = (None, None);
    if let Some(cb_id) = cb_node {
        if let Some(cb_st) = styles.get(&cb_id) {
            let (x_rev, y_rev) = super::cssom_grid_cb::cb_writing_starts_reversed(cb_st);
            if is_grid_area {
                if x_rev {
                    static_from_right = Some(0.0);
                }
                if y_rev {
                    static_from_bottom = Some(0.0);
                }
            } else if (x_rev || y_rev) && cb_st.display != Some(diting_css::Display::Inline) {
                let mut sum_r = used_px(&cb_st.padding.right);
                let mut sum_b = used_px(&cb_st.padding.bottom);
                let mut cur = dom.with_node(nid, |n| n.parent).flatten();
                while let Some(a) = cur {
                    if a == cb_id {
                        break;
                    }
                    if let Some(ast) = styles.get(&a) {
                        let br = if ast.border_style.is_some() {
                            used_px(&ast.border_width.right)
                        } else {
                            0.0
                        };
                        let bb = if ast.border_style.is_some() {
                            used_px(&ast.border_width.bottom)
                        } else {
                            0.0
                        };
                        sum_r += used_px(&ast.margin.right) + br + used_px(&ast.padding.right);
                        sum_b += used_px(&ast.margin.bottom) + bb + used_px(&ast.padding.bottom);
                    }
                    cur = dom.with_node(a, |n| n.parent).flatten();
                }
                if x_rev {
                    static_from_right = Some(sum_r);
                }
                if y_rev {
                    static_from_bottom = Some(sum_b);
                }
            }
        }
    }
    Some(PlacedBox {
        border,
        cb,
        static_from_right,
        static_from_bottom,
        is_grid_area,
    })
}

/// Px value of a border side (borders cannot be percentages; keywords are
/// width keywords that never reach a border arm — 0 for both).
#[cfg(feature = "screenshot")]
fn used_px(l: &Option<diting_css::Length>) -> f32 {
    match l {
        Some(diting_css::Length::Px(v)) => *v,
        _ => 0.0,
    }
}

#[cfg(feature = "screenshot")]
pub(super) fn side_css(l: &Option<diting_css::Length>) -> String {
    use diting_css::Length;
    match l {
        None => "0px".to_string(),
        Some(Length::Px(v)) => format!("{}px", format_number(*v)),
        Some(Length::Percent(p)) => format!("{}%", format_number(*p)),
        Some(Length::Calc { percent, px }) => format_calc_pct_px(*percent, *px),
        Some(Length::Auto) => "auto".to_string(),
        Some(Length::MinContent | Length::MaxContent | Length::FitContent) => "0px".to_string(),
    }
}

#[cfg(feature = "screenshot")]
pub(crate) fn is_replaced_tag(tag: Option<&str>) -> bool {
    matches!(
        tag.map(|t| t.to_ascii_lowercase()).as_deref(),
        Some(
            "img"
                | "video"
                | "canvas"
                | "svg"
                | "iframe"
                | "embed"
                | "object"
                | "input"
                | "select"
                | "textarea"
                | "button"
                | "meter"
                | "progress"
        )
    )
}

#[cfg(feature = "screenshot")]
pub(crate) struct ResolvedExtras {
    pub has_box: bool,
    pub auto_margins: [Option<f32>; 4],
}

#[cfg(feature = "screenshot")]
fn is_unrendered_option(
    dom: &DomTree,
    nid: NodeId,
    styles: &std::collections::HashMap<NodeId, diting_css::ComputedStyle>,
) -> bool {
    let is_opt = dom
        .with_node(nid, |n| {
            n.as_element()
                .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("option"))
        })
        .unwrap_or(false);
    if !is_opt {
        return false;
    }
    let mut cur = dom.with_node(nid, |n| n.parent).flatten();
    for _ in 0..8 {
        let Some(p) = cur else {
            break;
        };
        let sel_check = dom.with_node(p, |n| {
            let e = n.as_element()?;
            if !e.local.as_str().eq_ignore_ascii_case("select") {
                return None;
            }
            let is_listbox = n.get_attribute("multiple").is_some()
                || n.get_attribute("size")
                    .and_then(|v| v.trim().parse::<u32>().ok())
                    .is_some_and(|sz| sz > 1);
            Some(!is_listbox)
        });
        if let Some(Some(is_dropdown)) = sel_check {
            return is_dropdown && styles.get(&p).is_some();
        }
        cur = dom.with_node(p, |n| n.parent).flatten();
    }
    false
}

#[cfg(feature = "screenshot")]
pub(crate) fn compute_style_only_extras(
    dom: &DomTree,
    styles: &std::collections::HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    s: &diting_css::ComputedStyle,
    pseudo_kind: u8,
) -> ResolvedExtras {
    use diting_css::Display;
    if pseudo_kind != 0 {
        return ResolvedExtras {
            has_box: false,
            auto_margins: [None; 4],
        };
    }
    let mut has_box = s.display != Some(Display::None)
        && !s.display_contents
        && !is_unrendered_option(dom, nid, styles);
    if has_box {
        let mut cur = dom.with_node(nid, |n| n.parent).flatten();
        while let Some(p) = cur {
            if styles
                .get(&p)
                .is_some_and(|st| st.display == Some(Display::None))
            {
                has_box = false;
                break;
            }
            cur = dom.with_node(p, |n| n.parent).flatten();
        }
    }
    ResolvedExtras {
        has_box,
        auto_margins: [None; 4],
    }
}

#[cfg(feature = "screenshot")]
pub(crate) type LocalGeomMap = std::collections::HashMap<NodeId, ([f32; 4], [f32; 6])>;

/// Compute box generation flag and used `auto` margins (top, right, bottom, left)
/// for CSSOM resolved values (`min-width/min-height: auto`, non-replaced inline
/// `width`/`height`, and used `margin: auto`).
#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)] // Layout snapshot maps + element context passed directly on hot path
pub(crate) fn compute_resolved_extras(
    dom: &DomTree,
    rects: &std::collections::HashMap<NodeId, [f32; 4]>,
    styles: &std::collections::HashMap<NodeId, diting_css::ComputedStyle>,
    local_geom: &LocalGeomMap,
    nid: NodeId,
    s: &diting_css::ComputedStyle,
    pseudo_kind: u8,
    placed: Option<&PlacedBox>,
) -> ResolvedExtras {
    use diting_css::{Display, Length, PositionMode};
    if pseudo_kind != 0 {
        return ResolvedExtras {
            has_box: false,
            auto_margins: [None; 4],
        };
    }
    let mut has_box = s.display != Some(Display::None)
        && !s.display_contents
        && !is_unrendered_option(dom, nid, styles);
    if has_box {
        let mut cur = dom.with_node(nid, |n| n.parent).flatten();
        while let Some(p) = cur {
            if styles
                .get(&p)
                .is_some_and(|st| st.display == Some(Display::None))
            {
                has_box = false;
                break;
            }
            cur = dom.with_node(p, |n| n.parent).flatten();
        }
    }
    let mut auto_margins = [None; 4];
    let ml_auto = s.margin.left == Some(Length::Auto);
    let mr_auto = s.margin.right == Some(Length::Auto);
    let mt_auto = s.margin.top == Some(Length::Auto);
    let mb_auto = s.margin.bottom == Some(Length::Auto);
    if has_box && (ml_auto || mr_auto || mt_auto || mb_auto) {
        if let Some(p) = placed {
            let bw = p.border[2];
            let bh = p.border[3];
            let cb_w = p.cb[2];
            let cb_h = p.cb[3];
            let l_spec = s
                .left
                .as_ref()
                .filter(|v| !matches!(v, Length::Auto))
                .map(|v| len_against(v, cb_w));
            let r_spec = s
                .right
                .as_ref()
                .filter(|v| !matches!(v, Length::Auto))
                .map(|v| len_against(v, cb_w));
            if let (Some(lp), Some(rp)) = (l_spec, r_spec) {
                let avail = cb_w - lp - rp - bw;
                if ml_auto && mr_auto {
                    if avail >= 0.0 {
                        auto_margins[3] = Some(avail / 2.0);
                        auto_margins[1] = Some(avail / 2.0);
                    } else {
                        auto_margins[3] = Some(0.0);
                        auto_margins[1] = Some(avail);
                    }
                } else if ml_auto {
                    let mr = s
                        .margin
                        .right
                        .as_ref()
                        .map(|v| len_against(v, cb_w))
                        .unwrap_or(0.0);
                    auto_margins[3] = Some(avail - mr);
                } else if mr_auto {
                    let ml = s
                        .margin
                        .left
                        .as_ref()
                        .map(|v| len_against(v, cb_w))
                        .unwrap_or(0.0);
                    auto_margins[1] = Some(avail - ml);
                }
            } else {
                if ml_auto {
                    auto_margins[3] = Some(0.0);
                }
                if mr_auto {
                    auto_margins[1] = Some(0.0);
                }
            }
            let t_spec = s
                .top
                .as_ref()
                .filter(|v| !matches!(v, Length::Auto))
                .map(|v| len_against(v, cb_h));
            let b_spec = s
                .bottom
                .as_ref()
                .filter(|v| !matches!(v, Length::Auto))
                .map(|v| len_against(v, cb_h));
            if let (Some(tp), Some(bp)) = (t_spec, b_spec) {
                let avail = cb_h - tp - bp - bh;
                if mt_auto && mb_auto {
                    auto_margins[0] = Some(avail / 2.0);
                    auto_margins[2] = Some(avail / 2.0);
                } else if mt_auto {
                    let mb = s
                        .margin
                        .bottom
                        .as_ref()
                        .map(|v| len_against(v, cb_w))
                        .unwrap_or(0.0);
                    auto_margins[0] = Some(avail - mb);
                } else if mb_auto {
                    let mt = s
                        .margin
                        .top
                        .as_ref()
                        .map(|v| len_against(v, cb_w))
                        .unwrap_or(0.0);
                    auto_margins[2] = Some(avail - mt);
                }
            } else {
                if mt_auto {
                    auto_margins[0] = Some(0.0);
                }
                if mb_auto {
                    auto_margins[2] = Some(0.0);
                }
            }
        } else if !matches!(
            s.position,
            Some(PositionMode::Absolute | PositionMode::Fixed)
        ) && matches!(
            s.display,
            None | Some(Display::Block | Display::Flex | Display::Grid | Display::Table)
        ) {
            if let (Some((border, _)), Some(cb_w)) = (
                local_geom.get(&nid),
                cb_inline_for(dom, rects, styles, nid, 8),
            ) {
                let avail = cb_w - border[2];
                if ml_auto && mr_auto {
                    if avail >= 0.0 {
                        auto_margins[3] = Some(avail / 2.0);
                        auto_margins[1] = Some(avail / 2.0);
                    } else {
                        auto_margins[3] = Some(0.0);
                        auto_margins[1] = Some(avail);
                    }
                } else if ml_auto {
                    let mr = s
                        .margin
                        .right
                        .as_ref()
                        .map(|v| len_against(v, cb_w))
                        .unwrap_or(0.0);
                    auto_margins[3] = Some((avail - mr).max(0.0));
                } else if mr_auto {
                    let ml = s
                        .margin
                        .left
                        .as_ref()
                        .map(|v| len_against(v, cb_w))
                        .unwrap_or(0.0);
                    auto_margins[1] = Some(avail - ml);
                }
            }
            let parent_flex_cb_h = dom.with_node(nid, |n| n.parent).flatten().and_then(|p| {
                let ps = styles.get(&p)?;
                if !matches!(ps.display, Some(Display::Flex)) {
                    return None;
                }
                let pr = rects.get(&p)?;
                let b_tb = if ps.border_style.is_some() {
                    used_px(&ps.border_width.top) + used_px(&ps.border_width.bottom)
                } else {
                    0.0
                };
                let p_tb = used_px(&ps.padding.top) + used_px(&ps.padding.bottom);
                let u_tb = ps.used_scrollbar.map_or(0.0, |u| u.top + u.bottom);
                Some((pr[3] - b_tb - p_tb - u_tb).max(0.0))
            });
            if let (Some(cb_h), Some((border, _))) = (parent_flex_cb_h, local_geom.get(&nid)) {
                let avail_h = (cb_h - border[3]).max(0.0);
                if mt_auto && mb_auto {
                    auto_margins[0] = Some(avail_h / 2.0);
                    auto_margins[2] = Some(avail_h / 2.0);
                } else if mt_auto {
                    let mb = s
                        .margin
                        .bottom
                        .as_ref()
                        .map(|v| len_against(v, cb_h))
                        .unwrap_or(0.0);
                    auto_margins[0] = Some((avail_h - mb).max(0.0));
                } else if mb_auto {
                    let mt = s
                        .margin
                        .top
                        .as_ref()
                        .map(|v| len_against(v, cb_h))
                        .unwrap_or(0.0);
                    auto_margins[2] = Some((avail_h - mt).max(0.0));
                }
            } else {
                if mt_auto {
                    auto_margins[0] = Some(0.0);
                }
                if mb_auto {
                    auto_margins[2] = Some(0.0);
                }
            }
        }
    }
    ResolvedExtras {
        has_box,
        auto_margins,
    }
}

/// Apply resolved `min-width/min-height: auto`, used `auto` margins, and
/// computed `width`/`height` for boxless or non-replaced inline elements.
#[cfg(feature = "screenshot")]
pub(crate) fn host_content_box_for_pseudo(
    dom: &DomTree,
    rects: &std::collections::HashMap<NodeId, [f32; 4]>,
    styles: &std::collections::HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
) -> Option<(f32, f32)> {
    let mut cur = Some(nid);
    for _ in 0..32 {
        let id = cur?;
        let st = styles.get(&id)?;
        if st.display == Some(diting_css::Display::None) {
            return None;
        }
        if st.display_contents {
            cur = dom.with_node(id, |n| n.parent).flatten();
            continue;
        }
        let rect = rects.get(&id)?;
        let (bl, br, bt, bb) = if st.border_style.is_some() {
            (
                used_px(&st.border_width.left),
                used_px(&st.border_width.right),
                used_px(&st.border_width.top),
                used_px(&st.border_width.bottom),
            )
        } else {
            (0.0, 0.0, 0.0, 0.0)
        };
        let cb_w = (rect[2] - bl - br).max(0.0);
        let pl = st
            .padding
            .left
            .as_ref()
            .map(|v| len_against(v, cb_w))
            .unwrap_or(0.0);
        let pr = st
            .padding
            .right
            .as_ref()
            .map(|v| len_against(v, cb_w))
            .unwrap_or(0.0);
        let pt = st
            .padding
            .top
            .as_ref()
            .map(|v| len_against(v, cb_w))
            .unwrap_or(0.0);
        let pb = st
            .padding
            .bottom
            .as_ref()
            .map(|v| len_against(v, cb_w))
            .unwrap_or(0.0);
        return Some((
            (rect[2] - bl - br - pl - pr).max(0.0),
            (rect[3] - bt - bb - pt - pb).max(0.0),
        ));
    }
    None
}

#[cfg(feature = "screenshot")]
pub(crate) fn apply_resolved_extras_for_pseudo(
    out: &mut Vec<(String, String)>,
    target: &diting_css::ComputedStyle,
    tag: Option<&str>,
    extras: &ResolvedExtras,
    inv_z: f32,
    pseudo_kind: u8,
    pseudo_host_cb_uz: Option<(f32, f32)>,
) {
    if pseudo_kind == 0 {
        apply_resolved_extras(out, target, tag, extras, inv_z);
    } else {
        if let Some(w) = spell_pseudo_dim_with_cb(target, "width", pseudo_kind, pseudo_host_cb_uz) {
            out.push(("width".to_string(), w));
        }
        if let Some(h) = spell_pseudo_dim_with_cb(target, "height", pseudo_kind, pseudo_host_cb_uz)
        {
            out.push(("height".to_string(), h));
        }
    }
}

#[cfg(feature = "screenshot")]
pub(crate) fn apply_resolved_extras(
    out: &mut Vec<(String, String)>,
    target: &diting_css::ComputedStyle,
    tag: Option<&str>,
    extras: &ResolvedExtras,
    inv_z: f32,
) {
    use diting_css::{Display, Length};
    let preserves_min_auto =
        extras.has_box && (target.parent_blockifies || target.has_aspect_ratio_val);
    if preserves_min_auto {
        for (prop, field) in [
            ("min-width", &target.min_width),
            ("min-height", &target.min_height),
        ] {
            if field.is_none() {
                if let Some(slot) = out.iter_mut().find(|(k, _)| k == prop) {
                    slot.1 = "auto".to_string();
                }
            }
        }
    }
    for (idx, prop) in [
        (0, "margin-top"),
        (1, "margin-right"),
        (2, "margin-bottom"),
        (3, "margin-left"),
    ] {
        if let Some(px) = extras.auto_margins[idx] {
            let v = px_spell(px * inv_z);
            if let Some(slot) = out.iter_mut().find(|(k, _)| k == prop) {
                slot.1 = v;
            }
        }
    }
    let non_replaced_inline = target.display == Some(Display::Inline)
        && !target.display_contents
        && !target.display_inline_flex
        && !target.display_inline_grid
        && !target.display_inline_table
        && !is_replaced_tag(tag);
    if !extras.has_box || non_replaced_inline {
        let spell_dim = |l: &Option<Length>, expr: &Option<std::sync::Arc<str>>| -> String {
            if let Some(e) = expr.as_deref() {
                return e.to_string();
            }
            match l {
                None | Some(Length::Auto) => "auto".to_string(),
                Some(Length::Px(v)) => px_spell(*v),
                Some(Length::Percent(p)) => format!("{}%", format_number(*p)),
                Some(Length::Calc { percent, px }) => format_calc_pct_px(*percent, *px),
                Some(Length::MinContent) => "min-content".to_string(),
                Some(Length::MaxContent) => "max-content".to_string(),
                Some(Length::FitContent) => "fit-content".to_string(),
            }
        };
        out.push((
            "width".to_string(),
            spell_dim(&target.width, &target.width_expr),
        ));
        out.push(("height".to_string(), spell_dim(&target.height, &None)));
    }
}

#[cfg(feature = "screenshot")]
pub(crate) fn spell_pseudo_dim_with_cb(
    target: &diting_css::ComputedStyle,
    prop: &str,
    pseudo_kind: u8,
    host_cb_uz: Option<(f32, f32)>,
) -> Option<String> {
    use diting_css::{Display, Length};
    let (l, expr) = match prop {
        "width" => (&target.width, &target.width_expr),
        "height" => (&target.height, &None),
        _ => return None,
    };
    let generates_non_inline_box = matches!(pseudo_kind, 1 | 2)
        && target.content.is_some()
        && !target.display_contents
        && target.display != Some(Display::None)
        && target.display != Some(Display::Inline);
    if generates_non_inline_box {
        if let Some((cb_w, cb_h)) = host_cb_uz {
            let basis = if prop == "width" { cb_w } else { cb_h };
            match l {
                Some(Length::Percent(p)) => return Some(px_spell(*p / 100.0 * basis)),
                Some(Length::Calc { percent, px }) => {
                    return Some(px_spell(*percent / 100.0 * basis + *px));
                }
                _ => {}
            }
        }
    }
    if let Some(e) = expr.as_deref() {
        return Some(e.to_string());
    }
    Some(match l {
        None | Some(Length::Auto) => "auto".to_string(),
        Some(Length::Px(v)) => px_spell(*v),
        Some(Length::Percent(p)) => format!("{}%", format_number(*p)),
        Some(Length::Calc { percent, px }) => format_calc_pct_px(*percent, *px),
        Some(Length::MinContent) => "min-content".to_string(),
        Some(Length::MaxContent) => "max-content".to_string(),
        Some(Length::FitContent) => "fit-content".to_string(),
    })
}

/// Single-property fast-path counterpart to `apply_resolved_extras`:
/// returns `Some(resolved)` when `prop` is affected by resolved `min-*: auto`,
/// used `margin: auto`, or boxless / non-replaced inline `width`/`height`.
#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)] // Used-value resolver takes borrowed DOM, style, layout, and viewport context
pub(crate) fn resolve_single_extra_prop(
    dom: &DomTree,
    rects: Option<&std::collections::HashMap<NodeId, [f32; 4]>>,
    styles: Option<&std::collections::HashMap<NodeId, diting_css::ComputedStyle>>,
    local_geom: Option<&LocalGeomMap>,
    nid: NodeId,
    s: &diting_css::ComputedStyle,
    target: &diting_css::ComputedStyle,
    tag: Option<&str>,
    pseudo_kind: u8,
    vp: (f32, f32),
    inv_z: f32,
    prop: &str,
) -> Option<String> {
    use diting_css::{Display, Length, PositionMode};
    if pseudo_kind != 0 {
        let host_cb_uz = match (rects, styles) {
            (Some(r), Some(st)) if matches!(pseudo_kind, 1 | 2) => {
                host_content_box_for_pseudo(dom, r, st, nid).map(|(w, h)| (w * inv_z, h * inv_z))
            }
            _ => None,
        };
        return spell_pseudo_dim_with_cb(target, prop, pseudo_kind, host_cb_uz);
    }
    let extras = match (rects, styles, local_geom) {
        (Some(r), Some(st), Some(lg)) => {
            let placed = if matches!(
                s.position,
                Some(PositionMode::Absolute | PositionMode::Fixed)
            ) {
                placed_box_for(dom, r, st, lg, nid, vp)
            } else {
                None
            };
            compute_resolved_extras(dom, r, st, lg, nid, s, 0, placed.as_ref())
        }
        (_, Some(st), _) => compute_style_only_extras(dom, st, nid, s, 0),
        _ => ResolvedExtras {
            has_box: s.display != Some(Display::None) && !s.display_contents,
            auto_margins: [None; 4],
        },
    };
    match prop {
        "min-width" => {
            if target.min_width.is_none()
                && extras.has_box
                && (target.parent_blockifies || target.has_aspect_ratio_val)
            {
                return Some("auto".to_string());
            }
            None
        }
        "min-height" => {
            if target.min_height.is_none()
                && extras.has_box
                && (target.parent_blockifies || target.has_aspect_ratio_val)
            {
                return Some("auto".to_string());
            }
            None
        }
        "margin-top" => extras.auto_margins[0].map(|px| px_spell(px * inv_z)),
        "margin-right" => extras.auto_margins[1].map(|px| px_spell(px * inv_z)),
        "margin-bottom" => extras.auto_margins[2].map(|px| px_spell(px * inv_z)),
        "margin-left" => extras.auto_margins[3].map(|px| px_spell(px * inv_z)),
        "width" | "height" => {
            let non_replaced_inline = target.display == Some(Display::Inline)
                && !target.display_contents
                && !target.display_inline_flex
                && !target.display_inline_grid
                && !target.display_inline_table
                && !is_replaced_tag(tag);
            if !extras.has_box || non_replaced_inline {
                let (l, expr) = if prop == "width" {
                    (&target.width, &target.width_expr)
                } else {
                    (&target.height, &None)
                };
                if let Some(e) = expr.as_deref() {
                    return Some(e.to_string());
                }
                return Some(match l {
                    None | Some(Length::Auto) => "auto".to_string(),
                    Some(Length::Px(v)) => px_spell(*v),
                    Some(Length::Percent(p)) => format!("{}%", format_number(*p)),
                    Some(Length::Calc { percent, px }) => format_calc_pct_px(*percent, *px),
                    Some(Length::MinContent) => "min-content".to_string(),
                    Some(Length::MaxContent) => "max-content".to_string(),
                    Some(Length::FitContent) => "fit-content".to_string(),
                });
            }
            None
        }
        _ => None,
    }
}

/// True when `nid` (or an ancestor) has `display: none` or `display: contents`,
/// meaning no layout box is generated (percentages in margin/padding stay computed).
#[cfg(feature = "screenshot")]
pub(crate) fn element_has_box(
    dom: &DomTree,
    styles: Option<&std::collections::HashMap<NodeId, diting_css::ComputedStyle>>,
    nid: NodeId,
    s: &diting_css::ComputedStyle,
) -> bool {
    match styles {
        Some(st) => compute_style_only_extras(dom, st, nid, s, 0).has_box,
        None => s.display != Some(diting_css::Display::None) && !s.display_contents,
    }
}
