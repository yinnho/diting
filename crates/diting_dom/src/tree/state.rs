//! Live interaction state: focus, hover, active, text selection, and
//! element scroll offsets — the per-document fields that die with the tree
//! on navigation (Chrome resets activeElement and hover the same way).
//! Split from tree.rs (god-file ratchet, ARCHITECTURE.md §6 P2); behavior
//! unchanged.

use std::collections::HashMap;

use super::{DomTree, DomTreeInner, NodeId};

/// Reserved internal state keys stored inside `DomTreeInner::custom_states`
/// so `:focus-visible`, keyboard-input heuristic, and `<dialog>:modal` share
/// the tree's lifetime and node-free cleanup without touching `tree.rs`.
const KEY_FOCUS_VISIBLE: &str = "\0__diting_focus_visible";
const KEY_FOCUS_VISIBLE_EXPLICIT_FALSE: &str = "\0__diting_fv_explicit_false";
const KEY_LAST_INPUT_NOT_KBD: &str = "\0__diting_last_input_not_kbd";
const KEY_MODAL_DIALOG: &str = "\0__diting_modal_dialog";
const KEY_USER_INTERACTED: &str = "\0__diting_user_interacted";
const KEY_XML_DOCUMENT: &str = "\0__diting_xml_document";
const KEY_FULLSCREEN: &str = "\0__diting_fullscreen";
const KEY_MEDIA_PLAYING: &str = "\0__diting_media_playing";
const KEY_MEDIA_SEEKING: &str = "\0__diting_media_seeking";
const KEY_MEDIA_BUFFERING: &str = "\0__diting_media_buffering";
const KEY_MEDIA_STALLED: &str = "\0__diting_media_stalled";
const KEY_MEDIA_MUTED: &str = "\0__diting_media_muted";
const KEY_MEDIA_MUTED_EXPLICIT: &str = "\0__diting_media_muted_explicit";

fn set_internal_flag(inner: &mut DomTreeInner, id: NodeId, key: &str, on: bool) -> bool {
    if on {
        inner
            .custom_states
            .entry(id)
            .or_default()
            .insert(key.to_string())
    } else if let Some(set) = inner.custom_states.get_mut(&id) {
        let removed = set.remove(key);
        if set.is_empty() {
            inner.custom_states.remove(&id);
        }
        removed
    } else {
        false
    }
}

fn has_internal_flag(inner: &DomTreeInner, id: NodeId, key: &str) -> bool {
    inner
        .custom_states
        .get(&id)
        .is_some_and(|s| s.contains(key))
}

/// Percent-decode a URL fragment. A broken `%` sequence stays as written.
fn decode_fragment(raw: &str) -> String {
    let raw = raw.strip_prefix('#').unwrap_or(raw);
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Whether a hover/focus/active anchor sits at or below `root` — a subtree
/// entering or leaving the document then carries the anchor with it, and the
/// `:hover`/`:focus`/`:active`/`:focus-within` compounds on ancestors
/// OUTSIDE the subtree flip with no attribute or structure change of their
/// own. Page steady state has no anchors, so the common case is three None
/// checks. Walk bounded like the other chain walks: a corrupted parent link
/// degrades to a long chain, not a hang.
pub(super) fn state_anchor_within(inner: &DomTreeInner, root: NodeId) -> bool {
    for anchor in [inner.hovered_node, inner.focused_node, inner.active_node]
        .into_iter()
        .flatten()
    {
        let mut cur = Some(anchor);
        for _ in 0..=inner.nodes.len() {
            let Some(c) = cur else { break };
            if c == root {
                return true;
            }
            cur = inner
                .nodes
                .get(c.index())
                .and_then(|n| n.as_ref())
                .and_then(|n| n.parent);
        }
    }
    false
}

/// Check whether a state flip involving `(old, new)` affects the connected
/// main document (`affects_main`) and/or a detached/iframe subtree
/// (`affects_within`).
#[inline]
fn state_change_scopes(
    inner: &DomTreeInner,
    old: Option<NodeId>,
    new: Option<NodeId>,
) -> (bool, bool) {
    let old_conn = old.is_some_and(|n| DomTree::is_connected_inner(inner, n));
    let new_conn = new.is_some_and(|n| DomTree::is_connected_inner(inner, n));
    let affects_main = old_conn || new_conn;
    let affects_within = (old.is_some() && !old_conn)
        || (new.is_some() && !new_conn)
        || (!affects_main && old.is_none() && new.is_none());
    (affects_main, affects_within)
}

#[inline]
pub(super) fn is_focus_visible_inner(inner: &DomTreeInner, id: NodeId) -> bool {
    if inner.focused_node != Some(id) {
        return false;
    }
    if has_internal_flag(inner, inner.document, KEY_FOCUS_VISIBLE) {
        return true;
    }
    !has_internal_flag(inner, inner.document, KEY_FOCUS_VISIBLE_EXPLICIT_FALSE)
        && inner
            .nodes
            .get(id.index())
            .and_then(|n| n.as_ref())
            .is_some_and(crate::selector::is_text_entry_node)
}

impl DomTree {
    /// The currently focused element, if any (blitz#839: :focus and friends
    /// must match live focus, not a static snapshot). Tree-level on purpose:
    /// focus dies with the document — navigation builds a new tree, and
    /// Chrome resets activeElement to body on navigation the same way.
    pub fn focused_node(&self) -> Option<NodeId> {
        self.inner.borrow().focused_node
    }

    pub fn set_focused_node(&self, id: Option<NodeId>) {
        let scopes = {
            let mut inner = self.inner.borrow_mut();
            if inner.focused_node == id {
                return;
            }
            let old = inner.focused_node;
            let (affects_main, affects_within) = state_change_scopes(&inner, old, id);
            let vis = id.is_some_and(|nid| {
                inner
                    .nodes
                    .get(nid.index())
                    .and_then(|n| n.as_ref())
                    .is_some_and(crate::selector::is_text_entry_node)
            });
            let doc = inner.document;
            inner.focused_node = id;
            set_internal_flag(&mut inner, doc, KEY_FOCUS_VISIBLE, vis);
            set_internal_flag(&mut inner, doc, KEY_FOCUS_VISIBLE_EXPLICIT_FALSE, false);
            inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
            if affects_main {
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
            }
            if affects_within {
                inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            }
            (affects_main, affects_within)
        };
        self.note_state_change_scoped(scopes.0, scopes.1);
    }

    /// True when `id` is the focused node and `:focus-visible` is active.
    /// Text-entry controls match `:focus-visible` whenever focused unless
    /// explicitly suppressed via `focus({ focusVisible: false })` (so changing
    /// `<input type="button">` to `type="text"` while focused enables
    /// `:focus-visible`, per WPT `focus-visible-027.html`).
    pub fn is_focus_visible(&self, id: NodeId) -> bool {
        let inner = self.inner.borrow();
        is_focus_visible_inner(&inner, id)
    }

    /// Chromium initial-load heuristic: defaults to `true` before any pointer
    /// interaction so initial programmatic/keyboard focus shows `:focus-visible`.
    pub fn last_input_was_keyboard(&self) -> bool {
        let inner = self.inner.borrow();
        !has_internal_flag(&inner, inner.document, KEY_LAST_INPUT_NOT_KBD)
    }

    pub fn set_last_input_was_keyboard(&self, was_kbd: bool) {
        let mut inner = self.inner.borrow_mut();
        let doc = inner.document;
        set_internal_flag(&mut inner, doc, KEY_LAST_INPUT_NOT_KBD, !was_kbd);
    }

    /// Atomically update focus target, `:focus-visible` flag, and optionally
    /// the `last_input_was_keyboard` modality tracker.
    pub fn set_focus_visible(&self, id: Option<NodeId>, visible: bool, was_kbd: Option<bool>) {
        self.set_focus_visible_ex(id, visible, was_kbd, false);
    }

    /// Like [`Self::set_focus_visible`], with an `explicit_false` marker when
    /// script explicitly requested `focus({ focusVisible: false })`.
    pub fn set_focus_visible_ex(
        &self,
        id: Option<NodeId>,
        visible: bool,
        was_kbd: Option<bool>,
        explicit_false: bool,
    ) {
        let changed = {
            let mut inner = self.inner.borrow_mut();
            let doc = inner.document;
            if let Some(wk) = was_kbd {
                set_internal_flag(&mut inner, doc, KEY_LAST_INPUT_NOT_KBD, !wk);
            }
            let old = inner.focused_node;
            let focus_changed = old != id;
            inner.focused_node = id;
            let vis_changed =
                set_internal_flag(&mut inner, doc, KEY_FOCUS_VISIBLE, id.is_some() && visible);
            let exp_changed = set_internal_flag(
                &mut inner,
                doc,
                KEY_FOCUS_VISIBLE_EXPLICIT_FALSE,
                id.is_some() && !visible && explicit_false,
            );
            let any = focus_changed || vis_changed || exp_changed;
            if any {
                let (affects_main, affects_within) = state_change_scopes(&inner, old, id);
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                if affects_main {
                    inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
                }
                if affects_within {
                    inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                }
                Some((affects_main, affects_within))
            } else {
                None
            }
        };
        if let Some((m, w)) = changed {
            self.note_state_change_scoped(m, w);
        }
    }

    /// True when `id` is an open modal `<dialog>` (opened via `showModal()`)
    /// and still connected to the document.
    pub fn is_modal_dialog(&self, id: NodeId) -> bool {
        let flag = {
            let inner = self.inner.borrow();
            has_internal_flag(&inner, id, KEY_MODAL_DIALOG)
        };
        flag && self.is_connected(id)
    }

    /// True when this tree represents a non-HTML (XML/XHTML/SVG) document,
    /// where attribute and tag selector names preserve ASCII case.
    pub fn is_xml_document(&self) -> bool {
        let inner = self.inner.borrow();
        let mutate_gen = inner.mutate_gen;
        if let Some((cached_gen, cached_val)) = inner.xml_doc_cache.get()
            && cached_gen == mutate_gen
        {
            return cached_val;
        }
        let doc = inner.document;
        let is_xml = if has_internal_flag(&inner, doc, KEY_XML_DOCUMENT) {
            true
        } else {
            let mut cur = inner
                .nodes
                .get(doc.index())
                .and_then(|s| s.as_ref())
                .and_then(|n| n.first_child);
            let mut found = false;
            while let Some(cid) = cur {
                let Some(node) = inner.nodes.get(cid.index()).and_then(|s| s.as_ref()) else {
                    break;
                };
                if let super::NodeData::Element { name, attrs, .. } = &node.data {
                    found = name.ns != diting_html5ever::ns!(html)
                        || attrs
                            .iter()
                            .any(|a| a.name.ns == diting_html5ever::ns!(xmlns));
                    break;
                }
                cur = node.next_sibling;
            }
            found
        };
        inner.xml_doc_cache.set(Some((mutate_gen, is_xml)));
        is_xml
    }

    /// Explicit override for XML/XHTML document mode when constructed via DOM APIs.
    pub fn set_xml_document(&self, is_xml: bool) {
        let mut inner = self.inner.borrow_mut();
        let doc = inner.document;
        set_internal_flag(&mut inner, doc, KEY_XML_DOCUMENT, is_xml);
        inner.xml_doc_cache.set(None);
    }

    /// Per-element user-interacted bit backing `:user-valid` / `:user-invalid`.
    pub fn is_user_interacted(&self, id: NodeId) -> bool {
        let inner = self.inner.borrow();
        has_internal_flag(&inner, id, KEY_USER_INTERACTED)
    }

    /// Set or clear the user-interacted bit for `id` (set on user input/change/
    /// blur/submit; cleared on form reset).
    pub fn set_user_interacted(&self, id: NodeId, interacted: bool) {
        let changed = {
            let mut inner = self.inner.borrow_mut();
            let changed = set_internal_flag(&mut inner, id, KEY_USER_INTERACTED, interacted);
            if changed {
                let conn = Self::is_connected_inner(&inner, id);
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                if conn {
                    inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
                } else {
                    inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                }
                Some(conn)
            } else {
                None
            }
        };
        if let Some(conn) = changed {
            self.note_state_change_scoped(conn, !conn);
        }
    }

    /// Set or clear `<dialog>:modal` state for `id`.
    pub fn set_modal_dialog(&self, id: NodeId, is_modal: bool) {
        let changed = {
            let mut inner = self.inner.borrow_mut();
            let changed = set_internal_flag(&mut inner, id, KEY_MODAL_DIALOG, is_modal);
            if changed {
                let conn = Self::is_connected_inner(&inner, id);
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                if conn {
                    inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
                    inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
                } else {
                    inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                    inner.within_structure_epoch_gen =
                        inner.within_structure_epoch_gen.wrapping_add(1);
                }
                Some(conn)
            } else {
                None
            }
        };
        if let Some(conn) = changed {
            self.note_state_change_scoped(conn, !conn);
        }
    }

    /// True when `id` is the document's active fullscreen element and still connected.
    pub fn is_fullscreen(&self, id: NodeId) -> bool {
        let flag = {
            let inner = self.inner.borrow();
            has_internal_flag(&inner, id, KEY_FULLSCREEN)
        };
        flag && self.is_connected(id)
    }

    /// Set (or clear when `None`) the active fullscreen element for this tree.
    pub fn set_fullscreen_node(&self, id: Option<NodeId>) {
        let changed = {
            let mut inner = self.inner.borrow_mut();
            let prev: Vec<NodeId> = inner
                .custom_states
                .iter()
                .filter_map(|(&nid, s)| s.contains(KEY_FULLSCREEN).then_some(nid))
                .collect();
            let mut any = false;
            for pid in prev {
                if Some(pid) != id {
                    any |= set_internal_flag(&mut inner, pid, KEY_FULLSCREEN, false);
                }
            }
            if let Some(nid) = id {
                any |= set_internal_flag(&mut inner, nid, KEY_FULLSCREEN, true);
            }
            if any {
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
                inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
                inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            }
            any
        };
        if changed {
            self.note_state_change();
        }
    }

    /// Sync CSS Selectors 4 media state flags for an `<audio>`/`<video>` element:
    /// bit0=playing, bit1=seeking, bit2=buffering, bit3=stalled, bit4=muted, bit5=muted_explicit.
    pub fn set_media_state_flags(&self, id: NodeId, bits: u8) {
        let changed = {
            let mut inner = self.inner.borrow_mut();
            let mut any = false;
            for (bit, key) in [
                (0x01u8, KEY_MEDIA_PLAYING),
                (0x02u8, KEY_MEDIA_SEEKING),
                (0x04u8, KEY_MEDIA_BUFFERING),
                (0x08u8, KEY_MEDIA_STALLED),
                (0x10u8, KEY_MEDIA_MUTED),
                (0x20u8, KEY_MEDIA_MUTED_EXPLICIT),
            ] {
                any |= set_internal_flag(&mut inner, id, key, (bits & bit) != 0);
            }
            if any {
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
                inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
                inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                inner.within_structure_epoch_gen = inner.within_structure_epoch_gen.wrapping_add(1);
            }
            any
        };
        if changed {
            self.note_state_change();
        }
    }

    /// Match a CSS Selectors 4 media pseudo-class (0=playing, 1=paused,
    /// 2=seeking, 3=buffering, 4=stalled, 5=muted) against `id`.
    pub fn matches_media_pseudo(&self, id: NodeId, kind: u8) -> bool {
        let inner = self.inner.borrow();
        let Some(node) = inner.nodes.get(id.index()).and_then(|s| s.as_ref()) else {
            return false;
        };
        let is_media = node.as_element().is_some_and(|e| {
            e.ns == diting_html5ever::ns!(html) && matches!(e.local.as_ref(), "audio" | "video")
        });
        if !is_media {
            return false;
        }
        match kind {
            0 => has_internal_flag(&inner, id, KEY_MEDIA_PLAYING),
            1 => !has_internal_flag(&inner, id, KEY_MEDIA_PLAYING),
            2 => has_internal_flag(&inner, id, KEY_MEDIA_SEEKING),
            3 => has_internal_flag(&inner, id, KEY_MEDIA_BUFFERING),
            4 => has_internal_flag(&inner, id, KEY_MEDIA_STALLED),
            5 => {
                if has_internal_flag(&inner, id, KEY_MEDIA_MUTED_EXPLICIT) {
                    has_internal_flag(&inner, id, KEY_MEDIA_MUTED)
                } else {
                    node.get_attribute("muted").is_some()
                }
            }
            _ => false,
        }
    }

    /// The element under the pointer, if any (#152). An element matches
    /// `:hover` when it IS this node or contains it, so a hover move can
    /// flip `:hover` compounds on the whole ancestor chain of either end
    /// — and with descendant combinators, on subjects arbitrarily deep
    /// under any chain element. The state stamp re-matches every rule
    /// that uses a state pseudo-class document-wide. Tree-level like focus:
    /// hover dies with the document on navigation, same as Chrome.
    pub fn hovered_node(&self) -> Option<NodeId> {
        self.inner.borrow().hovered_node
    }

    pub fn set_hovered_node(&self, id: Option<NodeId>) {
        let scopes = {
            let mut inner = self.inner.borrow_mut();
            if inner.hovered_node == id {
                return;
            }
            let old = inner.hovered_node;
            let (affects_main, affects_within) = state_change_scopes(&inner, old, id);
            inner.hovered_node = id;
            inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
            if affects_main {
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
            }
            if affects_within {
                inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            }
            (affects_main, affects_within)
        };
        self.note_state_change_scoped(scopes.0, scopes.1);
    }

    /// The element mid-press (#152): `:active` matches it and its ancestor
    /// chain from the mousedown until the mouseup — Chrome clears the state
    /// before dispatching pointerup (a gCS read inside a pointerup handler
    /// already shows the un-active style). Same chain-stamped setter shape
    /// as hover.
    pub fn active_node(&self) -> Option<NodeId> {
        self.inner.borrow().active_node
    }

    pub fn active_control(&self) -> Option<NodeId> {
        self.inner.borrow().active_control
    }

    pub fn active_self_only(&self) -> bool {
        self.inner.borrow().active_self_only
    }

    pub fn set_active_node(&self, id: Option<NodeId>) {
        self.set_active_node_mode(id, false);
    }

    pub fn set_active_node_mode(&self, id: Option<NodeId>, self_only: bool) {
        let scopes = {
            let mut inner = self.inner.borrow_mut();
            let eff_self_only = id.is_some() && self_only;
            if inner.active_node == id
                && inner.active_self_only == eff_self_only
                && (id.is_some() || inner.active_control.is_none())
            {
                return;
            }
            let old = inner.active_node;
            let old_ctrl = inner.active_control;
            let (m1, w1) = state_change_scopes(&inner, old, id);
            let (m2, w2) = state_change_scopes(&inner, old_ctrl, None);
            let affects_main = m1 || m2;
            let affects_within = w1 || w2;
            inner.active_node = id;
            inner.active_control = None;
            inner.active_self_only = eff_self_only;
            inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
            if affects_main {
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
            }
            if affects_within {
                inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            }
            (affects_main, affects_within)
        };
        self.note_state_change_scoped(scopes.0, scopes.1);
    }

    pub fn set_active_control(&self, id: Option<NodeId>) {
        let scopes = {
            let mut inner = self.inner.borrow_mut();
            if inner.active_control == id {
                return;
            }
            let old = inner.active_control;
            let (affects_main, affects_within) = state_change_scopes(&inner, old, id);
            inner.active_control = id;
            inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
            if affects_main {
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
            }
            if affects_within {
                inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            }
            (affects_main, affects_within)
        };
        self.note_state_change_scoped(scopes.0, scopes.1);
    }

    /// The document's decoded URL fragment. `:target` matches the element
    /// `getElementById` would return for it. An empty string matches nothing.
    pub fn css_target(&self) -> String {
        self.inner.borrow().css_target.clone()
    }

    /// Record the fragment from `location.hash` (leading `#` stripped,
    /// percent-decoded). Same-document hash changes call this before
    /// `hashchange` so a listener's `getComputedStyle` already sees the
    /// new `:target`. A no-op when the fragment did not change.
    pub fn set_css_target(&self, fragment: &str) {
        let decoded = decode_fragment(fragment);
        {
            let mut inner = self.inner.borrow_mut();
            if inner.css_target == decoded {
                return;
            }
            inner.css_target = decoded;
            inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
            inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
            inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
        }
        self.note_state_change();
    }

    /// The recorded text-entry selection as (node, start, end), if a
    /// script wrote one (setSelectionRange, selectionStart/End setters,
    /// value writes, focus). Offsets are the JS numbers passed through
    /// as-is — UTF-16 units; paint clamps to the value's char count, so
    /// astral characters diverge (accepted). Tree-level like focus: the
    /// record dies with the document on navigation. The caret paints only
    /// while this node ALSO holds focus — blur keeps the record, matching
    /// Chrome's hidden caret on an unfocused control.
    pub fn selection(&self) -> Option<(NodeId, usize, usize)> {
        self.inner.borrow().selection
    }

    pub fn set_selection(&self, sel: Option<(NodeId, usize, usize)>) {
        self.inner.borrow_mut().selection = sel;
    }

    /// Record one element-scroller's (scrollLeft, scrollTop). Single source of
    /// truth for both JS scrollTop/scrollLeft reads and paint-side shifts.
    /// Does NOT bump the tree epoch — `scroll_gen` invalidates shift caches.
    pub fn set_node_scroll(&self, id: NodeId, x: f32, y: f32) {
        let mut inner = self.inner.borrow_mut();
        let v = [x.max(0.0), y.max(0.0)];
        if inner.scroll_offsets.get(&id) != Some(&v) {
            inner.scroll_offsets.insert(id, v);
            inner.scroll_gen += 1;
        }
    }

    pub fn node_scroll(&self, id: NodeId) -> [f32; 2] {
        self.inner
            .borrow()
            .scroll_offsets
            .get(&id)
            .copied()
            .unwrap_or([0.0, 0.0])
    }

    /// The live element-scroller offsets, for the read-time shift walks.
    pub fn scroll_offsets(&self) -> HashMap<NodeId, [f32; 2]> {
        self.inner
            .borrow()
            .scroll_offsets
            .iter()
            .map(|(&k, &v)| (k, v))
            .collect()
    }

    pub fn scroll_gen(&self) -> u64 {
        self.inner.borrow().scroll_gen
    }

    pub fn is_popover_open(&self, id: NodeId) -> bool {
        self.inner.borrow().open_popovers.contains(&id)
    }

    pub fn is_picker_open(&self, id: NodeId) -> bool {
        self.inner.borrow().open_picker == Some(id)
    }

    pub fn set_open_picker(&self, id: Option<NodeId>) {
        let scopes = {
            let mut inner = self.inner.borrow_mut();
            if inner.open_picker == id {
                return;
            }
            let old = inner.open_picker;
            let (affects_main, affects_within) = state_change_scopes(&inner, old, id);
            inner.open_picker = id;
            inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
            if affects_main {
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
            }
            if affects_within {
                inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
            }
            (affects_main, affects_within)
        };
        self.note_state_change_scoped(scopes.0, scopes.1);
    }

    pub fn is_tool_active(&self, id: NodeId, submit: bool) -> bool {
        let inner = self.inner.borrow();
        if submit {
            inner.tool_submits.contains(&id)
        } else {
            inner.tool_forms.contains(&id)
        }
    }

    /// Returns `true` iff `id` currently refers to a live node in this tree.
    pub fn has_node(&self, id: NodeId) -> bool {
        let inner = self.inner.borrow();
        inner
            .nodes
            .get(id.index())
            .and_then(|n| n.as_ref())
            .is_some()
    }

    /// WebMCP declarative execution state behind `:tool-form-active` /
    /// `:tool-submit-active`.
    pub fn set_tool_active(&self, id: NodeId, submit: bool, on: bool) {
        const MAX_TOOL_ACTIVE_NODES: usize = 512;
        let changed = {
            let mut inner = self.inner.borrow_mut();
            if on
                && inner
                    .nodes
                    .get(id.index())
                    .and_then(|n| n.as_ref())
                    .is_none()
            {
                return;
            }
            let set = if submit {
                &mut inner.tool_submits
            } else {
                &mut inner.tool_forms
            };
            let changed = if on {
                if set.len() >= MAX_TOOL_ACTIVE_NODES && !set.contains(&id) {
                    return;
                }
                set.insert(id)
            } else {
                set.remove(&id)
            };
            if changed {
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
            }
            changed
        };
        if changed {
            self.note_state_change();
        }
    }

    pub fn set_popover_open(&self, id: NodeId, open: bool) {
        let changed = {
            let mut inner = self.inner.borrow_mut();
            let changed = if open {
                inner.open_popovers.insert(id)
            } else {
                inner.open_popovers.remove(&id)
            };
            if changed {
                let conn = Self::is_connected_inner(&inner, id);
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                if conn {
                    inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
                    inner.structure_epoch_gen = inner.structure_epoch_gen.wrapping_add(1);
                } else {
                    inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                    inner.within_structure_epoch_gen =
                        inner.within_structure_epoch_gen.wrapping_add(1);
                }
                Some(conn)
            } else {
                None
            }
        };
        if let Some(conn) = changed {
            self.note_state_change_scoped(conn, !conn);
        }
    }

    pub fn is_custom_element_defined(&self, id: NodeId) -> bool {
        self.inner.borrow().defined_custom_elements.contains(&id)
    }

    pub fn set_custom_element_defined(&self, id: NodeId, defined: bool) {
        let changed = {
            let mut inner = self.inner.borrow_mut();
            let changed = if defined {
                inner.defined_custom_elements.insert(id)
            } else {
                inner.defined_custom_elements.remove(&id)
            };
            if changed {
                let conn = Self::is_connected_inner(&inner, id);
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                if conn {
                    inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
                } else {
                    inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                }
                Some(conn)
            } else {
                None
            }
        };
        if let Some(conn) = changed {
            self.note_state_change_scoped(conn, !conn);
        }
    }

    pub fn has_custom_state(&self, id: NodeId, state: &str) -> bool {
        if state.starts_with('\0') {
            return false;
        }
        self.inner
            .borrow()
            .custom_states
            .get(&id)
            .is_some_and(|s| s.contains(state))
    }

    pub fn add_custom_state(&self, id: NodeId, state: String) {
        if state.starts_with('\0') {
            return;
        }
        let changed = {
            let mut inner = self.inner.borrow_mut();
            let changed = inner.custom_states.entry(id).or_default().insert(state);
            if changed {
                let conn = Self::is_connected_inner(&inner, id);
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                if conn {
                    inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
                } else {
                    inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                }
                Some(conn)
            } else {
                None
            }
        };
        if let Some(conn) = changed {
            self.note_state_change_scoped(conn, !conn);
        }
    }

    pub fn delete_custom_state(&self, id: NodeId, state: &str) {
        if state.starts_with('\0') {
            return;
        }
        let changed = {
            let mut inner = self.inner.borrow_mut();
            let changed = inner
                .custom_states
                .get_mut(&id)
                .is_some_and(|s| s.remove(state));
            if changed {
                let conn = Self::is_connected_inner(&inner, id);
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                if conn {
                    inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
                } else {
                    inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                }
                Some(conn)
            } else {
                None
            }
        };
        if let Some(conn) = changed {
            self.note_state_change_scoped(conn, !conn);
        }
    }

    pub fn clear_custom_states(&self, id: NodeId) {
        let changed = {
            let mut inner = self.inner.borrow_mut();
            let changed = if let Some(set) = inner.custom_states.get_mut(&id) {
                let before = set.len();
                set.retain(|k| k.starts_with('\0'));
                let removed = set.len() != before;
                if set.is_empty() {
                    inner.custom_states.remove(&id);
                }
                removed
            } else {
                false
            };
            if changed {
                let conn = Self::is_connected_inner(&inner, id);
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                if conn {
                    inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
                } else {
                    inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                }
                Some(conn)
            } else {
                None
            }
        };
        if let Some(conn) = changed {
            self.note_state_change_scoped(conn, !conn);
        }
    }

    pub fn is_form_associated(&self, id: NodeId) -> bool {
        self.inner.borrow().form_associated_elements.contains(&id)
    }

    pub fn set_form_associated(&self, id: NodeId, face: bool) {
        let changed = {
            let mut inner = self.inner.borrow_mut();
            let changed = if face {
                inner.form_associated_elements.insert(id)
            } else {
                inner.form_associated_elements.remove(&id)
            };
            if changed {
                let conn = Self::is_connected_inner(&inner, id);
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                if conn {
                    inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
                } else {
                    inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                }
                Some(conn)
            } else {
                None
            }
        };
        if let Some(conn) = changed {
            self.note_state_change_scoped(conn, !conn);
        }
    }

    pub fn is_custom_invalid(&self, id: NodeId) -> bool {
        self.inner.borrow().custom_invalid_elements.contains(&id)
    }

    pub fn set_custom_invalid(&self, id: NodeId, invalid: bool) {
        let changed = {
            let mut inner = self.inner.borrow_mut();
            let changed = if invalid {
                inner.custom_invalid_elements.insert(id)
            } else {
                inner.custom_invalid_elements.remove(&id)
            };
            if changed {
                let conn = Self::is_connected_inner(&inner, id);
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                if conn {
                    inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
                } else {
                    inner.within_epoch_gen = inner.within_epoch_gen.wrapping_add(1);
                }
                Some(conn)
            } else {
                None
            }
        };
        if let Some(conn) = changed {
            self.note_state_change_scoped(conn, !conn);
        }
    }

    /// True if `id` is disabled by an ancestor `<fieldset disabled>` and is NOT
    /// inside that fieldset's first `<legend>` child (HTML §4.10.16).
    pub fn is_disabled_by_fieldset(&self, id: NodeId) -> bool {
        let inner = self.inner.borrow();
        let node_at = |nid: NodeId| inner.nodes.get(nid.index()).and_then(|s| s.as_ref());
        let mut child_on_path = id;
        let mut cur = node_at(id).and_then(|n| n.parent);
        let max_steps = inner.nodes.len().saturating_add(16);
        let mut steps = 0usize;
        while let Some(pid) = cur {
            steps += 1;
            if steps > max_steps {
                break;
            }
            let Some(pnode) = node_at(pid) else {
                break;
            };
            if pnode
                .as_element()
                .is_some_and(|e| e.local.as_str() == "fieldset")
                && pnode.get_attribute("disabled").is_some()
            {
                let mut first_legend = None;
                let mut c = pnode.first_child;
                let mut sib_steps = 0usize;
                while let Some(cid) = c {
                    sib_steps += 1;
                    if sib_steps > max_steps {
                        break;
                    }
                    if let Some(cn) = node_at(cid) {
                        if cn
                            .as_element()
                            .is_some_and(|e| e.local.as_str() == "legend")
                        {
                            first_legend = Some(cid);
                            break;
                        }
                        c = cn.next_sibling;
                    } else {
                        break;
                    }
                }
                if first_legend != Some(child_on_path) {
                    return true;
                }
            }
            child_on_path = pid;
            cur = pnode.parent;
        }
        false
    }

    pub fn is_control_disabled(&self, id: NodeId) -> bool {
        let has_attr = self
            .with_node(id, |n| n.get_attribute("disabled").is_some())
            .unwrap_or(false);
        if has_attr {
            return true;
        }
        let is_option = self
            .with_node(id, |n| {
                n.as_element()
                    .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("option"))
            })
            .unwrap_or(false);
        if is_option {
            let mut cur = self.with_node(id, |n| n.parent).flatten();
            let mut saw_optgroup = false;
            while let Some(pid) = cur {
                let Some((local_opt, disabled, next_p)) = self.with_node(pid, |n| {
                    (
                        n.as_element().map(|e| e.local.to_ascii_lowercase()),
                        n.get_attribute("disabled").is_some(),
                        n.parent,
                    )
                }) else {
                    break;
                };
                if let Some(local) = local_opt {
                    match local.as_str() {
                        "option" | "hr" | "datalist" | "select" => return false,
                        "optgroup" => {
                            if saw_optgroup {
                                return false;
                            }
                            saw_optgroup = true;
                            if disabled {
                                return true;
                            }
                        }
                        _ => {}
                    }
                }
                cur = next_p;
            }
            return false;
        }
        let is_submittable_or_fs = self.is_form_associated(id)
            || self
                .with_node(id, |n| {
                    n.as_element().is_some_and(|e| {
                        matches!(
                            e.local.as_str(),
                            "input" | "button" | "select" | "textarea" | "fieldset"
                        )
                    })
                })
                .unwrap_or(false);
        is_submittable_or_fs && self.is_disabled_by_fieldset(id)
    }

    fn is_in_datalist(&self, id: NodeId) -> bool {
        self.ancestors(id).into_iter().any(|a| {
            self.with_node(a, |n| {
                n.as_element()
                    .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("datalist"))
            })
            .unwrap_or(false)
        })
    }

    fn radio_group_has_checked(&self, id: NodeId, name: &str) -> bool {
        let form_of = |nid: NodeId| {
            self.ancestors(nid).into_iter().find(|a| {
                self.with_node(*a, |n| {
                    n.as_element()
                        .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("form"))
                })
                .unwrap_or(false)
            })
        };
        let owner = form_of(id);
        let scope = owner
            .or_else(|| self.tree_scope_root(id))
            .unwrap_or_else(|| self.document());
        self.descendants(scope).into_iter().any(|cand| {
            let hit = self
                .with_node(cand, |n| {
                    n.as_element()
                        .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("input"))
                        && n.get_attribute("type")
                            .is_some_and(|t| t.eq_ignore_ascii_case("radio"))
                        && n.get_attribute("name") == Some(name)
                        && n.live_checked()
                            .unwrap_or_else(|| n.get_attribute("checked").is_some())
                })
                .unwrap_or(false);
            hit && form_of(cand) == owner
        })
    }

    fn is_native_control_candidate(&self, id: NodeId) -> bool {
        if self.is_control_disabled(id) || self.is_in_datalist(id) {
            return false;
        }
        self.with_node(id, |n| {
            let Some(e) = n.as_element() else {
                return false;
            };
            match e.local.as_str() {
                "input" => {
                    let t = n
                        .get_attribute("type")
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_else(|| "text".into());
                    !matches!(t.as_str(), "hidden" | "reset" | "button")
                        && n.get_attribute("readonly").is_none()
                }
                "textarea" => n.get_attribute("readonly").is_none(),
                "select" => true,
                _ => false,
            }
        })
        .unwrap_or(false)
    }

    fn native_constraint_invalid(&self, id: NodeId) -> bool {
        if self.is_custom_invalid(id) {
            return true;
        }
        enum Check {
            Ok,
            Invalid,
            RadioRequired(String),
            TextareaRequired,
            SelectRequired,
        }
        let check = self
            .with_node(id, |n| {
                let Some(e) = n.as_element() else {
                    return Check::Ok;
                };
                let req = n.get_attribute("required").is_some();
                match e.local.as_str() {
                    "input" => {
                        let t = n
                            .get_attribute("type")
                            .map(|s| s.to_ascii_lowercase())
                            .unwrap_or_else(|| "text".into());
                        match t.as_str() {
                            "checkbox" => {
                                let checked = n
                                    .live_checked()
                                    .unwrap_or_else(|| n.get_attribute("checked").is_some());
                                if req && !checked {
                                    Check::Invalid
                                } else {
                                    Check::Ok
                                }
                            }
                            "radio" => {
                                let checked = n
                                    .live_checked()
                                    .unwrap_or_else(|| n.get_attribute("checked").is_some());
                                if !req || checked {
                                    Check::Ok
                                } else if let Some(name) =
                                    n.get_attribute("name").filter(|s| !s.is_empty())
                                {
                                    Check::RadioRequired(name.to_string())
                                } else {
                                    Check::Invalid
                                }
                            }
                            "submit" | "image" | "range" | "color" => Check::Ok,
                            _ => {
                                let val = n
                                    .live_value()
                                    .or_else(|| n.get_attribute("value"))
                                    .unwrap_or("");
                                if req && val.is_empty() {
                                    return Check::Invalid;
                                }
                                if val.is_empty() {
                                    return Check::Ok;
                                }
                                if t == "email" {
                                    let multi = n.get_attribute("multiple").is_some();
                                    let ok = if multi {
                                        val.split(',').all(|p| is_valid_html_email(p.trim()))
                                    } else {
                                        is_valid_html_email(val)
                                    };
                                    if !ok {
                                        return Check::Invalid;
                                    }
                                } else if t == "url" {
                                    if !is_valid_html_url(val) {
                                        return Check::Invalid;
                                    }
                                } else if t == "number" {
                                    let Ok(num) = val.parse::<f64>() else {
                                        return Check::Invalid;
                                    };
                                    if !num.is_finite() {
                                        return Check::Invalid;
                                    }
                                    if let Some(min) =
                                        n.get_attribute("min").and_then(|s| s.parse::<f64>().ok())
                                        && num < min
                                    {
                                        return Check::Invalid;
                                    }
                                    if let Some(max) =
                                        n.get_attribute("max").and_then(|s| s.parse::<f64>().ok())
                                        && num > max
                                    {
                                        return Check::Invalid;
                                    }
                                }
                                Check::Ok
                            }
                        }
                    }
                    "textarea" => {
                        if !req {
                            return Check::Ok;
                        }
                        match n.live_value() {
                            Some(v) => {
                                if v.is_empty() {
                                    Check::Invalid
                                } else {
                                    Check::Ok
                                }
                            }
                            None => Check::TextareaRequired,
                        }
                    }
                    "select" => {
                        if req {
                            Check::SelectRequired
                        } else {
                            Check::Ok
                        }
                    }
                    _ => Check::Ok,
                }
            })
            .unwrap_or(Check::Ok);
        match check {
            Check::Ok => false,
            Check::Invalid => true,
            Check::RadioRequired(name) => !self.radio_group_has_checked(id, &name),
            Check::TextareaRequired => self.text_content(id).is_empty(),
            Check::SelectRequired => {
                let mut selected_val: Option<String> = None;
                let mut first_val: Option<String> = None;
                for cid in self.descendants(id) {
                    let opt = self.with_node(cid, |n| {
                        let e = n.as_element()?;
                        if e.local.as_str() != "option" {
                            return None;
                        }
                        let sel = n
                            .live_checked()
                            .unwrap_or_else(|| n.get_attribute("selected").is_some());
                        let val = n.get_attribute("value").map(str::to_string);
                        Some((sel, val))
                    });
                    if let Some(Some((sel, val_attr))) = opt {
                        let val = val_attr.unwrap_or_else(|| self.text_content(cid));
                        if first_val.is_none() {
                            first_val = Some(val.clone());
                        }
                        if sel {
                            selected_val = Some(val);
                            break;
                        }
                    }
                }
                selected_val.or(first_val).is_none_or(|v| v.is_empty())
            }
        }
    }

    /// Evaluate `:invalid` for FACE controls, native form controls, and `<form>`.
    pub fn is_element_invalid(&self, id: NodeId) -> bool {
        if self.is_form_associated(id) {
            return !self.is_control_disabled(id) && self.is_custom_invalid(id);
        }
        let tag = self.with_node(id, |n| n.as_element().map(|e| e.local.to_string()));
        match tag.flatten().as_deref() {
            Some("form") => {
                let max_steps = self.node_slot_count().saturating_add(16);
                let mut steps = 0usize;
                let mut stack = Vec::new();
                if let Some(fc) = self.with_node(id, |n| n.first_child).flatten() {
                    stack.push(fc);
                }
                while let Some(cur) = stack.pop() {
                    steps += 1;
                    if steps > max_steps {
                        break;
                    }
                    if let Some(next) = self.with_node(cur, |n| n.next_sibling).flatten() {
                        stack.push(next);
                    }
                    if let Some(fc) = self.with_node(cur, |n| n.first_child).flatten() {
                        stack.push(fc);
                    }
                    if self.is_form_associated(cur) {
                        if !self.is_control_disabled(cur) && self.is_custom_invalid(cur) {
                            return true;
                        }
                    } else if self.is_native_control_candidate(cur)
                        && self.native_constraint_invalid(cur)
                    {
                        return true;
                    }
                }
                false
            }
            Some("input" | "select" | "textarea") => {
                self.is_native_control_candidate(id) && self.native_constraint_invalid(id)
            }
            _ => false,
        }
    }

    /// Evaluate `:valid` for FACE controls, native form controls, and `<form>`.
    pub fn is_element_valid(&self, id: NodeId) -> bool {
        if self.is_form_associated(id) {
            return !self.is_control_disabled(id) && !self.is_custom_invalid(id);
        }
        let tag = self.with_node(id, |n| n.as_element().map(|e| e.local.to_string()));
        match tag.flatten().as_deref() {
            Some("form") => !self.is_element_invalid(id),
            Some("input" | "select" | "textarea") => {
                self.is_native_control_candidate(id) && !self.native_constraint_invalid(id)
            }
            _ => false,
        }
    }

    /// Evaluate `:user-valid` (HTML §4.15.3): matches only form controls (NOT
    /// `<form>` or `<fieldset>`) after user interaction when valid.
    pub fn is_element_user_valid(&self, id: NodeId) -> bool {
        if !self.is_user_interacted(id) {
            return false;
        }
        if self.is_form_associated(id) {
            return !self.is_control_disabled(id) && !self.is_custom_invalid(id);
        }
        let is_ctrl = self
            .with_node(id, |n| {
                n.as_element()
                    .is_some_and(|e| matches!(e.local.as_str(), "input" | "select" | "textarea"))
            })
            .unwrap_or(false);
        is_ctrl && self.is_native_control_candidate(id) && !self.native_constraint_invalid(id)
    }

    /// Evaluate `:user-invalid` (HTML §4.15.3): matches only form controls (NOT
    /// `<form>` or `<fieldset>`) after user interaction when invalid.
    pub fn is_element_user_invalid(&self, id: NodeId) -> bool {
        if !self.is_user_interacted(id) {
            return false;
        }
        if self.is_form_associated(id) {
            return !self.is_control_disabled(id) && self.is_custom_invalid(id);
        }
        let is_ctrl = self
            .with_node(id, |n| {
                n.as_element()
                    .is_some_and(|e| matches!(e.local.as_str(), "input" | "select" | "textarea"))
            })
            .unwrap_or(false);
        is_ctrl && self.is_native_control_candidate(id) && self.native_constraint_invalid(id)
    }
}

fn is_valid_html_email(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    if local.is_empty() || domain.is_empty() || domain.contains('@') {
        return false;
    }
    let local_ok = local.bytes().all(|b| {
        b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'.' | b'!'
                    | b'#'
                    | b'$'
                    | b'%'
                    | b'&'
                    | b'\''
                    | b'*'
                    | b'+'
                    | b'/'
                    | b'='
                    | b'?'
                    | b'^'
                    | b'_'
                    | b'`'
                    | b'{'
                    | b'|'
                    | b'}'
                    | b'~'
                    | b'-'
            )
    });
    if !local_ok {
        return false;
    }
    domain.split('.').all(|lbl| {
        !lbl.is_empty()
            && lbl.len() <= 63
            && !lbl.starts_with('-')
            && !lbl.ends_with('-')
            && lbl.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn is_valid_html_url(s: &str) -> bool {
    let Some((scheme, rest)) = s.split_once(':') else {
        return false;
    };
    let mut bytes = scheme.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphabetic()
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
        && !rest.chars().any(|c| c.is_whitespace())
}
