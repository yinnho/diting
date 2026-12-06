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

/// #242: the inline size of `nid`'s containing block, per CSS box rules:
/// in-flow boxes (static/relative/sticky) measure the DOM parent's content
/// box; absolutely positioned boxes measure the nearest positioned
/// ancestor's padding box; fixed boxes measure the initial containing
/// block (the html element's border box tracks the viewport). Ancestor
/// percentage insets resolve recursively (depth-capped; keyword/em insets
/// count 0 — em would need font metrics). `None` when geometry is missing
/// or the chain runs out — callers keep the declared spelling then.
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
        Some(PositionMode::Fixed) => icb_inline(dom, rects, nid),
        Some(PositionMode::Absolute) => {
            let mut cur = dom.with_node(nid, |n| n.parent).flatten();
            while let Some(p) = cur {
                if let Some(st) = styles.get(&p) {
                    if matches!(
                        st.position,
                        Some(PositionMode::Relative)
                            | Some(PositionMode::Absolute)
                            | Some(PositionMode::Fixed)
                            | Some(PositionMode::Sticky)
                    ) {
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
            let p = dom.with_node(nid, |n| n.parent).flatten()?;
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
    let p = dom.with_node(nid, |n| n.parent).flatten()?;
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

/// Static (and the no-geometry fallback): the specified value. A percentage
/// stays a percentage — it does not resolve against a box. Unset is `auto`.
#[cfg(feature = "screenshot")]
fn spell_specified(l: &Option<diting_css::Length>) -> String {
    use diting_css::Length;
    match l {
        None | Some(Length::Auto) => "auto".to_string(),
        Some(Length::Px(v)) => px_spell(*v),
        Some(Length::Percent(p)) => format!("{}%", format_number(*p)),
        Some(Length::Calc { percent, px }) => format!(
            "calc({}% + {}px)",
            format_number(*percent),
            format_number(*px)
        ),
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
            let specified = |l: &Option<diting_css::Length>, basis: f32, fallback: f32| match l {
                None | Some(diting_css::Length::Auto) => fallback,
                Some(v) => len_against(v, basis),
            };
            let left_fallback = p.border[0] - margin(&s.margin.left) - p.cb[0];
            let top_fallback = p.border[1] - margin(&s.margin.top) - p.cb[1];
            let right_fallback =
                p.cb[0] + p.cb[2] - (p.border[0] + p.border[2]) - margin(&s.margin.right);
            let bottom_fallback =
                p.cb[1] + p.cb[3] - (p.border[1] + p.border[3]) - margin(&s.margin.bottom);
            (
                px_spell(specified(&s.left, cb_w, left_fallback)),
                px_spell(specified(&s.top, cb_h, top_fallback)),
                px_spell(specified(&s.right, cb_w, right_fallback)),
                px_spell(specified(&s.bottom, cb_h, bottom_fallback)),
            )
        }
    }
}

/// Padding box of the containing block for an absolute or fixed element.
/// `None` for every other position (those insets do not use the box).
#[cfg(feature = "screenshot")]
pub(crate) fn cb_pad_box(
    dom: &DomTree,
    rects: &std::collections::HashMap<NodeId, [f32; 4]>,
    styles: &std::collections::HashMap<NodeId, diting_css::ComputedStyle>,
    nid: NodeId,
    viewport: (f32, f32),
) -> Option<[f32; 4]> {
    use diting_css::PositionMode;
    // The initial containing block is the viewport, not the html content
    // box — html's height shrinks to its content, and Chrome's abs/fixed
    // bottom is measured against the viewport.
    let icb = [0.0, 0.0, viewport.0, viewport.1];
    let own = styles.get(&nid)?;
    match own.position {
        Some(PositionMode::Fixed) => Some(icb),
        Some(PositionMode::Absolute) => {
            let mut cur = dom.with_node(nid, |n| n.parent).flatten();
            while let Some(p) = cur {
                if let Some(st) = styles.get(&p) {
                    if matches!(
                        st.position,
                        Some(PositionMode::Relative)
                            | Some(PositionMode::Absolute)
                            | Some(PositionMode::Fixed)
                            | Some(PositionMode::Sticky)
                    ) {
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
                        return Some([
                            rect[0] + bl,
                            rect[1] + bt,
                            rect[2] - bl - br,
                            rect[3] - bt - bb,
                        ]);
                    }
                }
                cur = dom.with_node(p, |n| n.parent).flatten();
            }
            Some(icb)
        }
        _ => None,
    }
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
        Some(Length::Calc { percent, px }) => {
            format!(
                "calc({}% + {}px)",
                format_number(*percent),
                format_number(*px)
            )
        }
        Some(Length::Auto) => "auto".to_string(),
        Some(Length::MinContent | Length::MaxContent | Length::FitContent) => "0px".to_string(),
    }
}
