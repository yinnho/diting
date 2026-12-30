//! Classic (non-overlay) scrollbars in the solve: which boxes reserve a
//! scrollbar/gutter, how the reservation is expressed to taffy, and the
//! overflow-driven fixed point for `overflow: auto`.
//!
//! The reservation rides in the taffy node's *padding* (the gutter sits
//! between the border and the padding in CSS, but every sum the box model
//! takes is the same, and padding is the one slot that already handles every
//! side, rtl and `both-edges` identically in block, flex and grid). What
//! was reserved is recorded per element as a [`UsedScrollbar`] so CSSOM
//! (`clientWidth`, `clientLeft`) and paint read one verdict.
//!
//! `overflow: auto` boxes only reserve once their content overflows, which is
//! only known after a solve: [`detect`] measures every candidate against the
//! solved tree, [`force`] records the axes that need a bar, and the caller
//! re-solves until nothing new appears (monotone, so it terminates).

use std::cell::RefCell;
use std::collections::HashMap;

use diting_css::{
    ComputedStyle, Display as CssDisplay, Length, Overflow, ScrollbarWidth, TextDirection,
    UsedScrollbar, WritingMode,
};
use diting_dom::tree::{DomTree, NodeId};
use diting_taffy::prelude::{LengthPercentage, Style};

use crate::layout_solve::SolvedGeometry;
use crate::solve_fixup::StyleLookup;
use crate::style_map::side_px;

/// Axes an auto box has been forced to reserve a bar on: (horizontal bar,
/// vertical bar).
type Axes = (bool, bool);

#[derive(Default)]
struct Forced {
    elems: HashMap<NodeId, Axes>,
    viewport: Axes,
}

thread_local! {
    static FORCED: RefCell<Forced> = RefCell::new(Forced::default());
    static CLASSIC: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
    static HIDDEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Run `f` with classic scrollbars switched off on this thread: no box
/// reserves a bar or gutter and the viewport keeps its full width. For the
/// static render paths (full-page PNG, iframe composites) that paint no
/// bars of their own, where a reserved-but-empty strip would be a defect.
pub fn without_classic_scrollbars<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            CLASSIC.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(CLASSIC.with(|c| c.replace(false)));
    f()
}

/// Run `f` with scrollbar visibility controlled by `hidden` (`--hide-scrollbars`
/// or `Emulation.setScrollbarsHidden`). Unlike [`without_classic_scrollbars`],
/// hiding scrollbars suppresses active bar reservations and paint while still
/// honoring explicit `scrollbar-gutter: stable` reservations, matching Blink.
pub fn with_scrollbars_hidden<R>(hidden: bool, f: impl FnOnce() -> R) -> R {
    struct RestoreHidden(bool);
    impl Drop for RestoreHidden {
        fn drop(&mut self) {
            HIDDEN.with(|h| h.set(self.0));
        }
    }
    let _restore = RestoreHidden(HIDDEN.with(|h| h.replace(hidden)));
    f()
}

/// True when active classic scrollbars are suppressed on this thread (either
/// `without_classic_scrollbars` or `with_scrollbars_hidden(true)`), so content
/// overflow never flips viewport scrollbar reservations.
#[inline]
pub(crate) fn active_bars_suppressed() -> bool {
    !CLASSIC.with(std::cell::Cell::get) || HIDDEN.with(std::cell::Cell::get)
}

/// Drop every forced axis (start of a fresh solve sequence).
pub(crate) fn reset() {
    FORCED.with(|f| *f.borrow_mut() = Forced::default());
}

fn forced_for(id: NodeId) -> Axes {
    FORCED.with(|f| f.borrow().elems.get(&id).copied().unwrap_or((false, false)))
}

fn viewport_forced() -> Axes {
    FORCED.with(|f| f.borrow().viewport)
}

fn px_or_none(l: &Option<Length>) -> bool {
    matches!(l, None | Some(Length::Px(_)))
}

fn padding_px(l: &Option<Length>) -> f32 {
    match l {
        Some(Length::Px(v)) => *v,
        _ => 0.0,
    }
}

fn is_vertical_mode(style: &ComputedStyle) -> bool {
    matches!(
        style.writing_mode,
        Some(
            WritingMode::VerticalRl
                | WritingMode::VerticalLr
                | WritingMode::SidewaysRl
                | WritingMode::SidewaysLr
        )
    )
}

/// Elements that never grow a classic scrollbar through this path: replaced
/// content and form controls paint their own, and tables/inlines have no
/// scroll container box.
fn eligible<S: StyleLookup>(tree: &DomTree, styles: &S, id: NodeId, style: &ComputedStyle) -> bool {
    if style.display_contents {
        return false;
    }
    if !matches!(
        style.display,
        None | Some(
            CssDisplay::Block | CssDisplay::Flex | CssDisplay::Grid | CssDisplay::InlineBlock
        )
    ) {
        return false;
    }
    enum TagClass {
        Body,
        Disallowed,
        Other,
    }
    let cls = tree
        .with_node(id, |n| {
            let e = n.as_element()?;
            let s = e.local.as_str();
            if s.eq_ignore_ascii_case("body") {
                Some(TagClass::Body)
            } else if [
                "html", "img", "video", "audio", "canvas", "iframe", "embed", "object", "svg",
                "input", "textarea", "select", "button", "details", "table", "tr", "td", "th",
                "math",
            ]
            .iter()
            .any(|t| s.eq_ignore_ascii_case(t))
            {
                Some(TagClass::Disallowed)
            } else {
                Some(TagClass::Other)
            }
        })
        .flatten();
    match cls {
        Some(TagClass::Body) => {
            !crate::layout_collect::body_overflow_propagates_with(tree, styles, id, |x| {
                has_box(styles, x)
            })
        }
        Some(TagClass::Other) => true,
        Some(TagClass::Disallowed) | None => false,
    }
}

/// The reservation for one box. `forced` carries the auto axes known to
/// overflow. `rtl_flip` puts the vertical bar on the left in rtl boxes
/// (true for elements, false for the viewport, which stays on the right).
fn plan_axes(
    style: &ComputedStyle,
    ox: Overflow,
    oy: Overflow,
    forced: Axes,
    rtl_flip: bool,
) -> Option<UsedScrollbar> {
    let w = style.scrollbar_width_kw().px();
    if w <= 0.0 || style.scrollbar_width_kw() == ScrollbarWidth::None || !CLASSIC.with(|c| c.get())
    {
        return None;
    }
    let hidden = HIDDEN.with(|h| h.get());
    let vertical_mode = is_vertical_mode(style);
    let bar_v = !hidden && (oy == Overflow::Scroll || (oy == Overflow::Auto && forced.1));
    let bar_h = !hidden && (ox == Overflow::Scroll || (ox == Overflow::Auto && forced.0));
    let g = style.scrollbar_gutter_kw();
    let scrolls = |o: Overflow| matches!(o, Overflow::Hidden | Overflow::Scroll | Overflow::Auto);
    let stable_v = g.stable && !vertical_mode && scrolls(oy);
    let stable_h = g.stable && vertical_mode && scrolls(ox);
    let rtl = rtl_flip && style.direction == Some(TextDirection::Rtl);
    let mut u = UsedScrollbar {
        thickness: w,
        vertical: bar_v,
        horizontal: bar_h,
        ..UsedScrollbar::default()
    };
    if bar_v || stable_v {
        if rtl {
            u.left = w;
        } else {
            u.right = w;
        }
    }
    if bar_h || stable_h {
        u.bottom = w;
    }
    if g.both_edges {
        if stable_v {
            if rtl {
                u.right = w;
            } else {
                u.left = w;
            }
        }
        if stable_h {
            u.top = w;
        }
    }
    // A percentage/calc padding cannot absorb a px reservation: that side
    // stays unreserved rather than guessed.
    if !px_or_none(&style.padding.left) {
        u.left = 0.0;
    }
    if !px_or_none(&style.padding.right) {
        u.right = 0.0;
    }
    if !px_or_none(&style.padding.top) {
        u.top = 0.0;
    }
    if !px_or_none(&style.padding.bottom) {
        u.bottom = 0.0;
    }
    if u.is_empty() { None } else { Some(u) }
}

fn plan_for<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    id: NodeId,
    style: &ComputedStyle,
) -> Option<UsedScrollbar> {
    if !CLASSIC.with(std::cell::Cell::get) {
        return None;
    }
    let (ox, oy) = style.resolved_overflow();
    let stable_gutter = style.scrollbar_gutter_kw().stable;
    if !stable_gutter
        && (HIDDEN.with(std::cell::Cell::get)
            || (!matches!(ox, Overflow::Scroll | Overflow::Auto)
                && !matches!(oy, Overflow::Scroll | Overflow::Auto)))
    {
        return None;
    }
    if !eligible(tree, styles, id, style) {
        return None;
    }
    plan_axes(style, ox, oy, forced_for(id), true)
}

/// Fold an element's classic scrollbar reservation into its taffy border box
/// inset so BOTH in-flow children and out-of-flow (`position: absolute;
/// right: 0; bottom: 0`) descendants stay strictly inside the scrollport
/// (CSS Positioning §2.1: scrollbar gutters shrink the padding-box CB).
pub(crate) fn apply<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    id: NodeId,
    style: &ComputedStyle,
    s: &mut Style,
) {
    if style.overflow_x.is_none() && style.overflow_y.is_none() && style.scrollbar_gutter.is_none()
    {
        return;
    }
    let Some(u) = plan_for(tree, styles, id, style) else {
        return;
    };
    let bline = style.border_style.is_some();
    let bpx = |l: &Option<Length>| if bline { padding_px(l) } else { 0.0 };
    if u.left > 0.0 {
        s.border.left = LengthPercentage::length(bpx(&style.border_width.left) + u.left);
    }
    if u.right > 0.0 {
        s.border.right = LengthPercentage::length(bpx(&style.border_width.right) + u.right);
    }
    if u.top > 0.0 {
        s.border.top = LengthPercentage::length(bpx(&style.border_width.top) + u.top);
    }
    if u.bottom > 0.0 {
        s.border.bottom = LengthPercentage::length(bpx(&style.border_width.bottom) + u.bottom);
    }
}

/// The viewport's `(overflow-x, overflow-y)`: the root element's, or the
/// first body's when the root leaves both visible (css-overflow-3 §3.3).
/// `visible` on the viewport behaves as `auto`.
fn viewport_overflow<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    root: NodeId,
    has_box: impl Fn(NodeId) -> bool,
) -> (Overflow, Overflow) {
    let axes = |id: NodeId| {
        styles
            .get_style(&id)
            .map(|s| s.resolved_overflow())
            .unwrap_or((Overflow::Visible, Overflow::Visible))
    };
    let (mut ox, mut oy) = axes(root);
    if ox == Overflow::Visible && oy == Overflow::Visible {
        let body = tree.children(root).into_iter().find(|c| {
            tree.with_node(*c, |n| {
                n.as_element()
                    .is_some_and(|e| (*e.local).eq_ignore_ascii_case("body"))
            })
            .unwrap_or(false)
        });
        if let Some(b) = body.filter(|b| has_box(*b)) {
            (ox, oy) = axes(b);
        }
    }
    let norm = |o: Overflow| {
        if o == Overflow::Visible {
            Overflow::Auto
        } else {
            o
        }
    };
    (norm(ox), norm(oy))
}

/// The viewport reservation under the current forced axes.
pub(crate) fn viewport_plan<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    root: NodeId,
) -> UsedScrollbar {
    let Some(root_style) = styles.get_style(&root) else {
        return UsedScrollbar::default();
    };
    let (ox, oy) = viewport_overflow(tree, styles, root, |b| has_box(styles, b));
    plan_axes(root_style, ox, oy, viewport_forced(), false).unwrap_or_default()
}

struct Extent {
    right: f32,
    bottom: f32,
}

const MAX_SCROLLBAR_WALK_DEPTH: usize = 256;

#[allow(clippy::too_many_arguments)]
fn walk<S: StyleLookup>(
    solved: &SolvedGeometry,
    styles: &S,
    node: diting_taffy::tree::NodeId,
    ox: f32,
    oy: f32,
    transparent: &[Option<NodeId>; 2],
    ext: &mut Extent,
    depth: usize,
) {
    if depth >= MAX_SCROLLBAR_WALK_DEPTH {
        return;
    }
    for &c in solved.taffy_tree.children_slice(node) {
        let Ok(l) = solved.taffy_tree.layout(c) else {
            continue;
        };
        let dom = solved.node_map.get(&c).copied();
        let style = dom.and_then(|d| styles.get_style(&d));
        if style.is_some_and(|s| s.position == Some(diting_css::PositionMode::Fixed)) {
            continue;
        }
        let (x, y) = (ox + l.location.x, oy + l.location.y);
        ext.right = ext.right.max(x + l.size.width);
        ext.bottom = ext.bottom.max(y + l.size.height);
        let clips = style
            .is_some_and(|s| s.clips_descendants() || s.contain_layout || s.contain_paint)
            && !transparent.iter().any(|t| t.is_some() && *t == dom);
        if !clips {
            walk(solved, styles, c, x, y, transparent, ext, depth + 1);
        }
    }
}

fn measure<S: StyleLookup>(
    solved: &SolvedGeometry,
    styles: &S,
    node: diting_taffy::tree::NodeId,
    transparent: &[Option<NodeId>; 2],
) -> Extent {
    let mut ext = Extent {
        right: 0.0,
        bottom: 0.0,
    };
    walk(solved, styles, node, 0.0, 0.0, transparent, &mut ext, 0);
    ext
}

/// Outcome of [`detect`]: whether any element or viewport scrollbar was newly forced.
#[derive(Clone, Copy, Default)]
pub(crate) struct DetectOutcome {
    pub(crate) elem_changed: bool,
    pub(crate) viewport_changed: bool,
}

impl DetectOutcome {
    pub(crate) fn any(self) -> bool {
        self.elem_changed || self.viewport_changed
    }
}

/// Measure every `overflow: auto` candidate and the viewport against the
/// solved tree; record the axes that now need a bar. Returns whether
/// anything new was forced (the caller re-solves when it did).
pub(crate) fn detect<S: StyleLookup>(
    solved: &SolvedGeometry,
    tree: &DomTree,
    styles: &S,
    root: NodeId,
) -> DetectOutcome {
    if HIDDEN.with(|h| h.get()) || !CLASSIC.with(|c| c.get()) {
        return DetectOutcome::default();
    }
    const EPS: f32 = 0.01;
    let mut out = DetectOutcome::default();
    let none = [None, None];
    let mut adds: Vec<(NodeId, Axes)> = Vec::new();
    for (&t, &d) in &solved.node_map {
        let Some(style) = styles.get_style(&d) else {
            continue;
        };
        let (ox, oy) = style.resolved_overflow();
        if ox != Overflow::Auto && oy != Overflow::Auto {
            continue;
        }
        if !eligible(tree, styles, d, style) {
            continue;
        }
        let forced = forced_for(d);
        let Some(u) = plan_axes(style, ox, oy, forced, true).or_else(|| {
            // Nothing reserved yet: still measure with a zero reservation.
            (style.scrollbar_width_kw().px() > 0.0 && CLASSIC.with(|c| c.get())).then(|| {
                UsedScrollbar {
                    thickness: style.scrollbar_width_kw().px(),
                    ..UsedScrollbar::default()
                }
            })
        }) else {
            continue;
        };
        let Ok(l) = solved.taffy_tree.layout(t) else {
            continue;
        };
        let ext = measure(solved, styles, t, &none);
        let bline = style.border_style.is_some();
        let bw = |l: &Option<Length>| if bline { side_px(*l) } else { 0.0 };
        let (br, bb) = (
            bw(&style.border_width.right),
            bw(&style.border_width.bottom),
        );
        let limit_b = l.size.height - bb - u.bottom;
        let need_v =
            oy == Overflow::Auto && ext.bottom + padding_px(&style.padding.bottom) > limit_b + EPS;
        // rtl overflows leftwards in CSS, but this engine lays the overflow
        // out left-anchored, so one rule serves both directions: the content
        // (which starts after any left reservation) outruns the right edge.
        let need_h = ox == Overflow::Auto
            && ext.right + padding_px(&style.padding.right) > l.size.width - br - u.right + EPS;
        let new = (need_h && !forced.0, need_v && !forced.1);
        if new.0 || new.1 {
            adds.push((d, (forced.0 || new.0, forced.1 || new.1)));
        }
    }
    FORCED.with(|f| {
        let mut f = f.borrow_mut();
        for (d, axes) in adds {
            f.elems.insert(d, axes);
            out.elem_changed = true;
        }
    });
    // Viewport.
    if let Some(root_style) = styles.get_style(&root) {
        let (ox, oy) = viewport_overflow(tree, styles, root, |b| has_box(styles, b));
        let forced = viewport_forced();
        let u = plan_axes(root_style, ox, oy, forced, false).unwrap_or_default();
        if let Some(icb) = solved.icb_node
            && let Ok(l) = solved.taffy_tree.layout(icb)
        {
            let body_prop = tree
                .children(root)
                .into_iter()
                .find(|c| {
                    tree.with_node(*c, |n| {
                        n.as_element()
                            .is_some_and(|e| (*e.local).eq_ignore_ascii_case("body"))
                    })
                    .unwrap_or(false)
                })
                .filter(|b| {
                    crate::layout_collect::body_overflow_propagates_with(tree, styles, *b, |x| {
                        has_box(styles, x)
                    })
                });
            let transparent = [Some(root), body_prop];
            let ext = measure(solved, styles, icb, &transparent);
            let need_v = oy == Overflow::Auto && ext.bottom > l.size.height - u.bottom + EPS;
            let need_h = ox == Overflow::Auto && ext.right > l.size.width - u.right + EPS;
            let new = (need_h && !forced.0, need_v && !forced.1);
            if new.0 || new.1 {
                FORCED.with(|f| f.borrow_mut().viewport = (forced.0 || new.0, forced.1 || new.1));
                out.viewport_changed = true;
            }
        }
    }
    out
}

/// Early viewport vertical-scrollbar check after `harvest_static_positions`
/// (before `reparent_out_of_flow`): when the in-flow document root ALREADY
/// overflows `viewport_height` and no in-flow `calc()` width can shrink it
/// back below the viewport, force the vertical viewport bar right away so the
/// existing `TaffyTree` finishes in ONE `solve_pass` instead of rebuilding
/// from scratch after `detect()`.
pub(crate) fn pre_check_viewport_vertical<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
    root: NodeId,
    taffy_tree: &crate::flow_tree::FlowTree<crate::text_run::TextLeaf>,
    root_node: diting_taffy::tree::NodeId,
    viewport_height: f32,
) -> Option<UsedScrollbar> {
    if !CLASSIC.with(|c| c.get()) || HIDDEN.with(|h| h.get()) {
        return None;
    }
    let root_style = styles.get_style(&root)?;
    let (_ox, oy) = viewport_overflow(tree, styles, root, |b| has_box(styles, b));
    if oy != Overflow::Auto {
        return None;
    }
    let forced = viewport_forced();
    if forced.1 {
        return None;
    }
    let l = taffy_tree.layout(root_node).ok()?;
    const EPS: f32 = 0.01;
    if l.size.height <= viewport_height + EPS {
        return None;
    }
    let is_pct = |l: Option<Length>| matches!(l, Some(Length::Percent(_)));
    let has_in_flow_reflow_risk = styles.any_style(|s| {
        if matches!(
            s.position,
            Some(diting_css::PositionMode::Absolute | diting_css::PositionMode::Fixed)
        ) {
            return false;
        }
        if s.float_side.is_some()
            || matches!(s.display, Some(CssDisplay::Table | CssDisplay::TableCell))
        {
            return true;
        }
        let native_calc = crate::style_map::can_native_calc_width(s);
        if !native_calc
            && (matches!(s.width, Some(Length::Calc { .. }))
                || matches!(s.min_width, Some(Length::Calc { .. }))
                || matches!(s.max_width, Some(Length::Calc { .. })))
        {
            return true;
        }
        let content_box = !matches!(s.box_sizing, Some(diting_css::BoxSizing::BorderBox));
        if content_box {
            let pct_pad = is_pct(s.padding.left) || is_pct(s.padding.right);
            let any_pb = pct_pad
                || s.padding.left.is_some()
                || s.padding.right.is_some()
                || s.border_style.is_some();
            if (!native_calc || pct_pad)
                && (is_pct(s.width) || is_pct(s.min_width) || is_pct(s.max_width))
                && any_pb
            {
                return true;
            }
            if matches!(s.width, Some(Length::Px(_))) && pct_pad {
                return true;
            }
        }
        false
    });
    if has_in_flow_reflow_risk {
        return None;
    }
    let candidate = plan_axes(root_style, _ox, oy, (forced.0, true), false)?;
    if candidate.right <= 0.0 && candidate.left <= 0.0 {
        return None;
    }
    FORCED.with(|f| {
        f.borrow_mut().viewport.1 = true;
    });
    Some(viewport_plan(tree, styles, root))
}

fn has_box<S: StyleLookup>(styles: &S, id: NodeId) -> bool {
    styles
        .get_style(&id)
        .is_some_and(|s| s.display != Some(CssDisplay::None) && !s.display_contents)
}

/// The settled reservation of every scroll container in a finished solve
/// (viewport verdict keyed by the root element).
pub(crate) fn finalize<S: StyleLookup>(
    solved: &SolvedGeometry,
    tree: &DomTree,
    styles: &S,
    root: NodeId,
) -> HashMap<NodeId, UsedScrollbar> {
    let mut out = HashMap::new();
    if !CLASSIC.with(std::cell::Cell::get) {
        return out;
    }
    let hidden = HIDDEN.with(std::cell::Cell::get);
    for &d in solved.node_map.values() {
        let Some(style) = styles.get_style(&d) else {
            continue;
        };
        if hidden && style.scrollbar_gutter.is_none() {
            continue;
        }
        if let Some(u) = plan_for(tree, styles, d, style) {
            out.insert(d, u);
        }
    }
    let vp = viewport_plan(tree, styles, root);
    if !vp.is_empty() {
        out.insert(root, vp);
    }
    out
}

impl SolvedGeometry {
    /// Copy each scroll container's settled scrollbar reservation and any
    /// direct `::before`/`::after` pseudo-box overflow onto its computed style,
    /// where CSSOM geometry and paint read them.
    pub fn annotate_styles(&self, styles: &mut HashMap<NodeId, ComputedStyle>) {
        for (id, u) in &self.used_scrollbars {
            if let Some(s) = styles.get_mut(id) {
                s.used_scrollbar = Some(*u);
            }
        }
        for (&tnid, &dom_id) in &self.node_map {
            let has_pseudos = styles.get(&dom_id).is_some_and(|s| s.pseudos.is_some());
            if !has_pseudos {
                continue;
            }
            let children = self.taffy_tree.children_slice(tnid);
            let mut max_r = 0.0f32;
            let mut max_b = 0.0f32;
            let mut found = false;
            for &c in children {
                if !matches!(
                    self.taffy_tree.get_node_context(c),
                    Some(crate::text_run::TextLeaf::Pseudo { .. })
                ) {
                    continue;
                }
                if let Ok(cl) = self.taffy_tree.layout(c) {
                    max_r = max_r.max(cl.location.x + cl.size.width);
                    max_b = max_b.max(cl.location.y + cl.size.height);
                    found = true;
                }
            }
            if found && let Some(s) = styles.get_mut(&dom_id) {
                let bline = s.border_style.is_some();
                let bl = if bline {
                    side_px(s.border_width.left)
                } else {
                    0.0
                };
                let bt = if bline {
                    side_px(s.border_width.top)
                } else {
                    0.0
                };
                let u = s.used_scrollbar.unwrap_or_default();
                let ext = [
                    (max_r - bl - u.left).max(0.0),
                    (max_b - bt - u.top).max(0.0),
                ];
                if let Some(pp) = s.pseudos.as_mut() {
                    pp.overflow_extent = Some(ext);
                } else {
                    s.pseudos = Some(Box::new(diting_css::PseudoPair {
                        before: None,
                        after: None,
                        overflow_extent: Some(ext),
                    }));
                }
            }
        }
    }

    /// Copy-on-write counterpart to [`Self::annotate_styles`] over a
    /// [`crate::style_tree::SharedStyleMap`]: only calls [`std::sync::Arc::make_mut`]
    /// on the sparse nodes that actually receive a `used_scrollbar` or
    /// `pseudos.overflow_extent` update, leaving unannotated nodes as zero-copy
    /// `Arc` clones sharing storage with [`crate::StyleTree::styles`].
    pub fn annotate_styles_shared(&self, styles: &mut crate::style_tree::SharedStyleMap) {
        let mut dedup: rustc_hash::FxHashMap<
            (usize, Option<[u32; 2]>),
            std::sync::Arc<ComputedStyle>,
        > = rustc_hash::FxHashMap::default();
        for (id, u) in &self.used_scrollbars {
            if let Some(arc) = styles.get_mut(id)
                && arc.used_scrollbar != Some(*u)
            {
                std::sync::Arc::make_mut(arc).used_scrollbar = Some(*u);
            }
        }
        for (&tnid, &dom_id) in &self.node_map {
            let Some(cur) = styles.get(&dom_id) else {
                continue;
            };
            if cur.pseudos.is_none() {
                continue;
            }
            let children = self.taffy_tree.children_slice(tnid);
            let mut max_r = 0.0f32;
            let mut max_b = 0.0f32;
            let mut found = false;
            for &c in children {
                if !matches!(
                    self.taffy_tree.get_node_context(c),
                    Some(crate::text_run::TextLeaf::Pseudo { .. })
                ) {
                    continue;
                }
                if let Ok(cl) = self.taffy_tree.layout(c) {
                    max_r = max_r.max(cl.location.x + cl.size.width);
                    max_b = max_b.max(cl.location.y + cl.size.height);
                    found = true;
                }
            }
            if !found {
                continue;
            }
            let bline = cur.border_style.is_some();
            let bl = if bline {
                side_px(cur.border_width.left)
            } else {
                0.0
            };
            let bt = if bline {
                side_px(cur.border_width.top)
            } else {
                0.0
            };
            let u = cur.used_scrollbar.unwrap_or_default();
            let ext = [
                (max_r - bl - u.left).max(0.0),
                (max_b - bt - u.top).max(0.0),
            ];
            if cur.pseudos.as_ref().and_then(|pp| pp.overflow_extent) == Some(ext) {
                continue;
            }
            let key = (
                std::sync::Arc::as_ptr(cur) as usize,
                Some([ext[0].to_bits(), ext[1].to_bits()]),
            );
            if let Some(shared_arc) = dedup.get(&key) {
                if let Some(slot) = styles.get_mut(&dom_id) {
                    *slot = std::sync::Arc::clone(shared_arc);
                }
            } else if let Some(arc) = styles.get_mut(&dom_id) {
                let s = std::sync::Arc::make_mut(arc);
                if let Some(pp) = s.pseudos.as_mut() {
                    pp.overflow_extent = Some(ext);
                } else {
                    s.pseudos = Some(Box::new(diting_css::PseudoPair {
                        before: None,
                        after: None,
                        overflow_extent: Some(ext),
                    }));
                }
                dedup.insert(key, std::sync::Arc::clone(arc));
            }
        }
    }
}
