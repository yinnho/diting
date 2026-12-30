//! The anonymous block that holds the in-flow siblings of a float zone.
//!
//! `float_zone` still calls these. This module names the builders it uses.

use std::collections::HashMap;

use diting_css::WhiteSpace;
use diting_dom::tree::{DomTree, NodeId};
use rustc_hash::{FxHashMap, FxHashSet};

use crate::composed::render_children;
use crate::element_build::{RunOwner, RunSeg, build_flow_children, flush_run_into};
use crate::flow_tree::FlowTree as TaffyTree;
use crate::image::DecodedImage;
use crate::solve_fixup::StyleLookup;
use crate::table::TableBuildMeta;
use crate::text::FontBook;
use crate::text_run::TextLeaf;
use crate::text_src;

/// The anonymous flow column of a float zone (8b/8i): every in-zone sibling
/// built normally inside one block wrapper. Not in node_map — it has no DOM
/// identity, so collect skips it and paints walk straight through to the
/// real children.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_flow_column<S: StyleLookup>(
    flow_dom: &[NodeId],
    tree: &DomTree,
    styles: &S,
    images: &HashMap<NodeId, DecodedImage>,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &mut FxHashMap<diting_taffy::tree::NodeId, NodeId>,
    flattened: &mut FxHashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    run_wrappers: &mut FxHashSet<diting_taffy::tree::NodeId>,
    meta: &mut TableBuildMeta,
    font_size: f32,
    lh_elem: f32,
    container_ws: WhiteSpace,
) -> Vec<diting_taffy::tree::NodeId> {
    let mut flow_children: Vec<diting_taffy::tree::NodeId> = Vec::new();
    let mut run: Vec<RunSeg> = Vec::new();
    let mut run_clip: Option<NodeId> = None;
    let run_frame = text_src::new_frame();
    let owner = RunOwner::AnonymousColumn {
        font_size,
        lh_elem,
        container_ws,
    };
    build_flow_children(
        tree,
        styles,
        images,
        fonts,
        taffy_tree,
        node_map,
        flattened,
        run_wrappers,
        meta,
        flow_dom,
        owner,
        run_frame,
        &mut flow_children,
        &mut run,
        &mut run_clip,
    );
    flush_run_into(
        tree,
        styles,
        fonts,
        owner,
        run_frame,
        &mut run,
        &mut flow_children,
        taffy_tree,
        run_wrappers,
        run_clip.take(),
    );
    flow_children
}

/// Whether `id`'s subtree can never paint anything: no non-whitespace text
/// outside metadata elements. MediaWiki parks
/// `<span class="mw-empty-elt"><link/><link/></span>` wrappers between its
/// floated infobox and the sidebar tables — the links are ResourceLoader
/// hints, not content — so a bare has-children check misreads the wrappers
/// as flow content and stops the same-side float rail from forming.
pub(crate) fn subtree_paints_nothing(tree: &DomTree, id: NodeId) -> bool {
    enum Step {
        Paints,
        Skip,
        Descend,
    }
    let mut stack = vec![id];
    while let Some(cur) = stack.pop() {
        let Some(step) = tree.with_node(cur, |n| match &n.data {
            diting_dom::NodeData::Text { contents } => {
                if contents.trim().is_empty() {
                    Step::Skip
                } else {
                    Step::Paints
                }
            }
            diting_dom::NodeData::Element { name, .. } => {
                if matches!(
                    name.local.as_str(),
                    "link" | "meta" | "style" | "script" | "template"
                ) || (name.local.as_str() == "noscript"
                    && &*name.ns == "http://www.w3.org/1999/xhtml")
                {
                    Step::Skip
                } else {
                    Step::Descend
                }
            }
            _ => Step::Skip,
        }) else {
            return false;
        };
        match step {
            Step::Paints => return false,
            Step::Skip => {}
            Step::Descend => {
                for child in render_children(tree, cur) {
                    stack.push(child);
                }
            }
        }
    }
    true
}
