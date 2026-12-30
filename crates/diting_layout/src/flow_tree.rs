//! Our own layout tree: node storage plus the dispatch that picks a taffy
//! algorithm per node.
//!
//! It exposes the same methods `diting_layout` used on `diting_taffy::TaffyTree`
//! (so it is aliased in as `TaffyTree` there), and runs the same taffy
//! block / flex / grid algorithms. What it owns is the dispatch, which is the
//! seam float wrapping needs: the stock tree never hands a text leaf the
//! block formatting context it sits in, so a leaf cannot ask where the
//! floats are (#299 / #300).
//!
//! Storage is what keeps a big page affordable (#307). A full node costs
//! 1.3 KB (a taffy `Style`, a layout `Cache`, two `Layout`s), and a mixed
//! paragraph makes one leaf per word - 50k nodes, 67 MB, on a Wikipedia
//! article. A word leaf has a fixed size and nothing else to style or cache,
//! so it is a *word node*: size, context and layout results only, laid out as
//! the fixed-size flex item it is. Both kinds live in chunked arrays (no
//! single reallocation of tens of MB).

use super::inline_flow;
use diting_taffy::style::{
    AlignSelf, BoxGenerationMode, BoxSizing, Contain, ContainingBlockClaims, Dimension, Direction,
    LengthPercentageAuto, Overflow, Position,
};
use diting_taffy::{AvailableSpace, FlexWrap};
use diting_taffy::{
    BlockContext, Cache, CacheTree, CollapsibleMarginSet, CoreStyle, DetailedGridInfo,
    DetailedLayoutInfo, Display, FlexboxItemStyle, Layout, LayoutBlockContainer,
    LayoutContainingBlock, LayoutFlexboxContainer, LayoutGridContainer, LayoutInput, LayoutOutput,
    LayoutPartialTree, Line, NodeId, Point, Rect, RunMode, Size, SizingMode, Style, TaffyError,
    TraversePartialTree, TraverseTree, compute_block_layout, compute_cached_layout,
    compute_flexbox_layout, compute_grid_layout, compute_hidden_layout, compute_leaf_layout,
    compute_oof_layout, compute_root_layout,
};
use rustc_hash::FxHashSet;

type Res<T> = Result<T, TaffyError>;

/// Word nodes carry this bit in their id.
const WORD: usize = 1 << 62;
const CHUNK: usize = 1024;

/// Append-only storage in fixed chunks: growing never moves what is stored.
struct Chunked<T> {
    chunks: Vec<Vec<T>>,
    len: usize,
}

impl<T> Chunked<T> {
    fn new() -> Self {
        Chunked {
            chunks: Vec::new(),
            len: 0,
        }
    }
    fn push(&mut self, t: T) -> usize {
        if self.chunks.last().is_none_or(|c| c.len() == CHUNK) {
            self.chunks.push(Vec::with_capacity(CHUNK));
        }
        self.chunks.last_mut().expect("a chunk").push(t);
        self.len += 1;
        self.len - 1
    }
    #[inline(always)]
    fn get(&self, i: usize) -> Option<&T> {
        self.chunks.get(i / CHUNK)?.get(i % CHUNK)
    }
    #[inline(always)]
    fn get_mut(&mut self, i: usize) -> Option<&mut T> {
        self.chunks.get_mut(i / CHUNK)?.get_mut(i % CHUNK)
    }
}

const NO_CACHE: u32 = u32::MAX;

struct Node<C> {
    style: Style,
    ctx: Option<C>,
    children: Vec<NodeId>,
    parent: Option<NodeId>,
    /// Index into [`FlowTree::caches`], or [`NO_CACHE`] when none is allocated.
    /// Contiguous pool cleared in `drop_caches` so finished trees hold zero
    /// cache weight without per-node `Box<Cache>` malloc/free churn.
    cache_idx: u32,
    /// Always unrounded; rounding reads this so it never rounds twice.
    unrounded: Layout,
    final_layout: Layout,
    /// True if this node or any descendant needs its `final_layout` recomputed.
    round_subtree_dirty: bool,
    /// Parent cumulative `(x, y)` origin used when `final_layout` was computed.
    last_round_origin: (f32, f32),
    hoisted: Vec<NodeId>,
    detailed: DetailedLayoutInfo,
}

/// A fixed-size text leaf: all a word has is its box.
struct Word<C> {
    ctx: C,
    parent: Option<NodeId>,
    size: Size<f32>,
    /// Never shrinks below its width (a nowrap run).
    pinned: bool,
    unrounded: Layout,
    final_layout: Layout,
    round_dirty: bool,
    last_round_origin: (f32, f32),
}

pub struct FlowTree<C = ()> {
    nodes: Chunked<Option<Node<C>>>,
    words: Chunked<Option<Word<C>>>,
    caches: Vec<Cache>,
    free_nodes: Vec<usize>,
    free_words: Vec<usize>,
    free_caches: Vec<u32>,
    rounding: bool,
    /// Boxes whose max-content width is their min-content width (table
    /// captions: they widen a table to their longest word, never to a line).
    min_as_max: FxHashSet<NodeId>,
    /// What the item-style traits return for a word node (Style is not Sync,
    /// so no static).
    blank: Style,
}

impl<C> Default for FlowTree<C> {
    fn default() -> Self {
        Self::new()
    }
}

#[inline(always)]
fn word_index(id: NodeId) -> Option<usize> {
    let u = usize::from(id);
    (u & WORD != 0).then_some(u & !WORD)
}

impl<C> FlowTree<C> {
    pub fn new() -> Self {
        Self::with_capacity(0)
    }

    /// Create a tree with pre-sized cache storage for an estimated `node_cap`
    /// elements, eliminating repeated `Vec<Cache>` reallocations on cold solves.
    pub fn with_capacity(node_cap: usize) -> Self {
        FlowTree {
            nodes: Chunked::new(),
            words: Chunked::new(),
            caches: Vec::with_capacity(node_cap),
            free_nodes: Vec::new(),
            free_words: Vec::new(),
            free_caches: Vec::new(),
            rounding: true,
            min_as_max: FxHashSet::default(),
            blank: Style::default(),
        }
    }

    #[inline(always)]
    pub fn is_word(&self, id: NodeId) -> bool {
        word_index(id).is_some()
    }

    /// Size `node`'s max-content like its min-content (a table caption).
    pub fn mark_min_as_max(&mut self, node: NodeId) {
        self.min_as_max.insert(node);
    }

    /// Layout is done: free every node's result cache.
    pub fn drop_caches(&mut self) {
        if !self.caches.is_empty() {
            for chunk in &mut self.nodes.chunks {
                for n in chunk.iter_mut().flatten() {
                    n.cache_idx = NO_CACHE;
                }
            }
            self.caches = Vec::new();
            self.free_caches.clear();
        }
    }

    /// Number of currently allocated live Taffy layout cache entries.
    #[inline]
    pub fn live_cache_count(&self) -> usize {
        self.caches.len().saturating_sub(self.free_caches.len())
    }

    pub fn enable_rounding(&mut self) {
        if !self.rounding {
            self.rounding = true;
            for n in self.nodes.chunks.iter_mut().flatten().flatten() {
                n.round_subtree_dirty = true;
            }
            for w in self.words.chunks.iter_mut().flatten().flatten() {
                w.round_dirty = true;
            }
        }
    }

    pub fn disable_rounding(&mut self) {
        self.rounding = false;
    }

    fn push(&mut self, style: Style, ctx: Option<C>, children: Vec<NodeId>) -> NodeId {
        let node = Node {
            style,
            ctx,
            children,
            parent: None,
            cache_idx: NO_CACHE,
            unrounded: Layout::new(),
            final_layout: Layout::new(),
            round_subtree_dirty: true,
            last_round_origin: (f32::NAN, f32::NAN),
            hoisted: Vec::new(),
            detailed: DetailedLayoutInfo::None,
        };
        let i = if let Some(slot) = self.free_nodes.pop() {
            *self.nodes.get_mut(slot).expect("free node slot in range") = Some(node);
            slot
        } else {
            self.nodes.push(Some(node))
        };
        NodeId::from(i)
    }

    /// A fixed-size text leaf (see the module doc).
    pub fn new_word(&mut self, width: f32, height: f32, ctx: C) -> NodeId {
        let word = Word {
            ctx,
            parent: None,
            size: Size { width, height },
            pinned: false,
            unrounded: Layout::new(),
            final_layout: Layout::new(),
            round_dirty: true,
            last_round_origin: (f32::NAN, f32::NAN),
        };
        let i = if let Some(slot) = self.free_words.pop() {
            *self.words.get_mut(slot).expect("free word slot in range") = Some(word);
            slot
        } else {
            self.words.push(Some(word))
        };
        NodeId::from(WORD | i)
    }

    /// Keep a leaf from shrinking below its width (a nowrap run).
    pub fn pin_shrink(&mut self, node: NodeId) {
        if let Some(i) = word_index(node) {
            if let Some(Some(w)) = self.words.get_mut(i) {
                w.pinned = true;
            }
        } else {
            let _ = self.with_style_mut(node, |st| st.flex_shrink = 0.0);
        }
    }

    fn exists(&self, id: NodeId) -> bool {
        match word_index(id) {
            Some(i) => matches!(self.words.get(i), Some(Some(_))),
            None => matches!(self.nodes.get(usize::from(id)), Some(Some(_))),
        }
    }

    /// Full nodes only; word nodes have no style, children or cache.
    #[inline(always)]
    fn get(&self, id: NodeId) -> Res<&Node<C>> {
        if word_index(id).is_some() {
            return Err(TaffyError::InvalidInputNode(id));
        }
        self.nodes
            .get(usize::from(id))
            .and_then(|n| n.as_ref())
            .ok_or(TaffyError::InvalidInputNode(id))
    }

    #[inline(always)]
    fn get_mut(&mut self, id: NodeId) -> Res<&mut Node<C>> {
        if word_index(id).is_some() {
            return Err(TaffyError::InvalidInputNode(id));
        }
        self.nodes
            .get_mut(usize::from(id))
            .and_then(|n| n.as_mut())
            .ok_or(TaffyError::InvalidInputNode(id))
    }

    fn set_parent(&mut self, id: NodeId, parent: Option<NodeId>) -> Res<()> {
        match word_index(id) {
            Some(i) => match self.words.get_mut(i) {
                Some(Some(w)) => w.parent = parent,
                _ => return Err(TaffyError::InvalidInputNode(id)),
            },
            None => self.get_mut(id)?.parent = parent,
        }
        Ok(())
    }

    pub fn new_leaf(&mut self, style: Style) -> Res<NodeId> {
        Ok(self.push(style, None, Vec::new()))
    }

    pub fn new_leaf_with_context(&mut self, style: Style, ctx: C) -> Res<NodeId> {
        Ok(self.push(style, Some(ctx), Vec::new()))
    }

    pub fn new_with_children(&mut self, style: Style, children: &[NodeId]) -> Res<NodeId> {
        for c in children {
            if !self.exists(*c) {
                return Err(TaffyError::InvalidChildNode(*c));
            }
        }
        let id = self.push(style, None, children.to_vec());
        for c in children {
            self.set_parent(*c, Some(id))?;
        }
        Ok(id)
    }

    /// Like [`Self::new_with_children`], taking ownership of `children` directly
    /// to avoid cloning the caller's child `Vec`.
    pub fn new_with_owned_children(&mut self, style: Style, children: Vec<NodeId>) -> Res<NodeId> {
        for &c in &children {
            if !self.exists(c) {
                return Err(TaffyError::InvalidChildNode(c));
            }
        }
        let next_slot = self.free_nodes.last().copied().unwrap_or(self.nodes.len);
        let expected_id = NodeId::from(next_slot);
        for &c in &children {
            self.set_parent(c, Some(expected_id))?;
        }
        let id = self.push(style, None, children);
        debug_assert_eq!(id, expected_id);
        Ok(id)
    }

    pub fn new_with_children_with_context(
        &mut self,
        style: Style,
        ctx: C,
        children: &[NodeId],
    ) -> Res<NodeId> {
        for c in children {
            if !self.exists(*c) {
                return Err(TaffyError::InvalidChildNode(*c));
            }
        }
        let id = self.push(style, Some(ctx), children.to_vec());
        for c in children {
            self.set_parent(*c, Some(id))?;
        }
        Ok(id)
    }

    /// Drop a node; its children stay in the tree, detached, and its slot is recycled.
    pub fn remove(&mut self, node: NodeId) -> Res<NodeId> {
        if !self.exists(node) {
            return Err(TaffyError::InvalidInputNode(node));
        }
        let _ = self.take_children_and_remove(node);
        Ok(node)
    }

    /// Detach a node, recycle its slot, and return its detached children without cloning.
    pub fn take_children_and_remove(&mut self, node: NodeId) -> Vec<NodeId> {
        if !self.exists(node) {
            return Vec::new();
        }
        if let Some(p) = self.parent(node) {
            if let Ok(pn) = self.get_mut(p) {
                pn.children.retain(|c| *c != node);
            }
            self.mark_round_dirty(p);
            let _ = self.mark_dirty(p);
        }
        if !self.min_as_max.is_empty() {
            self.min_as_max.remove(&node);
        }
        match word_index(node) {
            Some(i) => {
                *self.words.get_mut(i).expect("exists") = None;
                self.free_words.push(i);
                Vec::new()
            }
            None => {
                let slot = usize::from(node);
                let Some(old) = self.nodes.get_mut(slot).and_then(Option::take) else {
                    return Vec::new();
                };
                if old.cache_idx != NO_CACHE {
                    self.caches[old.cache_idx as usize].clear();
                    self.free_caches.push(old.cache_idx);
                }
                for &k in &old.children {
                    let _ = self.set_parent(k, None);
                }
                self.free_nodes.push(slot);
                old.children
            }
        }
    }

    pub fn get_node_context(&self, node: NodeId) -> Option<&C> {
        match word_index(node) {
            Some(i) => self.words.get(i)?.as_ref().map(|w| &w.ctx),
            None => self.get(node).ok()?.ctx.as_ref(),
        }
    }

    pub fn add_child(&mut self, parent: NodeId, child: NodeId) -> Res<()> {
        if !self.exists(child) {
            return Err(TaffyError::InvalidChildNode(child));
        }
        self.get(parent)
            .map_err(|_| TaffyError::InvalidParentNode(parent))?;
        self.set_parent(child, Some(parent))?;
        self.invalidate_round_origin(child);
        self.get_mut(parent)?.children.push(child);
        self.mark_round_dirty(parent);
        self.mark_dirty(parent)
    }

    pub fn set_children(&mut self, parent: NodeId, children: &[NodeId]) -> Res<()> {
        let old = self
            .get(parent)
            .map_err(|_| TaffyError::InvalidParentNode(parent))?
            .children
            .clone();
        for c in old {
            let _ = self.set_parent(c, None);
        }
        for &c in children {
            if !self.exists(c) {
                return Err(TaffyError::InvalidChildNode(c));
            }
            if let Some(prev) = self.parent(c) {
                self.remove_child(prev, c)?;
            }
            self.set_parent(c, Some(parent))?;
            self.invalidate_round_origin(c);
        }
        self.get_mut(parent)?.children = children.to_vec();
        self.mark_round_dirty(parent);
        self.mark_dirty(parent)
    }

    pub fn remove_child(&mut self, parent: NodeId, child: NodeId) -> Res<NodeId> {
        let pn = self
            .get_mut(parent)
            .map_err(|_| TaffyError::InvalidParentNode(parent))?;
        let idx = pn.children.iter().position(|c| *c == child);
        let Some(idx) = idx else {
            return Err(TaffyError::ChildIndexOutOfBounds {
                parent,
                child_index: usize::MAX,
                child_count: pn.children.len(),
            });
        };
        pn.children.remove(idx);
        let _ = self.set_parent(child, None);
        self.mark_round_dirty(parent);
        self.mark_dirty(parent)?;
        Ok(child)
    }

    pub fn parent(&self, child: NodeId) -> Option<NodeId> {
        match word_index(child) {
            Some(i) => self.words.get(i)?.as_ref()?.parent,
            None => self.get(child).ok()?.parent,
        }
    }

    pub fn children(&self, parent: NodeId) -> Res<Vec<NodeId>> {
        if word_index(parent).is_some() && self.exists(parent) {
            return Ok(Vec::new());
        }
        Ok(self.get(parent)?.children.clone())
    }

    /// Zero-allocation slice view over a node's children (empty for word/missing nodes).
    #[inline]
    pub fn children_slice(&self, parent: NodeId) -> &[NodeId] {
        if word_index(parent).is_some() {
            return &[];
        }
        self.get(parent).map_or(&[], |n| n.children.as_slice())
    }

    pub fn set_style(&mut self, node: NodeId, style: Style) -> Res<()> {
        self.get_mut(node)?.style = style;
        self.mark_round_dirty(node);
        self.mark_dirty(node)
    }

    /// Mutate a node's style in place without cloning `Style`, then invalidate.
    pub fn with_style_mut(&mut self, node: NodeId, f: impl FnOnce(&mut Style)) -> Res<()> {
        f(&mut self.get_mut(node)?.style);
        self.mark_round_dirty(node);
        self.mark_dirty(node)
    }

    /// The style of a full node. A word node has none (its size is its box).
    pub fn style(&self, node: NodeId) -> Res<&Style> {
        Ok(&self.get(node)?.style)
    }

    /// Resolved `grid-template-rows` and `grid-template-columns` for a node
    /// that was laid out as a grid. `None` for every other node. Track sizes
    /// are the used px list Chrome's getComputedStyle reports.
    pub fn used_grid_templates(&self, id: NodeId) -> Option<(String, String)> {
        let DetailedLayoutInfo::Grid(info) = &self.get(id).ok()?.detailed else {
            return None;
        };
        Some((
            Self::chrome_track_px(info.grid_template_rows(1.0)),
            Self::chrome_track_px(info.grid_template_columns(1.0)),
        ))
    }

    /// Chrome's used track list is LayoutUnit (1/64px) and at most six
    /// significant digits. `100 / 3` is `33.3281px`, `10 / 3` is `3.32812px`.
    fn chrome_track_px(raw: String) -> String {
        let mut out = String::new();
        let bytes = raw.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i].is_ascii_digit()
                || (bytes[i] == b'.' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
            {
                let start = i;
                if bytes[i] == b'.' {
                    i += 1;
                }
                while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                    i += 1;
                }
                if bytes.get(i..i + 2) == Some(b"px") {
                    let num: f64 = raw[start..i].parse().unwrap_or(0.0);
                    let units = if num >= 0.0 {
                        (num * 64.0).floor()
                    } else {
                        (num * 64.0).ceil()
                    };
                    out.push_str(&Self::chrome_sig6(units / 64.0));
                    continue;
                }
                out.push_str(&raw[start..i]);
                continue;
            }
            let ch = raw[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }

    fn chrome_sig6(q: f64) -> String {
        if q == 0.0 {
            return "0".to_string();
        }
        let neg = q.is_sign_negative();
        let abs = q.abs();
        let exp = abs.log10().floor() as i32;
        let scale = 10f64.powi(5 - exp);
        let scaled = abs * scale;
        let floor = scaled.floor();
        let frac = scaled - floor;
        let rounded = if (frac - 0.5).abs() < 1e-9 {
            if (floor as i64) % 2 == 0 {
                floor
            } else {
                floor + 1.0
            }
        } else if frac > 0.5 {
            floor + 1.0
        } else {
            floor
        };
        let val = rounded / scale;
        let decimals = (5 - exp).max(0) as usize;
        let mut text = format!("{val:.decimals$}");
        if text.contains('.') {
            text = text.trim_end_matches('0').trim_end_matches('.').to_string();
        }
        if neg { format!("-{text}") } else { text }
    }

    /// Layout relative to the parent (rounded when rounding is on).
    pub fn layout(&self, node: NodeId) -> Res<&Layout> {
        let rounding = self.rounding;
        match word_index(node) {
            Some(i) => match self.words.get(i) {
                Some(Some(w)) => Ok(if rounding {
                    &w.final_layout
                } else {
                    &w.unrounded
                }),
                _ => Err(TaffyError::InvalidInputNode(node)),
            },
            None => {
                let n = self.get(node)?;
                Ok(if rounding {
                    &n.final_layout
                } else {
                    &n.unrounded
                })
            }
        }
    }

    pub fn unrounded_layout(&self, node: NodeId) -> &Layout {
        match word_index(node) {
            Some(i) => {
                &self
                    .words
                    .get(i)
                    .and_then(|w| w.as_ref())
                    .expect("live node")
                    .unrounded
            }
            None => &self.get(node).expect("live node").unrounded,
        }
    }

    /// Cached `(top_margin, bottom_margin, margins_can_collapse_through)` from the
    /// most recent `RunMode::PerformLayout` pass (`Some((ZERO, ZERO, false))` for
    /// fixed-size word leaves).
    #[inline]
    pub fn cached_final_margins(
        &self,
        node: NodeId,
    ) -> Option<(CollapsibleMarginSet, CollapsibleMarginSet, bool)> {
        if word_index(node).is_some() {
            return Some((
                CollapsibleMarginSet::ZERO,
                CollapsibleMarginSet::ZERO,
                false,
            ));
        }
        let idx = self.get(node).ok()?.cache_idx;
        if idx == NO_CACHE {
            return None;
        }
        self.caches.get(idx as usize)?.final_layout_margins()
    }

    /// Clear the cache of `node` and of every ancestor above it that still
    /// holds one.
    pub fn mark_dirty(&mut self, node: NodeId) -> Res<()> {
        let mut cur = Some(node);
        while let Some(id) = cur {
            if word_index(id).is_some() {
                // Words are never cached: only what is above them can be stale.
                cur = self.parent(id);
                continue;
            }
            let (idx, parent) = {
                let n = self.get(id)?;
                (n.cache_idx, n.parent)
            };
            if idx == NO_CACHE {
                break;
            }
            let cache = &mut self.caches[idx as usize];
            let was_empty = cache.is_empty();
            cache.clear();
            if was_empty {
                break;
            }
            cur = parent;
        }
        Ok(())
    }

    /// Persistent-tree invalidation: walk ALL the way from `node` to the root
    /// clearing every allocated Taffy cache along the path without stopping
    /// early on `NO_CACHE` or an already-empty intermediate cache (so splicing
    /// a freshly-built child node with `NO_CACHE` still invalidates every
    /// cached ancestor above it).
    pub fn mark_dirty_node(&mut self, node: NodeId) -> Res<()> {
        let max_steps = self.nodes.len + self.words.len + 16;
        let mut steps = 0usize;
        let mut cur = Some(node);
        while let Some(id) = cur {
            steps += 1;
            if steps > max_steps {
                break;
            }
            if word_index(id).is_some() {
                cur = self.parent(id);
                continue;
            }
            let (idx, parent) = {
                let n = self.get(id)?;
                (n.cache_idx, n.parent)
            };
            if idx != NO_CACHE {
                self.caches[idx as usize].clear();
            }
            cur = parent;
        }
        Ok(())
    }

    /// Replace `parent.children[idx]` with `new_child`, updating parent links
    /// and invalidating caches along `parent -> root`. Returns the replaced
    /// old child id.
    pub fn replace_child_at(
        &mut self,
        parent: NodeId,
        idx: usize,
        new_child: NodeId,
    ) -> Res<NodeId> {
        if !self.exists(new_child) {
            return Err(TaffyError::InvalidChildNode(new_child));
        }
        let child_count = self
            .get(parent)
            .map_err(|_| TaffyError::InvalidParentNode(parent))?
            .children
            .len();
        if idx >= child_count {
            return Err(TaffyError::ChildIndexOutOfBounds {
                parent,
                child_index: idx,
                child_count,
            });
        }
        if let Some(prev_parent) = self.parent(new_child)
            && prev_parent != parent
        {
            let _ = self.remove_child(prev_parent, new_child);
        }
        let old = self.get_mut(parent)?.children[idx];
        self.get_mut(parent)?.children[idx] = new_child;
        let _ = self.set_parent(old, None);
        self.set_parent(new_child, Some(parent))?;
        self.invalidate_round_origin(new_child);
        self.mark_round_dirty(parent);
        self.mark_dirty_node(parent)?;
        Ok(old)
    }

    /// Insert `child` into `parent.children` at `idx` (clamped to `len`),
    /// invalidating caches along `parent -> root`.
    pub fn insert_child_at(&mut self, parent: NodeId, idx: usize, child: NodeId) -> Res<()> {
        if !self.exists(child) {
            return Err(TaffyError::InvalidChildNode(child));
        }
        if let Some(prev) = self.parent(child) {
            let _ = self.remove_child(prev, child);
        }
        self.set_parent(child, Some(parent))?;
        self.invalidate_round_origin(child);
        let kids = &mut self
            .get_mut(parent)
            .map_err(|_| TaffyError::InvalidParentNode(parent))?
            .children;
        kids.insert(idx.min(kids.len()), child);
        self.mark_round_dirty(parent);
        self.mark_dirty_node(parent)
    }

    /// Detach `root` from its parent (marking parent dirty) and recycle every
    /// node, word, and cache slot in `root`'s subtree.
    pub fn recycle_subtree(&mut self, root: NodeId) {
        if !self.exists(root) {
            return;
        }
        if let Some(p) = self.parent(root) {
            if let Ok(pn) = self.get_mut(p) {
                pn.children.retain(|c| *c != root);
                pn.hoisted.retain(|c| *c != root);
            }
            self.mark_round_dirty(p);
            let _ = self.mark_dirty_node(p);
        }
        self.recycle_detached_subtree(root);
    }

    pub(super) fn recycle_detached_subtree(&mut self, root: NodeId) {
        let mut stack = vec![root];
        let cap = self.nodes.len + self.words.len + 16;
        let mut steps = 0usize;
        while let Some(cur) = stack.pop() {
            steps += 1;
            if steps > cap || !self.exists(cur) {
                continue;
            }
            if !self.min_as_max.is_empty() {
                self.min_as_max.remove(&cur);
            }
            match word_index(cur) {
                Some(i) => {
                    *self.words.get_mut(i).expect("exists") = None;
                    self.free_words.push(i);
                }
                None => {
                    let slot = usize::from(cur);
                    if let Some(old) = self.nodes.get_mut(slot).and_then(Option::take) {
                        if old.cache_idx != NO_CACHE {
                            self.caches[old.cache_idx as usize].clear();
                            self.free_caches.push(old.cache_idx);
                        }
                        stack.extend(old.children);
                        self.free_nodes.push(slot);
                    }
                }
            }
        }
    }

    pub fn compute_layout_with_measure<M>(
        &mut self,
        node: NodeId,
        space: Size<AvailableSpace>,
        mut measure: M,
    ) -> Res<()>
    where
        M: FnMut(LayoutInput, NodeId, Option<&mut C>, &Style) -> LayoutOutput,
    {
        self.compute_layout_with_block_measure(node, space, move |inputs, id, ctx, style, _| {
            measure(inputs, id, ctx, style)
        })
    }

    /// Like [`Self::compute_layout_with_measure`], but a leaf laid out as an
    /// in-flow block child also receives the block formatting context it sits
    /// in, so it can ask where the floats are (`find_content_slot`).
    pub fn compute_layout_with_block_measure<M>(
        &mut self,
        node: NodeId,
        space: Size<AvailableSpace>,
        measure: M,
    ) -> Res<()>
    where
        M: FnMut(
            LayoutInput,
            NodeId,
            Option<&mut C>,
            &Style,
            Option<&mut BlockContext<'_>>,
        ) -> LayoutOutput,
    {
        if !self.exists(node) {
            return Err(TaffyError::InvalidInputNode(node));
        }
        let rounding = self.rounding;
        let mut view = View {
            tree: self,
            measure,
        };
        compute_root_layout(&mut view, node, space);
        if rounding {
            self.round_layout_incremental(node);
        }
        Ok(())
    }
}

#[path = "flow_tree_oof.rs"]
mod oof;
#[path = "flow_tree_round.rs"]
mod round;
use round::layout_bits_eq;

/// A node's style as the algorithms read it: a full node's own, or a zero-alloc
/// lightweight descriptor for a fixed-size word node backed by `FlowTree::blank`.
pub enum StyleRef<'a> {
    Full(&'a Style),
    Word {
        blank: &'a Style,
        size: Size<f32>,
        pinned: bool,
    },
}

impl StyleRef<'_> {
    #[inline(always)]
    fn s(&self) -> &Style {
        match self {
            StyleRef::Full(s) => s,
            StyleRef::Word { blank, .. } => blank,
        }
    }
}

impl CoreStyle for StyleRef<'_> {
    type CustomIdent = <Style as CoreStyle>::CustomIdent;
    #[inline(always)]
    fn box_generation_mode(&self) -> BoxGenerationMode {
        CoreStyle::box_generation_mode(self.s())
    }
    #[inline(always)]
    fn is_block(&self) -> bool {
        CoreStyle::is_block(self.s())
    }
    #[inline(always)]
    fn is_compressible_replaced(&self) -> bool {
        CoreStyle::is_compressible_replaced(self.s())
    }
    #[inline(always)]
    fn is_replaced(&self) -> bool {
        CoreStyle::is_replaced(self.s())
    }
    #[inline(always)]
    fn box_sizing(&self) -> BoxSizing {
        CoreStyle::box_sizing(self.s())
    }
    #[inline(always)]
    fn direction(&self) -> Direction {
        CoreStyle::direction(self.s())
    }
    #[inline(always)]
    fn overflow(&self) -> Point<Overflow> {
        CoreStyle::overflow(self.s())
    }
    #[inline(always)]
    fn scrollbar_width(&self) -> f32 {
        CoreStyle::scrollbar_width(self.s())
    }
    #[inline(always)]
    fn position(&self) -> Position {
        CoreStyle::position(self.s())
    }
    #[inline(always)]
    fn inset(&self) -> Rect<LengthPercentageAuto> {
        CoreStyle::inset(self.s())
    }
    #[inline(always)]
    fn is_containing_block(&self) -> ContainingBlockClaims {
        CoreStyle::is_containing_block(self.s())
    }
    #[inline(always)]
    fn size(&self) -> Size<Dimension> {
        match self {
            StyleRef::Full(s) => CoreStyle::size(s),
            StyleRef::Word { size, .. } => Size {
                width: Dimension::length(size.width),
                height: Dimension::length(size.height),
            },
        }
    }
    #[inline(always)]
    fn min_size(&self) -> Size<LengthPercentageAuto> {
        CoreStyle::min_size(self.s())
    }
    #[inline(always)]
    fn max_size(&self) -> Size<LengthPercentageAuto> {
        CoreStyle::max_size(self.s())
    }
    #[inline(always)]
    fn aspect_ratio(&self) -> Option<f32> {
        CoreStyle::aspect_ratio(self.s())
    }
    #[inline(always)]
    fn margin(&self) -> Rect<LengthPercentageAuto> {
        CoreStyle::margin(self.s())
    }
    #[inline(always)]
    fn padding(&self) -> Rect<diting_taffy::LengthPercentage> {
        CoreStyle::padding(self.s())
    }
    #[inline(always)]
    fn border(&self) -> Rect<diting_taffy::LengthPercentage> {
        CoreStyle::border(self.s())
    }
    #[inline(always)]
    fn contain(&self) -> Contain {
        CoreStyle::contain(self.s())
    }
}

impl FlexboxItemStyle for StyleRef<'_> {
    #[inline(always)]
    fn flex_basis(&self) -> Dimension {
        FlexboxItemStyle::flex_basis(self.s())
    }
    #[inline(always)]
    fn flex_grow(&self) -> f32 {
        FlexboxItemStyle::flex_grow(self.s())
    }
    #[inline(always)]
    fn flex_shrink(&self) -> f32 {
        match self {
            StyleRef::Full(s) => FlexboxItemStyle::flex_shrink(s),
            StyleRef::Word { pinned, .. } => {
                if *pinned {
                    0.0
                } else {
                    1.0
                }
            }
        }
    }
    #[inline(always)]
    fn align_self(&self) -> Option<AlignSelf> {
        FlexboxItemStyle::align_self(self.s())
    }
}

struct View<'a, C, M> {
    tree: &'a mut FlowTree<C>,
    measure: M,
}

impl<C, M> View<'_, C, M> {
    #[inline(always)]
    fn n(&self, id: NodeId) -> &Node<C> {
        self.tree
            .nodes
            .get(usize::from(id))
            .and_then(|n| n.as_ref())
            .expect("live full node")
    }
    #[inline(always)]
    fn n_mut(&mut self, id: NodeId) -> &mut Node<C> {
        self.tree
            .nodes
            .get_mut(usize::from(id))
            .and_then(|n| n.as_mut())
            .expect("live full node")
    }
    #[inline(always)]
    fn word(&self, id: NodeId) -> Option<&Word<C>> {
        self.tree.words.get(word_index(id)?)?.as_ref()
    }
    #[inline(always)]
    fn word_mut(&mut self, id: NodeId) -> Option<&mut Word<C>> {
        self.tree.words.get_mut(word_index(id)?)?.as_mut()
    }
    /// A full node's style; the default for a word (item-style traits that
    /// have no use for a word's own).
    #[inline(always)]
    fn style_or_default(&self, id: NodeId) -> &Style {
        if word_index(id).is_some() {
            &self.tree.blank
        } else {
            &self.n(id).style
        }
    }
    /// Normalize layout inputs that cannot affect `id`'s layout result so
    /// clean subtrees keep warm `Cache` hits across parent height changes
    /// (Flex-column shells, Grid tracks, OOF containing blocks) and across
    /// Grid/Flex/OOF measure vs layout passes.
    #[inline]
    fn normalize_cache_input(&self, id: NodeId, input: &LayoutInput) -> LayoutInput {
        let mut norm = *input;
        let n = self.n(id);
        let style = &n.style;
        let is_plain_block = !n.children.is_empty()
            && ((style.display == Display::Block && style.flex_wrap != FlexWrap::Wrap)
                || style.display == Display::FlowRoot);

        // `compute_block_layout` never reads `inputs.available_space.height`
        // (and never forwards it to children).
        if is_plain_block && norm.known_dimensions.height.is_none() {
            norm.available_space.height = AvailableSpace::MaxContent;
        }

        // Drop `parent_size.height` whenever `style`'s vertical sizing cannot
        // depend on it (all 4 Taffy algorithms only read `parent_size.height`
        // for `size.height`, `min_size.height`, and `max_size.height`).
        if norm.parent_size.height.is_some() {
            let min_max_independent = !style.min_size.height.into_raw().uses_percentage()
                && !style.max_size.height.into_raw().uses_percentage();
            let size_independent = !style.size.height.into_raw().uses_percentage()
                || (norm.sizing_mode == SizingMode::ContentSize
                    && norm.known_dimensions.width.is_some()
                    && norm.known_dimensions.height.is_some()
                    && norm.vertical_margins_are_collapsible == Line::FALSE);
            if min_max_independent && size_independent {
                norm.parent_size.height = None;
            }
        }

        norm
    }
}

impl<C, M> View<'_, C, M>
where
    M: FnMut(
        LayoutInput,
        NodeId,
        Option<&mut C>,
        &Style,
        Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput,
{
    fn compute(
        &mut self,
        id: NodeId,
        mut inputs: LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput {
        // A word is a fixed-size leaf: no cache, no children, no hoisting.
        if let Some(w) = self.word(id) {
            let (size, pinned) = (w.size, w.pinned);
            if inputs.run_mode == RunMode::PerformHiddenLayout {
                return compute_hidden_layout(self, id);
            }
            let style = StyleRef::Word {
                blank: &self.tree.blank,
                size,
                pinned,
            };
            return compute_leaf_layout(inputs, &style, |_, _| 0.0, |_, _| Size::ZERO);
        }
        if inputs.available_space.width == AvailableSpace::MaxContent
            && !self.tree.min_as_max.is_empty()
            && self.tree.min_as_max.contains(&id)
        {
            inputs.available_space.width = AvailableSpace::MinContent;
        }
        // An ancestor is `display:none`: lay this subtree out hidden.
        if inputs.run_mode == RunMode::PerformHiddenLayout {
            return compute_hidden_layout(self, id);
        }
        compute_cached_layout(self, id, inputs, |view, id, inputs| {
            let display = view.n(id).style.display;
            let has_children = !view.n(id).children.is_empty();
            // The inline-flow wrapper (`run_wrapper_style` with float wrap on):
            // a block-level box whose items wrap like a flex row. Beside a
            // float its lines take the free slots; elsewhere it is the flex row.
            let flow = has_children
                && display == Display::Block
                && view.n(id).style.flex_wrap == FlexWrap::Wrap;
            let mut out = match (display, has_children) {
                (Display::None, _) => compute_hidden_layout(view, id),
                (Display::Block, true) if flow => {
                    let justify = view.n(id).style.justify_content;
                    block_ctx
                        .as_deref()
                        .filter(|c| c.has_active_floats(0.0))
                        .and_then(|c| inline_flow::layout(view, id, inputs, c, justify))
                        .unwrap_or_else(|| compute_flexbox_layout(view, id, inputs))
                }
                (Display::Block, true) => compute_block_layout(view, id, inputs, block_ctx),
                (Display::FlowRoot, true) => compute_block_layout(view, id, inputs, None),
                (Display::Flex, true) => compute_flexbox_layout(view, id, inputs),
                // An empty grid still has tracks. Chrome resolves `1fr` on a
                // childless container, and `grid-template-rows: 100px` gives
                // that container a 100px height.
                (Display::Grid, _) => compute_grid_layout(view, id, inputs),
                (_, false) => {
                    let View { tree, measure } = view;
                    let n = tree
                        .nodes
                        .get_mut(usize::from(id))
                        .and_then(|n| n.as_mut())
                        .expect("live full node");
                    measure(inputs, id, n.ctx.as_mut(), &n.style, block_ctx)
                }
            };
            // Absolute / fixed boxes whose containing block is this node. Only
            // the full pass runs it: size-only passes must not write hoisted
            // layouts (a later cache hit would not rewrite them).
            if inputs.run_mode == RunMode::PerformLayout
                && (!out.oof_candidates.is_empty() || !view.n(id).hoisted.is_empty())
            {
                compute_oof_layout(view, id, &mut out);
            }
            out
        })
    }
}

pub struct ChildIter<'a>(std::slice::Iter<'a, NodeId>);
impl Iterator for ChildIter<'_> {
    type Item = NodeId;
    #[inline]
    fn next(&mut self) -> Option<NodeId> {
        self.0.next().copied()
    }
    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}
impl ExactSizeIterator for ChildIter<'_> {}
impl DoubleEndedIterator for ChildIter<'_> {
    #[inline]
    fn next_back(&mut self) -> Option<NodeId> {
        self.0.next_back().copied()
    }
}

impl<C, M> TraversePartialTree for View<'_, C, M>
where
    M: FnMut(
        LayoutInput,
        NodeId,
        Option<&mut C>,
        &Style,
        Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput,
{
    type ChildIter<'a>
        = ChildIter<'a>
    where
        Self: 'a;
    #[inline(always)]
    fn child_ids(&self, parent: NodeId) -> ChildIter<'_> {
        if word_index(parent).is_some() {
            return ChildIter([].iter());
        }
        ChildIter(self.n(parent).children.iter())
    }
    #[inline(always)]
    fn child_count(&self, parent: NodeId) -> usize {
        if word_index(parent).is_some() {
            return 0;
        }
        self.n(parent).children.len()
    }
    #[inline(always)]
    fn get_child_id(&self, parent: NodeId, index: usize) -> NodeId {
        self.n(parent).children[index]
    }
}

impl<C, M> TraverseTree for View<'_, C, M> where
    M: FnMut(
        LayoutInput,
        NodeId,
        Option<&mut C>,
        &Style,
        Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput
{
}

impl<C, M> LayoutPartialTree for View<'_, C, M>
where
    M: FnMut(
        LayoutInput,
        NodeId,
        Option<&mut C>,
        &Style,
        Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput,
{
    type CoreContainerStyle<'a>
        = StyleRef<'a>
    where
        Self: 'a;
    type CustomIdent = String;
    #[inline(always)]
    fn get_core_container_style(&self, id: NodeId) -> StyleRef<'_> {
        match self.word(id) {
            Some(w) => StyleRef::Word {
                blank: &self.tree.blank,
                size: w.size,
                pinned: w.pinned,
            },
            None => StyleRef::Full(&self.n(id).style),
        }
    }
    #[inline]
    fn set_unrounded_layout(&mut self, id: NodeId, layout: &Layout) {
        let needs_mark = match self.word_mut(id) {
            Some(w) => {
                if layout_bits_eq(&w.unrounded, layout) {
                    false
                } else {
                    w.unrounded = *layout;
                    true
                }
            }
            None => {
                let n = self.n_mut(id);
                if layout_bits_eq(&n.unrounded, layout) {
                    false
                } else {
                    n.unrounded = *layout;
                    !n.round_subtree_dirty
                }
            }
        };
        if needs_mark {
            self.tree.mark_round_dirty(id);
        }
    }
    #[inline]
    fn resolve_calc_value(&self, val: *const (), basis: f32) -> f32 {
        crate::style_map::resolve_track_expr(val, basis)
    }
    #[inline]
    fn compute_child_layout(&mut self, id: NodeId, inputs: LayoutInput) -> LayoutOutput {
        self.compute(id, inputs, None)
    }
}

impl<C, M> LayoutContainingBlock for View<'_, C, M>
where
    M: FnMut(
        LayoutInput,
        NodeId,
        Option<&mut C>,
        &Style,
        Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput,
{
    type OofItemStyle<'a>
        = &'a Style
    where
        Self: 'a;
    #[inline(always)]
    fn get_oof_item_style(&self, id: NodeId) -> &Style {
        self.style_or_default(id)
    }
    #[inline]
    fn clear_hoisted_children(&mut self, id: NodeId) {
        if word_index(id).is_none() {
            let hoisted = &mut self.n_mut(id).hoisted;
            if !hoisted.is_empty() {
                hoisted.clear();
                self.tree.mark_round_dirty(id);
            }
        }
    }
    #[inline]
    fn add_hoisted_children(&mut self, id: NodeId, hoisted: &[NodeId]) {
        if word_index(id).is_none() && !hoisted.is_empty() {
            self.n_mut(id).hoisted.extend_from_slice(hoisted);
            self.tree.mark_round_dirty(id);
        }
    }
    #[inline(always)]
    fn get_detailed_layout_info(&self, id: NodeId) -> &DetailedLayoutInfo {
        static NONE: DetailedLayoutInfo = DetailedLayoutInfo::None;
        if word_index(id).is_some() {
            &NONE
        } else {
            &self.n(id).detailed
        }
    }
}

impl<C, M> CacheTree for View<'_, C, M>
where
    M: FnMut(
        LayoutInput,
        NodeId,
        Option<&mut C>,
        &Style,
        Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput,
{
    #[inline]
    fn cache_get(&mut self, id: NodeId, input: &LayoutInput) -> Option<LayoutOutput> {
        if word_index(id).is_some() {
            return None;
        }
        let idx = self.n(id).cache_idx;
        if idx == NO_CACHE {
            return None;
        }
        let norm = self.normalize_cache_input(id, input);
        self.tree.caches[idx as usize].get(&norm)
    }
    #[inline]
    fn cache_store(&mut self, id: NodeId, input: &LayoutInput, out: LayoutOutput) {
        if word_index(id).is_none() {
            let norm = self.normalize_cache_input(id, input);
            let idx = self.n(id).cache_idx;
            if idx == NO_CACHE {
                let new_idx = if let Some(recycled) = self.tree.free_caches.pop() {
                    let c = &mut self.tree.caches[recycled as usize];
                    c.clear();
                    c.store(&norm, out);
                    recycled
                } else {
                    let i = self.tree.caches.len() as u32;
                    let mut c = Cache::new();
                    c.store(&norm, out);
                    self.tree.caches.push(c);
                    i
                };
                self.n_mut(id).cache_idx = new_idx;
            } else {
                self.tree.caches[idx as usize].store(&norm, out);
            }
        }
    }
    #[inline]
    fn cache_clear(&mut self, id: NodeId) {
        if word_index(id).is_none() {
            let idx = self.n(id).cache_idx;
            if idx != NO_CACHE {
                self.tree.caches[idx as usize].clear();
            }
        }
    }
}

impl<C, M> LayoutBlockContainer for View<'_, C, M>
where
    M: FnMut(
        LayoutInput,
        NodeId,
        Option<&mut C>,
        &Style,
        Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput,
{
    type BlockContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;
    type BlockItemStyle<'a>
        = &'a Style
    where
        Self: 'a;
    #[inline(always)]
    fn get_block_container_style(&self, id: NodeId) -> &Style {
        self.style_or_default(id)
    }
    #[inline(always)]
    fn get_block_child_style(&self, id: NodeId) -> &Style {
        self.style_or_default(id)
    }
    #[inline]
    fn compute_block_child_layout(
        &mut self,
        id: NodeId,
        inputs: LayoutInput,
        block_ctx: Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput {
        self.compute(id, inputs, block_ctx)
    }
}

impl<C, M> LayoutFlexboxContainer for View<'_, C, M>
where
    M: FnMut(
        LayoutInput,
        NodeId,
        Option<&mut C>,
        &Style,
        Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput,
{
    type FlexboxContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;
    type FlexboxItemStyle<'a>
        = StyleRef<'a>
    where
        Self: 'a;
    #[inline(always)]
    fn get_flexbox_container_style(&self, id: NodeId) -> &Style {
        self.style_or_default(id)
    }
    #[inline(always)]
    fn get_flexbox_child_style(&self, id: NodeId) -> StyleRef<'_> {
        match self.word(id) {
            Some(w) => StyleRef::Word {
                blank: &self.tree.blank,
                size: w.size,
                pinned: w.pinned,
            },
            None => StyleRef::Full(&self.n(id).style),
        }
    }
}

impl<C, M> LayoutGridContainer for View<'_, C, M>
where
    M: FnMut(
        LayoutInput,
        NodeId,
        Option<&mut C>,
        &Style,
        Option<&mut BlockContext<'_>>,
    ) -> LayoutOutput,
{
    type GridContainerStyle<'a>
        = &'a Style
    where
        Self: 'a;
    type GridItemStyle<'a>
        = &'a Style
    where
        Self: 'a;
    #[inline(always)]
    fn get_grid_container_style(&self, id: NodeId) -> &Style {
        self.style_or_default(id)
    }
    #[inline(always)]
    fn get_grid_child_style(&self, id: NodeId) -> &Style {
        self.style_or_default(id)
    }
    fn set_detailed_grid_info(&mut self, id: NodeId, info: DetailedGridInfo) {
        self.n_mut(id).detailed = DetailedLayoutInfo::Grid(Box::new(info));
    }
}
