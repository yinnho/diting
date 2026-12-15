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
const KEY_LAST_INPUT_NOT_KBD: &str = "\0__diting_last_input_not_kbd";
const KEY_MODAL_DIALOG: &str = "\0__diting_modal_dialog";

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
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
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

impl DomTree {
    /// The currently focused element, if any (blitz#839: :focus and friends
    /// must match live focus, not a static snapshot). Tree-level on purpose:
    /// focus dies with the document — navigation builds a new tree, and
    /// Chrome resets activeElement to body on navigation the same way.
    pub fn focused_node(&self) -> Option<NodeId> {
        self.inner.borrow().focused_node
    }

    pub fn set_focused_node(&self, id: Option<NodeId>) {
        {
            let mut inner = self.inner.borrow_mut();
            if inner.focused_node == id {
                return;
            }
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
            // A pseudo-state flip changes computed styles (:focus, :focus-within)
            // without touching tree shape, and the style-carrying caches
            // (layout_cache behind computed_style, solved boxes) only re-key
            // on the epoch — so the flip must move it. Same for the hover and
            // active setters below (#152); an attribute write still doesn't
            // bump, those go through note_restyle's own consumers.
            inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
            inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
        }
        // :focus/:focus-visible/:focus-within rules re-match document-wide
        // on the next sync (the old always-full match picked this up
        // implicitly).
        self.note_state_change();
    }

    /// True when `id` is the focused node and `:focus-visible` is active.
    pub fn is_focus_visible(&self, id: NodeId) -> bool {
        let inner = self.inner.borrow();
        inner.focused_node == Some(id)
            && has_internal_flag(&inner, inner.document, KEY_FOCUS_VISIBLE)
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
        let changed = {
            let mut inner = self.inner.borrow_mut();
            let doc = inner.document;
            if let Some(wk) = was_kbd {
                set_internal_flag(&mut inner, doc, KEY_LAST_INPUT_NOT_KBD, !wk);
            }
            let focus_changed = inner.focused_node != id;
            inner.focused_node = id;
            let vis_changed =
                set_internal_flag(&mut inner, doc, KEY_FOCUS_VISIBLE, id.is_some() && visible);
            let any = focus_changed || vis_changed;
            if any {
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
            }
            any
        };
        if changed {
            self.note_state_change();
        }
    }

    /// True when `id` is an open modal `<dialog>` (opened via `showModal()`).
    pub fn is_modal_dialog(&self, id: NodeId) -> bool {
        let inner = self.inner.borrow();
        has_internal_flag(&inner, id, KEY_MODAL_DIALOG)
    }

    /// Set or clear `<dialog>:modal` state for `id`.
    pub fn set_modal_dialog(&self, id: NodeId, is_modal: bool) {
        let changed = {
            let mut inner = self.inner.borrow_mut();
            let changed = set_internal_flag(&mut inner, id, KEY_MODAL_DIALOG, is_modal);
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
        {
            let mut inner = self.inner.borrow_mut();
            if inner.hovered_node == id {
                return;
            }
            inner.hovered_node = id;
            inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
            inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
        }
        self.note_state_change();
    }

    /// The element mid-press (#152): `:active` matches it and its ancestor
    /// chain from the mousedown until the mouseup — Chrome clears the state
    /// before dispatching pointerup (a gCS read inside a pointerup handler
    /// already shows the un-active style). Same chain-stamped setter shape
    /// as hover.
    pub fn active_node(&self) -> Option<NodeId> {
        self.inner.borrow().active_node
    }

    pub fn set_active_node(&self, id: Option<NodeId>) {
        {
            let mut inner = self.inner.borrow_mut();
            if inner.active_node == id {
                return;
            }
            inner.active_node = id;
            inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
            inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
        }
        self.note_state_change();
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
        self.inner.borrow().scroll_offsets.clone()
    }

    pub fn scroll_gen(&self) -> u64 {
        self.inner.borrow().scroll_gen
    }

    pub fn is_popover_open(&self, id: NodeId) -> bool {
        self.inner.borrow().open_popovers.contains(&id)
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
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
            }
            changed
        };
        if changed {
            self.note_state_change();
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
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
            }
            changed
        };
        if changed {
            self.note_state_change();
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
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
            }
            changed
        };
        if changed {
            self.note_state_change();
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
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
            }
            changed
        };
        if changed {
            self.note_state_change();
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
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
            }
            changed
        };
        if changed {
            self.note_state_change();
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
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
            }
            changed
        };
        if changed {
            self.note_state_change();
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
                inner.epoch_gen = inner.epoch_gen.wrapping_add(1);
                inner.layout_epoch_gen = inner.layout_epoch_gen.wrapping_add(1);
            }
            changed
        };
        if changed {
            self.note_state_change();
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

    /// Evaluate `:invalid` for FACE controls, native form controls, and `<form>`.
    pub fn is_element_invalid(&self, id: NodeId) -> bool {
        if self.is_form_associated(id) {
            return !self.is_control_disabled(id) && self.is_custom_invalid(id);
        }
        let tag = self.with_node(id, |n| n.as_element().map(|e| e.local.to_string()));
        match tag.flatten().as_deref() {
            Some("form") => {
                // Collect descendants of `<form>` and check if any owned control is invalid.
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
                    if self.is_custom_invalid(cur) && !self.is_control_disabled(cur) {
                        return true;
                    }
                }
                false
            }
            Some("input" | "select" | "textarea") => {
                !self.is_control_disabled(id) && self.is_custom_invalid(id)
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
                !self.is_control_disabled(id) && !self.is_custom_invalid(id)
            }
            _ => false,
        }
    }
}
