//! Which DOM text nodes (and which character ranges of them) each text leaf
//! of the solved tree carries, so range / client-rect queries can turn the
//! painted text back into per-node line fragments.
//!
//! The builders know the DOM node when they create a leaf but the leaf types
//! do not; threading an id through every constructor would touch dozens of
//! call sites, so the knowledge travels in thread-locals while one solve
//! builds, is packed into the `SolvedGeometry`, and is re-armed for the
//! collect walk that stamps it onto the paint items.

use diting_dom::tree::NodeId;
use rustc_hash::FxHashMap;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

/// (DOM text node, start char in the leaf's text, char length).
/// (text node, char index in the item's text where the node's chars begin, char
/// count). The start is signed: a line item cut from the middle of a run
/// begins after some node's first chars.
pub(crate) type Segs = Arc<[(NodeId, i32, u32)]>;
pub(crate) type SrcMap = Rc<FxHashMap<diting_taffy::tree::NodeId, Segs>>;

thread_local! {
    static PENDING: RefCell<Vec<(u32, NodeId)>> = const { RefCell::new(Vec::new()) };
    static FRAMES: Cell<u32> = const { Cell::new(0) };
    static CUR: Cell<Option<NodeId>> = const { Cell::new(None) };
    static BUILDING: RefCell<FxHashMap<diting_taffy::tree::NodeId, Segs>> = RefCell::new(FxHashMap::default());
    static ACTIVE: RefCell<Option<SrcMap>> = const { RefCell::new(None) };
}

/// A solve starts: forget the previous tree's leaves.
pub(crate) fn reset() {
    PENDING.with(|p| p.borrow_mut().clear());
    FRAMES.with(|f| f.set(0));
    CUR.with(|c| c.set(None));
    BUILDING.with(|b| b.borrow_mut().clear());
}

/// Drop and release capacity of all thread-local text-source tracking buffers
/// on the calling thread before OS memory reclamation runs.
pub(crate) fn clear_thread_caches() {
    PENDING.with(|p| {
        let mut p = p.borrow_mut();
        p.clear();
        p.shrink_to_fit();
    });
    FRAMES.with(|f| f.set(0));
    CUR.with(|c| c.set(None));
    BUILDING.with(|b| {
        let mut b = b.borrow_mut();
        b.clear();
        b.shrink_to_fit();
    });
    ACTIVE.with(|a| *a.borrow_mut() = None);
}

/// The solve finished: hand its map to the geometry.
pub(crate) fn take() -> SrcMap {
    Rc::new(BUILDING.with(|b| std::mem::take(&mut *b.borrow_mut())))
}

/// A `RunSeg::Text` for this DOM text node entered the pending run.
pub(crate) fn note_seg(frame: u32, node: NodeId) {
    PENDING.with(|p| p.borrow_mut().push((frame, node)));
}

/// A run-building context starts (runs nest: an inline element builds its own
/// run inside its parent's), so pending nodes are tagged by their context.
pub(crate) fn new_frame() -> u32 {
    FRAMES.with(|f| {
        f.set(f.get() + 1);
        f.get()
    })
}

/// The run is being flushed: take its text nodes in order.
pub(crate) fn drain_pending(frame: u32) -> Vec<NodeId> {
    if frame == 0 {
        return Vec::new();
    }
    PENDING.with(|p| {
        let mut p = p.borrow_mut();
        if p.is_empty() {
            return Vec::new();
        }
        let mine = p
            .iter()
            .filter(|(f, _)| *f == frame)
            .map(|(_, n)| *n)
            .collect();
        p.retain(|(f, _)| *f != frame);
        mine
    })
}

/// Fast zero-allocation drain for the overwhelmingly common single-segment text
/// run (runs nest strictly LIFO, so the matching entry is normally at the tail).
#[inline]
pub(crate) fn drain_pending_one(frame: u32) -> Option<NodeId> {
    if frame == 0 {
        return None;
    }
    PENDING.with(|p| {
        let mut p = p.borrow_mut();
        if p.last().is_some_and(|&(f, _)| f == frame) {
            let (_, n) = p.pop().expect("checked last");
            // Usually there was only 1 entry for this frame; clear any extras if present.
            if p.last().is_some_and(|&(f, _)| f == frame) {
                p.retain(|(f, _)| *f != frame);
            }
            return Some(n);
        }
        let pos = p.iter().position(|&(f, _)| f == frame)?;
        let (_, n) = p.remove(pos);
        if p.iter().any(|&(f, _)| f == frame) {
            p.retain(|(f, _)| *f != frame);
        }
        Some(n)
    })
}

/// The word leaves built next belong to this text node.
pub(crate) fn set_cur(node: Option<NodeId>) {
    CUR.with(|c| c.set(node));
}

pub(crate) fn cur() -> Option<NodeId> {
    CUR.with(|c| c.get())
}

pub(crate) fn register(leaf: diting_taffy::tree::NodeId, segs: Vec<(NodeId, i32, u32)>) {
    if !segs.is_empty() {
        BUILDING.with(|b| b.borrow_mut().insert(leaf, segs.into()));
    }
}

/// Zero-intermediate-`Vec` registration for a single-segment text run.
#[inline]
pub(crate) fn register_one(leaf: diting_taffy::tree::NodeId, node: NodeId, start: i32, len: u32) {
    let segs: Segs = Arc::from([(node, start, len)]);
    BUILDING.with(|b| b.borrow_mut().insert(leaf, segs));
}

/// Steal a leaf's build-time registration (used when a pre run is exploded
/// into per-hard-line leaves — the original leaf dies and its segs must ride
/// the replacements so Range/getClientRects still find the span's text).
pub(crate) fn take_building(leaf: diting_taffy::tree::NodeId) -> Option<Segs> {
    BUILDING.with(|b| b.borrow_mut().remove(&leaf))
}

/// Char ranges (start, end) in `text` of each token `tokenize` yields: words
/// advance by their length, whitespace tokens swallow the whole collapsed run.
pub(crate) fn token_ranges(text: &str, tokens: &[String]) -> Vec<(u32, u32)> {
    let chars: Vec<char> = text.chars().collect();
    let mut cur = 0usize;
    let mut out = Vec::with_capacity(tokens.len());
    for t in tokens {
        // Leading whitespace the tokenizer folded away (tokenize_ws trims).
        if !t.trim().is_empty() {
            while cur < chars.len() && chars[cur].is_whitespace() {
                cur += 1;
            }
        }
        let start = cur;
        if t.trim().is_empty() {
            while cur < chars.len() && chars[cur].is_whitespace() {
                cur += 1;
            }
        } else {
            cur = (cur + t.chars().count()).min(chars.len());
        }
        out.push((start as u32, cur as u32));
    }
    out
}

/// Arm the map for one collect walk; dropping the guard disarms it.
pub(crate) struct Armed;
pub(crate) fn arm(map: SrcMap) -> Armed {
    ACTIVE.with(|a| *a.borrow_mut() = Some(map));
    Armed
}
impl Drop for Armed {
    fn drop(&mut self) {
        ACTIVE.with(|a| *a.borrow_mut() = None);
    }
}

pub(crate) fn lookup(leaf: diting_taffy::tree::NodeId) -> Option<Segs> {
    ACTIVE.with(|a| a.borrow().as_ref().and_then(|m| m.get(&leaf).cloned()))
}

/// The part of `segs` (run coordinates) a line item covering run chars
/// `[from, to)` needs, re-based to the line's own text.
pub(crate) fn slice(segs: &Segs, from: u32, to: u32) -> Segs {
    let (from, to) = (from as i64, to as i64);
    segs.iter()
        .filter(|(_, s, l)| (*s as i64) < to && *s as i64 + *l as i64 > from)
        .map(|(n, s, l)| (*n, (*s as i64 - from) as i32, *l))
        .collect::<Vec<_>>()
        .into()
}

/// Pair a flushed run's text nodes with the char lengths of their segments.
pub(crate) fn seg_ranges(nodes: &[NodeId], lens: &[u32]) -> Vec<(NodeId, i32, u32)> {
    let mut start = 0i32;
    nodes
        .iter()
        .zip(lens.iter())
        .map(|(n, l)| {
            let r = (*n, start, *l);
            start += *l as i32;
            r
        })
        .collect()
}

// Moved out of mod.rs (god-file ratchet): inline-run edge whitespace trimming.
use super::flow_tree::FlowTree as TaffyTree;
use super::text_run::TextLeaf;

/// CSS Text §4.1.1: collapse consecutive collapsible whitespace word leaves
/// across inline element boundaries (ignoring out-of-flow absolute children),
/// retaining only the first space of each run so inline boxes own the right
/// leading/trailing collapsed space.
pub(crate) fn collapse_run_whitespace(
    taffy_tree: &mut TaffyTree<TextLeaf>,
    leaves: &mut Vec<diting_taffy::tree::NodeId>,
) {
    let mut prev_was_ws = false;
    let mut kept = Vec::with_capacity(leaves.len());
    for node in leaves.drain(..) {
        let is_abs = taffy_tree
            .style(node)
            .is_ok_and(|s| s.position == diting_taffy::style::Position::Absolute);
        if is_abs {
            kept.push(node);
            continue;
        }
        let is_ws = matches!(
            taffy_tree.get_node_context(node),
            Some(TextLeaf::Word { text, .. }) if text.trim().is_empty()
        );
        if is_ws {
            if prev_was_ws {
                let _ = taffy_tree.remove(node);
            } else {
                prev_was_ws = true;
                kept.push(node);
            }
        } else {
            prev_was_ws = false;
            kept.push(node);
        }
    }
    *leaves = kept;
}

/// CSS §16.6.1: collapsible whitespace at the edges of an inline formatting
/// context contributes no width. The pure-text path already trims edges
/// (measure_text_leaf); the mixed-run path used to keep whitespace-only word
/// leaves, and each tokenized space carried its full advance into
/// shrink-to-fit/max-content widths — newline+indent text nodes between
/// inline siblings added phantom space runs (obscura#764's +15px). Detached
/// leaves are removed from the tree, like the flatten-path cleanup.
pub(crate) fn trim_run_edge_whitespace(
    taffy_tree: &mut TaffyTree<TextLeaf>,
    leaves: &mut Vec<diting_taffy::tree::NodeId>,
) {
    let is_ws = |tree: &TaffyTree<TextLeaf>, node: diting_taffy::tree::NodeId| {
        matches!(
            tree.get_node_context(node),
            Some(TextLeaf::Word { text, .. }) if text.trim().is_empty()
        )
    };
    let is_abs = |tree: &TaffyTree<TextLeaf>, node: diting_taffy::tree::NodeId| {
        tree.style(node)
            .is_ok_and(|s| s.position == diting_taffy::style::Position::Absolute)
    };
    let mut i = 0;
    while i < leaves.len() {
        let n = leaves[i];
        if is_abs(taffy_tree, n) {
            i += 1;
            continue;
        }
        if is_ws(taffy_tree, n) {
            let _ = taffy_tree.remove(leaves.remove(i));
        } else {
            break;
        }
    }
    let mut j = leaves.len();
    while j > 0 {
        j -= 1;
        let n = leaves[j];
        if is_abs(taffy_tree, n) {
            continue;
        }
        if is_ws(taffy_tree, n) {
            let _ = taffy_tree.remove(leaves.remove(j));
        } else {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clear_thread_caches_empties_and_shrinks_buffers() {
        let f = new_frame();
        note_seg(f, NodeId(1));
        BUILDING.with(|b| {
            b.borrow_mut().insert(
                diting_taffy::tree::NodeId::from(1u64),
                Arc::from([(NodeId(1), 0, 4)]),
            );
        });
        assert!(PENDING.with(|p| !p.borrow().is_empty()));
        assert!(BUILDING.with(|b| !b.borrow().is_empty()));

        clear_thread_caches();

        assert!(PENDING.with(|p| p.borrow().is_empty() && p.borrow().capacity() == 0));
        assert!(BUILDING.with(|b| b.borrow().is_empty() && b.borrow().capacity() == 0));
        assert!(ACTIVE.with(|a| a.borrow().is_none()));
        assert_eq!(FRAMES.with(Cell::get), 0);
        assert_eq!(CUR.with(Cell::get), None);
    }
}
