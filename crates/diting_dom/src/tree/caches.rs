//! Persisted per-tree caches the style pipeline parks between runs: the
//! incremental selector match state (#111) and the layout crate's
//! per-element cascade memo. Split from tree.rs (god-file ratchet,
//! ARCHITECTURE.md §6 P2).

use super::{DomTree, MatchCacheBox, MatchDirty, NodeId, WithinMatchCache};

impl DomTree {
    /// Mark an element's selector matches stale without saying what
    /// changed: the next sync rebuilds. Writers that know what they changed
    /// use the scoped hooks instead (`note_attr_change` and friends).
    pub fn note_restyle(&self, _id: NodeId) {
        let mut inner = self.inner.borrow_mut();
        inner.stamp_match_dirty(|d| d.set_full());
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
    }

    /// Escape hatch for mutation paths the dirty registry cannot describe:
    /// the next incremental match sync rebuilds from scratch. No production
    /// mutation path needs it yet; the dirty-registry tests drive it.
    #[cfg(test)]
    pub(crate) fn note_match_full(&self) {
        self.inner.borrow_mut().match_dirty.full = true;
    }

    pub(crate) fn take_match_dirty(&self) -> MatchDirty {
        std::mem::take(&mut self.inner.borrow_mut().match_dirty)
    }

    /// Take the persisted match state; the caller decides whether it still
    /// fits the current rule list (see `rule_match_sets_incremental`).
    pub(crate) fn take_match_cache(&self) -> Option<MatchCacheBox> {
        self.inner.borrow_mut().match_cache.take()
    }

    pub(crate) fn set_match_cache(&self, cache: MatchCacheBox) {
        self.inner.borrow_mut().match_cache = Some(cache);
    }

    pub(crate) fn take_within_match_dirty(&self) -> MatchDirty {
        std::mem::take(&mut self.inner.borrow_mut().within_match_dirty)
    }

    pub(crate) fn take_within_match_cache(&self) -> Option<Box<WithinMatchCache>> {
        self.inner.borrow_mut().within_match_cache.take()
    }

    pub(crate) fn set_within_match_cache(&self, cache: Box<WithinMatchCache>) {
        self.inner.borrow_mut().within_match_cache = Some(cache);
    }

    #[cfg(test)]
    pub(crate) fn has_within_match_cache(&self) -> bool {
        self.inner.borrow().within_match_cache.is_some()
    }

    #[cfg(test)]
    pub(crate) fn within_match_dirty_any(&self) -> bool {
        self.inner.borrow().within_match_dirty.any()
    }

    #[cfg(test)]
    pub(crate) fn match_dirty_any(&self) -> bool {
        self.inner.borrow().match_dirty.any()
    }

    /// Hand out the persisted cascade memo — opaque here, the dom crate
    /// cannot name ComputedStyle; every entry is keyed on its full inputs,
    /// so no mutation path needs to invalidate it. The caller puts it back
    /// with [`DomTree::set_style_memo`] after the run.
    pub fn take_style_memo(&self) -> Option<Box<dyn std::any::Any>> {
        self.inner.borrow_mut().style_memo.take()
    }

    pub fn set_style_memo(&self, memo: Box<dyn std::any::Any>) {
        self.inner.borrow_mut().style_memo = Some(memo);
    }

    /// An attribute write from the ops layer (`Node::set_attribute` has no
    /// tree handle), old value read before the write: only rules reading
    /// the changed class tokens / id / attribute name re-match, inside a
    /// zone anchored at the written element's parent.
    pub fn note_attr_change(&self, id: NodeId, name: &str, old: Option<&str>, new: Option<&str>) {
        let mut inner = self.inner.borrow_mut();
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        if inner.has_any_match_cache() {
            let parent = if inner.generations.get(id.index()).copied() == Some(id.generation()) {
                inner
                    .nodes
                    .get(id.index())
                    .and_then(|n| n.as_ref())
                    .and_then(|n| n.parent)
            } else {
                None
            };
            inner.stamp_match_dirty(|d| {
                d.attr_change(name, old, new);
                d.attr_zone(id, parent);
            });
        }
    }

    /// Single-borrow null-namespace attribute write for the hot `className` /
    /// `setAttribute` path. Skips `old: Option<String>` allocation and
    /// `MatchDirty` work whenever `need_old` is false and `match_cache` is
    /// absent, updates `inline_style_count`/`stylesheet_epoch_gen` inline, and
    /// optionally returns shadow-including connectivity in the same borrow.
    pub fn set_attribute_fast(
        &self,
        id: NodeId,
        name: &str,
        value: &str,
        need_old: bool,
        check_conn: bool,
    ) -> (Option<String>, bool) {
        let mut inner = self.inner.borrow_mut();
        if inner.generations.get(id.index()).copied() != Some(id.generation()) {
            return (None, false);
        }
        let has_match_cache = inner.has_any_match_cache();
        let track_style_attr = name.eq_ignore_ascii_case("style");
        let is_id_attr = name == "id";
        let (old, parent, was_style_attr, now_style_attr, is_ss_elem) = {
            let Some(Some(node)) = inner.nodes.get_mut(id.index()) else {
                return (None, false);
            };
            let was_sa = track_style_attr && super::style_epoch::node_has_inline_style(node);
            let ss_el = super::style_epoch::is_stylesheet_element(node);
            let old = if is_id_attr {
                node.get_attribute_ns("", "id").map(str::to_string)
            } else if need_old || has_match_cache {
                node.get_attribute(name).map(str::to_string)
            } else {
                None
            };
            let parent = node.parent;
            node.set_attribute_str(name, value);
            let now_sa = track_style_attr && super::style_epoch::node_has_inline_style(node);
            (old, parent, was_sa, now_sa, ss_el)
        };
        if is_id_attr {
            super::id_index::update_id_index_inner(&mut inner, id, old.as_deref(), Some(value));
        }
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        if has_match_cache {
            inner.stamp_match_dirty(|d| {
                d.attr_change(name, old.as_deref(), Some(value));
                d.attr_zone(id, parent);
            });
        }
        let style_attr_changed = was_style_attr != now_style_attr;
        let conn = if style_attr_changed || is_ss_elem {
            let anc = super::style_epoch::ancestor_info_inner(&inner, id);
            if anc.connected {
                if !was_style_attr && now_style_attr {
                    inner.inline_style_count += 1;
                } else if was_style_attr && !now_style_attr {
                    inner.inline_style_count = inner.inline_style_count.saturating_sub(1);
                }
                if is_ss_elem {
                    inner.stylesheet_epoch_gen = inner.stylesheet_epoch_gen.wrapping_add(1);
                }
            }
            anc.connected
        } else if check_conn {
            Self::is_connected_inner(&inner, id)
        } else {
            false
        };
        (old, conn)
    }

    /// Write an attribute and stamp exactly what changed; returns the old
    /// value (the ops layer's id index wants it).
    pub fn set_attribute_noted(&self, id: NodeId, name: &str, value: &str) -> Option<String> {
        self.set_attribute_fast(id, name, value, true, false).0
    }

    /// The namespaced write: the namespace is DOM state and belongs on the
    /// stored attribute (custom-element reactions, serialization and clones
    /// all read it back), keyed by (namespace, local) like the spec's
    /// attribute list. The invalidation stamp keys off the qualified name —
    /// the matcher only reads class/id/style, which never carry a prefix.
    pub fn set_attribute_ns_noted(
        &self,
        id: NodeId,
        ns: &str,
        qualified: &str,
        value: &str,
    ) -> Option<String> {
        let local = if ns.is_empty() {
            qualified
        } else {
            qualified
                .rsplit_once(':')
                .map(|(_, l)| l)
                .unwrap_or(qualified)
        };
        let old = self
            .with_node(id, |n| n.get_attribute_ns(ns, local).map(str::to_string))
            .flatten();
        self.with_node_mut(id, |n| n.set_attribute_ns(ns, qualified, value.to_string()));
        self.note_attr_change(id, qualified, old.as_deref(), Some(value));
        old
    }

    pub fn replace_attribute_node_ns_noted(
        &self,
        id: NodeId,
        ns: &str,
        qualified: &str,
        value: &str,
    ) -> Option<String> {
        let local = if ns.is_empty() {
            qualified
        } else {
            qualified
                .rsplit_once(':')
                .map(|(_, l)| l)
                .unwrap_or(qualified)
        };
        let old = self
            .with_node(id, |n| n.get_attribute_ns(ns, local).map(str::to_string))
            .flatten();
        self.with_node_mut(id, |n| {
            n.replace_attribute_node_ns(ns, qualified, value.to_string())
        });
        self.note_attr_change(id, qualified, old.as_deref(), Some(value));
        old
    }

    /// Hover/active/focus moved (tree/state.rs): only rules using those
    /// pseudo-classes re-match, document-wide (`:focus-within`, `:hover`
    /// up the chain and every descendant-combinator subject under it).
    pub(crate) fn note_state_change(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.stamp_match_dirty(|d| d.state = true);
    }

    /// A text node's data changed in place (`:empty` on its parent).
    pub fn note_text_change(&self, id: NodeId) {
        let mut inner = self.inner.borrow_mut();
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        if inner.has_any_match_cache() {
            let parent = if inner.generations.get(id.index()).copied() == Some(id.generation()) {
                inner
                    .nodes
                    .get(id.index())
                    .and_then(|n| n.as_ref())
                    .and_then(|n| n.parent)
            } else {
                None
            };
            inner.stamp_match_dirty(|d| {
                if let Some(p) = parent {
                    d.parent_zone(p);
                }
                d.structure = true;
            });
        }
    }

    /// A form control's live value / checkedness / indeterminate state
    /// changed (`:checked`, `:indeterminate`, `:valid`/`:invalid`,
    /// `:user-valid`/`:user-invalid` and the other live-state rules).
    pub fn note_live_change(&self) {
        let mut inner = self.inner.borrow_mut();
        inner.stamp_match_dirty(|d| {
            d.live = true;
            d.state = true;
        });
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
        inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
    }
}
