//! Incremental layout sessions (`PersistentLayoutSession`), cached iframe
//! viewport lookup, pure-Rust `IntersectionObserver` batch evaluation,
//! `offsetParent`, `scrollIntoView` planning, cascade-free `elementFromPoint`,
//! and synchronous iframe cache teardown (Track D).

#[cfg(feature = "screenshot")]
use std::collections::HashMap;
#[cfg(feature = "screenshot")]
use std::rc::Rc;

#[cfg(feature = "screenshot")]
use diting_css::{Display, Overflow, PositionMode};
#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeData, NodeId};
#[cfg(feature = "screenshot")]
use diting_layout::PersistentLayoutSession;
#[cfg(feature = "screenshot")]
use diting_webidl::layout_host::{IoBatchRequest, IoBatchTargetResult, IoBatchTargetSpace};
#[cfg(feature = "screenshot")]
use rustc_hash::FxHashMap;

#[cfg(feature = "screenshot")]
use super::super::JsState;
#[cfg(feature = "screenshot")]
use super::super::dom_style::{
    LocalGeomMapRc, RectMapView, SharedStylesRef, StyleMapView, border_sides_px,
    is_element_scroller_view, is_in_viewport_fixed_subtree_view, is_non_replaced_inline,
    materialize_shared_styles, pack_fx_local_geom_rc, pack_fx_rects_rc, root_html_node,
};
#[cfg(feature = "screenshot")]
pub(crate) use super::super::dom_style_custom::{
    clean_f32_coord, contains_ascii_ci, establishes_fixed_cb,
};
#[cfg(feature = "screenshot")]
use super::super::dom_style_custom::{
    parse_clip_path_inset, style_has_bailout_transform, style_padding_sides_px,
};
#[cfg(feature = "screenshot")]
use super::super::hit_test::{flat_parent, is_in_viewport_fixed_subtree, sticky_shifts};
#[cfg(feature = "screenshot")]
use super::ensure_layout_run;
#[cfg(feature = "screenshot")]
use super::iframe_run::{iframe_layout_run_opts, with_iframe_layout_shared};

/// Maximum number of concurrent per-iframe incremental layout sessions kept warm.
#[cfg(feature = "screenshot")]
pub(crate) const MAX_IFRAME_SESSIONS: usize = 4;

/// Packed geometry + styles bundle extracted from an [`IncrementalSessionSlot`].
#[cfg(feature = "screenshot")]
pub(crate) type PackedIncrementalOutput = (
    Rc<HashMap<NodeId, [f32; 4]>>,
    Vec<NodeId>,
    HashMap<NodeId, diting_css::ComputedStyle>,
    LocalGeomMapRc,
    (f32, f32),
);

/// Per-document persistent style + Taffy layout session slot backed by
/// [`PersistentLayoutSession`].
#[cfg(feature = "screenshot")]
pub(crate) struct IncrementalSessionSlot {
    pub(crate) session: PersistentLayoutSession,
    pub(crate) last_epoch: u64,
    pub(crate) last_viewport: (u32, u32),
    pub(crate) layout_ready: bool,
    pub(crate) style_epoch: u64,
    pub(crate) style_viewport: (u32, u32),
    has_styles_env: bool,
    has_layout_env: bool,
    sb_hidden: bool,
    web_fonts_key: u64,
    base_url_hash: u64,
    pub(crate) last_solved_layout_rev: Option<u64>,
    packed_revs: Option<(u64, u64)>,
    cached_rects: Option<Rc<HashMap<NodeId, [f32; 4]>>>,
    cached_local: Option<LocalGeomMapRc>,
    overrides_revs: Option<(u64, u64)>,
    cached_style_overrides: FxHashMap<NodeId, std::sync::Arc<diting_css::ComputedStyle>>,
    pub(crate) dirty_visual_rects: Vec<[f32; 4]>,
}

#[cfg(feature = "screenshot")]
impl IncrementalSessionSlot {
    pub(crate) fn new(within_root: Option<NodeId>) -> Self {
        Self {
            session: PersistentLayoutSession::new(within_root),
            last_epoch: u64::MAX,
            last_viewport: (0, 0),
            layout_ready: false,
            style_epoch: u64::MAX,
            style_viewport: (0, 0),
            has_styles_env: false,
            has_layout_env: false,
            sb_hidden: false,
            web_fonts_key: 0,
            base_url_hash: 0,
            last_solved_layout_rev: None,
            packed_revs: None,
            cached_rects: None,
            cached_local: None,
            overrides_revs: None,
            cached_style_overrides: FxHashMap::default(),
            dirty_visual_rects: Vec::new(),
        }
    }

    pub(crate) fn reset_all(&mut self) {
        self.session.clear();
        self.last_epoch = u64::MAX;
        self.last_viewport = (0, 0);
        self.layout_ready = false;
        self.style_epoch = u64::MAX;
        self.style_viewport = (0, 0);
        self.has_styles_env = false;
        self.has_layout_env = false;
        self.last_solved_layout_rev = None;
        self.packed_revs = None;
        self.cached_rects = None;
        self.cached_local = None;
        self.overrides_revs = None;
        self.cached_style_overrides.clear();
        self.dirty_visual_rects.clear();
    }

    pub(crate) fn sync_style_overrides(&mut self, output_unchanged: bool) {
        let st = self.session.style_tree();
        let revs = (st.style_revision, st.layout_revision);
        if output_unchanged && self.overrides_revs == Some(revs) {
            return;
        }
        self.cached_style_overrides = self.session.style_overrides();
        self.overrides_revs = Some(revs);
    }

    #[inline]
    pub(crate) fn shared_styles(&self) -> SharedStylesRef<'_> {
        SharedStylesRef::new(self.session.styles(), Some(&self.cached_style_overrides))
    }

    #[inline]
    pub(crate) fn styles_for_epoch(&self, epoch: u64) -> SharedStylesRef<'_> {
        let ov =
            (self.layout_ready && self.last_epoch == epoch).then_some(&self.cached_style_overrides);
        SharedStylesRef::new(self.session.styles(), ov)
    }

    pub(crate) fn ensure_style_env(&mut self, base_url_hash: u64) {
        if self.has_styles_env && self.base_url_hash != base_url_hash {
            self.reset_all();
        }
        self.has_styles_env = true;
        self.base_url_hash = base_url_hash;
    }

    pub(crate) fn ensure_full_env(
        &mut self,
        sb_hidden: bool,
        web_fonts_key: u64,
        base_url_hash: u64,
    ) {
        let style_changed = self.has_styles_env && self.base_url_hash != base_url_hash;
        let layout_changed = self.has_layout_env
            && (self.sb_hidden != sb_hidden || self.web_fonts_key != web_fonts_key);
        if style_changed || layout_changed {
            self.reset_all();
        }
        self.has_styles_env = true;
        self.has_layout_env = true;
        self.sb_hidden = sb_hidden;
        self.web_fonts_key = web_fonts_key;
        self.base_url_hash = base_url_hash;
    }

    /// Pack or reuse zero-repack `Rc` geometry maps from `self.session.output()`
    /// and materialize annotated `ComputedStyle`s.
    pub(crate) fn pack_output(
        &mut self,
        epoch: u64,
        vwb: u32,
        vhb: u32,
        output_unchanged: bool,
    ) -> PackedIncrementalOutput {
        let st = self.session.style_tree();
        let revs = (st.style_revision, st.layout_revision);
        let out = self.session.output();
        let (rects_rc, local_rc) = if output_unchanged
            && self.packed_revs == Some(revs)
            && self.last_viewport == (vwb, vhb)
            && let (Some(r), Some(l)) = (&self.cached_rects, &self.cached_local)
        {
            (Rc::clone(r), Rc::clone(l))
        } else {
            let r = pack_fx_rects_rc(&out.rects);
            let l = pack_fx_local_geom_rc(&out.local_geom);
            self.packed_revs = Some(revs);
            self.cached_rects = Some(Rc::clone(&r));
            self.cached_local = Some(Rc::clone(&l));
            (r, l)
        };
        let paint_order = out.paint_order.clone();
        let ink = out.text_ink_extent;
        self.dirty_visual_rects.clear();
        self.dirty_visual_rects.extend(
            out.dirty_visual_rects
                .iter()
                .map(|r| [r.x, r.y, r.width, r.height]),
        );
        self.last_epoch = epoch;
        self.last_viewport = (vwb, vhb);
        self.last_solved_layout_rev = Some(revs.1);
        let styles =
            materialize_shared_styles(self.session.styles(), self.session.solved_geometry());
        (rects_rc, paint_order, styles, local_rc, ink)
    }
}

/// Realm-scoped holder for main-document and bounded-LRU iframe incremental
/// layout sessions.
#[cfg(feature = "screenshot")]
#[derive(Default)]
pub(crate) struct IncrementalLayoutSessions {
    pub(crate) main: Option<IncrementalSessionSlot>,
    pub(crate) iframes: Vec<(NodeId, IncrementalSessionSlot)>,
}

#[cfg(feature = "screenshot")]
impl IncrementalLayoutSessions {
    pub(crate) fn main_slot_mut(&mut self) -> &mut IncrementalSessionSlot {
        self.main
            .get_or_insert_with(|| IncrementalSessionSlot::new(None))
    }

    pub(crate) fn clear_main(&mut self) {
        if let Some(mut slot) = self.main.take() {
            slot.reset_all();
        }
    }

    #[inline]
    pub(crate) fn iframe_slot(&self, root: NodeId) -> Option<&IncrementalSessionSlot> {
        self.iframes
            .iter()
            .find(|(r, _)| *r == root)
            .map(|(_, s)| s)
    }

    pub(crate) fn iframe_slot_mut(&mut self, root: NodeId) -> &mut IncrementalSessionSlot {
        if let Some(pos) = self.iframes.iter().position(|(r, _)| *r == root) {
            let last = self.iframes.len() - 1;
            if pos != last {
                let entry = self.iframes.remove(pos);
                self.iframes.push(entry);
            }
            return &mut self.iframes.last_mut().expect("non-empty").1;
        }
        if self.iframes.len() >= MAX_IFRAME_SESSIONS {
            let (_, mut evicted) = self.iframes.remove(0);
            evicted.reset_all();
        }
        self.iframes
            .push((root, IncrementalSessionSlot::new(Some(root))));
        &mut self.iframes.last_mut().expect("just pushed").1
    }

    pub(crate) fn purge_iframe(&mut self, root: NodeId) {
        if let Some(pos) = self.iframes.iter().position(|(r, _)| *r == root) {
            let (_, mut slot) = self.iframes.remove(pos);
            slot.reset_all();
        }
    }

    pub(crate) fn clear(&mut self) {
        self.clear_main();
        for (_, mut slot) in self.iframes.drain(..) {
            slot.reset_all();
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.main.is_none() && self.iframes.is_empty()
    }
}

/// Walk `parent` and `shadow_host` links to find the owning document or
/// fabricated iframe root (`<html>`) of `nid` in pure Rust.
#[cfg(feature = "screenshot")]
pub(crate) fn subtree_doc_root(dom: &DomTree, nid: NodeId) -> NodeId {
    let mut cur = nid;
    for _ in 0..4096 {
        if let Some(p) = dom.with_node(cur, |n| n.parent).flatten() {
            cur = p;
            continue;
        }
        if let Some(host) = dom.shadow_host(cur) {
            cur = host;
            continue;
        }
        break;
    }
    cur
}

// ============================================================================
// Shared pure-Rust geometry, style, containing-block, and clip helpers
// ============================================================================

#[cfg(feature = "screenshot")]
#[inline]
fn clean_rect4(r: [f64; 4]) -> [f64; 4] {
    [
        clean_f32_coord(r[0]),
        clean_f32_coord(r[1]),
        clean_f32_coord(r[2]),
        clean_f32_coord(r[3]),
    ]
}

#[cfg(feature = "screenshot")]
#[inline]
fn snap_margin_collapse(lo: f64, hi: f64) -> (f64, f64) {
    if hi < lo && (lo - hi) < 1e-6 {
        (lo, lo)
    } else {
        (lo, hi)
    }
}

#[cfg(feature = "screenshot")]
fn parse_margin_px(raw: &str, vw: f64, vh: f64) -> (f64, f64, f64, f64) {
    let mut vals = [0.0f64; 4];
    for (i, tok) in raw.split_whitespace().take(4).enumerate() {
        let base = if i == 0 || i == 2 { vh } else { vw };
        if let Some(n) = tok.strip_suffix("px").and_then(|s| s.parse::<f64>().ok()) {
            vals[i] = n;
        } else if let Some(p) = tok.strip_suffix('%').and_then(|s| s.parse::<f64>().ok()) {
            vals[i] = base * (p / 100.0);
        }
    }
    (vals[0], vals[1], vals[2], vals[3])
}

#[cfg(feature = "screenshot")]
fn is_unslotted_light_child(dom: &DomTree, id: NodeId) -> bool {
    let Some(p) = dom.with_node(id, |n| n.parent).flatten() else {
        return false;
    };
    dom.shadow_root(p).is_some() && dom.assigned_slot(id).is_none()
}

#[cfg(feature = "screenshot")]
pub(crate) fn flat_elem_parent_within(
    dom: &DomTree,
    id: NodeId,
    doc_root: NodeId,
) -> Option<NodeId> {
    if id == doc_root {
        return None;
    }
    let next = flat_parent(dom, id)?;
    if next == doc_root && doc_root == dom.document() {
        return None;
    }
    if dom.with_node(next, |n| n.is_element()).unwrap_or(false) {
        Some(next)
    } else {
        None
    }
}

/// Step one link up the CSS containing-block chain within `doc_root`.
#[cfg(feature = "screenshot")]
pub(crate) fn cb_parent_rust<S: StyleMapView + ?Sized>(
    dom: &DomTree,
    styles: &S,
    el: NodeId,
    doc_root: NodeId,
    skip_display_contents: bool,
    include_preserve_3d: bool,
) -> Option<NodeId> {
    let pos = styles.get_style(&el).and_then(|s| s.position);
    let is_abs = pos == Some(PositionMode::Absolute);
    let is_fix = pos == Some(PositionMode::Fixed);
    if !is_abs && !is_fix && !skip_display_contents {
        return flat_elem_parent_within(dom, el, doc_root);
    }
    let mut cur = flat_elem_parent_within(dom, el, doc_root);
    for _ in 0..4096 {
        let anc = cur?;
        let ast = styles.get_style(&anc)?;
        if !skip_display_contents || !ast.display_contents {
            if !is_abs && !is_fix {
                return Some(anc);
            }
            if establishes_fixed_cb(ast, include_preserve_3d) {
                return Some(anc);
            }
            if is_abs && !matches!(ast.position, None | Some(PositionMode::Static)) {
                return Some(anc);
            }
        }
        cur = flat_elem_parent_within(dom, anc, doc_root);
    }
    None
}

#[cfg(feature = "screenshot")]
pub(crate) fn has_display_none_memo<S: StyleMapView + ?Sized>(
    dom: &DomTree,
    styles: &S,
    doc_root: NodeId,
    nid: NodeId,
    memo: &mut FxHashMap<NodeId, Option<bool>>,
) -> Option<bool> {
    let mut visited: Vec<NodeId> = Vec::new();
    let mut cur = Some(nid);
    let mut res = Some(false);
    for _ in 0..4096 {
        let Some(id) = cur else {
            break;
        };
        if let Some(&cached) = memo.get(&id) {
            res = cached;
            break;
        }
        if is_unslotted_light_child(dom, id) {
            res = None;
            break;
        }
        visited.push(id);
        let Some(st) = styles.get_style(&id) else {
            res = None;
            break;
        };
        if st.display == Some(Display::None) {
            res = Some(true);
            break;
        }
        cur = flat_elem_parent_within(dom, id, doc_root);
    }
    for id in visited {
        memo.insert(id, res);
    }
    res
}

#[cfg(feature = "screenshot")]
pub(crate) fn doc_body_node(dom: &DomTree, html_root: Option<NodeId>) -> Option<NodeId> {
    let html = html_root?;
    dom.children(html).into_iter().find(|&c| {
        dom.with_node(c, |n| match &n.data {
            NodeData::Element { name, .. } => {
                name.ns == diting_html5ever::ns!(html)
                    && (name.local.as_str().eq_ignore_ascii_case("body")
                        || name.local.as_str().eq_ignore_ascii_case("frameset"))
            }
            _ => false,
        })
        .unwrap_or(false)
    })
}

#[cfg(feature = "screenshot")]
pub(crate) fn iframe_node_viewport_rect<R: RectMapView + ?Sized, S: StyleMapView + ?Sized>(
    dom: &DomTree,
    rects: &R,
    styles: &S,
    root: NodeId,
    html_root: Option<NodeId>,
    scrolls: &HashMap<NodeId, [f32; 2]>,
    nid: NodeId,
) -> [f64; 4] {
    let Some([mut x, mut y, w, h]) = rects.get_rect(&nid) else {
        return [0.0; 4];
    };
    if !scrolls.is_empty() {
        let fixed_to_vp = is_in_viewport_fixed_subtree_view(dom, styles, nid, root);
        let mut cur = nid;
        for _ in 0..512 {
            let Some(cb) = cb_parent_rust(dom, styles, cur, root, false, false) else {
                break;
            };
            if cb == root {
                break;
            }
            if Some(cb) != html_root
                && is_element_scroller_view(dom, rects, styles, cb)
                && let Some(o) = scrolls.get(&cb)
            {
                x -= o[0];
                y -= o[1];
            }
            cur = cb;
        }
        if !fixed_to_vp
            && let Some(hr) = html_root
            && let Some(o) = scrolls.get(&hr)
        {
            x -= o[0];
            y -= o[1];
        }
    }
    clean_rect4([f64::from(x), f64::from(y), f64::from(w), f64::from(h)])
}

#[cfg(feature = "screenshot")]
pub(crate) fn main_node_viewport_rect(
    dom: &DomTree,
    rects: &HashMap<NodeId, [f32; 4]>,
    styles: &HashMap<NodeId, diting_css::ComputedStyle>,
    shifts: &HashMap<NodeId, [f32; 2]>,
    root_scroll: (f64, f64),
    nid: NodeId,
) -> [f64; 4] {
    let Some(&[rx, ry, rw, rh]) = rects.get(&nid) else {
        return [0.0; 4];
    };
    let sh = shifts.get(&nid).copied().unwrap_or([0.0, 0.0]);
    let mut x = clean_f32_coord(f64::from(rx + sh[0]));
    let mut y = clean_f32_coord(f64::from(ry + sh[1]));
    let w = clean_f32_coord(f64::from(rw));
    let h = clean_f32_coord(f64::from(rh));
    if (root_scroll.0 != 0.0 || root_scroll.1 != 0.0)
        && !is_in_viewport_fixed_subtree(dom, styles, nid)
    {
        x -= root_scroll.0;
        y -= root_scroll.1;
    }
    [x, y, w, h]
}

// ============================================================================
// Pure-Rust `overflow-clip-margin` & `scroll-margin` ancestor clip helper
// ============================================================================

#[cfg(feature = "screenshot")]
fn ancestor_clip_box_rust(
    dom: &DomTree,
    anc: NodeId,
    ast: &diting_css::ComputedStyle,
    rect_vp: [f64; 4],
    scroll_margin: &str,
    has_nonzero_sm: bool,
) -> Option<(f64, f64, f64, f64)> {
    let (ox, oy) = ast.resolved_overflow();
    let ox_clips = ox != Overflow::Visible;
    let oy_clips = oy != Overflow::Visible;
    let is_scroll_container = matches!(ox, Overflow::Hidden | Overflow::Scroll | Overflow::Auto)
        || matches!(oy, Overflow::Hidden | Overflow::Scroll | Overflow::Auto);
    let cp_raw = ast
        .clip_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"));

    if !ox_clips && !oy_clips && cp_raw.is_none() {
        return Some((
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::INFINITY,
        ));
    }

    let [bx, by, bw, bh] = rect_vp;
    let (cb_x, cb_y, cb_w, cb_h) = if ox_clips || oy_clips {
        let [bt, br, bb, bl] = if matches!(ast.display, Some(Display::Table)) {
            [0.0; 4]
        } else {
            border_sides_px(ast)
        };
        let u = ast.used_scrollbar.unwrap_or_default();
        let pad_box = if is_non_replaced_inline(dom, anc, ast) {
            (bx, by, 0.0, 0.0)
        } else {
            let z = if ast.zoom_accum.is_finite() && ast.zoom_accum > 0.0 {
                f64::from(ast.zoom_accum)
            } else {
                1.0
            };
            let inv_z = if (z - 1.0).abs() > 1e-6 { 1.0 / z } else { 1.0 };
            let ct = ((f64::from(bt + u.top)) * inv_z).round() * z;
            let cl = ((f64::from(bl + u.left)) * inv_z).round() * z;
            let cw = ((bw - f64::from(bl + br + u.left + u.right)).max(0.0) * inv_z).round() * z;
            let ch = ((bh - f64::from(bt + bb + u.top + u.bottom)).max(0.0) * inv_z).round() * z;
            (bx + cl, by + ct, cw, ch)
        };
        let ocm = ast
            .rare_layout
            .as_deref()
            .and_then(|r| r.overflow_clip_margin.as_deref())
            .unwrap_or("");
        let is_svg = dom
            .with_node(anc, |n| {
                n.as_element()
                    .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("svg"))
            })
            .unwrap_or(false);
        if ocm.is_empty() && !is_svg {
            pad_box
        } else {
            let mut visual_box: Option<&str> = None;
            let mut margin_px = 0.0f64;
            let low = ocm.trim().to_ascii_lowercase();
            for tok in low.split_whitespace() {
                match tok {
                    "content-box" | "padding-box" | "border-box" => visual_box = Some(tok),
                    _ => {
                        if let Some(n) = tok.strip_suffix("px").and_then(|s| s.parse::<f64>().ok())
                            && n.is_finite()
                            && n > 0.0
                        {
                            margin_px = n;
                        }
                    }
                }
            }
            let eff = visual_box.unwrap_or(if is_svg { "content-box" } else { "padding-box" });
            let (mut x, mut y, mut w, mut h) = match eff {
                "border-box" => (bx, by, bw, bh),
                "content-box" => {
                    let [pt, pr, pb, pl] = style_padding_sides_px(ast);
                    (
                        bx + f64::from(bl) + pl,
                        by + f64::from(bt) + pt,
                        (bw - f64::from(bl + br) - pl - pr).max(0.0),
                        (bh - f64::from(bt + bb) - pt - pb).max(0.0),
                    )
                }
                _ => pad_box,
            };
            if margin_px > 0.0 {
                let z = if ast.zoom_accum.is_finite() && ast.zoom_accum > 0.0 {
                    f64::from(ast.zoom_accum)
                } else {
                    1.0
                };
                let m = margin_px * z;
                if ox == Overflow::Clip {
                    x -= m;
                    w += 2.0 * m;
                }
                if oy == Overflow::Clip {
                    y -= m;
                    h += 2.0 * m;
                }
            }
            (x, y, w, h)
        }
    } else {
        (bx, by, bw, bh)
    };

    let (mut cx0, mut cy0, mut cx1, mut cy1) = (
        if ox_clips { cb_x } else { f64::NEG_INFINITY },
        if oy_clips { cb_y } else { f64::NEG_INFINITY },
        if ox_clips { cb_x + cb_w } else { f64::INFINITY },
        if oy_clips { cb_y + cb_h } else { f64::INFINITY },
    );
    if let Some(cp) = cp_raw {
        let (px0, py0, px1, py1) = parse_clip_path_inset(cp, cb_x, cb_y, cb_w, cb_h)?;
        cx0 = cx0.max(px0);
        cy0 = cy0.max(py0);
        cx1 = cx1.min(px1);
        cy1 = cy1.min(py1);
    }
    if is_scroll_container && has_nonzero_sm {
        let (smt, smr, smb, sml) = parse_margin_px(scroll_margin, cb_w, cb_h);
        if cx0.is_finite() {
            let (nx0, nx1) = snap_margin_collapse(cx0 - sml, cx1 + smr);
            cx0 = nx0;
            cx1 = nx1;
        }
        if cy0.is_finite() {
            let (ny0, ny1) = snap_margin_collapse(cy0 - smt, cy1 + smb);
            cy0 = ny0;
            cy1 = ny1;
        }
    }
    Some((cx0, cy0, cx1, cy1))
}

#[cfg(feature = "screenshot")]
#[derive(Clone, Copy)]
enum ChainClipMemo {
    Clip((f64, f64, f64, f64)),
    Bailout,
}

#[cfg(feature = "screenshot")]
fn mark_chain_bailout(
    memo: &mut FxHashMap<NodeId, ChainClipMemo>,
    steps: Vec<(NodeId, (f64, f64, f64, f64))>,
    extra: Option<NodeId>,
) -> ChainClipMemo {
    for (id, _) in steps {
        memo.insert(id, ChainClipMemo::Bailout);
    }
    if let Some(id) = extra {
        memo.insert(id, ChainClipMemo::Bailout);
    }
    ChainClipMemo::Bailout
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
fn eval_ancestor_chain_clip_rust<S: StyleMapView + ?Sized>(
    dom: &DomTree,
    styles: &S,
    doc_root: NodeId,
    html_root: Option<NodeId>,
    body_node: Option<NodeId>,
    body_propagates: bool,
    stop_el: Option<NodeId>,
    scroll_margin: &str,
    has_nonzero_sm: bool,
    start_anc: NodeId,
    vp_rect_of: &dyn Fn(NodeId) -> [f64; 4],
    memo: &mut FxHashMap<NodeId, ChainClipMemo>,
) -> ChainClipMemo {
    let mut steps: Vec<(NodeId, (f64, f64, f64, f64))> = Vec::new();
    let mut base = (
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
        f64::INFINITY,
        f64::INFINITY,
    );
    let mut cur = Some(start_anc);
    for _ in 0..4096 {
        let Some(anc) = cur else {
            break;
        };
        if stop_el == Some(anc) || (stop_el.is_none() && Some(anc) == html_root) {
            break;
        }
        if let Some(&hit) = memo.get(&anc) {
            match hit {
                ChainClipMemo::Bailout => return mark_chain_bailout(memo, steps, None),
                ChainClipMemo::Clip(b) => {
                    base = b;
                    break;
                }
            }
        }
        if body_propagates && Some(anc) == body_node {
            cur = cb_parent_rust(dom, styles, anc, doc_root, false, false);
            continue;
        }
        let Some(ast) = styles.get_style(&anc) else {
            return mark_chain_bailout(memo, steps, Some(anc));
        };
        if style_has_bailout_transform(ast) {
            return mark_chain_bailout(memo, steps, Some(anc));
        }
        let (ox, oy) = ast.resolved_overflow();
        let needs_rect = ox != Overflow::Visible
            || oy != Overflow::Visible
            || ast.clip_path.as_deref().is_some_and(|s| {
                let t = s.trim();
                !t.is_empty() && !t.eq_ignore_ascii_case("none")
            });
        let local_box = if !needs_rect {
            (
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
                f64::INFINITY,
                f64::INFINITY,
            )
        } else {
            let r_vp = vp_rect_of(anc);
            let Some(lb) =
                ancestor_clip_box_rust(dom, anc, ast, r_vp, scroll_margin, has_nonzero_sm)
            else {
                return mark_chain_bailout(memo, steps, Some(anc));
            };
            lb
        };
        let stop_fixed = ast.position == Some(PositionMode::Fixed) && stop_el.is_none();
        steps.push((anc, local_box));
        if stop_fixed {
            break;
        }
        cur = cb_parent_rust(dom, styles, anc, doc_root, false, false);
    }
    let mut acc = base;
    for (anc_id, (cx0, cy0, cx1, cy1)) in steps.into_iter().rev() {
        acc = (
            acc.0.max(cx0),
            acc.1.max(cy0),
            acc.2.min(cx1),
            acc.3.min(cy1),
        );
        memo.insert(anc_id, ChainClipMemo::Clip(acc));
    }
    ChainClipMemo::Clip(acc)
}

#[cfg(feature = "screenshot")]
fn is_in_cb_chain_rust<S: StyleMapView + ?Sized>(
    dom: &DomTree,
    styles: &S,
    doc_root: NodeId,
    target: NodeId,
    ancestor: NodeId,
) -> bool {
    if target == ancestor {
        return false;
    }
    let mut cur = cb_parent_rust(dom, styles, target, doc_root, false, false);
    for _ in 0..4096 {
        let Some(cb) = cur else {
            return false;
        };
        if cb == ancestor {
            return true;
        }
        cur = cb_parent_rust(dom, styles, cb, doc_root, false, false);
    }
    false
}

#[cfg(feature = "screenshot")]
fn target_needs_js_fallback(dom: &DomTree, id: NodeId, html_root: Option<NodeId>) -> bool {
    if Some(id) == html_root {
        return true;
    }
    dom.with_node(id, |n| {
        let Some(e) = n.as_element() else {
            return true;
        };
        e.ns == diting_html5ever::ns!(svg)
            || e.local.as_str().eq_ignore_ascii_case("option")
            || e.local.as_str().eq_ignore_ascii_case("body")
            || e.local.as_str().eq_ignore_ascii_case("html")
    })
    .unwrap_or(true)
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
fn finalize_io_ratio(
    rx: f64,
    ry: f64,
    rw: f64,
    rh: f64,
    ix0: f64,
    iy0: f64,
    ix1: f64,
    iy1: f64,
) -> (bool, f64, f64, f64) {
    let overlaps = ix0 <= ix1 && iy0 <= iy1;
    let iw = if overlaps { (ix1 - ix0).max(0.0) } else { 0.0 };
    let ih = if overlaps { (iy1 - iy0).max(0.0) } else { 0.0 };
    let area = rw * rh;
    let eps_x = (rw * 2.5e-4).min(0.25);
    let eps_y = (rh * 2.5e-4).min(0.25);
    let ratio = if !overlaps {
        0.0
    } else if area <= 0.0
        || ((ix0 - rx).abs() <= eps_x
            && (ix1 - (rx + rw)).abs() <= eps_x
            && (iy0 - ry).abs() <= eps_y
            && (iy1 - (ry + rh)).abs() <= eps_y)
    {
        1.0
    } else {
        ((iw * ih) / area).clamp(0.0, 1.0)
    };
    (overlaps, iw, ih, ratio)
}

#[cfg(feature = "screenshot")]
fn io_empty_result(
    nid: i32,
    r: [f64; 4],
    zero_root_bounds: bool,
    null_root_bounds: bool,
    used_iframe: bool,
) -> IoBatchTargetResult {
    IoBatchTargetResult {
        nid,
        active: true,
        rx: r[0],
        ry: r[1],
        rw: r[2],
        rh: r[3],
        ix0: 0.0,
        iy0: 0.0,
        iw: 0.0,
        ih: 0.0,
        overlaps: false,
        ratio: 0.0,
        zero_root_bounds,
        null_root_bounds,
        used_iframe,
    }
}

#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
fn eval_batch_targets_in_doc<R: RectMapView + ?Sized, S: StyleMapView + ?Sized>(
    dom: &DomTree,
    rects: &R,
    styles: &S,
    doc_root: NodeId,
    html_root: Option<NodeId>,
    root_el: Option<NodeId>,
    clip_rect: [f64; 4],
    scroll_margin: &str,
    used_iframe: bool,
    null_root_bounds: bool,
    burst_borrowed: bool,
    target_nids: &[i32],
    vp_rect_of: &dyn Fn(NodeId) -> [f64; 4],
) -> Vec<IoBatchTargetResult> {
    let body_node = doc_body_node(dom, html_root);
    let body_propagates = body_node.is_some()
        && html_root
            .and_then(|hr| styles.get_style(&hr))
            .is_none_or(|hs| hs.resolved_overflow() == (Overflow::Visible, Overflow::Visible));
    let has_nonzero_sm = !scroll_margin.is_empty() && scroll_margin != "0px 0px 0px 0px";
    let mut dn_memo: FxHashMap<NodeId, Option<bool>> = FxHashMap::default();
    let mut chain_memo: FxHashMap<NodeId, ChainClipMemo> = FxHashMap::default();
    let mut out = Vec::with_capacity(target_nids.len());

    for &raw_nid in target_nids {
        if raw_nid < 0 {
            continue;
        }
        let nid = NodeId::new(raw_nid as u32);
        if doc_root == dom.document() {
            if !dom.is_connected(nid) {
                continue;
            }
        } else if subtree_doc_root(dom, nid) != doc_root {
            continue;
        }
        if target_needs_js_fallback(dom, nid, html_root) {
            continue;
        }
        let Some(has_dn) = has_display_none_memo(dom, styles, doc_root, nid, &mut dn_memo) else {
            continue;
        };
        if has_dn {
            out.push(io_empty_result(
                raw_nid,
                [0.0; 4],
                true,
                null_root_bounds,
                used_iframe,
            ));
            continue;
        }
        if burst_borrowed && !rects.contains_rect(&nid) && !styles.contains_style(&nid) {
            continue;
        }
        let Some(tstyle) = styles.get_style(&nid) else {
            continue;
        };
        if style_has_bailout_transform(tstyle) {
            continue;
        }
        let [rx, ry, rw, rh] = vp_rect_of(nid);
        if let Some(r_el) = root_el
            && !is_in_cb_chain_rust(dom, styles, doc_root, nid, r_el)
        {
            out.push(io_empty_result(
                raw_nid,
                [rx, ry, rw, rh],
                false,
                null_root_bounds,
                used_iframe,
            ));
            continue;
        }

        let mut ix0 = rx.max(clip_rect[0]);
        let mut iy0 = ry.max(clip_rect[1]);
        let mut ix1 = (rx + rw).min(clip_rect[2]);
        let mut iy1 = (ry + rh).min(clip_rect[3]);

        if let Some(cp_raw) = tstyle
            .clip_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
        {
            let Some((px0, py0, px1, py1)) = parse_clip_path_inset(cp_raw, rx, ry, rw, rh) else {
                continue;
            };
            ix0 = ix0.max(px0);
            iy0 = iy0.max(py0);
            ix1 = ix1.min(px1);
            iy1 = iy1.min(py1);
        }

        let pos_fixed = tstyle.position == Some(PositionMode::Fixed);
        if (!pos_fixed || root_el.is_some())
            && let Some(first_anc) = cb_parent_rust(dom, styles, nid, doc_root, false, false)
        {
            match eval_ancestor_chain_clip_rust(
                dom,
                styles,
                doc_root,
                html_root,
                body_node,
                body_propagates,
                root_el,
                scroll_margin,
                has_nonzero_sm,
                first_anc,
                vp_rect_of,
                &mut chain_memo,
            ) {
                ChainClipMemo::Bailout => continue,
                ChainClipMemo::Clip((ax0, ay0, ax1, ay1)) => {
                    ix0 = ix0.max(ax0);
                    iy0 = iy0.max(ay0);
                    ix1 = ix1.min(ax1);
                    iy1 = iy1.min(ay1);
                }
            }
        }

        let (overlaps, iw, ih, ratio) = finalize_io_ratio(rx, ry, rw, rh, ix0, iy0, ix1, iy1);
        out.push(IoBatchTargetResult {
            nid: raw_nid,
            active: true,
            rx,
            ry,
            rw,
            rh,
            ix0: if overlaps { ix0 } else { 0.0 },
            iy0: if overlaps { iy0 } else { 0.0 },
            iw,
            ih,
            overlaps,
            ratio,
            zero_root_bounds: false,
            null_root_bounds,
            used_iframe,
        });
    }
    out
}

/// D.2: Pure-Rust batch `IntersectionObserver` geometry evaluator.
#[cfg(feature = "screenshot")]
pub(crate) fn compute_intersection_batch_impl(
    gs: &JsState,
    dom: &DomTree,
    req: &IoBatchRequest<'_>,
) -> Vec<IoBatchTargetResult> {
    if !gs.layout_policy.uses_real_layout() || req.target_nids.is_empty() {
        return Vec::new();
    }
    match req.space {
        IoBatchTargetSpace::SameDoc {
            iframe_root_and_vp: None,
        } => {
            let epoch = ensure_layout_run(gs, dom, dom.main_doc_layout_epoch());
            let shifts = sticky_shifts(gs, dom);
            let root_scroll = (
                clean_f32_coord(f64::from(gs.scroll_offset.0)),
                clean_f32_coord(f64::from(gs.scroll_offset.1)),
            );
            let guard = gs.layout_cache.borrow();
            let Some((_, run)) = guard.as_ref().filter(|(e, _)| *e == epoch) else {
                return Vec::new();
            };
            let html_root = root_html_node(dom, dom.document(), &run.2);
            let root_el = req
                .root_el_nid
                .and_then(|n| (n >= 0).then(|| NodeId::new(n as u32)));
            let vp_rect_of =
                |id: NodeId| main_node_viewport_rect(dom, &run.0, &run.2, &shifts, root_scroll, id);
            eval_batch_targets_in_doc(
                dom,
                &run.0,
                &run.2,
                dom.document(),
                html_root,
                root_el,
                req.root_clip,
                req.scroll_margin,
                false,
                false,
                gs.layout_burst_borrowed.get(),
                req.target_nids,
                &vp_rect_of,
            )
        }
        IoBatchTargetSpace::SameDoc {
            iframe_root_and_vp: Some((root_raw, (vw, vh, no_scroll))),
        } => {
            if root_raw < 0 {
                return Vec::new();
            }
            let root = NodeId::new(root_raw as u32);
            if root == dom.document() {
                return Vec::new();
            }
            let scrolls = dom.scroll_offsets();
            let root_el = req
                .root_el_nid
                .and_then(|n| (n >= 0).then(|| NodeId::new(n as u32)));
            if let Some(res) =
                with_iframe_layout_shared(gs, dom, root, vw, vh, no_scroll, |out, styles| {
                    let html_root = root_html_node(dom, root, &styles);
                    let vp_rect_of = |id: NodeId| {
                        iframe_node_viewport_rect(
                            dom, &out.rects, &styles, root, html_root, &scrolls, id,
                        )
                    };
                    eval_batch_targets_in_doc(
                        dom,
                        &out.rects,
                        &styles,
                        root,
                        html_root,
                        root_el,
                        req.root_clip,
                        req.scroll_margin,
                        true,
                        false,
                        false,
                        req.target_nids,
                        &vp_rect_of,
                    )
                })
            {
                return res;
            }
            let run = iframe_layout_run_opts(gs, dom, root, vw, vh, no_scroll);
            let html_root = root_html_node(dom, root, &run.2);
            let vp_rect_of = |id: NodeId| {
                iframe_node_viewport_rect(dom, &*run.0, &run.2, root, html_root, &scrolls, id)
            };
            eval_batch_targets_in_doc(
                dom,
                &*run.0,
                &run.2,
                root,
                html_root,
                root_el,
                req.root_clip,
                req.scroll_margin,
                true,
                false,
                false,
                req.target_nids,
                &vp_rect_of,
            )
        }
        IoBatchTargetSpace::SingleIframeToMain {
            iframe_root_nid,
            iframe_vp: (iw, ih, no_scroll),
            frame_el_nid,
            implicit_cross_origin,
            same_origin_with_top,
        } => {
            if iframe_root_nid < 0 || frame_el_nid < 0 {
                return Vec::new();
            }
            let iframe_root = NodeId::new(iframe_root_nid as u32);
            let frame_el = NodeId::new(frame_el_nid as u32);
            if iframe_root == dom.document() || !dom.is_connected(frame_el) {
                return Vec::new();
            }
            // Step 1: Compute the enclosing `<iframe>` projection & main-doc ancestor clip ONCE.
            let frame_clip_in_iframe: Option<[f64; 4]> = {
                let epoch = ensure_layout_run(gs, dom, dom.main_doc_layout_epoch());
                let shifts = sticky_shifts(gs, dom);
                let root_scroll = (
                    clean_f32_coord(f64::from(gs.scroll_offset.0)),
                    clean_f32_coord(f64::from(gs.scroll_offset.1)),
                );
                let guard = gs.layout_cache.borrow();
                let Some((_, run)) = guard.as_ref().filter(|(e, _)| *e == epoch) else {
                    return Vec::new();
                };
                let mut dn_memo = FxHashMap::default();
                let Some(frame_dn) =
                    has_display_none_memo(dom, &run.2, dom.document(), frame_el, &mut dn_memo)
                else {
                    return Vec::new();
                };
                if frame_dn {
                    // Frame is hidden (`display: none`) -> clip collapses to empty.
                    Some([1.0, 1.0, -1.0, -1.0])
                } else {
                    let Some(fst) = run.2.get(&frame_el) else {
                        return Vec::new();
                    };
                    // 3D-transformed or non-translation 2D-transformed `<iframe>`
                    // (scale/rotate/skew) falls back to exact JS 4x4 matrix
                    // projection; pure 2D translation (e.g. `translate(-50%, -50%)`)
                    // shifts the frame origin by `(mat[4], mat[5])` directly.
                    let is_pure_2d_translate = |a: f32, b: f32, c: f32, d: f32| {
                        (a - 1.0).abs() <= 1e-6
                            && b.abs() <= 1e-6
                            && c.abs() <= 1e-6
                            && (d - 1.0).abs() <= 1e-6
                    };
                    if fst.transform_3d.is_some() {
                        return Vec::new();
                    }
                    let own_tf = fst.effective_transform();
                    if own_tf.is_some_and(|t| !is_pure_2d_translate(t.a, t.b, t.c, t.d)) {
                        return Vec::new();
                    }
                    let root_el = req
                        .root_el_nid
                        .and_then(|n| (n >= 0).then(|| NodeId::new(n as u32)));
                    if let Some(r_el) = root_el
                        && frame_el != r_el
                        && !is_in_cb_chain_rust(dom, &run.2, dom.document(), frame_el, r_el)
                    {
                        return Vec::new();
                    }
                    let [fx, fy, fw, fh] = match run.4.get(&frame_el) {
                        Some(&([lx, ly, lw, lh], mat)) => {
                            if !is_pure_2d_translate(mat[0], mat[1], mat[2], mat[3])
                                || !mat[4].is_finite()
                                || !mat[5].is_finite()
                            {
                                return Vec::new();
                            }
                            let sh = shifts.get(&frame_el).copied().unwrap_or([0.0, 0.0]);
                            let mut x = clean_f32_coord(f64::from((lx + mat[4]) + sh[0]));
                            let mut y = clean_f32_coord(f64::from((ly + mat[5]) + sh[1]));
                            if (root_scroll.0 != 0.0 || root_scroll.1 != 0.0)
                                && !is_in_viewport_fixed_subtree(dom, &run.2, frame_el)
                            {
                                x -= root_scroll.0;
                                y -= root_scroll.1;
                            }
                            [
                                x,
                                y,
                                clean_f32_coord(f64::from(lw)),
                                clean_f32_coord(f64::from(lh)),
                            ]
                        }
                        None => {
                            if own_tf.is_some() {
                                return Vec::new();
                            }
                            main_node_viewport_rect(
                                dom,
                                &run.0,
                                &run.2,
                                &shifts,
                                root_scroll,
                                frame_el,
                            )
                        }
                    };
                    let [bt, _, _, bl] = border_sides_px(fst);
                    let [pt, _, _, pl] = style_padding_sides_px(fst);
                    let dx = fx + f64::from(bl) + pl;
                    let dy = fy + f64::from(bt) + pt;

                    let base_root_clip = if implicit_cross_origin {
                        req.raw_root
                    } else if !same_origin_with_top {
                        req.root_bounds
                    } else {
                        req.root_clip
                    };
                    let (mut mx0, mut my0, mut mx1, mut my1) = (
                        base_root_clip[0],
                        base_root_clip[1],
                        base_root_clip[2],
                        base_root_clip[3],
                    );
                    if let Some(cp_raw) = fst
                        .clip_path
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
                    {
                        let Some((px0, py0, px1, py1)) =
                            parse_clip_path_inset(cp_raw, fx, fy, fw, fh)
                        else {
                            return Vec::new();
                        };
                        mx0 = mx0.max(px0);
                        my0 = my0.max(py0);
                        mx1 = mx1.min(px1);
                        my1 = my1.min(py1);
                    }
                    let frame_is_root = root_el == Some(frame_el);
                    let frame_fixed = fst.position == Some(PositionMode::Fixed);
                    if !frame_is_root
                        && (!frame_fixed || root_el.is_some())
                        && let Some(first_anc) =
                            cb_parent_rust(dom, &run.2, frame_el, dom.document(), false, false)
                    {
                        let html_root = root_html_node(dom, dom.document(), &run.2);
                        let body_node = doc_body_node(dom, html_root);
                        let body_prop = body_node.is_some()
                            && html_root.and_then(|hr| run.2.get(&hr)).is_none_or(|hs| {
                                hs.resolved_overflow() == (Overflow::Visible, Overflow::Visible)
                            });
                        let eff_sm = if same_origin_with_top {
                            req.scroll_margin
                        } else {
                            ""
                        };
                        let has_nz = !eff_sm.is_empty() && eff_sm != "0px 0px 0px 0px";
                        let mut main_chain_memo = FxHashMap::default();
                        let vp_of = |id: NodeId| {
                            main_node_viewport_rect(dom, &run.0, &run.2, &shifts, root_scroll, id)
                        };
                        match eval_ancestor_chain_clip_rust(
                            dom,
                            &run.2,
                            dom.document(),
                            html_root,
                            body_node,
                            body_prop,
                            root_el,
                            eff_sm,
                            has_nz,
                            first_anc,
                            &vp_of,
                            &mut main_chain_memo,
                        ) {
                            ChainClipMemo::Bailout => return Vec::new(),
                            ChainClipMemo::Clip((ax0, ay0, ax1, ay1)) => {
                                mx0 = mx0.max(ax0);
                                my0 = my0.max(ay0);
                                mx1 = mx1.min(ax1);
                                my1 = my1.min(ay1);
                            }
                        }
                    }

                    let (iw_f, ih_f) = (f64::from(iw), f64::from(ih));
                    let has_nz_sm =
                        !req.scroll_margin.is_empty() && req.scroll_margin != "0px 0px 0px 0px";
                    let (vp_x0, vp_x1, vp_y0, vp_y1) = if has_nz_sm {
                        let (smt, smr, smb, sml) = parse_margin_px(req.scroll_margin, iw_f, ih_f);
                        let (x0, x1) = snap_margin_collapse(-sml, iw_f + smr);
                        let (y0, y1) = snap_margin_collapse(-smt, ih_f + smb);
                        (x0, x1, y0, y1)
                    } else {
                        (0.0, iw_f, 0.0, ih_f)
                    };
                    Some([
                        vp_x0.max(mx0 - dx),
                        vp_y0.max(my0 - dy),
                        vp_x1.min(mx1 - dx),
                        vp_y1.min(my1 - dy),
                    ])
                }
            };
            let Some(eff_clip) = frame_clip_in_iframe else {
                return Vec::new();
            };

            // Step 2: Ensure iframe layout ONCE and evaluate ALL targets in one pass!
            let scrolls = dom.scroll_offsets();
            if let Some(res) =
                with_iframe_layout_shared(gs, dom, iframe_root, iw, ih, no_scroll, |out, styles| {
                    let html_root = root_html_node(dom, iframe_root, &styles);
                    let vp_rect_of = |id: NodeId| {
                        iframe_node_viewport_rect(
                            dom,
                            &out.rects,
                            &styles,
                            iframe_root,
                            html_root,
                            &scrolls,
                            id,
                        )
                    };
                    eval_batch_targets_in_doc(
                        dom,
                        &out.rects,
                        &styles,
                        iframe_root,
                        html_root,
                        None,
                        eff_clip,
                        req.scroll_margin,
                        true,
                        implicit_cross_origin,
                        false,
                        req.target_nids,
                        &vp_rect_of,
                    )
                })
            {
                return res;
            }
            let run = iframe_layout_run_opts(gs, dom, iframe_root, iw, ih, no_scroll);
            let html_root = root_html_node(dom, iframe_root, &run.2);
            let vp_rect_of = |id: NodeId| {
                iframe_node_viewport_rect(
                    dom,
                    &*run.0,
                    &run.2,
                    iframe_root,
                    html_root,
                    &scrolls,
                    id,
                )
            };
            eval_batch_targets_in_doc(
                dom,
                &*run.0,
                &run.2,
                iframe_root,
                html_root,
                None,
                eff_clip,
                req.scroll_margin,
                true,
                implicit_cross_origin,
                false,
                req.target_nids,
                &vp_rect_of,
            )
        }
    }
}

#[cfg(all(test, feature = "screenshot"))]
mod tests {
    use super::*;
    use crate::ops::state::JsState;
    use diting_dom::{NodeData, parse_html};
    use diting_html5ever::{LocalName, QualName, ns};
    use diting_webidl::layout_host::{IoBatchRequest, IoBatchTargetSpace};

    fn make_html_el(dom: &DomTree, tag: &str, attrs: &[(&str, &str)]) -> NodeId {
        let id = dom.new_node(NodeData::Element {
            name: QualName::new(None, ns!(html), LocalName::from(tag)),
            attrs: Vec::new(),
            template_contents: None,
            mathml_annotation_xml_integration_point: false,
            live_value: None,
            live_checked: None,
            live_indeterminate: false,
        });
        for &(k, v) in attrs {
            dom.set_attribute_noted(id, k, v);
        }
        id
    }

    fn build_iframe_subtree(dom: &DomTree) -> (NodeId, [NodeId; 4]) {
        let html = make_html_el(dom, "html", &[("style", "margin:0;padding:0")]);
        let body = make_html_el(
            dom,
            "body",
            &[("style", "margin:0;padding:0;position:relative")],
        );
        dom.append_child(html, body);
        let inside = make_html_el(
            dom,
            "div",
            &[(
                "style",
                "position:absolute;left:50px;top:40px;width:100px;height:80px",
            )],
        );
        let partial = make_html_el(
            dom,
            "div",
            &[(
                "style",
                "position:absolute;left:750px;top:560px;width:100px;height:80px",
            )],
        );
        let outside = make_html_el(
            dom,
            "div",
            &[(
                "style",
                "position:absolute;left:900px;top:700px;width:100px;height:80px",
            )],
        );
        let hidden = make_html_el(
            dom,
            "div",
            &[("style", "display:none;width:50px;height:50px")],
        );
        for t in [inside, partial, outside, hidden] {
            dom.append_child(body, t);
        }
        (html, [inside, partial, outside, hidden])
    }

    #[test]
    fn io_batch_pure_translation_iframe_fast_path_and_bailouts() {
        let dom = parse_html(
            "<html><body style='margin:0;padding:0'>\
             <iframe id='tr' style='position:absolute;left:50%;top:50%;transform:translate(-50%,-50%);width:800px;height:600px;border:0;padding:0'></iframe>\
             <div style='position:absolute;left:0;top:0;transform:translate(40px,20px)'>\
               <iframe id='anc_tr' style='position:absolute;left:200px;top:40px;transform:translate(0px,0px);width:800px;height:600px;border:0;padding:0'></iframe>\
             </div>\
             <iframe id='clip' style='position:absolute;left:100%;top:50%;transform:translate(-50%,-50%);width:800px;height:600px;border:0;padding:0'></iframe>\
             <iframe id='rot' style='position:absolute;left:50%;top:50%;transform:translate(-50%,-50%) rotate(15deg);width:800px;height:600px;border:0;padding:0'></iframe>\
             <iframe id='scl' style='position:absolute;left:50%;top:50%;transform:translate(-50%,-50%) scale(1.25);width:800px;height:600px;border:0;padding:0'></iframe>\
             </body></html>",
        );
        let gs = JsState {
            viewport: (1280.0, 720.0),
            ..JsState::default()
        };
        let (iframe_root, [inside, partial, outside, hidden]) = build_iframe_subtree(&dom);
        let target_nids = [
            inside.raw() as i32,
            partial.raw() as i32,
            outside.raw() as i32,
            hidden.raw() as i32,
        ];

        let run_for = |sel: &str| {
            let frame_el = dom.query_selector(sel).unwrap().unwrap();
            let req = IoBatchRequest {
                space: IoBatchTargetSpace::SingleIframeToMain {
                    iframe_root_nid: iframe_root.raw() as i32,
                    iframe_vp: (800.0, 600.0, false),
                    frame_el_nid: frame_el.raw() as i32,
                    implicit_cross_origin: false,
                    same_origin_with_top: true,
                },
                root_el_nid: None,
                raw_root: [0.0, 0.0, 1280.0, 720.0],
                root_bounds: [0.0, 0.0, 1280.0, 720.0],
                root_clip: [0.0, 0.0, 1280.0, 720.0],
                scroll_margin: "",
                target_nids: &target_nids,
            };
            compute_intersection_batch_impl(&gs, &dom, &req)
        };

        // Pure translate(-50%, -50%) hits the Rust fast path!
        let res = run_for("#tr");
        assert_eq!(
            res.len(),
            4,
            "pure-translation iframe must hit batch fast path"
        );
        assert_eq!(
            (res[0].rx, res[0].ry, res[0].rw, res[0].rh),
            (50.0, 40.0, 100.0, 80.0)
        );
        assert!(res[0].overlaps && (res[0].ratio - 1.0).abs() < 1e-6);
        assert_eq!(
            (res[1].ix0, res[1].iy0, res[1].iw, res[1].ih),
            (750.0, 560.0, 50.0, 40.0)
        );
        assert!(res[1].overlaps && (res[1].ratio - 0.25).abs() < 1e-6);
        assert!(!res[2].overlaps && res[2].ratio == 0.0);
        assert!(!res[3].overlaps && res[3].zero_root_bounds);

        // Ancestor pure-translation also hits the fast path with identical geometry.
        let res_anc = run_for("#anc_tr");
        assert_eq!(res_anc.len(), 4);
        assert_eq!(res_anc[0].ratio, res[0].ratio);
        assert_eq!(res_anc[1].ratio, res[1].ratio);

        // Translated iframe extending past right edge of 1280px main viewport:
        // frame_el x = 1280 - 400 = 880, so only x in [0, 400] inside iframe is visible!
        // `partial` at x=750..850 is clipped out by the main viewport.
        let res_clip = run_for("#clip");
        assert_eq!(res_clip.len(), 4);
        assert!(res_clip[0].overlaps && (res_clip[0].ratio - 1.0).abs() < 1e-6);
        assert!(
            !res_clip[1].overlaps,
            "target past main viewport right edge must be clipped"
        );

        // Non-translation transforms (rotate / scale) MUST still bail out to JS 4x4 projection.
        assert!(run_for("#rot").is_empty(), "rotated iframe must bail out");
        assert!(run_for("#scl").is_empty(), "scaled iframe must bail out");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn io_batch_pure_translation_iframe_js_fallback_bit_exact_parity() {
        use crate::runtime::JsRuntime;

        let html_pct = "<!doctype html><html style='overflow:hidden'><body style='margin:0;padding:0;overflow:hidden'>\
            <iframe id='f' style='position:absolute;left:50%;top:50%;transform:translate(-50%,-50%);width:800px;height:600px;border:0;padding:0'></iframe>\
            </body></html>";
        let html_px = "<!doctype html><html style='overflow:hidden'><body style='margin:0;padding:0;overflow:hidden'>\
            <iframe id='f' style='position:absolute;left:640px;top:360px;transform:translate(-400px,-300px);width:800px;height:600px;border:0;padding:0'></iframe>\
            </body></html>";
        let html_ref = "<!doctype html><html style='overflow:hidden'><body style='margin:0;padding:0;overflow:hidden'>\
            <iframe id='f' style='position:absolute;left:240px;top:60px;width:800px;height:600px;border:0;padding:0'></iframe>\
            </body></html>";

        let probe_js = r#"async (forceFallback) => {
            if (forceFallback && document.body.animate) {
                document.body.animate([{ opacity: 1 }, { opacity: 1 }], { duration: 60000 });
            }
            const f = document.getElementById('f');
            const doc = f.contentDocument;
            doc.documentElement.style.cssText = 'margin:0;padding:0';
            doc.body.style.cssText = 'margin:0;padding:0;position:relative';
            doc.body.innerHTML =
                '<div id="t_in" style="position:absolute;left:50px;top:40px;width:100px;height:80px"></div>' +
                '<div id="t_part" style="position:absolute;left:750px;top:560px;width:100px;height:80px"></div>' +
                '<div id="t_out" style="position:absolute;left:900px;top:700px;width:100px;height:80px"></div>' +
                '<div id="t_none" style="display:none;width:50px;height:50px"></div>';
            const ids = ['t_in', 't_part', 't_out', 't_none'];
            const got = {};
            const io = new f.contentWindow.IntersectionObserver((entries) => {
                for (const e of entries) {
                    const rect = (r) => r ? [r.x, r.y, r.width, r.height, r.top, r.right, r.bottom, r.left] : null;
                    got[e.target.id] = {
                        bcr: rect(e.boundingClientRect),
                        ir: rect(e.intersectionRect),
                        rb: rect(e.rootBounds),
                        isIntersecting: e.isIntersecting,
                        ratio: e.intersectionRatio,
                    };
                }
            }, { threshold: [0, 0.25, 0.5, 1] });
            for (const id of ids) io.observe(doc.getElementById(id));
            await new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)));
            io.disconnect();
            return got;
        }"#;

        let run_case = |doc_html: &'static str, force_fallback: bool| async move {
            let mut rt = JsRuntime::new();
            rt.set_dom(parse_html(doc_html));
            rt.set_url("http://example.com/test");
            rt.set_viewport_emulation(1280.0, 720.0, false, 1.0);
            rt.call_function_on_remote(
                &format!("async () => await ({probe_js})({force_fallback})"),
                None,
                &[],
                true,
                true,
            )
            .await
            .unwrap()
            .value
            .unwrap()
        };

        let fast_pct = run_case(html_pct, false).await;
        let fast_px = run_case(html_px, false).await;
        let fallback_px = run_case(html_px, true).await;
        let ref_untransformed = run_case(html_ref, false).await;
        assert_eq!(
            fast_pct, ref_untransformed,
            "translate(-50%,-50%) iframe IO fast path must match exact untransformed geometry bit-for-bit"
        );
        assert_eq!(
            fast_px, fallback_px,
            "translate(-400px,-300px) iframe IO fast path must match JS 4x4 fallback bit-for-bit"
        );
        assert_eq!(fast_pct, fast_px);
        assert_eq!(fast_pct["t_in"]["isIntersecting"], serde_json::json!(true));
        assert_eq!(fast_pct["t_in"]["ratio"].as_f64(), Some(1.0));
        assert_eq!(
            fast_pct["t_part"]["isIntersecting"],
            serde_json::json!(true)
        );
        assert_eq!(fast_pct["t_part"]["ratio"].as_f64(), Some(0.25));
        assert_eq!(
            fast_pct["t_out"]["isIntersecting"],
            serde_json::json!(false)
        );
        assert_eq!(
            fast_pct["t_none"]["isIntersecting"],
            serde_json::json!(false)
        );
    }

    #[test]
    fn content_document_named_access_cache_and_element_from_point_fast_path() {
        use crate::runtime::JsRuntime;

        let html = "<!doctype html><html><body style='margin:0;padding:0'>\
            <div id='box' style='position:absolute;left:10px;top:10px;width:100px;height:100px'></div>\
            <div id='inertWrap' inert style='position:absolute;left:200px;top:10px;width:100px;height:100px'>\
              <div id='inertChild' style='width:100px;height:100px'></div>\
            </div>\
            <iframe id='f' style='position:absolute;left:10px;top:200px;width:400px;height:300px;border:0'></iframe>\
            </body></html>";
        let mut rt = JsRuntime::new();
        rt.set_dom(parse_html(html));
        rt.set_url("http://example.com/test");
        let out = rt
            .evaluate(
                r#"(() => {
                    const f = document.getElementById('f');
                    const d = f.contentDocument;
                    d.body.innerHTML = '<form id="f1" name="login"></form><img id="i1" name="logo">';
                    const r1 = [f.contentDocument.login === d.getElementById('f1'), f.contentDocument.logo === d.getElementById('i1')];
                    // Repeat reads hit the epoch cache with identical results.
                    const r2 = [f.contentDocument.login === d.getElementById('f1'), f.contentDocument.logo === d.getElementById('i1')];
                    // Mutate: add, rename, remove — cache MUST invalidate.
                    const f2 = d.createElement('form');
                    f2.setAttribute('name', 'signup');
                    d.body.appendChild(f2);
                    const hasSignup = f.contentDocument.signup === f2;
                    d.getElementById('f1').setAttribute('name', 'auth');
                    const renamed = [f.contentDocument.login === undefined, f.contentDocument.auth === d.getElementById('f1')];
                    f2.remove();
                    const removed = f.contentDocument.signup === undefined;

                    // elementFromPoint fast path: hit, inert skip, out-of-bounds null, single valueOf, TypeError checks.
                    let coercions = 0;
                    const xObj = { valueOf() { coercions++; return 50; } };
                    const hitBox = document.elementFromPoint(xObj, 50) === document.getElementById('box');
                    const hitInert = document.elementFromPoint(250, 50);
                    const inertSkipped = hitInert !== document.getElementById('inertChild') && hitInert !== document.getElementById('inertWrap');
                    const oobNull = document.elementFromPoint(-5, 10) === null && document.elementFromPoint(5000, 10) === null;
                    let fewArgsErr = false;
                    try { document.elementFromPoint(10); } catch (e) { fewArgsErr = e instanceof TypeError; }
                    let nanErr = false;
                    try { document.elementFromPoint(NaN, 10); } catch (e) { nanErr = e instanceof TypeError; }
                    return JSON.stringify({ r1, r2, hasSignup, renamed, removed, coercions, hitBox, inertSkipped, oobNull, fewArgsErr, nanErr });
                })()"#,
            )
            .unwrap();
        let v: serde_json::Value = serde_json::from_str(out.as_str().unwrap()).unwrap();
        assert_eq!(v["r1"], serde_json::json!([true, true]));
        assert_eq!(v["r2"], serde_json::json!([true, true]));
        assert_eq!(v["hasSignup"], serde_json::json!(true));
        assert_eq!(v["renamed"], serde_json::json!([true, true]));
        assert_eq!(v["removed"], serde_json::json!(true));
        assert!(v["coercions"].as_i64().unwrap() >= 1);
        assert_eq!(v["hitBox"], serde_json::json!(true));
        assert_eq!(v["inertSkipped"], serde_json::json!(true));
        assert_eq!(v["oobNull"], serde_json::json!(true));
        assert_eq!(v["fewArgsErr"], serde_json::json!(true));
        assert_eq!(v["nanErr"], serde_json::json!(true));
    }
}
