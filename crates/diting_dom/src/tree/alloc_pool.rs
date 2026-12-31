//! O(1) topology-stamped parent-root cache (`ParentRootCache`).
//!
//! Turns repeated ancestor-root / `is_connected` walks under shared containers
//! (e.g. `React-Stockcharts-SVG` `<g>` groups and live `HTMLCollection` owner
//! walks) into O(1) direct-mapped cache hits, invalidated automatically by
//! bumping `LinkTopoGen` on parent/shadow link mutations.

use std::cell::Cell;

use super::{DomTreeInner, NodeId};

/// Nonzero monotonic parent/shadow-link topology counter occupying the low
/// 62 bits so `0` denotes an empty `ParentRootCache` entry and bits 62–63
/// carry `(inside_style, crossed_shadow)` for zero-TLS `ancestor_info_inner`.
const TOPO_MASK: u64 = (1u64 << 62) - 1;
const FLAG_INSIDE_STYLE: u64 = 1u64 << 62;
const FLAG_CROSSED_SHADOW: u64 = 1u64 << 63;

#[derive(Clone, Copy)]
pub(crate) struct LinkTopoGen(u64);

impl Default for LinkTopoGen {
    #[inline]
    fn default() -> Self {
        Self(1)
    }
}

impl LinkTopoGen {
    #[inline(always)]
    pub(crate) fn get(self) -> u64 {
        self.0
    }

    #[inline(always)]
    pub(crate) fn bump(&mut self, cache: &ParentRootCache) {
        let next = self.0.wrapping_add(1) & TOPO_MASK;
        if next == 0 {
            self.0 = 1;
            cache.clear();
        } else {
            self.0 = next;
        }
    }
}

/// 8-slot direct-mapped cache `(topo_and_flags, parent_id, shadow_including_root)`
/// turning repeated `is_connected`, `set_plain_attr_fast`, and
/// `ancestor_info_inner` walks under shared containers into zero-TLS O(1)
/// lookups (128 bytes total, shared across all three callers).
pub(crate) struct ParentRootCache {
    slots: [Cell<(u64, NodeId, NodeId)>; 8],
}

impl Default for ParentRootCache {
    #[inline]
    fn default() -> Self {
        Self {
            slots: [const { Cell::new((0, NodeId(0), NodeId(0))) }; 8],
        }
    }
}

impl ParentRootCache {
    #[inline]
    pub(crate) fn clear(&self) {
        for s in &self.slots {
            s.set((0, NodeId(0), NodeId(0)));
        }
    }

    #[inline(always)]
    fn slot_idx(parent: NodeId) -> usize {
        let idx = parent.index();
        (idx ^ (idx >> 3)) & 7
    }
}

/// Compute `(shadow_including_root, inside_style, crossed_shadow)` for `start`
/// (inclusive of `start` itself for `inside_style`) using `DomFastAux`'s
/// 8-slot zero-TLS `ParentRootCache`, keyed by `link_topo_gen`.
#[inline(always)]
pub(crate) fn parent_ancestor_info_cached(
    inner: &DomTreeInner,
    start: NodeId,
) -> (NodeId, bool, bool) {
    let doc = inner.document;
    if start == doc {
        return (doc, false, false);
    }
    let topo = inner.fast_aux.link_topo_gen.get();
    let slot = ParentRootCache::slot_idx(start);
    let (g, cached_p, cached_root) = inner.fast_aux.parent_root_cache.slots[slot].get();
    if (g & TOPO_MASK) == topo && cached_p == start {
        return (
            cached_root,
            (g & FLAG_INSIDE_STYLE) != 0,
            (g & FLAG_CROSSED_SHADOW) != 0,
        );
    }
    parent_ancestor_info_miss(inner, start, doc, topo, slot)
}

#[cold]
#[inline(never)]
fn parent_ancestor_info_miss(
    inner: &DomTreeInner,
    start: NodeId,
    doc: NodeId,
    topo: u64,
    slot: usize,
) -> (NodeId, bool, bool) {
    let nodes = inner.nodes.as_slice();
    let cap = nodes.len();
    let has_shadow = !inner.shadow_roots.is_empty();
    let mut cur = start;
    let mut inside_style = false;
    let mut crossed_shadow = false;
    let mut steps = 0usize;
    if !has_shadow {
        while steps <= cap {
            steps += 1;
            let idx = cur.index();
            if idx >= cap {
                break;
            }
            // SAFETY: `idx < cap == nodes.len()`.
            let Some(n) = (unsafe { nodes.get_unchecked(idx) }).as_ref() else {
                break;
            };
            if !inside_style && super::style_epoch::is_style_element(n) {
                inside_style = true;
            }
            let Some(p) = n.parent else {
                break;
            };
            cur = p;
            if cur == doc {
                break;
            }
        }
    } else {
        while steps <= cap {
            steps += 1;
            let Some(n) = nodes.get(cur.index()).and_then(Option::as_ref) else {
                break;
            };
            if !inside_style && super::style_epoch::is_style_element(n) {
                inside_style = true;
            }
            if let Some(p) = n.parent {
                cur = p;
                if cur == doc {
                    break;
                }
                continue;
            }
            if let Some(sr) = inner.shadow_roots.get(&cur) {
                crossed_shadow = true;
                cur = sr.host;
                if cur == doc {
                    break;
                }
                continue;
            }
            break;
        }
    }
    let packed = topo
        | if inside_style { FLAG_INSIDE_STYLE } else { 0 }
        | if crossed_shadow {
            FLAG_CROSSED_SHADOW
        } else {
            0
        };
    inner.fast_aux.parent_root_cache.slots[slot].set((packed, start, cur));
    (cur, inside_style, crossed_shadow)
}

/// Compute the shadow-including root of `start` using `inner.fast_aux.parent_root_cache`,
/// keyed by `inner.fast_aux.link_topo_gen`.
#[inline(always)]
pub(crate) fn root_of_parent_cached(inner: &DomTreeInner, start: NodeId) -> NodeId {
    parent_ancestor_info_cached(inner, start).0
}

/// Fast O(1)-cached shadow-including connectivity check for `DomTree::is_connected_inner`.
#[inline(always)]
pub(crate) fn is_connected_cached(inner: &DomTreeInner, node: NodeId) -> bool {
    let doc = inner.document;
    if node == doc {
        return true;
    }
    let Some(n) = inner.nodes.get(node.index()).and_then(Option::as_ref) else {
        return false;
    };
    if let Some(p) = n.parent {
        return root_of_parent_cached(inner, p) == doc;
    }
    if !inner.shadow_roots.is_empty()
        && let Some(sr) = inner.shadow_roots.get(&node)
    {
        return root_of_parent_cached(inner, sr.host) == doc;
    }
    false
}

/// Fast O(1)-cached shadow-including root of `node` (returns `node` itself when
/// detached root).
#[inline(always)]
pub(crate) fn root_of_node_cached(inner: &DomTreeInner, node: NodeId) -> NodeId {
    let doc = inner.document;
    if node == doc {
        return doc;
    }
    let Some(n) = inner.nodes.get(node.index()).and_then(Option::as_ref) else {
        return node;
    };
    if let Some(p) = n.parent {
        return root_of_parent_cached(inner, p);
    }
    if !inner.shadow_roots.is_empty()
        && let Some(sr) = inner.shadow_roots.get(&node)
    {
        return root_of_parent_cached(inner, sr.host);
    }
    node
}

#[cfg(test)]
mod tests {
    use super::super::DomTree;
    use diting_html5ever::local_name;

    #[test]
    fn parent_root_cache_tracks_attach_detach_and_shadow_moves() {
        let tree = DomTree::new();
        let doc = tree.document();
        let html = tree.new_plain_html_element(local_name!("html"), false);
        let g = tree.new_plain_html_element(local_name!("g"), false);
        let r1 = tree.new_plain_html_element(local_name!("rect"), false);
        let r2 = tree.new_plain_html_element(local_name!("rect"), false);
        tree.append_child(html, g);
        tree.append_child(g, r1);
        tree.append_child(g, r2);

        // Detached iframe-like subtree.
        assert!(!tree.is_connected(r1));
        assert!(!tree.is_connected(r2));
        assert_eq!(tree.read_view().root_of_fast(r1), html);
        assert_eq!(tree.read_view().root_of_fast(r2), html);

        // Connect html to doc -> cache invalidates immediately.
        tree.append_child(doc, html);
        assert!(tree.is_connected(r1));
        assert!(tree.is_connected(r2));
        assert_eq!(tree.read_view().root_of_fast(r1), doc);

        // Detach g -> cache invalidates immediately.
        tree.detach(g);
        assert!(!tree.is_connected(r1));
        assert!(!tree.is_connected(r2));
        assert_eq!(tree.read_view().root_of_fast(r2), g);

        // Shadow root attach/detach invalidates cache too.
        let host = tree.new_plain_html_element(local_name!("div"), false);
        tree.append_child(html, host);
        let sr = tree
            .attach_shadow_root(host, crate::ShadowRootMode::Open)
            .unwrap();
        tree.append_child(sr, g);
        assert!(tree.is_connected(r1));
        assert!(tree.is_connected(r2));
        tree.detach(host);
        assert!(!tree.is_connected(r1));
        assert!(!tree.is_connected(r2));
    }
}
