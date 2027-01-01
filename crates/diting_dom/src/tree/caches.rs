//! Persisted per-tree caches the style pipeline parks between runs: the
//! incremental selector match state (#111) and the layout crate's
//! per-element cascade memo. Split from tree.rs (god-file ratchet,
//! ARCHITECTURE.md §6 P2).

use diting_html5ever::{LocalName, Namespace, QualName, local_name, ns};

use super::{
    Attribute, DIRTY_LAYOUT_DESCENDANT, DIRTY_LAYOUT_MASK, DIRTY_LAYOUT_SELF,
    DIRTY_STYLE_DESCENDANT, DIRTY_STYLE_MASK, DIRTY_STYLE_SELF, DIRTY_STYLE_SUBTREE, DomTree,
    DomTreeInner, MatchCacheBox, MatchDirty, Node, NodeData, NodeId, WithinMatchCache,
};

/// Map hot HTML and SVG null-namespace attribute names to static `LocalName`
/// atoms without touching the global `string_cache` interning lock.
#[inline]
fn static_attr_local_name(name: &str) -> LocalName {
    match name {
        "class" => local_name!("class"),
        "id" => local_name!("id"),
        "style" => local_name!("style"),
        "d" => local_name!("d"),
        "transform" => local_name!("transform"),
        "x" => local_name!("x"),
        "y" => local_name!("y"),
        "x1" => local_name!("x1"),
        "y1" => local_name!("y1"),
        "x2" => local_name!("x2"),
        "y2" => local_name!("y2"),
        "dx" => local_name!("dx"),
        "dy" => local_name!("dy"),
        "cx" => local_name!("cx"),
        "cy" => local_name!("cy"),
        "r" => local_name!("r"),
        "rx" => local_name!("rx"),
        "ry" => local_name!("ry"),
        "width" => local_name!("width"),
        "height" => local_name!("height"),
        "fill" => local_name!("fill"),
        "fill-opacity" => local_name!("fill-opacity"),
        "fill-rule" => local_name!("fill-rule"),
        "stroke" => local_name!("stroke"),
        "stroke-width" => local_name!("stroke-width"),
        "stroke-opacity" => local_name!("stroke-opacity"),
        "stroke-dasharray" => local_name!("stroke-dasharray"),
        "stroke-linecap" => local_name!("stroke-linecap"),
        "stroke-linejoin" => local_name!("stroke-linejoin"),
        "opacity" => local_name!("opacity"),
        "points" => local_name!("points"),
        "text-anchor" => local_name!("text-anchor"),
        "viewBox" => local_name!("viewBox"),
        "preserveAspectRatio" => local_name!("preserveAspectRatio"),
        "clip-path" => local_name!("clip-path"),
        "clip-rule" => local_name!("clip-rule"),
        "offset" => local_name!("offset"),
        "stop-color" => local_name!("stop-color"),
        "stop-opacity" => local_name!("stop-opacity"),
        "font-size" => local_name!("font-size"),
        "font-family" => local_name!("font-family"),
        "font-weight" => local_name!("font-weight"),
        "href" => local_name!("href"),
        "src" => local_name!("src"),
        "type" => local_name!("type"),
        "name" => local_name!("name"),
        "value" => local_name!("value"),
        "role" => local_name!("role"),
        "tabindex" => local_name!("tabindex"),
        "disabled" => local_name!("disabled"),
        "checked" => local_name!("checked"),
        "selected" => local_name!("selected"),
        "hidden" => local_name!("hidden"),
        "open" => local_name!("open"),
        "title" => local_name!("title"),
        "alt" => local_name!("alt"),
        "for" => local_name!("for"),
        "placeholder" => local_name!("placeholder"),
        "rel" => local_name!("rel"),
        "target" => local_name!("target"),
        "slot" => local_name!("slot"),
        "aria-label" => local_name!("aria-label"),
        _ => LocalName::from(name),
    }
}

#[inline]
fn attr_may_affect_intrinsic_geometry(name: &str) -> bool {
    matches!(
        name,
        "src"
            | "srcset"
            | "width"
            | "height"
            | "value"
            | "placeholder"
            | "rows"
            | "cols"
            | "size"
            | "colspan"
            | "rowspan"
            | "type"
            | "open"
            | "multiple"
            | "dir"
            | "media"
    )
}

/// True for SVG-namespace descendant elements (`<path>`, `<rect>`, `<line>`,
/// `<g>`, `<text>`, etc.) whose geometry/paint attributes are consumed directly
/// by `diting_layout::svg` rather than HTML Taffy layout (`<svg>` itself and
/// `<foreignObject>` are excluded).
#[inline]
fn is_svg_descendant_element(node: &Node) -> bool {
    node.as_element().is_some_and(|e| {
        e.ns == diting_html5ever::ns!(svg) && !matches!(e.local.as_str(), "svg" | "foreignObject")
    })
}

/// Pure SVG geometry and paint attributes NOT read directly by
/// `diting_css::cascade` (`clip-path`, `style`, `class`, `id`, `dir`, `lang`,
/// `hidden`, `open`, `popover`, `href` are intentionally excluded).
/// Any CSS rule selecting `[d]`, `[transform]`, `[width]`, etc. still fires
/// via `MatchDirty::attr_change` -> `sync_buckets_patched` -> `mark_style_dirty`.
#[inline]
fn is_svg_non_style_attr(name: &str) -> bool {
    matches!(
        name,
        "d" | "transform"
            | "points"
            | "x"
            | "y"
            | "x1"
            | "y1"
            | "x2"
            | "y2"
            | "dx"
            | "dy"
            | "cx"
            | "cy"
            | "r"
            | "rx"
            | "ry"
            | "width"
            | "height"
            | "fill"
            | "fill-opacity"
            | "fill-rule"
            | "stroke"
            | "stroke-width"
            | "stroke-opacity"
            | "stroke-dasharray"
            | "stroke-dashoffset"
            | "stroke-linecap"
            | "stroke-linejoin"
            | "stroke-miterlimit"
            | "opacity"
            | "text-anchor"
            | "dominant-baseline"
            | "alignment-baseline"
            | "offset"
            | "stop-color"
            | "stop-opacity"
            | "shape-rendering"
            | "vector-effect"
            | "rotate"
            | "pathLength"
            | "viewBox"
            | "preserveAspectRatio"
            | "gradientTransform"
            | "patternTransform"
            | "marker-start"
            | "marker-mid"
            | "marker-end"
            | "paint-order"
            | "fx"
            | "fy"
            | "fr"
    )
}

#[inline]
fn attr_dirty_flags(name: &str) -> u8 {
    let mut flags = DIRTY_STYLE_SELF;
    let mut buf = [0u8; 24];
    let lower: &str = if !name.bytes().any(|b| b.is_ascii_uppercase()) {
        name
    } else if name.len() <= buf.len() {
        for (dst, &b) in buf.iter_mut().zip(name.as_bytes()) {
            *dst = b.to_ascii_lowercase();
        }
        std::str::from_utf8(&buf[..name.len()]).unwrap_or(name)
    } else {
        return flags;
    };
    match lower {
        "style" => {
            flags |= DIRTY_LAYOUT_SELF | super::dirty_bits::MARK_SKIP_MATCH;
        }
        "src" | "srcset" | "width" | "height" | "value" | "placeholder" | "rows" | "cols"
        | "size" | "colspan" | "rowspan" | "type" | "multiple" | "media" | "hidden" | "checked"
        | "selected" | "align" | "valign" | "bgcolor" | "color" | "face" => {
            flags |= DIRTY_LAYOUT_SELF;
        }
        "cellpadding" | "cellspacing" | "border" | "rules" | "frame" | "open" | "disabled"
        | "start" | "reversed" | "dir" | "lang" | "slot" => {
            flags |= DIRTY_STYLE_SUBTREE | DIRTY_LAYOUT_SELF;
        }
        _ => {}
    }
    flags
}

/// True for ASCII-lowercase attribute names read by ANY CSS pseudo-class
/// implemented in `diting_dom::selector` (`:checked`, `:disabled`, `:enabled`,
/// `:link`, `:open`, `:popover-open`, `:dir`, `:lang`, `:read-only`,
/// `:read-write`, `:required`, `:optional`, `:placeholder-shown`, `:in-range`,
/// `:out-of-range`, `:default`, `:indeterminate`, `:muted`, `:heading(...)`,
/// `:valid`, `:invalid`, `::part`, `::slotted`, etc.).
#[inline]
fn is_pseudo_class_attr(lower: &str) -> bool {
    matches!(
        lower,
        "checked"
            | "selected"
            | "type"
            | "name"
            | "value"
            | "disabled"
            | "readonly"
            | "required"
            | "placeholder"
            | "min"
            | "max"
            | "step"
            | "pattern"
            | "minlength"
            | "maxlength"
            | "multiple"
            | "novalidate"
            | "form"
            | "contenteditable"
            | "href"
            | "open"
            | "popover"
            | "dir"
            | "lang"
            | "muted"
            | "part"
            | "exportparts"
            | "slot"
            | "headingoffset"
            | "headingreset"
            | "hidden"
            | "tabindex"
            | "is"
            | "style"
    )
}

/// Directly stamp per-node dirty bits and route `MatchDirty` to the exact
/// main-doc vs detached/iframe scope with zero temporary `MatchDirty`
/// allocation, skipping `MatchDirty` completely whenever NO rule in the
/// active `MatchCacheBox` references the written attribute.
#[inline]
#[allow(clippy::too_many_arguments)]
fn stamp_attr_dirty_direct(
    inner: &mut DomTreeInner,
    id: NodeId,
    parent: Option<NodeId>,
    conn: bool,
    name: &str,
    old: Option<&str>,
    new: Option<&str>,
    is_svg_desc: bool,
) {
    let svg_non_style = is_svg_desc && is_svg_non_style_attr(name);
    let flags = if svg_non_style {
        DIRTY_LAYOUT_SELF
    } else {
        attr_dirty_flags(name)
    };
    let cur_bits = inner.dirty_bits.get(id.index()).copied().unwrap_or(0);
    let mut prop = 0u8;
    if (flags & DIRTY_STYLE_MASK) != 0 {
        prop |= DIRTY_STYLE_DESCENDANT;
    }
    if (flags & DIRTY_LAYOUT_MASK) != 0 {
        prop |= DIRTY_LAYOUT_DESCENDANT;
    }
    let parent_ready = match parent {
        Some(p) => (inner.dirty_bits.get(p.index()).copied().unwrap_or(0) & prop) == prop,
        None => inner.shadow_roots.is_empty() || !inner.shadow_roots.contains_key(&id),
    };
    if (cur_bits & flags) != flags || !parent_ready {
        super::dirty_bits::mark_dirty_inner(inner, id, flags);
    }
    if !svg_non_style
        && name.len() == 4
        && !inner.shadow_roots_by_host.is_empty()
        && name.eq_ignore_ascii_case("slot")
        && let Some(p) = parent
        && inner.shadow_roots_by_host.contains_key(&p)
    {
        super::dirty_bits::mark_dirty_inner(inner, p, DIRTY_STYLE_SELF | DIRTY_LAYOUT_SELF);
    }
    let has_main = conn && inner.match_cache.is_some();
    let has_within = if conn {
        inner
            .within_match_cache
            .as_ref()
            .is_some_and(|w| !w.root_is_detached)
    } else {
        inner.within_match_cache.is_some()
    };
    if !has_main && !has_within {
        return;
    }
    let mut has_upper = false;
    let mut has_colon = false;
    for &b in name.as_bytes() {
        if b.is_ascii_uppercase() {
            has_upper = true;
        } else if b == b':' {
            has_colon = true;
        }
    }
    let is_ascii_lower = !has_upper;
    let mut lower_buf = [0u8; 32];
    let plain_lower: Option<&str> = if has_colon {
        None
    } else if is_ascii_lower {
        (svg_non_style || (name != "class" && name != "id")).then_some(name)
    } else if name.len() <= lower_buf.len() {
        for (dst, &b) in lower_buf.iter_mut().zip(name.as_bytes()) {
            *dst = b.to_ascii_lowercase();
        }
        std::str::from_utf8(&lower_buf[..name.len()])
            .ok()
            .filter(|&s| svg_non_style || (s != "class" && s != "id"))
    } else {
        None
    };
    let (stamp_main, stamp_within) = if let Some(lower) = plain_lower {
        let is_pseudo = !svg_non_style && is_pseudo_class_attr(lower);
        let sm = has_main
            && inner
                .match_cache
                .as_ref()
                .is_some_and(|mc| mc.tracks_plain_attr(lower, is_pseudo));
        let sw = has_within
            && inner
                .within_match_cache
                .as_ref()
                .is_some_and(|w| w.cache.tracks_plain_attr(lower, is_pseudo));
        (sm, sw)
    } else {
        (has_main, has_within)
    };
    if !stamp_main && !stamp_within {
        return;
    }
    let can_dedup_attr = old != new && plain_lower.is_some();
    let stamp_one = |d: &mut MatchDirty| {
        if d.full {
            return;
        }
        if can_dedup_attr {
            let already = if is_ascii_lower {
                d.attrs.iter().rev().any(|a| a.as_str() == name)
            } else {
                d.attrs.iter().rev().any(|a| a.eq_ignore_ascii_case(name))
            };
            if !already {
                d.attr_change(name, old, new);
            }
        } else {
            d.attr_change(name, old, new);
        }
        d.attr_zone(id, parent);
    };
    if stamp_main {
        stamp_one(&mut inner.match_dirty);
    }
    if stamp_within {
        stamp_one(&mut inner.within_match_dirty);
    }
}

impl DomTree {
    /// Mark an element's selector matches stale without saying what
    /// changed: the next sync rebuilds. Writers that know what they changed
    /// use the scoped hooks instead (`note_attr_change` and friends).
    pub fn note_restyle(&self, id: NodeId) {
        let mut inner = self.inner.borrow_mut();
        inner.stamp_match_dirty(|d| d.set_full());
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        if !Self::is_connected_inner(&inner, id) {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            inner.within_stylesheet_epoch_gen = inner.within_stylesheet_epoch_gen.wrapping_add(1);
        }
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
        let mut inner = self.inner.borrow_mut();
        inner.within_match_cache = Some(cache);
        inner.fast_aux.within_cache_gen = inner.fast_aux.within_cache_gen.wrapping_add(1);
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
        super::id_index::maybe_invalidate_exact_attr_on_attr_write(&mut inner, name);
        if name.eq_ignore_ascii_case("id") {
            inner.within_id_struct_gen = inner.within_id_struct_gen.wrapping_add(1);
        }
        let is_live = inner.generations.get(id.index()).copied() == Some(id.generation());
        let (parent, is_ss_elem, is_svg_desc) = if is_live {
            inner
                .nodes
                .get(id.index())
                .and_then(|n| n.as_ref())
                .map(|n| {
                    (
                        n.parent,
                        super::style_epoch::is_stylesheet_element(n),
                        is_svg_descendant_element(n),
                    )
                })
                .unwrap_or((None, false, false))
        } else {
            (None, false, false)
        };
        let has_match_cache = inner.has_any_match_cache();
        let need_conn =
            has_match_cache || !inner.subdoc_roots.is_empty() || inner.within_match_cache.is_some();
        let conn = if need_conn {
            Self::is_connected_inner(&inner, id)
        } else {
            false
        };
        if !conn {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            if !is_svg_desc && attr_may_affect_intrinsic_geometry(name) {
                inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            }
            if is_ss_elem {
                inner.within_stylesheet_epoch_gen =
                    inner.within_stylesheet_epoch_gen.wrapping_add(1);
            }
        }
        if has_match_cache {
            stamp_attr_dirty_direct(&mut inner, id, parent, conn, name, old, new, is_svg_desc);
        }
    }

    /// Single-borrow null-namespace attribute write for the hot `className` /
    /// `setAttribute` path. Skips `old: Option<String>` allocation and
    /// `MatchDirty` work whenever `need_old` is false and `match_cache` is
    /// absent, skips all invalidation on byte-identical rewrites, updates
    /// `inline_style_count`/`stylesheet_epoch_gen` inline, and optionally
    /// returns shadow-including connectivity in the same borrow.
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
        let has_real_match_cache =
            inner.match_cache.is_some() || inner.within_match_cache.is_some();
        let is_id_attr = name == "id";
        let need_old_for_match = has_real_match_cache
            && (name == "class"
                || is_id_attr
                || name.eq_ignore_ascii_case("class")
                || name.eq_ignore_ascii_case("id"));
        let is_named_item_attr = name == "name" || is_id_attr;
        let (unchanged, old, parent, added_inline_style, is_ss_elem, is_svg_desc, named_item_state) = {
            let d = &mut *inner;
            let Some(Some(node)) = d.nodes.get_mut(id.index()) else {
                return (None, false);
            };
            let parent = node.parent;
            let NodeData::Element {
                name: el_name,
                attrs,
                ..
            } = &mut node.data
            else {
                return (None, false);
            };
            // Single pass over `attrs`: find existing qualified-name match and
            // (only for `id`) any null-namespace `id` attribute simultaneously.
            let mut found_idx: Option<usize> = None;
            let mut null_id_idx: Option<usize> = None;
            for (i, a) in attrs.iter().enumerate() {
                if found_idx.is_none() && a.qualified_name_eq(name) {
                    found_idx = Some(i);
                    if !is_id_attr || (a.name.ns.is_empty() && a.name.local == local_name!("id")) {
                        if is_id_attr {
                            null_id_idx = Some(i);
                        }
                        break;
                    }
                }
                if is_id_attr
                    && null_id_idx.is_none()
                    && a.name.ns.is_empty()
                    && a.name.local == local_name!("id")
                {
                    null_id_idx = Some(i);
                    if found_idx.is_some() {
                        break;
                    }
                }
            }
            if let Some(idx) = found_idx
                && attrs[idx].value == value
            {
                let old_ret = if is_id_attr {
                    null_id_idx.map(|i| attrs[i].value.clone())
                } else if need_old {
                    Some(value.to_string())
                } else {
                    None
                };
                (true, old_ret, parent, false, false, false, None)
            } else {
                let el_local = el_name.local.as_str();
                let ss_el =
                    el_local.eq_ignore_ascii_case("style") || el_local.eq_ignore_ascii_case("link");
                let svg_desc =
                    el_name.ns == ns!(svg) && !matches!(el_local, "svg" | "foreignObject");
                let old = if is_id_attr {
                    null_id_idx.map(|i| attrs[i].value.clone())
                } else if need_old || need_old_for_match {
                    found_idx.map(|i| attrs[i].value.clone())
                } else {
                    None
                };
                let added_style = if let Some(idx) = found_idx {
                    attrs[idx].value.clear();
                    attrs[idx].value.push_str(value);
                    false
                } else {
                    attrs.push(Attribute {
                        name: QualName::new(
                            None,
                            Namespace::default(),
                            static_attr_local_name(name),
                        ),
                        value: value.to_string(),
                    });
                    name == "style"
                };
                let named_st = is_named_item_attr
                    .then(|| super::id_index::is_named_doc_item_candidate(el_name, attrs));
                (false, old, parent, added_style, ss_el, svg_desc, named_st)
            }
        };
        let check_conn_fast = |inner: &DomTreeInner| -> bool {
            match parent {
                Some(p) => Self::is_connected_inner(inner, p),
                None => {
                    if id == inner.document {
                        true
                    } else if inner.shadow_roots.is_empty() {
                        false
                    } else {
                        inner
                            .shadow_roots
                            .get(&id)
                            .is_some_and(|sr| Self::is_connected_inner(inner, sr.host))
                    }
                }
            }
        };
        if unchanged {
            let conn = if check_conn {
                check_conn_fast(&inner)
            } else {
                false
            };
            return (old, conn);
        }
        if let Some(rev) = inner.attr_revs.get_mut(id.index()) {
            *rev = rev.wrapping_add(1);
        }
        if is_id_attr {
            super::id_index::update_id_index_inner(&mut inner, id, old.as_deref(), Some(value));
        }
        if let Some(is_cand) = named_item_state {
            if is_cand {
                inner.named_doc_item_nodes.insert(id);
            } else if !inner.named_doc_item_nodes.is_empty() {
                inner.named_doc_item_nodes.remove(&id);
            }
        }
        super::id_index::maybe_invalidate_exact_attr_on_attr_write(&mut inner, name);
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        let need_within_check =
            !inner.subdoc_roots.is_empty() || inner.within_match_cache.is_some();
        let conn = if added_inline_style || is_ss_elem {
            let connected = check_conn_fast(&inner);
            if connected {
                if added_inline_style {
                    inner.inline_style_count += 1;
                }
                if is_ss_elem {
                    inner.stylesheet_epoch_gen = inner.stylesheet_epoch_gen.wrapping_add(1);
                }
            } else {
                inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                if !is_svg_desc && attr_may_affect_intrinsic_geometry(name) {
                    inner.within_structure_epoch_gen =
                        inner.within_structure_epoch_gen.wrapping_add(1);
                }
                if is_ss_elem {
                    inner.within_stylesheet_epoch_gen =
                        inner.within_stylesheet_epoch_gen.wrapping_add(1);
                }
            }
            connected
        } else if check_conn || need_within_check || has_match_cache {
            let c = check_conn_fast(&inner);
            if !c {
                inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                if !is_svg_desc && attr_may_affect_intrinsic_geometry(name) {
                    inner.within_structure_epoch_gen =
                        inner.within_structure_epoch_gen.wrapping_add(1);
                }
            }
            c
        } else {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            if !is_svg_desc && attr_may_affect_intrinsic_geometry(name) {
                inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            }
            false
        };
        if has_match_cache {
            // For non-class/id attrs where `old` wasn't allocated, `unchanged == false`
            // already guarantees `old != Some(value)`.
            let old_for_dirty = if need_old_for_match || is_id_attr || need_old {
                old.as_deref()
            } else {
                None
            };
            stamp_attr_dirty_direct(
                &mut inner,
                id,
                parent,
                conn,
                name,
                old_for_dirty,
                Some(value),
                is_svg_desc,
            );
        }
        (old, conn)
    }

    /// Single-borrow fast writer for plain null-namespace attributes (neither
    /// `id`/`name`/`slot`/`href`/`rel`/`style`, nor needing `old` for MO/CE).
    /// Fuses unchanged-value detection, `existed` check, ancestor `root_info`
    /// walk (only when `need_root_info_if_new && !existed`), in-place mutation,
    /// and `stamp_attr_dirty_direct` into ONE `DomTree` borrow.
    ///
    /// Returns `(changed, existed, mutated, connected, root_info, dom_realms)`.
    /// `dom_realms` carries `(node_dom_rid, root_dom_rid)` when
    /// `need_root_info_if_new && !existed` so callers skip a second `DomTree`
    /// read borrow in `same_realm_as_root_iso`.
    /// When `mutate_if_connected` is `false` and the element is connected to
    /// the main document with a changed value, returns `mutated = false` so the
    /// caller can invoke pre-mutation layout-observer triage before writing.
    #[allow(clippy::type_complexity)]
    pub fn set_plain_attr_fast(
        &self,
        id: NodeId,
        name: &str,
        value: &str,
        check_conn: bool,
        need_root_info_if_new: bool,
        mutate_if_connected: bool,
    ) -> (bool, bool, bool, bool, Option<i32>, (u32, u32)) {
        let mut inner = self.inner.borrow_mut();
        if inner.generations.get(id.index()).copied() != Some(id.generation()) {
            return (false, true, false, false, None, (0, 0));
        }
        let (found_idx, parent, is_ss_elem, is_svg_desc) = {
            let Some(Some(node)) = inner.nodes.get(id.index()) else {
                return (false, true, false, false, None, (0, 0));
            };
            let NodeData::Element {
                name: el_name,
                attrs,
                ..
            } = &node.data
            else {
                return (false, true, false, false, None, (0, 0));
            };
            let found_idx = if !name.as_bytes().contains(&b':') {
                attrs.iter().position(|a| {
                    a.name.local.as_str() == name
                        && a.name.prefix.as_deref().is_none_or(str::is_empty)
                })
            } else {
                attrs.iter().position(|a| a.qualified_name_eq(name))
            };
            if let Some(idx) = found_idx
                && attrs[idx].value == value
            {
                return (false, true, false, false, None, (0, 0));
            }
            let el_local = el_name.local.as_str();
            let ss_el = el_name.local == local_name!("style")
                || el_name.local == local_name!("link")
                || (el_local.len() == 5
                    && (el_local.as_bytes()[0] | 0x20) == b's'
                    && el_local.eq_ignore_ascii_case("style"))
                || (el_local.len() == 4
                    && (el_local.as_bytes()[0] | 0x20) == b'l'
                    && el_local.eq_ignore_ascii_case("link"));
            let svg_desc = el_name.ns == ns!(svg)
                && el_name.local != local_name!("svg")
                && el_local != "foreignObject";
            (found_idx, node.parent, ss_el, svg_desc)
        };
        let existed = found_idx.is_some();
        let has_match_cache = inner.has_any_match_cache();
        let need_within_check =
            !inner.subdoc_roots.is_empty() || inner.within_match_cache.is_some();
        let need_root_info = need_root_info_if_new && !existed;
        let need_conn = check_conn
            || !mutate_if_connected
            || is_ss_elem
            || need_within_check
            || has_match_cache;
        // O(1) topology-cached parent-root lookup computing `conn`, `root_info`,
        // and `(node_dom_rid, root_dom_rid)` in one borrow (avoids walking 10+
        // SVG/iframe ancestors or re-borrowing `DomTree` on `setAttribute`).
        let (conn, root_info, dom_realms) = if need_conn || need_root_info {
            let doc = inner.document;
            let cur = match parent {
                Some(p) => super::alloc_pool::root_of_parent_cached(&inner, p),
                None if !inner.shadow_roots.is_empty() => {
                    inner.shadow_roots.get(&id).map_or(id, |sr| {
                        super::alloc_pool::root_of_parent_cached(&inner, sr.host)
                    })
                }
                None => id,
            };
            let c = cur == doc;
            if need_root_info {
                let ri = if c {
                    Some(0)
                } else {
                    (cur != id).then_some(cur.raw() as i32)
                };
                let root_def = inner.fast_aux.root_default_realm_fast(cur);
                let node_rid = inner
                    .fast_aux
                    .get_node_override_slot(id.index())
                    .unwrap_or(root_def);
                let root_rid = if c {
                    0
                } else {
                    inner
                        .fast_aux
                        .get_node_override_slot(cur.index())
                        .unwrap_or(root_def)
                };
                (c, ri, (node_rid, root_rid))
            } else {
                (c, None, (0, 0))
            }
        } else {
            (false, None, (0, 0))
        };
        if conn && !mutate_if_connected {
            return (true, existed, false, true, root_info, dom_realms);
        }
        let has_real_match_cache =
            inner.match_cache.is_some() || inner.within_match_cache.is_some();
        let need_old_for_match = has_real_match_cache
            && (name == "class"
                || (name.len() == 5
                    && (name.as_bytes()[0] | 0x20) == b'c'
                    && name.eq_ignore_ascii_case("class")));
        let old_for_class = {
            let d = &mut *inner;
            let Some(Some(node)) = d.nodes.get_mut(id.index()) else {
                return (false, existed, false, conn, root_info, dom_realms);
            };
            let NodeData::Element { attrs, .. } = &mut node.data else {
                return (false, existed, false, conn, root_info, dom_realms);
            };
            let old = if need_old_for_match {
                found_idx.map(|i| attrs[i].value.clone())
            } else {
                None
            };
            if let Some(idx) = found_idx {
                attrs[idx].value.clear();
                attrs[idx].value.push_str(value);
            } else {
                attrs.push(Attribute {
                    name: QualName::new(None, Namespace::default(), static_attr_local_name(name)),
                    value: value.to_string(),
                });
            }
            old
        };
        if let Some(rev) = inner.attr_revs.get_mut(id.index()) {
            *rev = rev.wrapping_add(1);
        }
        super::id_index::maybe_invalidate_exact_attr_on_attr_write(&mut inner, name);
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        if !conn {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            if !is_svg_desc && attr_may_affect_intrinsic_geometry(name) {
                inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            }
            if is_ss_elem {
                inner.within_stylesheet_epoch_gen =
                    inner.within_stylesheet_epoch_gen.wrapping_add(1);
            }
        } else if is_ss_elem {
            inner.stylesheet_epoch_gen = inner.stylesheet_epoch_gen.wrapping_add(1);
        }
        if has_match_cache {
            let old_for_dirty = if need_old_for_match {
                old_for_class.as_deref()
            } else {
                None
            };
            stamp_attr_dirty_direct(
                &mut inner,
                id,
                parent,
                conn,
                name,
                old_for_dirty,
                Some(value),
                is_svg_desc,
            );
        }
        (true, existed, true, conn, root_info, dom_realms)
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

    /// Hover/active/focus/target moved (tree/state.rs): only rules using those
    /// pseudo-classes re-match (`:focus-within`, `:hover`, `:target`) in the
    /// affected scope(s).
    pub(crate) fn note_state_change_scoped(&self, affects_main: bool, affects_within: bool) {
        let mut inner = self.inner.borrow_mut();
        if affects_main && inner.match_cache.is_some() {
            inner.match_dirty.state = true;
        }
        if affects_within && inner.within_match_cache.is_some() {
            inner.within_match_dirty.state = true;
        }
    }

    /// A text node's data changed in place (`:empty` on its parent).
    pub fn note_text_change(&self, id: NodeId) {
        let mut inner = self.inner.borrow_mut();
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        let anc = super::style_epoch::ancestor_info_inner(&inner, id);
        if !anc.connected {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            if anc.inside_style {
                inner.within_stylesheet_epoch_gen =
                    inner.within_stylesheet_epoch_gen.wrapping_add(1);
            }
        }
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
        inner.bump_main_layout_epoch();
        inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
        inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
    }

    /// Scoped variant of [`Self::note_live_change`] for a known form-control
    /// target `id`: routes selector invalidation strictly to `id`'s document
    /// scope and stamps only `id` (never `<html>` / `DIRTY_STYLE_SUBTREE`) so
    /// sibling `:checked ~ ...` rules re-match incrementally without forcing a
    /// full-tree style walk or root layout invalidation.
    pub fn note_live_change_for(&self, id: NodeId) {
        let mut inner = self.inner.borrow_mut();
        let conn = Self::is_connected_inner(&inner, id);
        let is_scoped_leaf_input = inner.generations.get(id.index()).copied()
            == Some(id.generation())
            && inner
                .nodes
                .get(id.index())
                .and_then(Option::as_ref)
                .is_some_and(|n| {
                    n.first_child.is_none()
                        && match &n.data {
                            NodeData::Element { name, attrs, .. } => {
                                &*name.local == "input"
                                    && *name.ns == diting_html5ever::ns!(html)
                                    && !attrs.iter().any(|a| {
                                        a.name.ns.is_empty()
                                            && &*a.name.local == "type"
                                            && a.value.eq_ignore_ascii_case("radio")
                                    })
                            }
                            _ => false,
                        }
                });
        super::dirty_bits::stamp_match_dirty_scoped(&mut inner, conn, |d| {
            if is_scoped_leaf_input {
                d.note_live_node(id);
            } else {
                d.live = true;
                d.state = true;
            }
        });
        super::dirty_bits::mark_dirty_inner(
            &mut inner,
            id,
            super::DIRTY_STYLE_SELF | super::DIRTY_LAYOUT_SELF,
        );
        inner.mutate_gen = inner.mutate_gen.wrapping_add(1);
        inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
        if conn {
            inner.bump_main_layout_epoch();
        } else {
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_html;
    use crate::tree::DIRTY_ALL_MASK;

    #[test]
    fn unchanged_set_attribute_fast_skips_invalidation_but_returns_old() {
        let tree = parse_html("<html><body><div id='a' data-k='v1'></div></body></html>");
        let div = tree.get_element_by_id("a").unwrap();
        let rules = ["[data-k='v2']"];
        let _ = tree.rule_match_sets_incremental(&rules, 1);
        tree.clear_dirty_subtree(tree.document(), DIRTY_ALL_MASK);

        let m0 = tree.mutation_epoch();
        let (old, _) = tree.set_attribute_fast(div, "data-k", "v1", true, false);
        assert_eq!(old.as_deref(), Some("v1"));
        assert_eq!(
            tree.mutation_epoch(),
            m0,
            "identical write must not bump mutation_epoch"
        );
        assert!(
            !tree.match_dirty_any(),
            "identical write must not dirty match cache"
        );
        assert_eq!(
            tree.dirty_bits(div),
            0,
            "identical write must not set dirty bits"
        );

        // Changing value MUST invalidate cleanly.
        let (old2, _) = tree.set_attribute_fast(div, "data-k", "v2", false, false);
        assert_eq!(old2, None);
        assert!(tree.mutation_epoch() > m0);
        assert!(tree.match_dirty_any());
        assert_ne!(tree.dirty_bits(div) & DIRTY_STYLE_SELF, 0);
    }

    #[test]
    fn svg_descendant_geom_attrs_stay_incremental_without_style_dirty_or_vec_overflow() {
        let tree = parse_html(
            "<html><body><svg id='s' width='400' height='200'>\
             <g id='g'><path id='p' d='M0 0'/><rect id='r' x='0' y='0' width='10' height='10'/></g>\
             </svg></body></html>",
        );
        let svg = tree.get_element_by_id("s").unwrap();
        let path = tree.get_element_by_id("p").unwrap();
        let rect = tree.get_element_by_id("r").unwrap();
        let rules = ["[d='M9 9']", "svg[width='500']"];
        let _ = tree.rule_match_sets_incremental(&rules, 1);
        tree.enable_dirty_tracking();
        tree.clear_dirty_subtree(tree.document(), DIRTY_ALL_MASK);

        // 5,000 SVG geometry writes must NOT overflow MatchDirty::attrs to `full`
        // and must stamp DIRTY_LAYOUT_SELF (for repaint) WITHOUT DIRTY_STYLE_SELF.
        for i in 0..5_000 {
            let d = format!("M0 {i}");
            let _ = tree.set_attribute_fast(path, "d", &d, false, false);
            let w = format!("{}", 10 + (i % 50));
            let _ = tree.set_attribute_fast(rect, "width", &w, false, false);
        }
        assert_eq!(tree.dirty_bits(path), DIRTY_LAYOUT_SELF);
        assert_eq!(tree.dirty_bits(rect), DIRTY_LAYOUT_SELF);
        assert_ne!(tree.dirty_bits(svg) & DIRTY_LAYOUT_DESCENDANT, 0);
        assert_eq!(tree.dirty_bits(svg) & DIRTY_STYLE_MASK, 0);
        assert!(
            !tree.inner.borrow().match_dirty.full,
            "deduped attrs must not overflow to full"
        );

        // A CSS selector targeting `[d='M9 9']` STILL matches via MatchDirty.
        let _ = tree.set_attribute_fast(path, "d", "M9 9", false, false);
        let sets = tree.rule_match_sets_incremental(&rules, 1);
        assert!(
            sets.hits
                .get(&0)
                .is_some_and(|h| h.iter().any(|&(s, _)| s == path.index()))
        );

        // Mutating `<svg width>` itself STILL marks `<svg>` layout+style dirty!
        let _ = tree.set_attribute_fast(svg, "width", "500", false, false);
        assert_ne!(tree.dirty_bits(svg) & DIRTY_LAYOUT_SELF, 0);
        assert_ne!(tree.dirty_bits(svg) & DIRTY_STYLE_SELF, 0);
    }

    #[test]
    fn untracked_svg_attrs_skip_match_dirty_while_tracked_and_pseudo_attrs_still_stamp() {
        let tree = parse_html(
            "<html><body><svg width='400' height='200'>\
             <g><path id='p' d='M0 0'/><rect id='r' x='0' y='0' width='10' height='10'/></g>\
             </svg><button id='b'>ok</button><div id='h'><span id='s'></span></div></body></html>",
        );
        let path = tree.get_element_by_id("p").unwrap();
        let rect = tree.get_element_by_id("r").unwrap();
        let btn = tree.get_element_by_id("b").unwrap();
        let span = tree.get_element_by_id("s").unwrap();
        // Stylesheet uses `:disabled` (wild rule), `[data-hot='1']`, and `:has([data-flag])`,
        // but does NOT reference `[d]`, `[x]`, `[width]`, or `[transform]`.
        let rules = ["button:disabled", "[data-hot='1']", "div:has([data-flag])"];
        let _ = tree.rule_match_sets_incremental(&rules, 1);
        assert!(!tree.match_dirty_any());

        // Untracked SVG geometry attrs must NOT dirty match_dirty at all!
        let _ = tree.set_attribute_fast(path, "d", "M1 2 L3 4", false, false);
        let _ = tree.set_attribute_fast(rect, "x", "42", false, false);
        let _ = tree.set_attribute_fast(rect, "width", "99", false, false);
        let _ = tree.set_attribute_fast(rect, "transform", "translate(5,6)", false, false);
        assert!(
            !tree.match_dirty_any(),
            "untracked SVG attrs must skip MatchDirty stamping"
        );

        // Pseudo-class attribute (`disabled`) MUST still stamp when wild rules exist.
        let _ = tree.set_attribute_fast(btn, "disabled", "", false, false);
        assert!(tree.match_dirty_any());
        let sets1 = tree.rule_match_sets_incremental(&rules, 1);
        assert!(
            sets1
                .hits
                .get(&0)
                .is_some_and(|h| h.iter().any(|&(s, _)| s == btn.index()))
        );

        // Explicitly referenced `[data-hot]` MUST still stamp.
        let _ = tree.set_attribute_fast(rect, "data-hot", "1", false, false);
        assert!(tree.match_dirty_any());
        let sets2 = tree.rule_match_sets_incremental(&rules, 1);
        assert!(
            sets2
                .hits
                .get(&1)
                .is_some_and(|h| h.iter().any(|&(s, _)| s == rect.index()))
        );

        // `:has([data-flag])` tracks `data-flag` in dep_attr_desc -> MUST still stamp.
        let _ = tree.set_attribute_fast(span, "data-flag", "yes", false, false);
        assert!(tree.match_dirty_any());
        let sets3 = tree.rule_match_sets_incremental(&rules, 1);
        let host = tree.get_element_by_id("h").unwrap();
        assert!(
            sets3
                .hits
                .get(&2)
                .is_some_and(|h| h.iter().any(|&(s, _)| s == host.index()))
        );
    }

    #[test]
    fn single_pass_set_attribute_fast_handles_inline_style_and_repeated_dirty_writes() {
        let tree = parse_html("<html><body><div id='d'></div></body></html>");
        let div = tree.get_element_by_id("d").unwrap();
        let doc = tree.document();
        tree.enable_dirty_tracking();
        tree.clear_dirty_subtree(doc, DIRTY_ALL_MASK);

        let before_inline = tree.inline_style_count();
        let _ = tree.set_attribute_fast(div, "style", "color:red", false, true);
        assert_eq!(tree.inline_style_count(), before_inline + 1);
        assert_ne!(tree.dirty_bits(div) & DIRTY_LAYOUT_SELF, 0);
        assert_ne!(tree.dirty_bits(doc) & DIRTY_LAYOUT_DESCENDANT, 0);

        // Updating an existing style attribute must not double-count inline_style_count.
        let _ = tree.set_attribute_fast(div, "style", "color:blue", false, true);
        assert_eq!(tree.inline_style_count(), before_inline + 1);
        assert_eq!(
            tree.with_node(div, |n| n.get_attribute("style").map(str::to_string))
                .flatten()
                .as_deref(),
            Some("color:blue")
        );
    }

    #[test]
    fn wave17d_dom_hot_loops_parity_pop_n_tracks_plain_attr_and_cached_id_filter() {
        // 1. FreeSlotBitmap::pop_n_with: full-word (64 consecutive), partial-word, and mixed patterns.
        let mut bm = crate::tree::free_bitmap::FreeSlotBitmap::default();
        let mut expected = Vec::new();
        for s in 0..160u32 {
            bm.push(s);
            expected.push(s);
        }
        for s in (200..260u32).step_by(3) {
            bm.push(s);
            expected.push(s);
        }
        let mut got = Vec::new();
        let n1 = bm.pop_n_with(75, |s| got.push(s));
        assert_eq!(n1, 75);
        let n2 = bm.pop_n_with(500, |s| got.push(s));
        assert_eq!(n1 + n2, expected.len());
        assert_eq!(got, expected);
        assert!(bm.is_empty());

        // 2. Cached IdIndexFilter invalidation across id mutations + bulk_free_fast.
        let mut items = String::new();
        for i in 0..40 {
            items.push_str(&format!("<div id=\"keep-{i}\">k</div>"));
        }
        let tree = parse_html(&format!(
            "<html><body><section id=\"s\">{items}</section><ul id=\"list\"></ul></body></html>"
        ));
        let list = tree.get_element_by_id("list").unwrap();
        let mut detached_roots = Vec::new();
        for i in 0..20 {
            let li = tree.new_node(crate::tree::NodeData::Element {
                name: diting_html5ever::QualName::new(
                    None,
                    diting_html5ever::ns!(html),
                    diting_html5ever::LocalName::from("li"),
                ),
                attrs: vec![crate::tree::Attribute {
                    name: diting_html5ever::QualName::new(
                        None,
                        diting_html5ever::ns!(),
                        diting_html5ever::LocalName::from("id"),
                    ),
                    value: format!("tmp-{i}"),
                }],
                template_contents: None,
                mathml_annotation_xml_integration_point: false,
                live_value: None,
                live_checked: None,
                live_indeterminate: false,
            });
            tree.append_child(list, li);
            assert_eq!(tree.get_element_by_id(&format!("tmp-{i}")), Some(li));
            tree.detach(li);
            detached_roots.push(li);
        }
        let _ = tree.free_detached_subtrees_bulk_stats(&detached_roots);
        for i in 0..20 {
            assert_eq!(tree.get_element_by_id(&format!("tmp-{i}")), None);
        }
        for i in 0..40 {
            assert!(tree.get_element_by_id(&format!("keep-{i}")).is_some());
        }
    }

    #[test]
    #[ignore = "Wave 17D Target 4 microbench: Plot SVG attr stamping + jQuery pop_n_with / bulk free"]
    fn bench_wave17d_dom_hot_loops() {
        use std::time::Instant;
        // 1. SVG Plot attribute writes with active selector cache
        let mut svg = String::from("<svg id=\"plot\" viewBox=\"0 0 800 600\">");
        for i in 0..200 {
            svg.push_str(&format!("<path id=\"p{i}\" d=\"M0 0L10 10\"></path>"));
        }
        svg.push_str("</svg>");
        let tree = parse_html(&format!("<html><body>{svg}</body></html>"));
        let rules = [
            "body",
            "#plot",
            "svg path.active",
            "div[data-tooltip]",
            "section[aria-expanded=\"true\"] > ul",
            ".card:hover .title",
        ];
        let _ = tree.rule_match_sets_incremental(&rules, 17);
        let paths: Vec<NodeId> = (0..200)
            .map(|i| tree.get_element_by_id(&format!("p{i}")).unwrap())
            .collect();
        let t0 = Instant::now();
        for iter in 0..50usize {
            let dval = if iter % 2 == 0 {
                "M0 0L20 30"
            } else {
                "M1 1L25 35"
            };
            for &p in &paths {
                let _ = tree.set_attribute_fast(p, "d", dval, true, true);
                let _ = tree.set_attribute_fast(p, "fill", "#336699", true, true);
                let _ = tree.set_attribute_fast(p, "transform", "translate(1,2)", true, true);
            }
        }
        let attr_ns = t0.elapsed().as_nanos() as f64 / (50.0 * 200.0 * 3.0);

        // 2. FreeSlotBitmap::pop_n_with batch pop throughput
        let mut bm = crate::tree::free_bitmap::FreeSlotBitmap::default();
        let iters = 1000usize;
        let t1 = Instant::now();
        let mut sink = 0u32;
        for _ in 0..iters {
            for s in 0..512u32 {
                bm.push(s);
            }
            bm.pop_n_with(512, |s| sink ^= s);
        }
        let pop_ns = t1.elapsed().as_nanos() as f64 / (iters as f64 * 512.0);
        eprintln!(
            "[bench_wave17d_dom] svg_set_attr={:.1}ns/call pop_n_with={:.2}ns/slot sink={}",
            attr_ns, pop_ns, sink
        );
    }
}
