//! Direct `OpState -> DomTree` host bridge for HTML reflected attributes (Phase B4).
//!
//! Eliminates all JS `tagName`/`getAttribute`/`hasAttribute`/`_domParse` JSON
//! round-trips on reflected attribute reads and brand checks.

use super::reflect_gen;
use crate::ops::SharedState;
use diting_dom::NodeId;
use diting_runtime::v8;
use diting_runtime::webidl::{self, ReflectHost};

/// Register the Chrome 157 HTML reflection spec table and direct `DomTree`
/// readers with `diting_runtime::webidl` (called at snapshot restore alongside
/// `register_embedder_registry` and `register_window_order`).
pub fn register() {
    webidl::register_reflect_host(ReflectHost {
        specs: reflect_gen::SPECS,
        read_tag_and_attr: dom_read_tag_and_attr,
        read_tag: dom_read_tag,
    });
}

fn dom_read_tag_and_attr(
    isolate: &v8::Isolate,
    nid: u32,
    attr: &str,
) -> Option<(String, Option<String>)> {
    webidl::with_op_state(isolate, |state| {
        let gs = {
            let state = state.borrow();
            state.try_borrow::<SharedState>()?.clone()
        };
        let gs = gs.borrow();
        let dom = gs.dom.as_ref()?;
        dom.with_node(NodeId::new(nid), |n| {
            let name = n.as_element()?;
            if name.ns != diting_html5ever::ns!(html) {
                return None;
            }
            let tag = (*name.local).to_ascii_lowercase();
            let val = n.get_attribute(attr).map(str::to_string);
            Some((tag, val))
        })?
    })?
}

fn dom_read_tag(isolate: &v8::Isolate, nid: u32) -> Option<String> {
    webidl::with_op_state(isolate, |state| {
        let gs = {
            let state = state.borrow();
            state.try_borrow::<SharedState>()?.clone()
        };
        let gs = gs.borrow();
        let dom = gs.dom.as_ref()?;
        dom.with_node(NodeId::new(nid), |n| {
            let name = n.as_element()?;
            if name.ns != diting_html5ever::ns!(html) {
                return None;
            }
            Some((*name.local).to_ascii_lowercase())
        })?
    })?
}
