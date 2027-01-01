//! Persistent incremental layout session slots (`IncrementalSessionSlot` /
//! `IncrementalLayoutSessions`) and main-document incremental style/solve/paint
//! runners — split from `incremental.rs` and `iframe_run.rs` (ratchet).

#[cfg(feature = "screenshot")]
use std::collections::HashMap;
#[cfg(feature = "screenshot")]
use std::rc::Rc;

#[cfg(feature = "screenshot")]
use diting_css::Display;
#[cfg(feature = "screenshot")]
use diting_dom::{DomTree, NodeId};
#[cfg(feature = "screenshot")]
use diting_layout::PersistentLayoutSession;

#[cfg(feature = "screenshot")]
use super::super::JsState;
#[cfg(feature = "screenshot")]
use super::super::dom_style::{
    LocalGeomMapRc, SharedStylesRef, materialize_shared_styles, pack_fx_local_geom_rc,
    pack_fx_rects_rc, pack_local_geom_rc, pack_rects_rc,
};

/// Maximum number of concurrent per-iframe incremental layout sessions kept warm.
#[cfg(feature = "screenshot")]
pub(crate) const MAX_IFRAME_SESSIONS: usize = 4;

/// Packed geometry + styles bundle extracted from an [`IncrementalSessionSlot`].
#[cfg(feature = "screenshot")]
pub(crate) type PackedIncrementalOutput = (
    Rc<HashMap<NodeId, [f32; 4]>>,
    Vec<NodeId>,
    diting_layout::SharedStyleMap,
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
    pub(crate) last_shadow_groups_key: u64,
    has_styles_env: bool,
    has_layout_env: bool,
    sb_hidden: bool,
    web_fonts_key: u64,
    base_url_hash: u64,
    pub(crate) last_solved_layout_rev: Option<u64>,
    pub(crate) solve_gen: u64,
    packed_revs: Option<(u64, u64, u64, u32, u32)>,
    cached_rects: Option<Rc<HashMap<NodeId, [f32; 4]>>>,
    cached_local: Option<LocalGeomMapRc>,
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
            last_shadow_groups_key: 0,
            has_styles_env: false,
            has_layout_env: false,
            sb_hidden: false,
            web_fonts_key: 0,
            base_url_hash: 0,
            last_solved_layout_rev: None,
            solve_gen: 0,
            packed_revs: None,
            cached_rects: None,
            cached_local: None,
            dirty_visual_rects: Vec::new(),
        }
    }

    #[inline]
    pub(crate) fn has_state(&self) -> bool {
        self.has_styles_env
            || self.has_layout_env
            || self.layout_ready
            || self.session.solved_geometry().is_some()
            || !self.session.styles().is_empty()
    }

    pub(crate) fn reset_all(&mut self) {
        self.session.clear();
        self.last_epoch = u64::MAX;
        self.last_viewport = (0, 0);
        self.layout_ready = false;
        self.style_epoch = u64::MAX;
        self.style_viewport = (0, 0);
        self.last_shadow_groups_key = 0;
        self.has_styles_env = false;
        self.has_layout_env = false;
        self.last_solved_layout_rev = None;
        self.solve_gen = 0;
        self.invalidate_packed();
        self.dirty_visual_rects.clear();
        if self.dirty_visual_rects.capacity() > 4096 {
            self.dirty_visual_rects.shrink_to(256);
        }
    }

    pub(crate) fn reset_layout_only(&mut self) {
        self.session.clear_layout_keep_styles();
        self.last_epoch = u64::MAX;
        self.last_viewport = (0, 0);
        self.layout_ready = false;
        self.has_layout_env = false;
        self.last_solved_layout_rev = None;
        self.solve_gen = 0;
        self.invalidate_packed();
        self.dirty_visual_rects.clear();
        if self.dirty_visual_rects.capacity() > 4096 {
            self.dirty_visual_rects.shrink_to(256);
        }
    }

    pub(crate) fn invalidate_packed(&mut self) {
        self.packed_revs = None;
        self.cached_rects = None;
        self.cached_local = None;
    }

    #[inline]
    pub(crate) fn packed_matches_prev(&self, vwb: u32, vhb: u32) -> bool {
        self.solve_gen > 0
            && self
                .packed_revs
                .is_some_and(|(_, _, g, pw, ph)| g == self.solve_gen - 1 && pw == vwb && ph == vhb)
    }

    #[inline]
    pub(crate) fn shared_styles(&self) -> SharedStylesRef<'_> {
        SharedStylesRef::new(
            self.session.styles(),
            Some(self.session.cached_style_overrides()),
        )
    }

    #[inline]
    pub(crate) fn styles_for_epoch(&self, epoch: u64) -> SharedStylesRef<'_> {
        let ov = (self.layout_ready && self.last_epoch == epoch)
            .then_some(self.session.cached_style_overrides());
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
        if style_changed {
            self.reset_all();
        } else if layout_changed {
            self.reset_layout_only();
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
        let stamp = (
            st.style_revision,
            st.layout_revision,
            self.solve_gen,
            vwb,
            vhb,
        );
        let out = self.session.output();
        let (rects_rc, local_rc) = if output_unchanged
            && self.packed_revs == Some(stamp)
            && let (Some(r), Some(l)) = (&self.cached_rects, &self.cached_local)
        {
            (Rc::clone(r), Rc::clone(l))
        } else if self.session.last_used_incremental_solve()
            && !self.session.last_size_changed()
            && self.packed_matches_prev(vwb, vhb)
            && let (Some(r_rc), Some(l_rc)) = (&mut self.cached_rects, &mut self.cached_local)
            && let (Some(rmap), Some(lmap)) = (Rc::get_mut(r_rc), Rc::get_mut(l_rc))
        {
            let (dirty_doms, removed_doms) = self.session.last_dirty_output_doms();
            out.patch_packed_maps(dirty_doms, removed_doms, rmap, lmap);
            self.packed_revs = Some(stamp);
            (Rc::clone(r_rc), Rc::clone(l_rc))
        } else {
            let r = pack_fx_rects_rc(&out.rects);
            let l = pack_fx_local_geom_rc(&out.local_geom);
            self.packed_revs = Some(stamp);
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
        self.last_solved_layout_rev = Some(stamp.1);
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
        if let Some(slot) = self.main.as_mut()
            && slot.has_state()
        {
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
            let _ = self.iframes.remove(0);
        }
        self.iframes
            .push((root, IncrementalSessionSlot::new(Some(root))));
        &mut self.iframes.last_mut().expect("just pushed").1
    }

    pub(crate) fn purge_iframe(&mut self, root: NodeId) {
        if let Some(pos) = self.iframes.iter().position(|(r, _)| *r == root) {
            let _ = self.iframes.remove(pos);
        }
    }

    pub(crate) fn clear(&mut self) {
        self.main = None;
        self.iframes.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.main.as_ref().is_none_or(|s| !s.has_state()) && self.iframes.is_empty()
    }
}

/// Update `gs.css_extent` and clear focus when the focused node or a flat-tree
/// ancestor became `display: none` during an incremental main-doc cascade.
#[cfg(feature = "screenshot")]
fn apply_main_extent_and_focus(
    gs: &JsState,
    dom: &DomTree,
    styles: &diting_layout::SharedStyleMap,
) {
    let mut css_extent = 0.0f64;
    let mut endless_cycle = 0.0f64;
    for cs in styles.values() {
        if let Some(a) = cs.animation.as_ref() {
            if a.iterations.is_finite() {
                css_extent = css_extent.max((a.delay + a.duration * a.iterations) as f64);
            } else {
                endless_cycle = endless_cycle.max((a.delay + a.duration) as f64);
            }
        }
    }
    for tr in gs.css_transitions.borrow().iter() {
        css_extent = css_extent.max(tr.start + (tr.delay + tr.duration) as f64);
    }
    if css_extent <= 0.0 {
        css_extent = endless_cycle;
    }
    gs.css_extent.set(css_extent);
    if let Some(focused) = dom.focused_node() {
        let mut cur = Some(focused);
        let mut hidden = false;
        while let Some(id) = cur {
            if styles
                .get(&id)
                .is_some_and(|st| st.display == Some(Display::None))
            {
                hidden = true;
                break;
            }
            cur = super::flat_parent(dom, id);
        }
        if hidden {
            dom.set_focus_visible(None, false, None);
        }
    }
}

/// Run main-document `PersistentLayoutSession::sync_styles` (for either
/// `StyleOnly` or the style phase of `GeometryOnly`).
#[cfg(feature = "screenshot")]
#[allow(clippy::too_many_arguments)]
pub(super) fn run_main_inc_styles(
    gs: &JsState,
    dom: &DomTree,
    rules: &[diting_css::ParsedRule],
    keyframes: &diting_css::KeyframesMap,
    viewport: (f32, f32),
    css_key: u64,
    doc_base_str: Option<&str>,
    anim_custom_ov: Option<std::sync::Arc<diting_layout::AnimCustomOverrides>>,
    layout_env: Option<(bool, u64)>,
    materialize: bool,
) -> Option<diting_layout::SharedStyleMap> {
    let base_url_hash = {
        use std::hash::{Hash, Hasher};
        let mut h = rustc_hash::FxHasher::default();
        doc_base_str.hash(&mut h);
        h.finish()
    };
    let mut sessions = gs.incremental_sessions.borrow_mut();
    let slot = sessions.main_slot_mut();
    match layout_env {
        Some((sb_hidden, web_fonts_key)) => {
            slot.ensure_full_env(sb_hidden, web_fonts_key, base_url_hash)
        }
        None => slot.ensure_style_env(base_url_hash),
    }
    let live_trans_ov = super::super::dom::live_css_transitions_override(gs);
    let trans_guard = gs.css_transitions.borrow();
    let eff_trans = live_trans_ov.as_deref().unwrap_or(&trans_guard);
    diting_css::with_doc_base_url(doc_base_str, || {
        diting_layout::with_anim_custom_overrides(anim_custom_ov, || {
            slot.session.sync_styles(
                dom,
                rules,
                keyframes,
                gs.effective_css_time(),
                eff_trans,
                viewport,
                Some(css_key),
            );
        })
    });
    apply_main_extent_and_focus(gs, dom, slot.session.styles());
    materialize.then(|| materialize_shared_styles(slot.session.styles(), None))
}

/// Run main-document `PersistentLayoutSession::sync_layout_incremental_with_network`
/// after `run_main_inc_styles`, update `gs.solves`, and pack output.
#[cfg(feature = "screenshot")]
pub(super) fn run_main_inc_solve(
    gs: &JsState,
    dom: &DomTree,
    viewport: (f32, f32),
    sb_hidden: bool,
    doc_base_str: Option<&str>,
) -> (PackedIncrementalOutput, &'static str, usize, usize) {
    let fonts = diting_layout::diting_fonts::font_book();
    let mut sessions = gs.incremental_sessions.borrow_mut();
    let slot = sessions.main_slot_mut();
    let had_solved = slot.session.solved_geometry().is_some();
    let prev_lrev = slot.last_solved_layout_rev;
    let dom_layout_dirty =
        dom.has_dirty_in_subtree(dom.document(), diting_dom::tree::DIRTY_LAYOUT_MASK);
    diting_layout::with_scrollbars_hidden(sb_hidden, || {
        slot.session.sync_layout_incremental_with_network(
            dom,
            &fonts,
            viewport,
            &gs.image_decode_cache,
            diting_layout::ImageDecodeMode::DimensionsOnly,
            None,
            doc_base_str,
        );
    });
    let inc_used = slot.session.last_used_incremental_solve();
    let cur_lrev = slot.session.style_tree().layout_revision;
    let ran_taffy = !had_solved || !inc_used || dom_layout_dirty || prev_lrev != Some(cur_lrev);
    if ran_taffy {
        gs.solves.set(gs.solves.get() + 1);
    }
    let solve_src = if !ran_taffy {
        "inc-paint"
    } else if inc_used {
        "inc-layout"
    } else {
        "inc-cold"
    };
    let output_unchanged = had_solved && !ran_taffy && !dom_layout_dirty;
    if !output_unchanged {
        slot.solve_gen = slot.solve_gen.wrapping_add(1);
    }
    let packed = slot.pack_output(
        dom.main_doc_layout_epoch(),
        viewport.0.to_bits(),
        viewport.1.to_bits(),
        output_unchanged,
    );
    let dirty_cnt = slot.dirty_visual_rects.len();
    let cache_cnt = slot.session.live_taffy_cache_count();
    (packed, solve_src, dirty_cnt, cache_cnt)
}

/// Lazily collect paint items for a fresh main-doc geometry-only layout run
/// against either `gs.geometry_cache` or `gs.incremental_sessions.main`.
#[cfg(feature = "screenshot")]
pub(super) fn lazy_upgrade_main_paint(
    gs: &JsState,
    dom: &DomTree,
    epoch: u64,
    geom_fresh: bool,
) -> Option<u64> {
    let (vw, vh) = gs.viewport;
    let inc_geom_fresh = !geom_fresh
        && gs
            .incremental_sessions
            .borrow()
            .main
            .as_ref()
            .is_some_and(|slot| {
                slot.last_epoch == epoch
                    && slot.last_viewport == (vw.to_bits(), vh.to_bits())
                    && slot
                        .session
                        .solved_geometry()
                        .is_some_and(|s| !s.needs_paint_images())
            });
    if !geom_fresh && !inc_geom_fresh {
        return None;
    }
    let (e, (_, _, styles_map, _, _, _, _)) = gs.layout_cache.borrow_mut().take()?;
    let fonts = diting_layout::diting_fonts::font_book();
    let font_hint = gs
        .web_fonts
        .borrow()
        .doc0_hint_for(epoch, gs.layout_rev.get());
    let (rects, items, paint_order, local_geom, sticky_spans, scroller_spans) =
        super::super::fonts::with_doc_web_fonts_keyed(gs, dom, 0, font_hint, || {
            let collect = |solved: &diting_layout::SolvedGeometry| {
                let canvases = gs.canvas_images.borrow();
                diting_layout::layout_collect_with_images(
                    dom,
                    &styles_map,
                    &fonts,
                    solved,
                    vw,
                    Some(&canvases),
                )
            };
            if geom_fresh {
                {
                    let mut guard = gs.geometry_cache.borrow_mut();
                    let (_, solved, _) = guard.as_mut().expect("freshness checked above");
                    super::upgrade_solved_images(gs, solved);
                }
                let guard = gs.geometry_cache.borrow();
                collect(&guard.as_ref().expect("freshness checked above").1)
            } else {
                let guard = gs.incremental_sessions.borrow();
                let solved = guard
                    .main
                    .as_ref()
                    .and_then(|slot| slot.session.solved_geometry())
                    .expect("freshness checked above");
                collect(solved)
            }
        });
    let ink = diting_layout::paint::text_ink_extent(&items);
    let upgraded = (
        pack_rects_rc(rects),
        paint_order,
        styles_map,
        items,
        pack_local_geom_rc(local_geom),
        sticky_spans,
        scroller_spans,
    );
    *gs.layout_cache.borrow_mut() = Some((e, upgraded));
    gs.layout_paint_ready.set(true);
    gs.layout_text_ink_extent.set(ink);
    Some(e)
}

#[cfg(feature = "screenshot")]
pub(super) type ResolvedIframeShadowGroup =
    (u64, super::super::state::ParsedShadowSheet, Vec<NodeId>);

#[cfg(feature = "screenshot")]
#[derive(PartialEq, Eq)]
struct IframeShadowGroupsKey {
    tree_id: u64,
    root: NodeId,
    shadow_topology_epoch: u64,
    within_ss_epoch: u64,
    shadow_adopted_epoch: u64,
    cs_rev: u64,
    ext_rev: u64,
    vw_bits: u32,
    vh_bits: u32,
    media_hash: u64,
}

#[cfg(feature = "screenshot")]
type CachedIframeShadowGroups = (
    IframeShadowGroupsKey,
    u64,
    std::sync::Arc<Vec<ResolvedIframeShadowGroup>>,
    bool,
);

#[cfg(feature = "screenshot")]
thread_local! {
    static IFRAME_SHADOW_GROUPS_CACHE: std::cell::RefCell<Vec<CachedIframeShadowGroups>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static EMPTY_SHADOW_GROUPS: std::sync::Arc<Vec<ResolvedIframeShadowGroup>> =
        std::sync::Arc::new(Vec::new());
}

#[cfg(feature = "screenshot")]
pub(super) fn clear_thread_shadow_groups_cache() {
    IFRAME_SHADOW_GROUPS_CACHE.with(|c| c.borrow_mut().clear());
}

#[cfg(feature = "screenshot")]
pub(super) fn purge_thread_shadow_groups_cache_for_root(old_root: NodeId) {
    IFRAME_SHADOW_GROUPS_CACHE.with(|c| {
        c.borrow_mut().retain(|(k, ..)| k.root != old_root);
    });
}

/// O(1)-cached shadow-root stylesheet resolution for an iframe subtree: skips
/// DOM shadow walks, `<style>` text extraction, and sheet-key hashing whenever
/// `(shadow_topology_epoch, within_ss_epoch, shadow_adopted_epoch, cs_rev,
/// ext_rev, viewport, media)` are unchanged — immune to ordinary shadow-free
/// DOM churn (`appendChild`/`removeChild`/text edits).
#[cfg(feature = "screenshot")]
pub(super) fn iframe_resolve_shadow_groups_cached(
    gs: &JsState,
    dom: &DomTree,
    root: NodeId,
    vw: f32,
    vh: f32,
    media_hash: u64,
) -> (u64, std::sync::Arc<Vec<ResolvedIframeShadowGroup>>, bool) {
    if !dom.subtree_has_shadow_roots(root) {
        return (0, EMPTY_SHADOW_GROUPS.with(std::sync::Arc::clone), false);
    }
    let key = IframeShadowGroupsKey {
        tree_id: dom.tree_id(),
        root,
        shadow_topology_epoch: dom.shadow_topology_epoch(),
        within_ss_epoch: dom.within_stylesheet_epoch(),
        shadow_adopted_epoch: dom.shadow_adopted_epoch(),
        cs_rev: gs.dom_core.constructed_sheets.borrow().rev(),
        ext_rev: gs.ext_sheets.borrow().rev(),
        vw_bits: vw.to_bits(),
        vh_bits: vh.to_bits(),
        media_hash,
    };
    if let Some(hit) = IFRAME_SHADOW_GROUPS_CACHE.with(|c| {
        c.borrow()
            .iter()
            .find(|(k, ..)| k == &key)
            .map(|(_, gk, arc, hp)| (*gk, std::sync::Arc::clone(arc), *hp))
    }) {
        return hit;
    }
    let groups = {
        let ext = gs.ext_sheets.borrow();
        gs.dom_core
            .constructed_sheets
            .borrow()
            .collect_shadow_groups(dom, root, &ext)
    };
    if groups.is_empty() {
        let empty = EMPTY_SHADOW_GROUPS.with(std::sync::Arc::clone);
        IFRAME_SHADOW_GROUPS_CACHE.with(|c| {
            let mut v = c.borrow_mut();
            if let Some(pos) = v.iter().position(|(k, ..)| k.root == root) {
                v[pos] = (key, 0, std::sync::Arc::clone(&empty), false);
            } else {
                if v.len() >= 4 {
                    v.remove(0);
                }
                v.push((key, 0, std::sync::Arc::clone(&empty), false));
            }
        });
        return (0, empty, false);
    }
    let (vwb, vhb) = (vw.to_bits(), vh.to_bits());
    let mut out = Vec::with_capacity(groups.len());
    let mut has_props = false;
    let mut gk_hasher = rustc_hash::FxHasher::default();
    use std::hash::{Hash, Hasher};
    groups.len().hash(&mut gk_hasher);
    for g in groups {
        let skey = {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            (0x6966_725f_7368_6164u64, g.cache_key, vwb, vhb, media_hash).hash(&mut h);
            h.finish()
        };
        let cached = gs.shadow_sheet_parse_cache.borrow_mut().get(skey);
        let parsed = match cached {
            Some(c) => c,
            None => {
                let (r, kf, snap) = diting_css::props::with_session_props(None, &[], || {
                    let (r, kf, _) = diting_css::parse_stylesheet_full(
                        g.css.as_ref(),
                        (vw, vh),
                        gs.media_type,
                        &gs.media_overrides,
                    );
                    (r, kf, diting_css::props::registry_snapshot())
                });
                let arc = std::sync::Arc::new((r, kf, snap));
                gs.shadow_sheet_parse_cache
                    .borrow_mut()
                    .insert(skey, std::sync::Arc::clone(&arc));
                arc
            }
        };
        has_props |= !parsed.2.is_empty();
        skey.hash(&mut gk_hasher);
        g.roots.len().hash(&mut gk_hasher);
        for &r in &g.roots {
            r.raw().hash(&mut gk_hasher);
        }
        out.push((skey, parsed, g.roots));
    }
    let gk = gk_hasher.finish().max(1);
    let arc = std::sync::Arc::new(out);
    IFRAME_SHADOW_GROUPS_CACHE.with(|c| {
        let mut v = c.borrow_mut();
        if let Some(pos) = v.iter().position(|(k, ..)| k.root == root) {
            v[pos] = (key, gk, std::sync::Arc::clone(&arc), has_props);
        } else {
            if v.len() >= 4 {
                v.remove(0);
            }
            v.push((key, gk, std::sync::Arc::clone(&arc), has_props));
        }
    });
    (gk, arc, has_props)
}
