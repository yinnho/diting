//! Mutation stamps consumed by [`crate::tree::DomTree::rule_match_sets_incremental`].
//!
//! Split out of `match_index.rs` to keep the matcher module well under the
//! layering audit's god-file cap while keeping all dirty-tracking logic in one
//! cohesive place.

use std::collections::HashSet;

use crate::tree::NodeId;

const ZONE_ANCHOR_CAP: usize = 2048;
/// Cap on per-window dirty node vectors (`roots`, `purge_roots`). Sized high
/// enough that repeated `innerHTML` churn on a single container (e.g. 100
/// iterations of TodoMVC `Adding100Items` producing ~60k ephemeral nodes) stays
/// incremental instead of forcing a full document/iframe rebuild.
const DIRTY_NODE_VEC_CAP: usize = 131_072;
/// Cap on per-window dirty string vectors (`classes`, `ids`, `attrs`).
/// Exceeding it degrades cleanly to a full rebuild (`full = true`) and drops
/// accumulated stamps so sustained DOM churn without style sync never grows
/// memory unboundedly.
const DIRTY_VEC_CAP: usize = 4096;

/// Mutations the incremental matcher needs to know about, stamped by the
/// tree at every structural change and by the `note_*` hooks at attribute,
/// state, text and live-control writes. Consumed (emptied) by the next
/// [`crate::tree::DomTree::rule_match_sets_incremental`] sync.
#[derive(Default)]
pub(crate) struct MatchDirty {
    /// Roots of inserted or re-parented subtrees: every element at and
    /// below re-probes against every rule.
    pub(crate) roots: Vec<NodeId>,
    /// Roots of detached subtrees: same treatment as `roots` — if the
    /// subtree was re-inserted elsewhere it also carries a `roots` stamp
    /// and re-probes; if it stayed detached the purge drops its hits; if
    /// the slot was freed and reused the new occupant carries its own
    /// insert stamp, so the purge never outlives its meaning.
    pub(crate) purge_roots: Vec<NodeId>,
    /// Any slot freed in this window forces a full rebuild (刀17). The hit
    /// vectors key on bare slots, so a free+reuse inside the window makes
    /// them ambiguous: the purge stamp's tagged NodeId no longer resolves
    /// (generation mismatch reads as dead — correctly), leaving the dead
    /// occupant's hits to alias the new one. Without frees, slots are
    /// stable across the window and the incremental passes stay exact.
    pub(crate) freed: bool,
    /// A child list or a text node changed somewhere: structural rules
    /// re-match inside the parent zones.
    pub(crate) structure: bool,
    /// Hover/active/focus moved: state rules re-match document-wide.
    pub(crate) state: bool,
    /// A form control's live value/checkedness changed: wild rules only.
    pub(crate) live: bool,
    /// Lowercased class tokens, ids and attribute names attribute writes
    /// changed: the rules reading them re-match inside the write zones.
    pub(crate) classes: Vec<String>,
    pub(crate) ids: Vec<String>,
    pub(crate) attrs: Vec<String>,
    /// Zone anchors for this window's mutations, bounding where a rule
    /// whose dependencies changed can have flipped (see the sync's pass 2).
    ///
    /// `elem_zones` — the elements attr writes landed on. Which slice of
    /// the tree a fired dep re-matches depends on its side in the selector
    /// (RuleDeps): subject-side deps only at the element itself, descendant
    /// deps in its subtree, sibling deps around it (the parent zone).
    ///
    /// `parent_zones` — the parents of attr-written elements, and of
    /// inserted/detached/text-edited nodes. A structurally-depending rule
    /// (sibling combinators, :nth-*, :first/last/only, :empty) can flip at
    /// the changed element's siblings and their subtrees, which the
    /// element zone cannot see.
    ///
    /// Each set is capped independently; an overflow degrades only its own
    /// rules' re-match to document-wide.
    pub(crate) elem_zones: HashSet<NodeId>,
    pub(crate) parent_zones: HashSet<NodeId>,
    pub(crate) elem_zone_full: bool,
    pub(crate) parent_zone_full: bool,
    /// Set when a mutation path the registry cannot describe ran — the
    /// next sync rebuilds from scratch.
    pub(crate) full: bool,
}

impl MatchDirty {
    fn overflow_to_full(&mut self) {
        self.full = true;
        self.roots.clear();
        self.purge_roots.clear();
        self.classes.clear();
        self.ids.clear();
        self.attrs.clear();
        self.elem_zones.clear();
        self.parent_zones.clear();
        self.elem_zone_full = true;
        self.parent_zone_full = true;
    }

    pub(crate) fn set_full(&mut self) {
        self.overflow_to_full();
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    pub(crate) fn any(&self) -> bool {
        self.full
            || self.freed
            || self.structure
            || self.state
            || self.live
            || !self.roots.is_empty()
            || !self.purge_roots.is_empty()
            || !self.classes.is_empty()
            || !self.ids.is_empty()
            || !self.attrs.is_empty()
            || !self.elem_zones.is_empty()
            || !self.parent_zones.is_empty()
            || self.elem_zone_full
            || self.parent_zone_full
    }

    pub(crate) fn note_purge(&mut self, id: NodeId) {
        if self.full {
            return;
        }
        if self.purge_roots.last() == Some(&id) {
            return;
        }
        if self.purge_roots.len() >= DIRTY_NODE_VEC_CAP {
            self.set_full();
            return;
        }
        self.purge_roots.push(id);
    }

    pub(crate) fn inserted(&mut self, root: NodeId) {
        self.structure = true;
        if self.full {
            return;
        }
        if self.roots.len() >= DIRTY_NODE_VEC_CAP {
            self.overflow_to_full();
            return;
        }
        self.roots.push(root);
    }

    pub(crate) fn detached(&mut self, root: NodeId) {
        self.structure = true;
        if self.full {
            return;
        }
        if self.purge_roots.len() >= DIRTY_NODE_VEC_CAP {
            self.overflow_to_full();
            return;
        }
        self.purge_roots.push(root);
    }

    /// Anchor the element zone at a written element and the parent zone at
    /// its parent — see [`MatchDirty::elem_zones`]. Deduplicates before
    /// checking the cap so repeated writes/inserts on one container do not
    /// overflow into a document-wide re-match.
    pub(crate) fn attr_zone(&mut self, elem: NodeId, parent: Option<NodeId>) {
        if self.full {
            return;
        }
        if !self.elem_zone_full {
            if self.elem_zones.len() < ZONE_ANCHOR_CAP {
                self.elem_zones.insert(elem);
            } else if !self.elem_zones.contains(&elem) {
                self.elem_zone_full = true;
            }
        }
        if let Some(p) = parent {
            self.parent_zone(p);
        }
    }

    /// Anchor the parent zone at `parent` (inserts, detaches, text edits).
    pub(crate) fn parent_zone(&mut self, parent: NodeId) {
        if self.full {
            return;
        }
        if !self.parent_zone_full {
            if self.parent_zones.len() < ZONE_ANCHOR_CAP {
                self.parent_zones.insert(parent);
            } else if !self.parent_zones.contains(&parent) {
                self.parent_zone_full = true;
            }
        }
    }

    /// One attribute write, old value read before it landed. A
    /// byte-identical rewrite changes nothing a selector can see.
    pub(crate) fn attr_change(&mut self, name: &str, old: Option<&str>, new: Option<&str>) {
        if self.full || old == new {
            return;
        }
        if self.attrs.len() >= DIRTY_VEC_CAP
            || self.classes.len() >= DIRTY_VEC_CAP
            || self.ids.len() >= DIRTY_VEC_CAP
        {
            self.overflow_to_full();
            return;
        }
        let lower = name.to_ascii_lowercase();
        // A qualified name (`xlink:href`) is matched by its local part.
        if let Some((_, local)) = lower.rsplit_once(':') {
            self.attrs.push(local.to_string());
        }
        match lower.as_str() {
            "class" => {
                let old_s = old.unwrap_or("").trim_ascii();
                let new_s = new.unwrap_or("").trim_ascii();
                if old_s.is_empty() {
                    self.classes
                        .extend(new_s.split_ascii_whitespace().map(str::to_ascii_lowercase));
                } else if new_s.is_empty() {
                    self.classes
                        .extend(old_s.split_ascii_whitespace().map(str::to_ascii_lowercase));
                } else if !old_s.bytes().any(|b| b.is_ascii_whitespace())
                    && !new_s.bytes().any(|b| b.is_ascii_whitespace())
                {
                    if old_s != new_s {
                        self.classes.push(old_s.to_ascii_lowercase());
                        self.classes.push(new_s.to_ascii_lowercase());
                    }
                } else {
                    let a: HashSet<&str> = old_s.split_ascii_whitespace().collect();
                    let b: HashSet<&str> = new_s.split_ascii_whitespace().collect();
                    self.classes
                        .extend(a.symmetric_difference(&b).map(|t| t.to_ascii_lowercase()));
                }
            }
            "id" => self.ids.extend(
                [old, new]
                    .into_iter()
                    .flatten()
                    .map(|v| v.to_ascii_lowercase()),
            ),
            _ => {}
        }
        self.attrs.push(lower);
        if self.attrs.len() > DIRTY_VEC_CAP
            || self.classes.len() > DIRTY_VEC_CAP
            || self.ids.len() > DIRTY_VEC_CAP
        {
            self.overflow_to_full();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dirty_vec_overflow_degrades_to_full_and_releases_vecs() {
        let mut d = MatchDirty::default();
        for i in 0..=DIRTY_NODE_VEC_CAP {
            d.inserted(NodeId::new(i as u32));
        }
        assert!(d.full);
        assert!(d.roots.is_empty());
        assert!(d.elem_zones.is_empty());

        let mut d2 = MatchDirty::default();
        for i in 0..=DIRTY_VEC_CAP {
            d2.attr_change("class", Some(&format!("a{i}")), Some(&format!("b{i}")));
        }
        assert!(d2.full);
        assert!(d2.classes.is_empty());
        assert!(d2.attrs.is_empty());

        let mut d3 = MatchDirty::default();
        assert!(!d3.any());
        d3.note_purge(NodeId::new(1));
        d3.note_purge(NodeId::new(1));
        assert_eq!(d3.purge_roots.len(), 1);
        assert!(d3.any());
        for i in 2..=(DIRTY_NODE_VEC_CAP + 2) {
            d3.note_purge(NodeId::new(i as u32));
        }
        assert!(d3.full);
        assert!(d3.purge_roots.is_empty());
        d3.clear();
        assert!(!d3.any());
    }
}
