//! IME focus tracking for text-entry elements in UI compositor surfaces.
//!
//! Inspects the live DOM's `focused_node()` and layout rectangle to emit
//! `ime_focus` when focus enters or updates a text-entry control (`<input>` of
//! text-like type, `<textarea>`, or `contenteditable`) and `ime_blur` when
//! focus leaves text-entry controls.

use diting::diting_dom::{DomTree, NodeId};
use serde::Serialize;

/// Bounding rectangle of the focused text-entry control in viewport CSS pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ImeRect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

/// Snapshot of the currently focused text-entry element.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImeState {
    pub node_id: u32,
    pub rect: ImeRect,
    pub input_type: String,
    pub value: String,
}

/// Transition emitted to the compositor host when IME focus changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImeTransition {
    Focus {
        rect: ImeRect,
        input_type: String,
        value: String,
    },
    Blur,
}

/// Tracks the last emitted IME focus state to suppress redundant events.
#[derive(Default)]
pub struct ImeTracker {
    last: Option<ImeState>,
}

impl ImeTracker {
    pub fn new() -> Self {
        Self { last: None }
    }

    /// Re-inspect the page's focused element and return a transition if IME
    /// focus entered, updated (rect/type/value/node), or blurred.
    pub fn sync(&mut self, page: &crate::page::Page) -> Option<ImeTransition> {
        let current = probe_ime_state(page);
        if current == self.last {
            return None;
        }
        let transition = match &current {
            Some(st) => Some(ImeTransition::Focus {
                rect: st.rect,
                input_type: st.input_type.clone(),
                value: st.value.clone(),
            }),
            None => self.last.as_ref().map(|_| ImeTransition::Blur),
        };
        self.last = current;
        transition
    }

    /// Clear tracked state (e.g. on page reload) and emit `Blur` if an IME
    /// target was previously active.
    pub fn reset(&mut self) -> Option<ImeTransition> {
        self.last.take().map(|_| ImeTransition::Blur)
    }
}

fn probe_ime_state(page: &crate::page::Page) -> Option<ImeState> {
    let (nid, input_type, value) = page.inner.with_dom(inspect_focused_text_entry)??;
    let rect = page
        .inner
        .node_layout_rect(nid)
        .map(|[x, y, w, h]| ImeRect {
            x: x.round() as i32,
            y: y.round() as i32,
            w: w.round().max(0.0) as u32,
            h: h.round().max(0.0) as u32,
        })
        .unwrap_or(ImeRect {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
        });
    Some(ImeState {
        node_id: nid.0,
        rect,
        input_type,
        value,
    })
}

fn inspect_focused_text_entry(dom: &DomTree) -> Option<(NodeId, String, String)> {
    let nid = dom.focused_node()?;
    let (tag, attr_type, live_val, attr_val) = dom.with_node(nid, |node| {
        let tag = AsRef::<str>::as_ref(&node.as_element()?.local).to_ascii_lowercase();
        let attr_type = node.get_attribute("type").map(str::to_string);
        let live_val = node.live_value().map(str::to_string);
        let attr_val = node.get_attribute("value").map(str::to_string);
        Some((tag, attr_type, live_val, attr_val))
    })??;

    if tag == "input" {
        let raw_type = attr_type
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("text")
            .to_ascii_lowercase();
        if is_non_text_input_type(&raw_type) {
            return None;
        }
        let value = live_val.or(attr_val).unwrap_or_default();
        return Some((nid, raw_type, value));
    }

    if tag == "textarea" {
        let value = live_val.unwrap_or_else(|| dom.text_content(nid));
        return Some((nid, "textarea".to_string(), value));
    }

    if is_contenteditable(dom, nid) {
        let value = dom.text_content(nid);
        return Some((nid, "contenteditable".to_string(), value));
    }

    None
}

fn is_non_text_input_type(ty: &str) -> bool {
    matches!(
        ty,
        "button"
            | "submit"
            | "reset"
            | "checkbox"
            | "radio"
            | "hidden"
            | "image"
            | "file"
            | "range"
            | "color"
    )
}

fn is_contenteditable(dom: &DomTree, start: NodeId) -> bool {
    let mut cur = Some(start);
    for _ in 0..256 {
        let Some(id) = cur else {
            break;
        };
        let step = dom.with_node(id, |node| {
            let attr = node.get_attribute("contenteditable").map(str::to_string);
            (attr, node.parent)
        });
        let Some((attr, parent)) = step else {
            break;
        };
        if let Some(val) = attr {
            let v = val.trim();
            if v.eq_ignore_ascii_case("false") {
                return false;
            }
            if v.is_empty()
                || v.eq_ignore_ascii_case("true")
                || v.eq_ignore_ascii_case("plaintext-only")
            {
                return true;
            }
        }
        cur = parent;
    }
    false
}
