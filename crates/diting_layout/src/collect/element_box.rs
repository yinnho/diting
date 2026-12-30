//! Element-box paint pass, outside list-marker emitter, and stacking-band
//! child classifier for the `collect` walk.

use diting_css::{Display as CssDisplay, Overflow, PositionMode, WhiteSpace};
use diting_dom::tree::{DomTree, NodeId};

use super::box_paint::{paint_background, paint_border, paint_replaced};
use super::{Ctx, Out, Xf, ZEscape, with_alpha};
use crate::Rect;
use crate::flow_tree::FlowTree as TaffyTree;
use crate::layout_collect::body_overflow_propagates;
use crate::paint_items::{PaintItem, TextGradient};
use crate::pseudo::pseudo_leaf_style;
use crate::replaced::is_replaced_tag;
use crate::solve_fixup::StyleLookup;
use crate::style_map::side_px;
use crate::text::FontBook;
use crate::text_run::{TextLeaf, clamp_corner_radii};

/// #206 (blitz #1003 absorption, marker v1): an `li` paints its list
/// marker OUTSIDE the border box, hanging off the outer left edge (the
/// outer right edge under rtl) and sharing the first text line's
/// typography so the baselines align. Layout never sees the marker —
/// Chrome's outside marker box takes no space in the principal box, and
/// the ul's UA padding is what visually hosts the bullets. The index is
/// the li's position among same-parent li siblings (css-lists item
/// counter); the typography comes from the first Run/Word leaf in the
/// laid-out subtree. Called only on the prebaked (diagonal) path — a
/// transformed li under a SetXf bracket skips its marker.
#[allow(clippy::too_many_arguments)]
fn push_list_marker(
    tree: &DomTree,
    taffy_tree: &TaffyTree<TextLeaf>,
    node: diting_taffy::tree::NodeId,
    dom_id: NodeId,
    cs: &diting_css::ComputedStyle,
    rect: Rect,
    fonts: &FontBook,
    alpha: f32,
    xf: Xf,
    items: &mut Vec<PaintItem>,
) {
    let is_li = tree
        .with_node(dom_id, |n| {
            n.as_element().is_some_and(|e| &*e.local == "li")
        })
        .unwrap_or(false);
    if !is_li {
        return;
    }
    // Author display changes de-list the item (display:flex/inline li
    // generates no marker in Chrome); the UA Block keeps one.
    if !matches!(cs.display, Some(CssDisplay::Block)) {
        return;
    }
    let ty = cs
        .list_style_type
        .unwrap_or(diting_css::ListStyleType::Disc);
    if ty == diting_css::ListStyleType::None {
        return;
    }
    let mut index = 1usize;
    let mut sib = tree.with_node(dom_id, |n| n.prev_sibling).flatten();
    while let Some(s) = sib {
        if tree
            .with_node(s, |n| n.as_element().is_some_and(|e| &*e.local == "li"))
            .unwrap_or(false)
        {
            index += 1;
        }
        sib = tree.with_node(s, |n| n.prev_sibling).flatten();
    }
    let text = ty.marker_text(index);
    // First text leaf in the laid-out subtree: its line-box top and
    // font params carry the marker (baseline alignment for free). An
    // li with no text falls back to the content box's first line.
    let mut fs = cs.font_size.unwrap_or(diting_css::DEFAULT_ROOT_FONT_SIZE);
    let mut lh = fs * 1.2;
    let mut bold = cs.font_weight.unwrap_or(400) >= 600;
    let mut mono = false;
    let mut han = None;
    let mut first_line_y = rect.y + side_px(cs.border_width.top) + side_px(cs.padding.top);
    let mut stack: Vec<(diting_taffy::tree::NodeId, f32, f32)> = vec![(node, 0.0, 0.0)];
    while let Some((n, ox, oy)) = stack.pop() {
        let kids = taffy_tree.children(n).unwrap_or_default();
        for &c in kids.iter().rev() {
            let Ok(l) = taffy_tree.layout(c) else {
                continue;
            };
            let (cx, cy) = (ox + l.location.x, oy + l.location.y);
            let leaf = match taffy_tree.get_node_context(c) {
                Some(leaf @ TextLeaf::Run { .. }) | Some(leaf @ TextLeaf::Word { .. }) => {
                    Some(leaf)
                }
                _ => None,
            };
            if let Some(leaf) = leaf {
                match leaf {
                    TextLeaf::Run {
                        font_size,
                        line_height,
                        bold: b,
                        mono: m,
                        han: h,
                        ..
                    }
                    | TextLeaf::Word {
                        font_size,
                        line_height,
                        bold: b,
                        mono: m,
                        han: h,
                        ..
                    } => {
                        fs = *font_size;
                        lh = *line_height;
                        bold = *b;
                        mono = *m;
                        han = *h;
                    }
                    _ => unreachable!(),
                }
                first_line_y = rect.y + cy;
                stack.clear();
                break;
            }
            stack.push((c, cx, cy));
        }
    }
    if text.is_empty() || fs <= 0.0 {
        return;
    }
    let advance = fonts.advance_width(&text, fs, bold, mono, han);
    let gap = fs * 0.25;
    let rtl = matches!(cs.direction, Some(diting_css::TextDirection::Rtl));
    let x = if rtl {
        rect.x + rect.width + gap
    } else {
        rect.x - advance - gap
    };
    let color = cs
        .color
        .map(|c| [c.0, c.1, c.2, c.3])
        .unwrap_or([0, 0, 0, 255]);
    items.push(PaintItem::Text {
        text,
        font_size: fs * xf.d,
        bold,
        color: with_alpha(color, alpha),
        line_height: lh * xf.d,
        x: x * xf.a + xf.e,
        y: first_line_y * xf.d + xf.f,
        wrap_at: f32::INFINITY,
        gradient: None,
        decorations: diting_css::TextDecorations::default(),
        mono,
        word_spacing: 0.0,
        truncate_at: None,
        tokens: None,
        ws: WhiteSpace::Normal,
        text_shadow: None,
        small_caps: false,
        han,
        // A marker is a single line anchored at its own x — alignment
        // inside the tile never applies.
        last_line_align: None,
        src: None,
    });
}

/// Per-frame state the element-box pass opens and `collect`'s tail closes
/// (clip / transform / blend brackets, the scroller span, the map and
/// text gradient handed to descendants).
pub(super) struct BoxState {
    pub(super) clips: bool,
    pub(super) xf_bracket: bool,
    pub(super) blend_bracket: bool,
    pub(super) scroll_span: Option<(NodeId, usize)>,
    pub(super) child_xf: Xf,
    pub(super) text_gradient: Option<(TextGradient, [f32; 6])>,
}

/// The element-box pass of one `collect` frame (moved out of its body
/// verbatim): backgrounds, borders, replaced content, clip/transform/blend
/// brackets and scroller spans for the boxed DOM element `dom_id`.
#[allow(clippy::too_many_arguments)]
pub(super) fn element_box<S: StyleLookup>(
    cx: &Ctx<'_, S>,
    out: &mut Out,
    dom_id: &NodeId,
    node: diting_taffy::tree::NodeId,
    layout: &diting_taffy::tree::Layout,
    abs: (f32, f32),
    raw_abs: (f32, f32),
    alpha: f32,
    strut_pad: f32,
    t_lin: (f32, f32, f32, f32),
    t_tr: (f32, f32),
    xf: Xf,
    st: BoxState,
) -> BoxState {
    let Ctx {
        tree,
        taffy_tree,
        styles,
        fonts,
        static_pos,
        ..
    } = *cx;
    // Every path through the pass decides `clips` before reading it.
    let mut clips;
    let BoxState {
        clips: _,
        mut xf_bracket,
        mut blend_bracket,
        mut scroll_span,
        mut child_xf,
        mut text_gradient,
    } = st;
    let rect = Rect {
        x: abs.0,
        y: abs.1,
        width: layout.size.width,
        height: layout.size.height - strut_pad,
    };
    let _ = static_pos;
    // The transform's linear part pivots on the element's own
    // (already translate-folded) box: the center (50% 50%) by
    // default, or the declared transform-origin (#244) — keywords
    // normalized to percentages at parse, percentages resolving
    // against the element's own border box here. Pivoting the
    // accumulated function list there equals CSS transform-origin
    // composition (the translate rode the same absolute axes the
    // offset fold used, so both list orders come out exact).
    // Ancestors wrap outside via compose. Diagonal linear parts
    // keep pre-baking geometry into item fields (the historical
    // path); a rotate/skew flips this element's whole item range
    // into local coordinates bracketed by SetXf/ClearXf, and paint
    // inverse-maps per pixel.
    // mix-blend-mode (#222): a non-normal mode opens the blend
    // bracket BEFORE the element's own first item — background,
    // pseudo boxes, text runs and children all paint into the
    // group, exactly the slice Chrome composites. A blending
    // element is a stacking context (establishes_stacking_context
    // above), so z-band hoisting can never tear the pair.
    if cx.collect_paint
        && let Some(mode) = styles
            .get_style(dom_id)
            .and_then(|s| s.mix_blend_mode)
            .filter(|m| *m != diting_css::MixBlendMode::Normal)
    {
        out.items.push(PaintItem::BlendBegin { mode });
        blend_bracket = true;
    }
    let prebake = if t_lin != (1.0f32, 0.0, 0.0, 1.0) || t_tr != (0.0f32, 0.0) {
        let origin = |l: diting_css::Length, basis: f32| match l {
            diting_css::Length::Px(v) => v,
            diting_css::Length::Percent(p) => p / 100.0 * basis,
            diting_css::Length::Calc { percent, .. } => percent / 100.0 * basis,
            _ => 0.0,
        };
        let (ox, oy) = match styles.get_style(dom_id).and_then(|s| s.transform_origin) {
            // z only matters for a 3D transform. This pivot is 2D.
            Some((lx, ly, _)) => (origin(lx, rect.width), origin(ly, rect.height)),
            None => (rect.width / 2.0, rect.height / 2.0),
        };
        let (rcx, rcy) = (rect.x + ox, rect.y + oy);
        let own = Xf {
            a: t_lin.0,
            b: t_lin.1,
            c: t_lin.2,
            d: t_lin.3,
            e: rcx - (t_lin.0 * rcx + t_lin.2 * rcy) + t_tr.0,
            f: rcy - (t_lin.1 * rcx + t_lin.3 * rcy) + t_tr.1,
        };
        child_xf = Xf::compose(xf, own);
        if !cx.collect_paint {
            false
        } else if !xf.is_diagonal() {
            // Inside an open bracket the canvas top already equals
            // xf, so only the own map composes on top of it.
            out.items.push(PaintItem::SetXf { xf: own.to_array() });
            xf_bracket = true;
            false
        } else if !child_xf.is_diagonal() {
            // First non-diagonal map on a prebaked chain: the canvas
            // top is identity here, so the bracket carries the FULL
            // accumulated map.
            out.items.push(PaintItem::SetXf {
                xf: child_xf.to_array(),
            });
            xf_bracket = true;
            false
        } else {
            true
        }
    } else {
        xf.is_diagonal()
    };
    // gBCR/hit-testing rect: the TRANSFORMED box (Chrome reports the
    // mapped bounds — a 4-corner bounding box under rotation;
    // translate is already in `rect` via the offset fold).
    let mrect = child_xf.map_rect(rect);
    // #243: the JS-facing geometry maps keep taffy's UNROUNDED origin AND
    // size so adjacent subpixel siblings, range diffs, and zoomed offsets
    // stay consistent without half-rounded overlap/gap artifacts. Paint below
    // keeps the rounded box (`rect` / `mrect`, whole-pixel text/bands), and
    // the IDL integer accessors round on read.
    let raw_rect = {
        let ul = taffy_tree.unrounded_layout(node);
        Rect {
            x: raw_abs.0,
            y: raw_abs.1,
            width: ul.size.width,
            height: ul.size.height - strut_pad,
        }
    };
    out.rects.insert(*dom_id, child_xf.map_rect(raw_rect));
    // The un-mapped twin plus the total map (event-coordinate
    // surface, blitz #663 family): offsetX/Y inverse-maps the hit
    // point through the map and subtracts this box's padding edge.
    out.local_geom
        .insert(*dom_id, (raw_rect, child_xf.to_array()));
    if !cx.collect_paint {
        return BoxState {
            clips: false,
            xf_bracket: false,
            blend_bracket: false,
            scroll_span: None,
            child_xf,
            text_gradient: None,
        };
    }
    // Items under a SetXf bracket paint in LOCAL coordinates (raw
    // `rect`); the prebaked path uses the mapped box.
    let bg_rect = if prebake { mrect } else { rect };
    // Outside list marker (#206): laid out with the box, painted
    // hanging off the border box's outer edge.
    if prebake && let Some(cs) = styles.get_style(dom_id) {
        push_list_marker(
            tree, taffy_tree, node, *dom_id, cs, rect, fonts, alpha, child_xf, out.items,
        );
    }
    // CSS2.1 paints cell > row > row-group backgrounds. Row groups
    // have their own wrapper boxes since the sticky-group batch, so
    // the group's bg paints on its own band (under the rows, which
    // are its taffy children) — the old paint-time DOM climb that
    // faked a group band onto the row is gone with the boxless
    // group. (If the group wrapper fails to build, the group's bg
    // is dropped — error fallback only.)
    let bg = styles.get_style(dom_id).and_then(|s| s.background_color);
    // Radii resolve per-axis against the LOCAL box (rx width, ry
    // height — the elliptical form), then ride the affine. Hoisted
    // above the fills so the color and gradient layers share them.
    let res = |l: &diting_css::Length, basis: f32| match l {
        diting_css::Length::Px(v) => *v,
        diting_css::Length::Percent(p) => p * basis / 100.0,
        diting_css::Length::Calc { percent, .. } => percent * basis / 100.0,
        diting_css::Length::Auto
        | diting_css::Length::MinContent
        | diting_css::Length::MaxContent
        | diting_css::Length::FitContent => 0.0,
    };
    let radii: [(f32, f32); 4] = styles
        .get_style(dom_id)
        .and_then(|s| s.corner_radii.as_ref())
        .map(|corners| {
            let rs = std::array::from_fn(|i| {
                // Radii ride the affine only on the prebaked path
                // (each axis scales by its diagonal entry); under a
                // SetXf bracket they stay local and the affine
                // rasterizer curves them.
                if prebake {
                    (
                        res(&corners[i].0, rect.width) * child_xf.a,
                        res(&corners[i].1, rect.height) * child_xf.d,
                    )
                } else {
                    (
                        res(&corners[i].0, rect.width),
                        res(&corners[i].1, rect.height),
                    )
                }
            });
            clamp_corner_radii(rs, bg_rect.width, bg_rect.height)
        })
        .unwrap_or([(0.0, 0.0); 4]);
    paint_background(
        cx,
        out,
        dom_id,
        alpha,
        bg,
        bg_rect,
        child_xf,
        radii,
        rect,
        &mut text_gradient,
    );
    // A border exists only with a line style; its color defaults to
    // currentColor = the element's own computed (inherited) color.
    let st = styles.get_style(dom_id);
    paint_border(
        cx, out, dom_id, alpha, bg_rect, child_xf, prebake, radii, st,
    );
    // A replaced box paints either its decoded image (batch 5b,
    // object-fit: fill over the content box — equals the border box
    // until replaced elements model border/padding) or the batch-5a
    // placeholder over its bg/border. The alt run resolves against
    // the img's inherited font/color context here so paint stays
    // style-free.
    let replaced = tree
        .with_node(*dom_id, |n| {
            n.as_element().map(|e| is_replaced_tag(&e.local))
        })
        .flatten()
        .unwrap_or(false);
    if replaced {
        paint_replaced(
            cx, out, dom_id, alpha, bg_rect, child_xf, prebake, rect, radii,
        );
    }
    // A clipping element constrains its DESCENDANTS' paint (its own
    // bg/border above are not clipped) to the padding box — the
    // border box inset by the border widths. Text runs are taffy
    // children here, so they land inside the clip pair too.
    let style = styles.get_style(dom_id);
    clips = style.is_some_and(|s| s.clips_descendants());
    if clips {
        // blitz#880 (css-overflow-3 §3.3): html's overflow belongs to
        // the viewport — the canvas bounds are the clip, never an
        // html clip push. A body whose overflow propagated to the
        // viewport has its used value flipped back to `visible` and
        // must not clip either.
        let tag = tree.get_node(*dom_id).and_then(|n| {
            n.as_element()
                .map(|e| e.local.to_ascii_lowercase().as_str().to_string())
        });
        if tag.as_deref() == Some("html")
            || (tag.as_deref() == Some("body")
                && body_overflow_propagates(tree, styles, *dom_id, |id| {
                    out.rects.contains_key(&id)
                }))
        {
            clips = false;
        }
    }
    if clips {
        let st = style.expect("checked above");
        let bline = st.border_style.is_some();
        let (bt, br, bb, bl) = (
            if bline {
                side_px(st.border_width.top)
            } else {
                0.0
            },
            if bline {
                side_px(st.border_width.right)
            } else {
                0.0
            },
            if bline {
                side_px(st.border_width.bottom)
            } else {
                0.0
            },
            if bline {
                side_px(st.border_width.left)
            } else {
                0.0
            },
        );
        // The clip rect is the padding box; the element's own radii
        // ride along (batch 7d) so descendants cut at the curve —
        // upstream clips through the rounded padding_box_path.
        let res = |l: &diting_css::Length, basis: f32| match l {
            diting_css::Length::Px(v) => *v,
            diting_css::Length::Percent(p) => p * basis / 100.0,
            diting_css::Length::Calc { percent, .. } => percent * basis / 100.0,
            diting_css::Length::Auto
            | diting_css::Length::MinContent
            | diting_css::Length::MaxContent
            | diting_css::Length::FitContent => 0.0,
        };
        let pad_w = (rect.width - bl - br).max(0.0);
        let pad_h = (rect.height - bt - bb).max(0.0);
        let radii: Option<[(f32, f32); 4]> = st
            .corner_radii
            .map(|cs| {
                let mut out = [(0.0f32, 0.0f32); 4];
                for (slot, (rx, ry)) in out.iter_mut().zip(cs.iter()) {
                    *slot = (res(rx, rect.width), res(ry, rect.height));
                }
                out
            })
            .or_else(|| {
                // Legacy uniform shortcut only when no per-corner
                // form was parsed at all.
                st.border_radius.map(|r| {
                    let v = match r {
                        diting_css::Length::Px(v) => v,
                        diting_css::Length::Percent(p) => p * rect.width / 100.0,
                        diting_css::Length::Calc { percent, .. } => percent * rect.width / 100.0,
                        diting_css::Length::Auto
                        | diting_css::Length::MinContent
                        | diting_css::Length::MaxContent
                        | diting_css::Length::FitContent => 0.0,
                    };
                    [(v, v); 4]
                })
            })
            .map(|rs| clamp_corner_radii(rs, pad_w, pad_h))
            .map(|rs| {
                // Descendants paint through child_xf; on the prebaked
                // path the clip (and its radii) rides the same
                // affine, under a bracket it stays local.
                if prebake {
                    rs.map(|(rx, ry)| (rx * child_xf.a, ry * child_xf.d))
                } else {
                    rs
                }
            });
        // The clip lives in child space (it bounds descendants) —
        // mapped through child_xf on the prebaked path, raw local
        // geometry under a bracket. The element's own bg/border
        // above are already painted and stay unclipped either way.
        let pad_local = Rect {
            x: rect.x + bl,
            y: rect.y + bt,
            width: pad_w,
            height: pad_h,
        };
        let pad_rect = if prebake {
            child_xf.map_rect(pad_local)
        } else {
            pad_local
        };
        let clip_item = match radii {
            Some(radii) if radii.iter().any(|r| r.0 > 0.0 && r.1 > 0.0) => PaintItem::ClipRounded {
                rect: pad_rect,
                radii,
            },
            _ => PaintItem::Clip { rect: pad_rect },
        };
        out.items.push(clip_item);
        // Sticky v2: a scroll container's span opens after its clip
        // — the clip rect (and the element's own bg/border above)
        // stay fixed while the scrolled subtree translates under
        // them. html/body never get here (viewport owns their
        // overflow, `clips` was flipped back to false above).
        if st.effective_overflow() != Overflow::Clip {
            scroll_span = Some((*dom_id, out.items.len()));
        }
    }
    BoxState {
        clips,
        xf_bracket,
        blend_bracket,
        scroll_span,
        child_xf,
        text_gradient,
    }
}

/// Stacking-band split of one `collect` frame's children (moved out
/// verbatim): each child lands in the negative / in-flow / positive z band,
/// or is deferred as a cross-parent escape when this frame is no barrier.
#[allow(clippy::too_many_arguments)]
pub(super) fn band_children<S: StyleLookup>(
    cx: &Ctx<'_, S>,
    children: &[diting_taffy::tree::NodeId],
    abs: (f32, f32),
    raw_abs: (f32, f32),
    alpha: f32,
    barrier: bool,
    child_xf: Xf,
    text_gradient: &Option<(TextGradient, [f32; 6])>,
    neg: &mut Vec<(i32, usize)>,
    mid: &mut Vec<(i32, usize)>,
    pos: &mut Vec<(i32, usize)>,
    pending: &mut Vec<ZEscape>,
) {
    let Ctx {
        dom_view,
        taffy_tree,
        node_map,
        styles,
        ..
    } = *cx;
    for (i, &child) in children.iter().enumerate() {
        let child_style = node_map
            .get(&child)
            .and_then(|d| styles.get_style(d))
            // A pseudo box leaf classifies by its own ComputedStyle
            // (#172): a positioned overlay ::before joins the
            // positioned band and out-paints in-flow content, like
            // Chrome's generated box.
            .or_else(|| pseudo_leaf_style(taffy_tree, styles, child));
        // Sticky counts as positioned here (CSS App. E step 8): a stuck
        // overlay must out-paint — and so out-rank in elementFromPoint,
        // which sorts by this order — any later static sibling whose tall
        // box covers the stuck band (uv-docs' .md-header case, #434).
        let mut positioned = child_style.is_some_and(|s| {
            matches!(
                s.position,
                Some(PositionMode::Relative)
                    | Some(PositionMode::Absolute)
                    | Some(PositionMode::Fixed)
                    | Some(PositionMode::Sticky)
            )
        });
        let mut member_z_override: Option<i32> = None;
        // Row-group wrappers (thead/tbody/tfoot stand-ins) establish no
        // box in CSS, so a sticky ROW inside one must still join the
        // table's positioned band — confining it to the group frame lets
        // a later tbody's tall static box cover the stuck header. The
        // group's own sticky style already classifies it directly; this
        // look-through only fires for a static group with positioned
        // member rows (z≠0 members stay per-parent, pre-existing).
        if !positioned {
            let is_group = node_map.get(&child).is_some_and(|d| {
                dom_view
                    .get(*d)
                    .and_then(|n| n.as_element())
                    .is_some_and(|e| {
                        let l = e.local.as_str();
                        l.eq_ignore_ascii_case("thead")
                            || l.eq_ignore_ascii_case("tbody")
                            || l.eq_ignore_ascii_case("tfoot")
                    })
            });
            if is_group {
                let mut any_pos = false;
                let mut member_max_z: i32 = 0;
                let mut member_min_z: i32 = 0;
                for &m in taffy_tree.children_slice(child) {
                    if let Some(s) = node_map.get(&m).and_then(|d| styles.get_style(d))
                        && matches!(
                            s.position,
                            Some(PositionMode::Relative)
                                | Some(PositionMode::Absolute)
                                | Some(PositionMode::Fixed)
                                | Some(PositionMode::Sticky)
                        )
                    {
                        any_pos = true;
                        let mz = s.z_index.unwrap_or(0);
                        member_max_z = member_max_z.max(mz);
                        member_min_z = member_min_z.min(mz);
                    }
                }
                if any_pos {
                    positioned = true;
                    // A member carrying a nonzero z drags the whole
                    // group into its hoisted band (a sticky row with
                    // z-index must still out-rank a positioned z:2
                    // sibling of the table); signless members keep the
                    // plain positioned band below.
                    if member_max_z > 0 {
                        member_z_override = Some(member_max_z);
                    } else if member_min_z < 0 {
                        member_z_override = Some(member_min_z);
                    }
                }
            }
        }
        let floated = child_style.is_some_and(|s| s.float_side.is_some());
        let z =
            member_z_override.unwrap_or_else(|| child_style.and_then(|s| s.z_index).unwrap_or(0));
        if z != 0 && positioned {
            // Hoisted band: painted before (z<0) / after (z>0) the
            // middle band, ascending within the band.
            if z < 0 {
                neg.push((z, i));
            } else if barrier {
                pos.push((z, i));
            } else {
                // Defer past this non-context parent, carrying the walk
                // env the direct call would have received — geometry is
                // recursion-order-free, so the subtree paints identical
                // wherever its slot lands; the barrier emits it in ITS
                // positive band below.
                pending.push(ZEscape {
                    z,
                    child,
                    offset: abs,
                    raw_offset: raw_abs,
                    xf: child_xf,
                    alpha,
                    gradient: text_gradient.clone(),
                });
            }
        } else if positioned {
            mid.push((2, i)); // paint level 2: above in-flow content
        } else if floated {
            mid.push((1, i)); // paint level 1: above static, below positioned
        } else {
            mid.push((0, i));
        }
    }
}

#[inline]
pub(super) fn shared_style<'a>(
    styles: &'a crate::style_tree::SharedStyleMap,
    id: &NodeId,
) -> Option<&'a diting_css::ComputedStyle> {
    styles.get(id).map(std::sync::Arc::as_ref)
}

#[inline]
pub(super) fn pseudo_leaf_style_shared<'a>(
    taffy_tree: &crate::flow_tree::FlowTree<crate::text_run::TextLeaf>,
    styles: &'a crate::style_tree::SharedStyleMap,
    node: diting_taffy::tree::NodeId,
) -> Option<&'a diting_css::ComputedStyle> {
    let crate::text_run::TextLeaf::Pseudo { host, before } = taffy_tree.get_node_context(node)?
    else {
        return None;
    };
    let pp = styles.get(host)?.pseudos.as_deref()?;
    if *before {
        pp.before.as_ref()
    } else {
        pp.after.as_ref()
    }
}

#[inline]
pub(super) fn f32_pair_eq(a: (f32, f32), b: (f32, f32)) -> bool {
    a.0.to_bits() == b.0.to_bits() && a.1.to_bits() == b.1.to_bits()
}

#[inline]
pub(super) fn opt_f32_pair_eq(a: Option<(f32, f32)>, b: Option<(f32, f32)>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => f32_pair_eq(x, y),
        _ => false,
    }
}

#[inline]
pub(super) fn xf_arr_eq(a: [f32; 6], b: [f32; 6]) -> bool {
    a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

#[inline]
pub(super) fn resolve_t_len(l: diting_css::Length, basis: f32) -> f32 {
    match l {
        diting_css::Length::Px(v) => v,
        diting_css::Length::Percent(p) => p / 100.0 * basis,
        diting_css::Length::Calc { percent, px } => percent / 100.0 * basis + px,
        _ => 0.0,
    }
}

#[inline]
pub(super) fn is_table_row_group(dom_view: &diting_dom::DomReadView<'_>, d: NodeId) -> bool {
    dom_view
        .get(d)
        .and_then(|n| n.as_element())
        .is_some_and(|e| {
            let l = e.local.as_str();
            l.len() == 5
                && (matches!(l, "tbody" | "thead" | "tfoot")
                    || l.eq_ignore_ascii_case("tbody")
                    || l.eq_ignore_ascii_case("thead")
                    || l.eq_ignore_ascii_case("tfoot"))
        })
}

#[inline]
pub(super) fn is_positioned_style(s: &diting_css::ComputedStyle) -> bool {
    matches!(
        s.position,
        Some(
            PositionMode::Relative
                | PositionMode::Absolute
                | PositionMode::Fixed
                | PositionMode::Sticky
        )
    )
}

/// Fast leaf path for [`FlowTree`] word nodes inside `collect_geometry_shared`:
/// word leaves never have a `dom_opt`, children, `static_pos`, or `Pseudo`
/// context, so we skip `node_map.get` and `SubtreeCollectCache::entries` bloat
/// completely while preserving exact `abs_by_node` and `text_ink_extent`.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn collect_word_leaf_shared(
    cx: &crate::layout_collect::SharedGeomCtx<'_>,
    out: &mut crate::layout_collect::SharedGeomOut<'_>,
    node: diting_taffy::tree::NodeId,
    loc: (f32, f32),
    size: (f32, f32),
    ul_loc: (f32, f32),
    ul_size: (f32, f32),
    node_ctx: Option<&TextLeaf>,
    offset: (f32, f32),
    raw_offset: (f32, f32),
    xf: Xf,
) {
    let dy = if cx.baseline_shifts.is_empty() {
        0.0
    } else {
        cx.baseline_shifts.get(&node).copied().unwrap_or(0.0)
    };
    let abs = (offset.0 + loc.0, offset.1 + dy + loc.1);
    let raw_abs = (raw_offset.0 + ul_loc.0, raw_offset.1 + dy + ul_loc.1);
    if cx.record_abs_by_node && out.cache.kid_to_flattened.contains_key(&node) {
        let mapped_abs = xf.map_rect(Rect {
            x: raw_abs.0,
            y: raw_abs.1,
            width: ul_size.0,
            height: ul_size.1,
        });
        out.cache.abs_by_node.insert(node, mapped_abs);
        if let Some(ref mut touched) = out.touched_abs_nodes {
            touched.push(node);
        }
    }
    if cx.compute_ink
        && let Some(TextLeaf::Word {
            text,
            font_size,
            line_height,
            ..
        }) = node_ctx
    {
        let mapped = if xf.is_diagonal() {
            let wrap_at = if size.0.is_finite() {
                (size.0 * xf.a).max(1.0)
            } else {
                f32::INFINITY
            };
            let est = crate::paint::est_width(text, *font_size * xf.d);
            let lines = (est / wrap_at).ceil().max(1.0);
            Rect {
                x: abs.0 * xf.a + xf.e,
                y: abs.1 * xf.d + xf.f,
                width: est.min(wrap_at),
                height: lines * (*line_height * xf.d),
            }
        } else {
            let wrap_at = size.0.max(1.0);
            let est = crate::paint::est_width(text, *font_size);
            let lines = (est / wrap_at).ceil().max(1.0);
            xf.map_rect(Rect {
                x: abs.0,
                y: abs.1,
                width: est.min(wrap_at),
                height: lines * *line_height,
            })
        };
        out.text_ink_extent.0 = out.text_ink_extent.0.max(mapped.x + mapped.width);
        out.text_ink_extent.1 = out.text_ink_extent.1.max(mapped.y + mapped.height);
    }
}
