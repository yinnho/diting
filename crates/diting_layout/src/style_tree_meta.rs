//! Dense generation-checked node metadata storage ([`StyleMetaTable`]) and
//! single-pass in-place warm full-walk sink ([`WarmInPlaceSink`]) for
//! [`crate::style_tree::StyleTree`].
//!
//! Replacing `FxHashMap<NodeId, StyleNodeMeta>` + `FxHashMap<u32, NodeId>`
//! with a base-shifted `Vec<Option<StyleNodeMeta>>` turns per-element metadata
//! and slot-to-node lookups into O(1) array indexing with zero hashing/probing
//! while keeping capacity warm across resets up to a bounded cap.

use std::sync::Arc;

use diting_css::ComputedStyle;
use diting_dom::DomReadView;
use diting_dom::tree::{DIRTY_LAYOUT_MASK, NodeId};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::cascade_walk::{StyleShareCache, StyleSink};
use crate::style_tree::{SharedStyleMap, StyleNodeMeta};
use crate::style_tree_full::{
    is_checkable_input_node, lookup_or_compute_hashes, style_uses_counters_or_quotes,
};

/// Maximum dense slot span before spilling out-of-range slots to `overflow`
/// (512 pages × 256 slots = 131,072 dense slots, zero base-shift spill when
/// recycled free-list slots have lower indices than the document root).
const PAGE_SHIFT: usize = 8;
const PAGE_SIZE: usize = 1 << PAGE_SHIFT;
const PAGE_MASK: usize = PAGE_SIZE - 1;
const MAX_DENSE_PAGES: usize = 512;
const MAX_DENSE_SPAN: usize = MAX_DENSE_PAGES * PAGE_SIZE;
/// Maximum warm pages retained by [`StyleMetaTable::clear_and_shrink`] (`32 × 256 = 8,192` slots).
const KEEP_WARM_PAGES: usize = 32;
const KEEP_OVERFLOW_CAP: usize = 1_024;

const EMPTY_META: StyleNodeMeta = StyleNodeMeta {
    layout_hash: 0,
    inherited_hash: 0,
    child_root_fs_bits: 0,
    zoom_accum_bits: 0,
    attr_rev: 0,
    nid_raw: 0,
    has_pseudo: false,
    is_uncacheable: false,
    has_inline_inherit: false,
    last_seen: 0,
    share_id: 0,
    inherit_face_id: 0,
    inherit_face_var: false,
};

struct StyleMetaPage {
    present: [u64; 4],
    entries: [StyleNodeMeta; PAGE_SIZE],
}

impl StyleMetaPage {
    #[inline]
    fn new_boxed() -> Box<Self> {
        Box::new(Self {
            present: [0; 4],
            entries: [EMPTY_META; PAGE_SIZE],
        })
    }

    #[inline(always)]
    fn is_present(&self, off: usize) -> bool {
        ((self.present[off >> 6] >> (off & 63)) & 1) != 0
    }

    #[inline(always)]
    fn mark_present(&mut self, off: usize) -> bool {
        let was_empty =
            (self.present[0] | self.present[1] | self.present[2] | self.present[3]) == 0;
        self.present[off >> 6] |= 1u64 << (off & 63);
        was_empty
    }

    #[inline(always)]
    fn clear_present(&mut self, off: usize) {
        self.present[off >> 6] &= !(1u64 << (off & 63));
    }
}

/// 2-level paged dense generation-checked per-node metadata table indexed by
/// `(NodeId::index() >> 8, NodeId::index() & 255)`, with a sparse overflow
/// fallback only for slots `>= 131_072`.
///
/// Serves both `NodeId -> &StyleNodeMeta` and `slot_index -> NodeId` queries
/// (eliminating the separate `slot_to_node: FxHashMap<u32, NodeId>` map) while
/// avoiding base-shift overflow spills when free-list-recycled DOM slots sit
/// below an iframe root's slot index.
pub(crate) struct StyleMetaTable {
    pages: Vec<Option<Box<StyleMetaPage>>>,
    active_pages: Vec<u16>,
    overflow: FxHashMap<NodeId, StyleNodeMeta>,
    overflow_slots: FxHashMap<u32, NodeId>,
}

impl StyleMetaTable {
    #[inline]
    pub(crate) fn new() -> Self {
        Self {
            pages: Vec::new(),
            active_pages: Vec::new(),
            overflow: FxHashMap::default(),
            overflow_slots: FxHashMap::default(),
        }
    }

    #[inline(always)]
    pub(crate) fn get(&self, id: NodeId) -> Option<&StyleNodeMeta> {
        let idx = id.index();
        if idx < MAX_DENSE_SPAN {
            if let Some(Some(page)) = self.pages.get(idx >> PAGE_SHIFT) {
                let off = idx & PAGE_MASK;
                if page.is_present(off) {
                    let m = &page.entries[off];
                    return (m.nid_raw == id.raw()).then_some(m);
                }
            }
            return None;
        }
        if !self.overflow.is_empty() {
            return self.overflow.get(&id);
        }
        None
    }

    #[inline(always)]
    pub(crate) fn get_mut(&mut self, id: NodeId) -> Option<&mut StyleNodeMeta> {
        let idx = id.index();
        if idx < MAX_DENSE_SPAN {
            if let Some(Some(page)) = self.pages.get_mut(idx >> PAGE_SHIFT) {
                let off = idx & PAGE_MASK;
                if page.is_present(off) {
                    let m = &mut page.entries[off];
                    return (m.nid_raw == id.raw()).then_some(m);
                }
            }
            return None;
        }
        if !self.overflow.is_empty() {
            return self.overflow.get_mut(&id);
        }
        None
    }

    #[inline(always)]
    pub(crate) fn contains(&self, id: NodeId) -> bool {
        self.get(id).is_some()
    }

    /// Look up the live styled [`NodeId`] currently stored at arena `slot`.
    #[inline(always)]
    pub(crate) fn node_at_slot(&self, slot: usize) -> Option<NodeId> {
        if slot < MAX_DENSE_SPAN {
            if let Some(Some(page)) = self.pages.get(slot >> PAGE_SHIFT) {
                let off = slot & PAGE_MASK;
                if page.is_present(off) {
                    return Some(NodeId::new(page.entries[off].nid_raw));
                }
            }
            return None;
        }
        if !self.overflow_slots.is_empty() {
            return self.overflow_slots.get(&(slot as u32)).copied();
        }
        None
    }

    #[inline]
    pub(crate) fn insert(&mut self, id: NodeId, meta: StyleNodeMeta) {
        debug_assert_eq!(meta.nid_raw, id.raw());
        let idx = id.index();
        if idx < MAX_DENSE_SPAN {
            let pg = idx >> PAGE_SHIFT;
            if pg >= self.pages.len() {
                self.pages.resize_with(pg + 1, || None);
            }
            let page = self.pages[pg].get_or_insert_with(StyleMetaPage::new_boxed);
            let off = idx & PAGE_MASK;
            if page.mark_present(off) {
                self.active_pages.push(pg as u16);
            }
            page.entries[off] = meta;
            return;
        }
        self.overflow.insert(id, meta);
        self.overflow_slots.insert(idx as u32, id);
    }

    /// Remove `id` only if the slot currently holds `id` (generation-safe
    /// against recycled arena slots).
    #[inline]
    pub(crate) fn remove(&mut self, id: NodeId) {
        let idx = id.index();
        if idx < MAX_DENSE_SPAN {
            if let Some(Some(page)) = self.pages.get_mut(idx >> PAGE_SHIFT) {
                let off = idx & PAGE_MASK;
                if page.is_present(off) && page.entries[off].nid_raw == id.raw() {
                    page.clear_present(off);
                }
            }
            return;
        }
        if !self.overflow.is_empty() {
            self.overflow.remove(&id);
            if self.overflow_slots.get(&(idx as u32)) == Some(&id) {
                self.overflow_slots.remove(&(idx as u32));
            }
        }
    }

    #[inline]
    pub(crate) fn clear(&mut self) {
        for &pg in &self.active_pages {
            if let Some(Some(page)) = self.pages.get_mut(pg as usize) {
                page.present = [0; 4];
            }
        }
        self.active_pages.clear();
        if !self.overflow.is_empty() {
            self.overflow.clear();
            self.overflow_slots.clear();
        }
    }

    pub(crate) fn clear_and_shrink(&mut self) {
        self.clear();
        let mut kept = 0usize;
        for slot in &mut self.pages {
            if slot.is_some() {
                if kept < KEEP_WARM_PAGES {
                    kept += 1;
                } else {
                    *slot = None;
                }
            }
        }
        while self.pages.last().is_some_and(Option::is_none) {
            self.pages.pop();
        }
        self.overflow.clear();
        if self.overflow.capacity() > KEEP_OVERFLOW_CAP {
            self.overflow.shrink_to(KEEP_OVERFLOW_CAP);
        }
        self.overflow_slots.clear();
        if self.overflow_slots.capacity() > KEEP_OVERFLOW_CAP {
            self.overflow_slots.shrink_to(KEEP_OVERFLOW_CAP);
        }
    }

    #[inline]
    pub(crate) fn reserve_slots(&mut self, est: usize) {
        let target_pages = est.min(MAX_DENSE_SPAN).div_ceil(PAGE_SIZE);
        if self.pages.capacity() < target_pages {
            self.pages.reserve(target_pages - self.pages.len());
        }
    }
}

/// Single-pass in-place warm [`StyleSink`] for `had_previous && transitions.is_empty()
/// && !has_shadows` in `StyleTree::run_full_walk_with_storage`.
///
/// Updates `styles` and dense `meta` directly during `visit_with_share_cache`,
/// eliminating the temporary `fresh: SharedStyleMap` allocation, `Vec<WarmMetaEntry>`,
/// per-node `Arc::clone`/`Arc::drop` churn, and second-pass diff scan.
pub(super) struct WarmInPlaceSink<'a> {
    pub(super) view: DomReadView<'a>,
    pub(super) styles: &'a mut SharedStyleMap,
    pub(super) meta: &'a mut StyleMetaTable,
    pub(super) pseudo_nodes: &'a mut FxHashSet<NodeId>,
    pub(super) animated_nodes: &'a mut FxHashSet<NodeId>,
    pub(super) always_check_nodes: &'a mut Vec<NodeId>,
    pub(super) dirty_layout_nodes: &'a mut Vec<NodeId>,
    pub(super) dirty_paint_nodes: &'a mut Vec<NodeId>,
    pub(super) pure_live_check_nodes: &'a mut Vec<NodeId>,
    pub(super) canon_hashes: &'a mut Vec<Option<(u64, u64, bool)>>,
    pub(super) arc_hashes: FxHashMap<usize, (u64, u64, bool)>,
    pub(super) style_eq_cache: FxHashMap<(usize, usize), bool>,
    pub(super) run_gen: u32,
    pub(super) cache_persisted: bool,
    pub(super) prev_had_cq: bool,
    pub(super) matched_old: usize,
    pub(super) structural_change: bool,
    pub(super) has_anim: bool,
    pub(super) has_inline_inherit: bool,
    pub(super) tree_has_inline_url: bool,
    pub(super) tree_has_counters_or_quotes: bool,
}

impl StyleSink for WarmInPlaceSink<'_> {
    const NEEDS_META: bool = true;

    fn with_capacity(_cap: usize) -> Self {
        unreachable!("WarmInPlaceSink is constructed directly")
    }

    #[inline]
    fn len(&self) -> usize {
        self.styles.len()
    }

    #[inline]
    fn get_style(&self, id: NodeId) -> Option<&ComputedStyle> {
        self.styles.get(&id).map(Arc::as_ref)
    }

    #[inline]
    fn insert_arc(&mut self, id: NodeId, style: Arc<ComputedStyle>) {
        self.styles.insert(id, style);
    }

    #[cfg_attr(not(debug_assertions), inline(always))]
    fn insert_arc_meta(
        &mut self,
        nid: NodeId,
        new_cs: Arc<ComputedStyle>,
        raw_share_id: u64,
        inherit_face: Option<(u64, bool)>,
        child_root_fs: f32,
        live_attr_rev: u32,
        nflags: u8,
    ) {
        if new_cs.animation.is_some() {
            self.has_anim = true;
            self.animated_nodes.insert(nid);
        }
        if (nflags & 8) != 0 {
            self.tree_has_inline_url = true;
        }
        let is_uncacheable = (nflags & 1) != 0;
        let has_inline_inherit = (nflags & 2) != 0;
        let canon_sid = if self.cache_persisted && StyleShareCache::is_canonical_id(raw_share_id) {
            raw_share_id as u32
        } else {
            0
        };
        let (iface_id, iface_var) = if self.cache_persisted {
            inherit_face.unwrap_or((0, false))
        } else {
            (0, false)
        };
        let cfs_bits = child_root_fs.to_bits();

        if let Some(old_meta) = self.meta.get_mut(nid)
            && let Some(old_cs) = self.styles.get_mut(&nid)
        {
            if old_meta.last_seen != self.run_gen {
                self.matched_old += 1;
            }
            if Arc::ptr_eq(old_cs, &new_cs) {
                if self.prev_had_cq
                    && !self.tree_has_counters_or_quotes
                    && style_uses_counters_or_quotes(&new_cs)
                {
                    self.tree_has_counters_or_quotes = true;
                }
                if old_meta.attr_rev != live_attr_rev {
                    old_meta.is_uncacheable = is_uncacheable;
                    old_meta.has_inline_inherit = has_inline_inherit;
                    old_meta.attr_rev = live_attr_rev;
                } else if (self.view.dirty_bits(nid) & DIRTY_LAYOUT_MASK) != 0
                    && self.view.get(nid).is_some_and(is_checkable_input_node)
                {
                    self.pure_live_check_nodes.push(nid);
                }
                if old_meta.is_uncacheable {
                    self.always_check_nodes.push(nid);
                }
                if old_meta.has_inline_inherit {
                    self.has_inline_inherit = true;
                }
                if old_meta.has_pseudo {
                    self.pseudo_nodes.insert(nid);
                }
                old_meta.child_root_fs_bits = cfs_bits;
                old_meta.last_seen = self.run_gen;
                old_meta.share_id = canon_sid;
                old_meta.inherit_face_id = iface_id;
                old_meta.inherit_face_var = iface_var;
                return;
            }
            let (new_layout_hash, new_inherited_hash, uses_cq) = lookup_or_compute_hashes(
                &new_cs,
                canon_sid,
                self.canon_hashes,
                &mut self.arc_hashes,
            );
            if uses_cq {
                self.tree_has_counters_or_quotes = true;
            }
            let has_pseudo = new_cs.pseudos.is_some();
            if has_pseudo {
                self.pseudo_nodes.insert(nid);
            }
            if has_inline_inherit {
                self.has_inline_inherit = true;
            }
            if is_uncacheable {
                self.always_check_nodes.push(nid);
            }
            if old_meta.layout_hash != new_layout_hash
                || (old_meta.attr_rev != live_attr_rev
                    && (self.view.dirty_bits(nid) & DIRTY_LAYOUT_MASK) != 0
                    && self.view.get(nid).is_some_and(is_checkable_input_node))
            {
                self.dirty_layout_nodes.push(nid);
                self.dirty_paint_nodes.push(nid);
            } else {
                let same = if old_meta.inherited_hash != new_inherited_hash {
                    false
                } else {
                    let pair = (Arc::as_ptr(old_cs) as usize, Arc::as_ptr(&new_cs) as usize);
                    *self
                        .style_eq_cache
                        .entry(pair)
                        .or_insert_with(|| old_cs.as_ref() == new_cs.as_ref())
                };
                if !same {
                    if old_meta.attr_rev == live_attr_rev
                        && self.view.get(nid).is_some_and(is_checkable_input_node)
                    {
                        self.pure_live_check_nodes.push(nid);
                    }
                    self.dirty_paint_nodes.push(nid);
                } else if old_meta.attr_rev == live_attr_rev
                    && (self.view.dirty_bits(nid) & DIRTY_LAYOUT_MASK) != 0
                    && self.view.get(nid).is_some_and(is_checkable_input_node)
                {
                    self.pure_live_check_nodes.push(nid);
                }
            }
            *old_meta = StyleNodeMeta {
                layout_hash: new_layout_hash,
                inherited_hash: new_inherited_hash,
                child_root_fs_bits: cfs_bits,
                zoom_accum_bits: new_cs.zoom_accum.to_bits(),
                attr_rev: live_attr_rev,
                nid_raw: nid.raw(),
                has_pseudo,
                is_uncacheable,
                has_inline_inherit,
                last_seen: self.run_gen,
                share_id: canon_sid,
                inherit_face_id: iface_id,
                inherit_face_var: iface_var,
            };
            *old_cs = new_cs;
            return;
        }

        let (new_layout_hash, new_inherited_hash, uses_cq) =
            lookup_or_compute_hashes(&new_cs, canon_sid, self.canon_hashes, &mut self.arc_hashes);
        if uses_cq {
            self.tree_has_counters_or_quotes = true;
        }
        let has_pseudo = new_cs.pseudos.is_some();
        if has_pseudo {
            self.pseudo_nodes.insert(nid);
        }
        if has_inline_inherit {
            self.has_inline_inherit = true;
        }
        if is_uncacheable {
            self.always_check_nodes.push(nid);
        }
        self.dirty_layout_nodes.push(nid);
        self.dirty_paint_nodes.push(nid);
        self.structural_change = true;
        let zoom_accum_bits = new_cs.zoom_accum.to_bits();
        self.meta.insert(
            nid,
            StyleNodeMeta {
                layout_hash: new_layout_hash,
                inherited_hash: new_inherited_hash,
                child_root_fs_bits: cfs_bits,
                zoom_accum_bits,
                attr_rev: live_attr_rev,
                nid_raw: nid.raw(),
                has_pseudo,
                is_uncacheable,
                has_inline_inherit,
                last_seen: self.run_gen,
                share_id: canon_sid,
                inherit_face_id: iface_id,
                inherit_face_var: iface_var,
            },
        );
        self.styles.insert(nid, new_cs);
    }

    fn apply_transitions(
        &mut self,
        _transitions: &[diting_css::CssTransition],
        _css_time: Option<f64>,
    ) {
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style_tree::StyleTree;

    fn dummy_meta(nid: NodeId, gen_seen: u32) -> StyleNodeMeta {
        StyleNodeMeta {
            layout_hash: 1,
            inherited_hash: 2,
            child_root_fs_bits: 16.0f32.to_bits(),
            zoom_accum_bits: 1.0f32.to_bits(),
            attr_rev: 0,
            nid_raw: nid.raw(),
            has_pseudo: false,
            is_uncacheable: false,
            has_inline_inherit: false,
            last_seen: gen_seen,
            share_id: 0,
            inherit_face_id: 0,
            inherit_face_var: false,
        }
    }

    #[test]
    fn style_meta_table_generation_checks_and_overflow_fallback() {
        let mut t = StyleMetaTable::new();
        let a_v1 = NodeId::new((1 << 24) | 5);
        let a_v2 = NodeId::new((2 << 24) | 5);
        let high_root = NodeId::new((1 << 24) | 5_000);
        let far = NodeId::new((3 << 24) | 200_000);

        // Insert a high root first, then a lower recycled slot: both must stay dense (zero overflow).
        t.insert(high_root, dummy_meta(high_root, 1));
        t.insert(a_v1, dummy_meta(a_v1, 1));
        assert!(t.overflow.is_empty());
        assert_eq!(t.node_at_slot(5_000), Some(high_root));
        t.insert(far, dummy_meta(far, 1));
        assert!(t.contains(a_v1));
        assert!(!t.contains(a_v2));
        assert_eq!(t.node_at_slot(5), Some(a_v1));
        assert_eq!(t.node_at_slot(200_000), Some(far));

        // Slot recycle overwrites slot 5 with higher generation; old remove must be a no-op.
        t.insert(a_v2, dummy_meta(a_v2, 2));
        assert!(!t.contains(a_v1));
        assert!(t.contains(a_v2));
        t.remove(a_v1);
        assert!(
            t.contains(a_v2),
            "removing stale generation must not clear recycled slot"
        );
        assert_eq!(t.node_at_slot(5), Some(a_v2));

        t.remove(far);
        assert!(!t.contains(far));
        assert_eq!(t.node_at_slot(200_000), None);
    }

    #[test]
    fn warm_in_place_full_walk_matches_cold_cascade_across_mutations_and_recycles() {
        let css = "div { color: rgb(1, 2, 3); } .hot { color: rgb(9, 8, 7); padding: 4px; } .gone { display: none; }";
        let rules = diting_css::parse_stylesheet_for(
            css,
            (1280.0, 720.0),
            diting_css::CssMediaType::Screen,
        );
        let kf = diting_css::KeyframesMap::default();
        let tree = diting_dom::tree_sink::parse_html(
            r#"<!doctype html><html><body><div id="r"><span class="a">1</span><span class="b">2</span></div></body></html>"#,
        );
        let mut st = StyleTree::new(None);
        let _ = st.recalc_incremental(&tree, &rules, &kf, None, &[], (1280.0, 720.0), None);

        // Remove a child, add a new child (reusing freed slot), toggle class, and force full walk via rule change.
        let r = tree.query_selector("#r").unwrap().unwrap();
        let a = tree.query_selector(".a").unwrap().unwrap();
        tree.remove(a);
        let fresh = tree
            .new_plain_html_element(diting_dom::diting_html5ever::LocalName::from("span"), false);
        tree.set_attribute_noted(fresh, "class", "hot");
        tree.append_child(r, fresh);
        let b = tree.query_selector(".b").unwrap().unwrap();
        tree.set_attribute_noted(b, "class", "hot");

        let rules2 = diting_css::parse_stylesheet_for(
            "div { color: rgb(1, 2, 3); } .hot { color: rgb(10, 20, 30); padding: 6px; }",
            (1280.0, 720.0),
            diting_css::CssMediaType::Screen,
        );
        let _ = st.recalc_incremental(&tree, &rules2, &kf, None, &[], (1280.0, 720.0), None);
        let cold = crate::compute_styles(&tree, &rules2, (1280.0, 720.0));

        assert_eq!(st.styles().len(), cold.len());
        for (nid, cold_cs) in &cold {
            let warm_cs = st.styles().get(nid).expect("warm style present");
            assert_eq!(warm_cs.as_ref(), cold_cs, "mismatch on {nid:?}");
            assert!(st.meta(*nid).is_some(), "dense meta missing for {nid:?}");
        }
        assert!(st.meta(a).is_none(), "removed node meta must be pruned");
    }
}
