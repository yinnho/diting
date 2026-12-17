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
    webidl::register_dom_pre_insert_probe(dom_pre_insert_probe);
}

fn dom_pre_insert_probe(
    isolate: &v8::Isolate,
    parent_nid: u32,
    node_nid: u32,
) -> Option<(bool, u8)> {
    webidl::with_op_state(isolate, |state| {
        let gs = {
            let state = state.borrow();
            state.try_borrow::<SharedState>()?.clone()
        };
        let gs = gs.borrow();
        let dom = gs.dom.as_ref()?;
        let p = NodeId::new(parent_nid);
        let n = NodeId::new(node_nid);
        dom.with_node(p, |_| ())?;
        let node_type = dom.with_node(n, |node| match &node.data {
            diting_dom::NodeData::Element { .. } => 1u8,
            diting_dom::NodeData::Text { .. } => 3,
            diting_dom::NodeData::ProcessingInstruction { .. } => 7,
            diting_dom::NodeData::Comment { .. } => 8,
            diting_dom::NodeData::Document => 9,
            diting_dom::NodeData::Doctype { .. } => 10,
            diting_dom::NodeData::DocumentFragment => 11,
        })?;
        let is_ancestor = dom.is_host_including_inclusive_ancestor(p, n);
        Some((is_ancestor, node_type))
    })?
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
