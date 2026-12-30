//! Replaced boxes: images, video, canvas, form controls, svg, iframe.
//!
//! The public entry points stay re-exported from the crate root. This
//! module names the style, image, and text helpers it calls.

use std::collections::{HashMap, HashSet};

use diting_css::{
    AlignMode, ComputedStyle, Display as CssDisplay, FlexDirection as CssFlexDirection,
    FlexWrapMode, GridTrack, JustifyMode, Length, ObjectFit, ObjectPositionPart, PositionMode,
    TrackSize,
};
use diting_dom::tree::{DomTree, NodeId};
use diting_taffy::prelude::{
    AvailableSpace, Dimension, LengthPercentage, LengthPercentageAuto, Position, Size, Style,
};
use diting_taffy::style::{AlignSelf, GridPlacement};

use crate::Rect;
use crate::flow_tree::FlowTree as TaffyTree;
use crate::image::{self, DecodedImage};
use crate::solve_fixup::{SolveAborted, StyleLookup, re_solve_taffy};
use crate::style_map::{grid_line, side_px};
use crate::svg;
use crate::text::FontBook;
use crate::text_run::{TextLeaf, selected_option_label};

/// Tags whose layout box is a replaced leaf: intrinsic size + aspect ratio,
/// no children in the layout tree. `input`/`textarea` join the img/canvas
/// family: an unstyled control used to fall through to the plain-block path
/// and measure 0×N (no content to lay out), which reads as "invisible" to
/// every rect-based consumer — Playwright's actionability loop waits forever
/// on a zero-height input (obscura#807 class). `svg` joins for the same
/// reason plus a stronger one: its children are shapes/text in viewBox
/// user units, not flow content — flowing them is the text-leak bug the
/// AginxOS svg batch starts from. The subtree compiles to paint ops at
/// collect time instead (see [`svg::compile_svg`]).
pub(crate) fn is_replaced_tag(tag: &str) -> bool {
    matches!(
        tag,
        "img"
            | "video"
            | "audio"
            | "iframe"
            | "canvas"
            | "object"
            | "embed"
            | "input"
            | "textarea"
            | "select"
            | "svg"
    )
}

/// Canonicalize an `<img>`-shaped URL against the document base. The byte
/// tables both fetch paths key (`ImageCache::network_bytes`, the screenshot
/// prefetch, the band-pump's `image_bytes`) hold ABSOLUTE URLs, so a
/// relative `src="dot.png"` that passes through raw never matches its own
/// fetched body — the img paints a placeholder while the bytes sit in the
/// table. Resolution follows the fetchers' own join (`base.join(raw)`), so
/// both sides produce the same canonical `Url` string. data:/blob: are
/// self-contained and pass through; an already-absolute src canonicalizes
/// through `Url::parse` (same normalizer `join` applies); without a base —
/// or against an unparseable base — the raw string survives unchanged,
/// preserving the pre-base pass-through (miss → placeholder).
pub(super) fn absolutize_img_src(raw: &str, base_url: Option<&str>) -> String {
    let raw = raw.trim();
    if raw.is_empty() || raw.starts_with("data:") || raw.starts_with("blob:") {
        return raw.to_string();
    }
    if let Ok(u) = url::Url::parse(raw) {
        return u.to_string();
    }
    match base_url
        .and_then(|b| url::Url::parse(b).ok())
        .and_then(|b| b.join(raw).ok())
    {
        Some(joined) => joined.to_string(),
        None => raw.to_string(),
    }
}

/// The URL an `<img>` should load: its `<picture>` parent's first matching
/// `<source>` candidate when present (media query evaluated at the layout
/// viewport), else the img's own srcset selection, else plain `src`
/// (HTML §4.8.4.3.9, product-simplified). `base_url` is the owner
/// document's URL — relative sources absolutize against it (see
/// [`absolutize_img_src`]) so the returned string is the key the fetched
/// byte tables use. None → the placeholder path.
pub fn resolve_img_source(
    tree: &DomTree,
    img: NodeId,
    viewport_width: f32,
    base_url: Option<&str>,
) -> Option<String> {
    let attr = |id: NodeId, name: &str| {
        tree.with_node(id, |n| n.get_attribute(name).map(|v| v.to_string()))
            .flatten()
    };

    // A <picture> parent contributes candidates only from <source> children
    // that precede the img in document order; the img itself terminates the
    // scan.
    if let Some(parent) = tree.with_node(img, |n| n.parent).flatten() {
        let parent_is_picture = tree
            .with_node(parent, |n| {
                n.as_element().map(|e| e.local.to_string() == "picture")
            })
            .flatten()
            .unwrap_or(false);
        if parent_is_picture {
            for child in tree.children(parent) {
                let tag = tree
                    .with_node(child, |n| n.as_element().map(|e| e.local.to_string()))
                    .flatten()
                    .unwrap_or_default();
                if child == img {
                    break;
                }
                if tag != "source" {
                    continue;
                }
                // media="(min-width: …)" / absent media both evaluate here;
                // a non-matching source is skipped to the next sibling.
                if !media_matches_width(attr(child, "media").as_deref(), viewport_width) {
                    continue;
                }
                if let Some(srcset) = attr(child, "srcset") {
                    let cands = image::parse_srcset(&srcset);
                    if let Some(c) = image::select_srcset_candidate(&cands, viewport_width) {
                        return Some(absolutize_img_src(&c.url, base_url));
                    }
                }
                // type="image/webp" etc.: without the candidate set matching
                // we fall through — a source with no usable srcset never wins.
            }
        }
    }

    if let Some(srcset) = attr(img, "srcset") {
        let cands = image::parse_srcset(&srcset);
        if let Some(c) = image::select_srcset_candidate(&cands, viewport_width) {
            return Some(absolutize_img_src(&c.url, base_url));
        }
    }

    attr(img, "src").map(|s| absolutize_img_src(&s, base_url))
}

/// Minimal media-query width gate for `<source media>`: supports the two
/// real-world forms `(min-width: Npx)` / `(max-width: Npx)` joined by
/// `and`, plus absent/`all`. Anything else declines (conservative: falls
/// through to the next source or the fallback img).
pub fn media_matches_width(media: Option<&str>, vw: f32) -> bool {
    let Some(media) = media.map(str::trim).filter(|m| !m.is_empty()) else {
        return true;
    };
    if media.eq_ignore_ascii_case("all") {
        return true;
    }
    // NOT-prefixed or print media queries: decline rather than guess.
    if media.contains("not ") || media.contains("print") {
        return false;
    }
    let mut ok = true;
    for clause in media.split(" and ") {
        let clause = clause.trim().trim_start_matches('(').trim_end_matches(')');
        if let Some(w) = clause
            .strip_prefix("min-width:")
            .and_then(|v| v.trim().strip_suffix("px"))
            .and_then(|v| v.trim().parse::<f32>().ok())
        {
            ok &= vw >= w;
        } else if let Some(w) = clause
            .strip_prefix("max-width:")
            .and_then(|v| v.trim().strip_suffix("px"))
            .and_then(|v| v.trim().parse::<f32>().ok())
        {
            ok &= vw <= w;
        }
        // Unknown feature inside a conjunction: leave `ok` untouched (the
        // common case is a single min/max-width clause anyway).
    }
    ok
}

/// The rect replaced content paints into, per object-fit/object-position
/// (batch 5c) — the port of blitz-paint's sizing.rs + render.rs draw_image
/// offset math. `box_rect` is the content box, (nw, nh) the natural size:
///
/// - Fill: the whole box (the pre-5c behavior).
/// - Contain / Cover: scale by min/max of the two axis ratios; blitz's
///   four-arm `(x<1, y<1)` match reduces to exactly that.
/// - None: natural size. ScaleDown: Contain unless natural is already
///   smaller than the contain result on width (then natural).
/// - Offset: each object-position part resolves against the free space
///   `box − paint` — percentages scale it, px lengths use it directly;
///   the initial 50%/50% centers. Cover offsets go negative (overflow).
pub fn object_paint_rect(
    box_rect: Rect,
    nw: f32,
    nh: f32,
    fit: ObjectFit,
    pos: (ObjectPositionPart, ObjectPositionPart),
) -> Rect {
    let (bw, bh) = (box_rect.width, box_rect.height);
    let paint = |w: f32, h: f32| Rect {
        x: 0.0,
        y: 0.0,
        width: w,
        height: h,
    };
    let size = if nw <= 0.0 || nh <= 0.0 || bw <= 0.0 || bh <= 0.0 {
        match fit {
            ObjectFit::None => paint(nw, nh),
            _ => paint(bw, bh),
        }
    } else {
        let (xr, yr) = (bw / nw, bh / nh);
        match fit {
            ObjectFit::Fill => paint(bw, bh),
            ObjectFit::Contain => paint(nw * xr.min(yr), nh * xr.min(yr)),
            ObjectFit::Cover => paint(nw * xr.max(yr), nh * xr.max(yr)),
            ObjectFit::None => paint(nw, nh),
            ObjectFit::ScaleDown => {
                let (cw, ch) = (nw * xr.min(yr), nh * xr.min(yr));
                if nw < cw {
                    paint(nw, nh)
                } else {
                    paint(cw, ch)
                }
            }
        }
    };
    let resolve = |part: ObjectPositionPart, free: f32| match part {
        ObjectPositionPart::Percent(p) => free * p / 100.0,
        ObjectPositionPart::Px(x) => x,
    };
    Rect {
        x: box_rect.x + resolve(pos.0, bw - size.width),
        y: box_rect.y + resolve(pos.1, bh - size.height),
        width: size.width,
        height: size.height,
    }
}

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
pub(super) fn cb_width_definite<S: StyleLookup>(tree: &DomTree, styles: &S, id: NodeId) -> bool {
    let mut cur = tree.with_node(id, |n| n.parent).flatten();
    while let Some(nid) = cur {
        let parent = tree.with_node(nid, |n| n.parent).flatten();
        if parent.is_none() {
            return true;
        }
        let Some(s) = styles.get_style(&nid) else {
            return false;
        };
        match s.width {
            Some(Length::Px(_)) => return true,
            Some(Length::Percent(_)) | Some(Length::Calc { .. }) => {
                if matches!(
                    s.position,
                    Some(PositionMode::Absolute | PositionMode::Fixed)
                ) {
                    return true;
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
            return s.left.is_some_and(|l| !matches!(l, Length::Auto))
                && s.right.is_some_and(|l| !matches!(l, Length::Auto));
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
            return false;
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
                        return false;
                    }
                    let grow = s.flex_grow.unwrap_or(0.0);
                    let shrink = s.flex_shrink.unwrap_or(1.0);
                    if matches!(s.flex_basis, Some(Length::Px(_))) && grow == 0.0 && shrink == 0.0 {
                        return true;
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
                    return false;
                }
                Some(CssDisplay::Grid) => {
                    if let Some(cols) = ps.grid_template_columns.as_deref()
                        && !cols.is_empty()
                    {
                        if cols.iter().all(is_fixed_px_track) {
                            return true;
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
                    return false;
                }
                _ => {}
            }
        }
        cur = parent;
    }
    false
}

/// CSS 2.1 §10.5, CSS Sizing 4 §5.2, CSS Flexbox §9.8 & CSS Grid §11: a
/// percentage height resolves when the containing block has a definite block
/// size — explicit `px`, percentage chain reaching a definite ancestor,
/// `aspect-ratio` + definite width, abspos with both `top` & `bottom`, a
/// flexed/stretched flex item inside a definite-height flex container, or a
/// stretched grid item in definite/fr row tracks. The document root counts as
/// definite (resolving against the viewport).
pub(super) fn cb_height_definite<S: StyleLookup>(tree: &DomTree, styles: &S, id: NodeId) -> bool {
    let mut cur = tree.with_node(id, |n| n.parent).flatten();
    while let Some(nid) = cur {
        let parent = tree.with_node(nid, |n| n.parent).flatten();
        if parent.is_none() {
            return true;
        }
        let Some(s) = styles.get_style(&nid) else {
            return false;
        };
        let abspos = matches!(
            s.position,
            Some(PositionMode::Absolute | PositionMode::Fixed)
        );
        match s.height {
            Some(Length::Px(_)) => return true,
            Some(Length::Percent(_)) | Some(Length::Calc { .. }) => {
                if abspos {
                    return true;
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
            return true;
        }
        // CSS Sizing 4 §5.2: a definite width paired with a positive
        // aspect-ratio makes the box's block size definite.
        if s.aspect_ratio.is_some_and(|ar| ar.is_finite() && ar > 0.0)
            && (matches!(s.width, Some(Length::Px(_)))
                || (matches!(s.width, Some(Length::Percent(_) | Length::Calc { .. }))
                    && cb_width_definite(tree, styles, nid)))
        {
            return true;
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
                            return true;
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
                                return true;
                            }
                            if rows.iter().any(is_definite_or_fr_track) {
                                cur = Some(pid);
                                continue;
                            }
                        } else if auto_rows_has_fixed_px(ps.grid_auto_rows_specified.as_deref()) {
                            return true;
                        }
                    }
                }
                _ => {}
            }
        }
        return false;
    }
    false
}

/// Empty every cached layout in `root`'s subtree (taffy's `mark_dirty`
/// propagates only to ancestors). The two post-layout repair passes use it
/// when a fixup touched a float: a repaired float's new collision extent is
/// invisible to its siblings' cache keys — (style, constraints) — so a
/// cached text leaf would keep its float_lines slots wrapped against the
/// float's old extent and paint across the repaired box.
pub(crate) fn bust_subtree_cache(node: diting_taffy::tree::NodeId, tree: &mut TaffyTree<TextLeaf>) {
    let mut stack = vec![node];
    while let Some(cur) = stack.pop() {
        let _ = tree.mark_dirty(cur);
        if let Ok(kids) = tree.children(cur) {
            stack.extend(kids);
        }
    }
}

/// Depth of a taffy node below the ICB — the post-layout repair passes sort
/// their fixups shallow-first so an inner fixup feeds an outer one's basis.
pub(crate) fn taffy_depth(
    taffy_tree: &TaffyTree<TextLeaf>,
    node: diting_taffy::tree::NodeId,
    icb: diting_taffy::tree::NodeId,
) -> usize {
    let (mut d, mut cur) = (0usize, node);
    while cur != icb {
        match taffy_tree.parent(cur) {
            Some(p) => {
                cur = p;
                d += 1;
            }
            None => break,
        }
    }
    d
}

/// Whether `height: <percent>` on element `id` resolves, or folds to `auto`
/// per CSS 2.1 §10.5: it resolves when the containing-block chain is definite
/// (see [`cb_height_definite`]) OR the element is absolutely positioned (the
/// §10.5 exception — its containing block is the nearest positioned
/// ancestor's padding box, definite by construction once that ancestor has
/// laid out).
pub(crate) fn pct_height_resolves<S: StyleLookup>(tree: &DomTree, styles: &S, id: NodeId) -> bool {
    let Some(s) = styles.get_style(&id) else {
        return false;
    };
    if !matches!(
        s.height,
        Some(diting_css::Length::Percent(_) | diting_css::Length::Calc { .. })
    ) {
        return false;
    }
    let abspos = matches!(
        s.position,
        Some(PositionMode::Absolute) | Some(PositionMode::Fixed)
    );
    abspos || cb_height_definite(tree, styles, id)
}

/// Build the taffy leaf for a replaced element. Per-tag natural-size
/// semantics (batch 7a), mirroring blitz-dom layout/mod.rs:
///
/// - `img`: a decoded image gives the natural size/ratio; attributes are
///   presentational hints overriding per-axis with the image ratio
///   back-filling; nothing at all → the CSS default replaced box 300×150.
/// - `canvas`: its width/height attributes ARE the intrinsic size
///   (defaulting 300×150) and it carries an aspect RATIO — a missing axis
///   transfers through it.
/// - `video`/`iframe`/`embed`: attribute-or-300×150 per axis, NO ratio —
///   `<video width=600>` lays out 600×150, height does not transfer.
pub(crate) fn build_replaced_leaf<S: StyleLookup>(
    tree: &DomTree,
    id: NodeId,
    styles: &S,
    images: &HashMap<NodeId, DecodedImage>,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &mut HashMap<diting_taffy::tree::NodeId, NodeId>,
    strut_descent: f32,
) -> Option<diting_taffy::tree::NodeId> {
    // #196: replaced elements skip build_element_inner's display gate (they
    // attach from three run-attach sites that call here directly), so a
    // display:none textarea — baidu/sina ship page templates as hidden
    // textareas — used to lay out as a real control and paint its value
    // (the raw `<style …>` template text) as visible content. One gate
    // here closes all three attach sites at once.
    let raw_style = styles.get_style(&id);
    if raw_style.and_then(|s| s.display) == Some(CssDisplay::None) {
        return None;
    }
    let default_style;
    let style: &ComputedStyle = match raw_style {
        Some(s) => s,
        None => {
            default_style = ComputedStyle::default();
            &default_style
        }
    };
    let (tag, parent_id, aw, ah, nat_w, nat_h, ratio_transfer) = {
        let view = tree.read_view();
        let node = view.get(id);
        let parent_id = node.and_then(|n| n.parent);
        let tag_str = node
            .and_then(|n| n.as_element())
            .map(|e| e.local.as_str())
            .unwrap_or("");
        let attr_f32 = |name: &str| {
            node.and_then(|n| n.get_attribute(name))
                .and_then(|v| v.parse::<f32>().ok())
        };
        let (aw, ah) = if tag_str == "svg" {
            (None, None)
        } else {
            (attr_f32("width"), attr_f32("height"))
        };
        let (nat_w, nat_h, ratio_transfer) = match tag_str {
            "input" => {
                let ty = node.and_then(|n| n.get_attribute("type")).unwrap_or("");
                if ty.eq_ignore_ascii_case("checkbox") || ty.eq_ignore_ascii_case("radio") {
                    (13.0, 13.0, false)
                } else if ty.eq_ignore_ascii_case("range") {
                    (129.0, 16.0, false)
                } else if ty.eq_ignore_ascii_case("image") {
                    let img_ratio = images.get(&id).map(|i| i.width as f32 / i.height as f32);
                    let (w, h) = match (aw, ah) {
                        (Some(w), Some(h)) if h > 0.0 => (w, h),
                        (Some(w), None) => (w, w / img_ratio.unwrap_or(1.0)),
                        (None, Some(h)) => (h * img_ratio.unwrap_or(1.0), h),
                        (None, None) => images
                            .get(&id)
                            .map(|i| (i.width as f32, i.height as f32))
                            .unwrap_or((177.0, 22.0)),
                        _ => (177.0, 22.0),
                    };
                    (w, h, true)
                } else if ty.eq_ignore_ascii_case("button")
                    || ty.eq_ignore_ascii_case("submit")
                    || ty.eq_ignore_ascii_case("reset")
                {
                    let label = node
                        .and_then(|n| n.live_value().or_else(|| n.get_attribute("value")))
                        .unwrap_or("");
                    let label = if label.is_empty() && ty.eq_ignore_ascii_case("submit") {
                        "Submit"
                    } else {
                        label
                    };
                    (label.chars().count() as f32 * 8.8 + 20.0, 22.0, false)
                } else {
                    (177.0, 22.0, false)
                }
            }
            "textarea" => {
                let rows = node
                    .and_then(|n| n.get_attribute("rows"))
                    .and_then(|v| v.trim().parse::<i32>().ok())
                    .filter(|&r| r > 0)
                    .unwrap_or(2) as f32;
                let lh = match style.line_height {
                    Some(diting_css::LineHeightSpec::Px(px)) if px.is_finite() && px > 0.0 => px,
                    Some(diting_css::LineHeightSpec::Number(n)) if n.is_finite() && n > 0.0 => {
                        n * style.font_size.unwrap_or(16.0)
                    }
                    _ => 19.0,
                };
                (177.0, rows * lh, false)
            }
            "select" => {
                let is_multiple = node.is_some_and(|n| n.get_attribute("multiple").is_some());
                let size_attr = node
                    .and_then(|n| n.get_attribute("size"))
                    .and_then(|v| v.trim().parse::<u32>().ok())
                    .filter(|&s| s > 0);
                let is_listbox = is_multiple || size_attr.is_some_and(|s| s > 1);
                let live_label = node
                    .and_then(|n| n.live_value())
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_string);
                drop(view);
                let label = live_label
                    .or_else(|| selected_option_label(tree, id))
                    .unwrap_or_default();
                let w = (label.chars().count() as f32 * 8.8 + 36.0).max(if is_listbox {
                    80.0
                } else {
                    36.0
                });
                let h = if is_listbox {
                    let rows = size_attr.unwrap_or(if is_multiple { 4 } else { 1 }).max(1);
                    rows as f32 * 18.0
                } else {
                    22.0
                };
                return build_replaced_leaf_finish(
                    tree,
                    styles,
                    id,
                    parent_id,
                    style,
                    taffy_tree,
                    node_map,
                    strut_descent,
                    "select",
                    aw,
                    ah,
                    w,
                    h,
                    false,
                );
            }
            "canvas" => (aw.unwrap_or(300.0), ah.unwrap_or(150.0), true),
            "audio" => {
                if node.is_some_and(|n| n.get_attribute("controls").is_some()) {
                    (aw.unwrap_or(300.0), ah.unwrap_or(54.0), false)
                } else {
                    (0.0, 0.0, false)
                }
            }
            "video" | "iframe" | "embed" | "object" => {
                (aw.unwrap_or(300.0), ah.unwrap_or(150.0), false)
            }
            "svg" => {
                let fs = style.font_size.unwrap_or(16.0);
                let svg_attr = |name: &str| {
                    node.and_then(|n| n.get_attribute(name))
                        .map(|v| svg::parse_svg_attr_len(v, fs))
                        .unwrap_or(svg::SvgAttrLen::Missing)
                };
                let (sw, sh) = (svg_attr("width"), svg_attr("height"));
                let vb = node
                    .and_then(|n| n.get_attribute("viewBox"))
                    .and_then(svg::parse_view_box);
                let (w, h, rt) = match vb {
                    Some((_, _, vw, vh)) => {
                        let r = vw / vh;
                        let (w, h) = match (sw, sh) {
                            (svg::SvgAttrLen::Valid(w), svg::SvgAttrLen::Valid(h)) => (w, h),
                            (svg::SvgAttrLen::Valid(w), _) => (w, w / r),
                            (_, svg::SvgAttrLen::Valid(h)) => (h * r, h),
                            (svg::SvgAttrLen::Missing, svg::SvgAttrLen::Missing) => (vw, vh),
                            _ => (0.0, 0.0),
                        };
                        (w, h, true)
                    }
                    None => (
                        match sw {
                            svg::SvgAttrLen::Valid(v) => v,
                            svg::SvgAttrLen::Negative => 0.0,
                            svg::SvgAttrLen::Missing => 300.0,
                        },
                        match sh {
                            svg::SvgAttrLen::Valid(v) => v,
                            svg::SvgAttrLen::Negative => 0.0,
                            svg::SvgAttrLen::Missing => 150.0,
                        },
                        false,
                    ),
                };
                let (saw, sah) = (
                    match sw {
                        svg::SvgAttrLen::Valid(v) => Some(v),
                        _ => None,
                    },
                    match sh {
                        svg::SvgAttrLen::Valid(v) => Some(v),
                        _ => None,
                    },
                );
                return build_replaced_leaf_finish(
                    tree,
                    styles,
                    id,
                    parent_id,
                    style,
                    taffy_tree,
                    node_map,
                    strut_descent,
                    "svg",
                    saw,
                    sah,
                    w,
                    h,
                    rt,
                );
            }
            _ => {
                let img_ratio = images.get(&id).map(|i| i.width as f32 / i.height as f32);
                let (w, h) = match (aw, ah) {
                    (Some(w), Some(h)) if h > 0.0 => (w, h),
                    (Some(w), None) => (w, w / img_ratio.unwrap_or(2.0)),
                    (None, Some(h)) => (h * img_ratio.unwrap_or(2.0), h),
                    (None, None) => images
                        .get(&id)
                        .map(|i| (i.width as f32, i.height as f32))
                        .unwrap_or((300.0, 150.0)),
                    _ => (300.0, 150.0),
                };
                (w, h, true)
            }
        };
        let static_tag = if tag_str == "img" { "img" } else { "" };
        (static_tag, parent_id, aw, ah, nat_w, nat_h, ratio_transfer)
    };
    build_replaced_leaf_finish(
        tree,
        styles,
        id,
        parent_id,
        style,
        taffy_tree,
        node_map,
        strut_descent,
        tag,
        aw,
        ah,
        nat_w,
        nat_h,
        ratio_transfer,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_replaced_leaf_finish<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    id: NodeId,
    parent_id: Option<NodeId>,
    style: &ComputedStyle,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &mut HashMap<diting_taffy::tree::NodeId, NodeId>,
    strut_descent: f32,
    tag: &str,
    aw: Option<f32>,
    ah: Option<f32>,
    nat_w: f32,
    nat_h: f32,
    ratio_transfer: bool,
) -> Option<diting_taffy::tree::NodeId> {
    // #120 zoom: the natural box is a declaration-class size — attrs are
    // presentational hints, decoded image dimensions and the form-control
    // default boxes are intrinsic — and Chrome renders all of them scaled
    // inside a zoom subtree. Scaling here (after the match) keeps the ratio
    // arithmetic above in unscaled coordinates, so ratio_transfer is
    // unaffected (both axes scale together).
    let (nat_w, nat_h) = (nat_w * style.zoom_accum, nat_h * style.zoom_accum);

    // Attrs block ratio transfer for img and svg: width/height attrs are
    // presentational-hint DECLARATIONS, so a CSS override of one axis does
    // not re-derive the other (#cssw stays 100×200, not 100×50). Canvas
    // attrs ARE the intrinsic size and never block.
    let (attr_dw, attr_dh) = if tag == "img" || tag == "svg" {
        (aw.is_some(), ah.is_some())
    } else {
        (false, false)
    };
    let ratio = (ratio_transfer && nat_w > 0.0 && nat_h > 0.0).then_some(nat_w / nat_h);
    let css_w_px = match style.width {
        Some(diting_css::Length::Px(w)) => Some(w),
        _ => None,
    };
    let css_h_px = match style.height {
        Some(diting_css::Length::Px(h)) => Some(h),
        _ => None,
    };
    // Build-time ratio transfer: with exactly one authored CSS px axis and
    // nothing declaring the other, the free axis derives through the
    // natural ratio. taffy's aspect_ratio only re-derives in block/column
    // flows — not the flex-row run wrapper inline atoms now join — while
    // Chrome transfers in every container.
    let derived_h = match (ratio, css_w_px) {
        (Some(r), Some(w)) if !attr_dh => Some(w / r),
        _ => None,
    };
    let derived_w = match (ratio, css_h_px) {
        (Some(r), Some(h)) if !attr_dw => Some(h * r),
        _ => None,
    };

    // Positioning rides into replaced leaves too (to_taffy_style does this
    // for every boxed element): without it an absolutely-positioned
    // input/img/select kept its taffy-relative style, the reparent pass
    // still moved it to the containing block, and it then stacked in flow
    // there ignoring its insets.
    let position = match style.position {
        Some(diting_css::PositionMode::Absolute) | Some(diting_css::PositionMode::Fixed) => {
            Position::Absolute
        }
        _ => Position::Relative,
    };
    let mut s = Style {
        item_is_replaced: true,
        position,
        ..Default::default()
    };
    // Flex/Grid item properties apply to replaced elements directly (e.g.
    // `<img style="flex:1; min-height:0">` or `<img style="align-self:center">`).
    if let Some(fg) = style.flex_grow {
        s.flex_grow = fg;
    }
    if let Some(fs) = style.flex_shrink {
        s.flex_shrink = fs;
    }
    if let Some(fb) = style.flex_basis {
        s.flex_basis = match fb {
            Length::Px(px) => Dimension::length(px),
            Length::Percent(p) => Dimension::percent(p / 100.0),
            Length::Calc { percent, .. } => Dimension::percent(percent / 100.0),
            Length::Auto | Length::MinContent | Length::MaxContent | Length::FitContent => {
                Dimension::auto()
            }
        };
    }
    if let Some(a) = style.align_self {
        s.align_self = Some(match a {
            AlignMode::Stretch => AlignSelf::STRETCH,
            AlignMode::FlexStart | AlignMode::Start => AlignSelf::FLEX_START,
            AlignMode::Center => AlignSelf::CENTER,
            AlignMode::FlexEnd | AlignMode::End => AlignSelf::FLEX_END,
        });
    }
    if let Some(j) = style.justify_self {
        s.justify_self = Some(match j {
            JustifyMode::Stretch => AlignSelf::STRETCH,
            JustifyMode::Center => AlignSelf::CENTER,
            JustifyMode::FlexEnd | JustifyMode::End => AlignSelf::FLEX_END,
            _ => AlignSelf::FLEX_START,
        });
    }
    if let Some(name) = &style.grid_area {
        let start = GridPlacement::NamedLine(format!("{name}-start"), 1);
        let end = GridPlacement::NamedLine(format!("{name}-end"), 1);
        s.grid_row = diting_taffy::geometry::Line {
            start: start.clone(),
            end: end.clone(),
        };
        s.grid_column = diting_taffy::geometry::Line { start, end };
    } else if style.grid_row_start.is_some()
        || style.grid_row_end.is_some()
        || style.grid_column_start.is_some()
        || style.grid_column_end.is_some()
    {
        s.grid_row = diting_taffy::geometry::Line {
            start: grid_line(&style.grid_row_start),
            end: grid_line(&style.grid_row_end),
        };
        s.grid_column = diting_taffy::geometry::Line {
            start: grid_line(&style.grid_column_start),
            end: grid_line(&style.grid_column_end),
        };
    }
    if style.margin.top.is_some()
        || style.margin.right.is_some()
        || style.margin.bottom.is_some()
        || style.margin.left.is_some()
    {
        s.margin = crate::style_map::margin_rect(style);
    }
    if style.top.is_some()
        || style.right.is_some()
        || style.bottom.is_some()
        || style.left.is_some()
    {
        s.inset = crate::style_map::inset_rect(style);
    }
    // UA/author border lays out on replaced boxes too (batch 7a): the
    // iframe's UA `2px inset` makes a width=600 attr box come out 604.
    // taffy sizes are border-box, so the attr/CSS size gets the widths
    // added (content-box semantics of the HTML attributes).
    let bline = style.border_style.is_some();
    let bw = |which: f32| -> LengthPercentage {
        LengthPercentage::length(if bline { which } else { 0.0 })
    };
    let (bt, br, bb, bl) = (
        side_px(style.border_width.top),
        side_px(style.border_width.right),
        side_px(style.border_width.bottom),
        side_px(style.border_width.left),
    );
    s.border = diting_taffy::geometry::Rect {
        top: bw(bt),
        right: bw(br),
        bottom: bw(bb),
        left: bw(bl),
    };
    // min-width / max-width / min-height / max-height clamp replaced boxes
    // just like normal boxes (e.g. `<svg width="-80" style="min-width:80px">`).
    let (pt, pr, pb, pl) = (
        side_px(style.padding.top),
        side_px(style.padding.right),
        side_px(style.padding.bottom),
        side_px(style.padding.left),
    );
    s.padding = diting_taffy::geometry::Rect {
        top: LengthPercentage::length(pt),
        right: LengthPercentage::length(pr),
        bottom: LengthPercentage::length(pb),
        left: LengthPercentage::length(pl),
    };
    let border_box = matches!(style.box_sizing, Some(diting_css::BoxSizing::BorderBox));
    let bw_x = if bline { bl + br } else { 0.0 };
    let bw_y = if bline { bt + bb } else { 0.0 };
    let bx_extra = if !border_box { bw_x + pl + pr } else { 0.0 };
    let by_extra = if !border_box { bw_y + pt + pb } else { 0.0 };
    s.min_size = Size {
        width: crate::style_map::lpa_clamp(style.min_width, bx_extra),
        height: crate::style_map::lpa_clamp(style.min_height, by_extra),
    };
    s.max_size = Size {
        width: crate::style_map::lpa_clamp(style.max_width, bx_extra),
        height: crate::style_map::lpa_clamp(style.max_height, by_extra),
    };

    let parent_style = parent_id.and_then(|p| styles.get_style(&p));
    let abspos = matches!(
        style.position,
        Some(PositionMode::Absolute | PositionMode::Fixed)
    );
    let in_flex = !abspos && parent_style.is_some_and(|p| p.display == Some(CssDisplay::Flex));
    let parent_is_flex_col = in_flex
        && parent_style.is_some_and(|p| {
            matches!(
                p.flex_direction,
                Some(CssFlexDirection::Column | CssFlexDirection::ColumnReverse)
            )
        });
    let parent_is_flex_row = in_flex && !parent_is_flex_col;
    let flexed_main = style.flex_grow.is_some_and(|g| g > 0.0)
        || matches!(
            style.flex_basis,
            Some(Length::Px(_) | Length::Percent(_) | Length::Calc { .. })
        );
    let pct_h_ok = matches!(style.height, Some(Length::Percent(_) | Length::Calc { .. }))
        && pct_height_resolves(tree, styles, id);
    let css_w_definite = matches!(style.width, Some(Length::Px(_)))
        || (matches!(style.width, Some(Length::Percent(_) | Length::Calc { .. }))
            && (abspos || cb_width_definite(tree, styles, id)))
        || (parent_is_flex_row && flexed_main);
    let css_h_definite = matches!(style.height, Some(Length::Px(_)))
        || pct_h_ok
        || (parent_is_flex_col && flexed_main);
    let both_definite = (css_w_definite && (css_h_definite || attr_dh))
        || (css_h_definite && (css_w_definite || attr_dw));

    // When a definite `%`/`calc` width leaves height `auto` (and no height
    // attr blocks ratio transfer), let Taffy derive height from the resolved
    // width via `aspect_ratio` instead of pinning to `nat_h` (and vice versa).
    let auto_h_from_pct_w = !both_definite
        && css_w_definite
        && matches!(style.width, Some(Length::Percent(_) | Length::Calc { .. }))
        && !attr_dh
        && ratio.is_some()
        && !matches!(style.height, Some(Length::Px(_)))
        && !pct_h_ok;
    let auto_w_from_pct_h = !both_definite
        && pct_h_ok
        && !attr_dw
        && ratio.is_some()
        && !matches!(
            style.width,
            Some(Length::Px(_) | Length::Percent(_) | Length::Calc { .. })
        );

    let flex_auto_w = parent_is_flex_row
        && flexed_main
        && !matches!(
            style.width,
            Some(Length::Px(_) | Length::Percent(_) | Length::Calc { .. })
        );
    let flex_auto_h = parent_is_flex_col
        && flexed_main
        && !matches!(style.height, Some(Length::Px(_)))
        && !pct_h_ok;

    // The strut descent (inline atoms only — block-level callers pass 0)
    // extends the LEAF below the element box so the line box spans the
    // strut's full extent; collect subtracts `baked_strut` back from the
    // recorded rect, so arms that do NOT add `strut_descent` (percent/calc
    // or auto height) must record `0.0` on `TextLeaf::Replaced`.
    let mut baked_strut = 0.0f32;
    s.size = Size {
        width: match style.width {
            Some(Length::Px(w)) => {
                Dimension::length(if border_box { w } else { w + bw_x + pl + pr })
            }
            Some(Length::Percent(p)) => Dimension::percent(p / 100.0),
            // Percent-only placeholder (same convention as to_taffy_style).
            Some(Length::Calc { percent, .. }) => Dimension::percent(percent / 100.0),
            Some(Length::Auto | Length::MinContent | Length::MaxContent | Length::FitContent)
            | None => {
                if auto_w_from_pct_h || flex_auto_w {
                    Dimension::auto()
                } else {
                    Dimension::length(derived_w.unwrap_or(nat_w) + bw_x + pl + pr)
                }
            }
        },
        height: match style.height {
            Some(Length::Px(h)) => {
                baked_strut = strut_descent;
                Dimension::length((if border_box { h } else { h + bw_y + pt + pb }) + strut_descent)
            }
            Some(Length::Percent(p)) if pct_h_ok => Dimension::percent(p / 100.0),
            Some(Length::Calc { percent, .. }) if pct_h_ok => Dimension::percent(percent / 100.0),
            // Percent (or calc with a percent part) against a content-sized
            // ancestor behaves as `auto` (§10.5) — for a replaced box its
            // natural height. Taffy would resolve the percent against an
            // indefinite CB to 0, collapsing `height:100%` iframes inside
            // auto-height wrappers (the webtop .window-body case) to zero.
            Some(
                Length::Auto
                | Length::MinContent
                | Length::MaxContent
                | Length::FitContent
                | Length::Percent(_)
                | Length::Calc { .. },
            )
            | None => {
                if auto_h_from_pct_w || flex_auto_h {
                    Dimension::auto()
                } else {
                    baked_strut = strut_descent;
                    Dimension::length(derived_h.unwrap_or(nat_h) + bw_y + pt + pb + strut_descent)
                }
            }
        },
    };
    // When both axes are explicitly constrained, clear `aspect_ratio`: Taffy's
    // `compute_leaf_layout` (`PerformLayout`) enforces
    // `height = max(clamped.height, clamped.width / aspect_ratio)` even when
    // both sizes are definite, which would inflate portrait `<img>` boxes past
    // their explicit `height: 100%` / `height: 358px` box and break
    // `object-fit: cover` / `contain`. Otherwise fold `baked_strut` into the
    // denominator so cyclic-percent height→width transfer lands on `nat_w`.
    s.aspect_ratio = if both_definite {
        None
    } else {
        (ratio_transfer && nat_w > 0.0 && nat_h > 0.0).then_some(nat_w / (nat_h + baked_strut))
    };

    let node = taffy_tree
        .new_leaf_with_context(
            s,
            TextLeaf::Replaced {
                strut_descent: baked_strut,
            },
        )
        .ok()?;
    node_map.insert(node, id);
    Some(node)
}

/// Natural `(width, height)` in CSS px for ratio-bearing replaced elements
/// (`img`, `canvas`, `svg`), scaled by `zoom_accum`, for CSS 2.1 §10.4
/// proportional min/max clamping.
fn replaced_intrinsic_ratio_size(
    tree: &DomTree,
    id: NodeId,
    st: &ComputedStyle,
    images: &HashMap<NodeId, DecodedImage>,
) -> Option<(f32, f32)> {
    let tag = tree
        .with_node(id, |n| n.as_element().map(|e| e.local.to_string()))
        .flatten()?;
    let attr = |name: &str| {
        tree.with_node(id, |n| n.get_attribute(name).map(|v| v.to_string()))
            .flatten()
            .and_then(|v| v.parse::<f32>().ok())
    };
    let (aw, ah) = (attr("width"), attr("height"));
    let (nat_w, nat_h) = match tag.as_str() {
        "img" => {
            let img_ratio = images.get(&id).map(|i| i.width as f32 / i.height as f32);
            match (aw, ah) {
                (Some(w), Some(h)) if h > 0.0 => (w, h),
                (Some(w), None) => (w, w / img_ratio.unwrap_or(2.0)),
                (None, Some(h)) => (h * img_ratio.unwrap_or(2.0), h),
                (None, None) => images.get(&id).map(|i| (i.width as f32, i.height as f32))?,
                _ => return None,
            }
        }
        "canvas" => (aw.unwrap_or(300.0), ah.unwrap_or(150.0)),
        "svg" => {
            let vb = tree
                .with_node(id, |n| n.get_attribute("viewBox").map(|v| v.to_string()))
                .flatten()
                .and_then(|v| svg::parse_view_box(&v))?;
            let (_, _, vw, vh) = vb;
            let r = vw / vh;
            let fs = st.font_size.unwrap_or(16.0);
            let svg_attr = |name: &str| {
                tree.with_node(id, |n| n.get_attribute(name).map(|v| v.to_string()))
                    .flatten()
                    .map(|v| svg::parse_svg_attr_len(&v, fs))
                    .unwrap_or(svg::SvgAttrLen::Missing)
            };
            match (svg_attr("width"), svg_attr("height")) {
                (svg::SvgAttrLen::Valid(w), svg::SvgAttrLen::Valid(h)) => (w, h),
                (svg::SvgAttrLen::Valid(w), _) => (w, w / r),
                (_, svg::SvgAttrLen::Valid(h)) => (h * r, h),
                (svg::SvgAttrLen::Missing, svg::SvgAttrLen::Missing) => (vw, vh),
                _ => return None,
            }
        }
        _ => return None,
    };
    let (w, h) = (nat_w * st.zoom_accum, nat_h * st.zoom_accum);
    (w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0).then_some((w, h))
}

/// CSS 2.1 §10.4 constraint resolution table for a replaced element with an
/// intrinsic aspect ratio and `width: auto; height: auto`. Returns `Some((w, h))`
/// when at least one min/max constraint is active, `None` when the natural size
/// already satisfies every bound.
fn resolve_replaced_min_max(
    w: f32,
    h: f32,
    min_w: Option<f32>,
    max_w: Option<f32>,
    min_h: Option<f32>,
    max_h: Option<f32>,
) -> Option<(f32, f32)> {
    let min_w = min_w.unwrap_or(0.0).max(0.0);
    let min_h = min_h.unwrap_or(0.0).max(0.0);
    let max_w = max_w.unwrap_or(f32::INFINITY).max(min_w);
    let max_h = max_h.unwrap_or(f32::INFINITY).max(min_h);
    let over_w = w > max_w;
    let over_h = h > max_h;
    let under_w = w < min_w;
    let under_h = h < min_h;
    if !over_w && !over_h && !under_w && !under_h {
        return None;
    }
    let out = match (over_w, over_h, under_w, under_h) {
        (true, true, _, _) => {
            if max_w / w <= max_h / h {
                (max_w, (max_w * h / w).max(min_h))
            } else {
                ((max_h * w / h).max(min_w), max_h)
            }
        }
        (true, false, false, true) => (max_w, min_h),
        (false, true, true, false) => (min_w, max_h),
        (false, false, true, true) => {
            if min_w / w <= min_h / h {
                ((min_h * w / h).min(max_w), min_h)
            } else {
                (min_w, (min_w * h / w).min(max_h))
            }
        }
        (true, _, _, _) => (max_w, (max_w * h / w).max(min_h)),
        (_, true, _, _) => ((max_h * w / h).max(min_w), max_h),
        (_, _, true, _) => (min_w, (min_w * h / w).min(max_h)),
        (_, _, _, true) => ((min_h * w / h).min(max_w), min_h),
        _ => (w, h),
    };
    Some(out)
}

/// Post-solve repair for replaced leaves:
/// 1. Inline-level replaced elements (`<img>`, `<svg>`, `<canvas>`, `<iframe>`)
///    sit inside an anonymous `run_wrapper` whose Taffy height is `auto`, which
///    prevents `%`/`calc()` `height` / `min-height` / `max-height` from seeing
///    the true containing block's definite height (`.tile { height: 358px }` or
///    Flex item `flex: 1; min-height: 0`). Once the containing block has
///    settled, resolve those height percentages against its content height.
/// 2. For `width: auto; height: auto` replaced elements clamped by `min-*` /
///    `max-*` (`max-width: 100%; max-height: 100%`), apply CSS 2.1 §10.4
///    proportional clamping and clear `aspect_ratio` so Taffy's leaf pass never
///    re-inflates height past `max-height`.
#[inline]
pub(crate) fn replaced_needs_repair_candidate(st: &ComputedStyle) -> bool {
    let pct_or_calc =
        |l: Option<Length>| matches!(l, Some(Length::Percent(_) | Length::Calc { .. }));
    if pct_or_calc(st.height) || pct_or_calc(st.min_height) || pct_or_calc(st.max_height) {
        return true;
    }
    let both_auto = matches!(st.width, None | Some(Length::Auto))
        && matches!(st.height, None | Some(Length::Auto));
    let has_clamp = st.min_width.is_some()
        || st.max_width.is_some()
        || st.min_height.is_some()
        || st.max_height.is_some();
    both_auto && has_clamp
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn repair_replaced_sizes<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    images: &HashMap<NodeId, DecodedImage>,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    candidates_in: &[(diting_taffy::tree::NodeId, NodeId)],
    run_wrappers: &HashSet<diting_taffy::tree::NodeId>,
    icb_node: diting_taffy::tree::NodeId,
    available: Size<AvailableSpace>,
) -> Result<bool, SolveAborted> {
    if candidates_in.is_empty() {
        return Ok(false);
    }
    let mut candidates: Vec<(diting_taffy::tree::NodeId, NodeId)> = candidates_in.to_vec();
    if candidates.len() > 1 {
        candidates.sort_by_key(|(t, _)| taffy_depth(taffy_tree, *t, icb_node));
    }
    let mut any_changed = false;
    let mut float_fixups = false;

    for (tnid, dom_id) in candidates {
        let Some(st) = styles.get_style(&dom_id) else {
            continue;
        };
        let parent = taffy_tree.parent(tnid);
        let in_run_wrapper = parent.is_some_and(|p| run_wrappers.contains(&p));
        let mut cb_opt = parent;
        while let Some(p) = cb_opt
            && run_wrappers.contains(&p)
        {
            cb_opt = taffy_tree.parent(p);
        }
        let Some(cb_tnid) = cb_opt else {
            continue;
        };
        let Ok(cb_layout) = taffy_tree.layout(cb_tnid) else {
            continue;
        };
        let cb_w = (cb_layout.size.width
            - cb_layout.padding.left
            - cb_layout.padding.right
            - cb_layout.border.left
            - cb_layout.border.right)
            .max(0.0);
        let cb_h = (cb_layout.size.height
            - cb_layout.padding.top
            - cb_layout.padding.bottom
            - cb_layout.border.top
            - cb_layout.border.bottom)
            .max(0.0);

        let bline = st.border_style.is_some();
        let pb_x = side_px(st.padding.left)
            + side_px(st.padding.right)
            + if bline {
                side_px(st.border_width.left) + side_px(st.border_width.right)
            } else {
                0.0
            };
        let pb_y = side_px(st.padding.top)
            + side_px(st.padding.bottom)
            + if bline {
                side_px(st.border_width.top) + side_px(st.border_width.bottom)
            } else {
                0.0
            };
        let border_box = matches!(st.box_sizing, Some(diting_css::BoxSizing::BorderBox));
        let by_extra = if border_box { 0.0 } else { pb_y };

        let h_def = cb_height_definite(tree, styles, dom_id);
        let pct_h_ok = pct_height_resolves(tree, styles, dom_id);
        let Some(mut ts) = taffy_tree.style(tnid).ok().cloned() else {
            continue;
        };
        let orig_ts = ts.clone();
        let mut changed = false;

        if (in_run_wrapper && pct_h_ok)
            || (pct_h_ok && matches!(st.height, Some(Length::Calc { px, .. }) if px != 0.0))
        {
            match st.height {
                Some(Length::Percent(p)) => {
                    ts.size.height = Dimension::length((cb_h * p / 100.0).max(0.0) + by_extra);
                    changed = true;
                }
                Some(Length::Calc { percent, px }) => {
                    ts.size.height =
                        Dimension::length((cb_h * percent / 100.0 + px).max(0.0) + by_extra);
                    changed = true;
                }
                _ => {}
            }
        }
        if in_run_wrapper && h_def {
            match st.min_height {
                Some(Length::Percent(p)) => {
                    ts.min_size.height =
                        LengthPercentageAuto::length((cb_h * p / 100.0).max(0.0) + by_extra);
                    changed = true;
                }
                Some(Length::Calc { percent, px }) => {
                    ts.min_size.height = LengthPercentageAuto::length(
                        (cb_h * percent / 100.0 + px).max(0.0) + by_extra,
                    );
                    changed = true;
                }
                _ => {}
            }
            match st.max_height {
                Some(Length::Percent(p)) => {
                    ts.max_size.height =
                        LengthPercentageAuto::length((cb_h * p / 100.0).max(0.0) + by_extra);
                    changed = true;
                }
                Some(Length::Calc { percent, px }) => {
                    ts.max_size.height = LengthPercentageAuto::length(
                        (cb_h * percent / 100.0 + px).max(0.0) + by_extra,
                    );
                    changed = true;
                }
                _ => {}
            }
        }

        let both_auto = matches!(st.width, None | Some(Length::Auto))
            && matches!(st.height, None | Some(Length::Auto));
        let has_clamp = st.min_width.is_some()
            || st.max_width.is_some()
            || st.min_height.is_some()
            || st.max_height.is_some();
        let flexed = st.flex_grow.is_some_and(|g| g > 0.0)
            || matches!(
                st.flex_basis,
                Some(Length::Px(_) | Length::Percent(_) | Length::Calc { .. })
            );
        if both_auto
            && has_clamp
            && !flexed
            && let Some((nat_w, nat_h)) = replaced_intrinsic_ratio_size(tree, dom_id, st, images)
        {
            let resolve_clamp =
                |l: Option<Length>, cb: f32, pct_ok: bool, pb: f32| -> Option<f32> {
                    let raw = match l? {
                        Length::Px(v) => v,
                        Length::Percent(p) if pct_ok => cb * p / 100.0,
                        Length::Calc { percent, px } if pct_ok => cb * percent / 100.0 + px,
                        _ => return None,
                    };
                    let content = if border_box { raw - pb } else { raw };
                    Some(content.max(0.0))
                };
            let w_def = matches!(
                st.position,
                Some(PositionMode::Absolute | PositionMode::Fixed)
            ) || cb_width_definite(tree, styles, dom_id);
            let min_w = resolve_clamp(st.min_width, cb_w, w_def, pb_x);
            let max_w = resolve_clamp(st.max_width, cb_w, w_def, pb_x);
            let min_h = resolve_clamp(st.min_height, cb_h, h_def, pb_y);
            let max_h = resolve_clamp(st.max_height, cb_h, h_def, pb_y);
            if let Some((rw, rh)) =
                resolve_replaced_min_max(nat_w, nat_h, min_w, max_w, min_h, max_h)
            {
                let baked_strut = match taffy_tree.get_node_context(tnid) {
                    Some(TextLeaf::Replaced { strut_descent }) => *strut_descent,
                    _ => 0.0,
                };
                ts.size.width = Dimension::length(rw + pb_x);
                ts.size.height = Dimension::length(rh + pb_y + baked_strut);
                ts.aspect_ratio = None;
                changed = true;
            }
        }

        if changed && ts != orig_ts {
            float_fixups |= st.float_side.is_some();
            let _ = taffy_tree.set_style(tnid, ts);
            any_changed = true;
        }
    }

    if any_changed {
        if float_fixups {
            bust_subtree_cache(icb_node, taffy_tree);
        }
        re_solve_taffy(taffy_tree, fonts, icb_node, available)?;
    }
    Ok(any_changed)
}
