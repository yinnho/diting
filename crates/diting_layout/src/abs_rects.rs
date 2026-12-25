//! Absolute page positions of every layout node, for the static-position
//! harvest.
//!
//! An absolute box's `location` is relative to its containing block (the
//! nearest positioned ancestor, else the root), not to its tree parent:
//! adding the parent chain on top doubled the offset of every auto-inset
//! absolute box deep in the page (#306).
//!
//! An ancestor's translate moves the whole subtree visually, and a static
//! position is the box's VISUAL flow spot, so the walk folds each
//! transform's translate into the offsets it hands down (#223: a fixed box
//! under a transformed ancestor takes its auto-inset coordinate from the
//! transformed origin, Chrome-truth). The box's own translate does not
//! enter its OWN record — paint applies that later, and the static
//! position is the pre-transform placement.

use std::collections::HashMap;

use rustc_hash::FxHashMap;

use diting_taffy::style::Position;

use super::Rect;
use super::flow_tree::FlowTree as TaffyTree;
use super::text_run::TextLeaf;
use diting_css::{ComputedStyle, Length};
use diting_dom::tree::NodeId;

fn translate_px(l: &Length, basis: f32) -> f32 {
    match l {
        Length::Px(v) => *v,
        Length::Percent(p) => p / 100.0 * basis,
        Length::Calc { percent, px } => percent / 100.0 * basis + *px,
        _ => 0.0,
    }
}

const MAX_ABS_RECT_DEPTH: usize = 256;

pub(crate) fn collect(
    taffy_tree: &TaffyTree<TextLeaf>,
    styles: &HashMap<NodeId, ComputedStyle>,
    node_map: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    node: diting_taffy::tree::NodeId,
    offset: (f32, f32),
    cb: (f32, f32),
    out: &mut FxHashMap<diting_taffy::tree::NodeId, Rect>,
) {
    collect_depth(taffy_tree, styles, node_map, node, offset, cb, out, 0);
}

#[allow(clippy::too_many_arguments)]
fn collect_depth(
    taffy_tree: &TaffyTree<TextLeaf>,
    styles: &HashMap<NodeId, ComputedStyle>,
    node_map: &HashMap<diting_taffy::tree::NodeId, NodeId>,
    node: diting_taffy::tree::NodeId,
    offset: (f32, f32),
    cb: (f32, f32),
    out: &mut FxHashMap<diting_taffy::tree::NodeId, Rect>,
    depth: usize,
) {
    if depth >= MAX_ABS_RECT_DEPTH {
        return;
    }
    let Ok(layout) = taffy_tree.layout(node) else {
        return;
    };
    let pos = taffy_tree
        .style(node)
        .map(|s| s.position)
        .unwrap_or_default();
    let base = if pos == Position::Absolute {
        cb
    } else {
        offset
    };
    let abs = (base.0 + layout.location.x, base.1 + layout.location.y);
    out.insert(
        node,
        Rect {
            x: abs.0,
            y: abs.1,
            width: layout.size.width,
            height: layout.size.height,
        },
    );
    let mut child_base = abs;
    if let Some(t) = node_map
        .get(&node)
        .and_then(|d| styles.get(d))
        .and_then(|s| s.effective_transform())
    {
        child_base.0 += translate_px(&t.tx, layout.size.width);
        child_base.1 += translate_px(&t.ty, layout.size.height);
    }
    let child_cb = if pos.is_positioned() { child_base } else { cb };
    for child in taffy_tree.children(node).unwrap_or_default() {
        collect_depth(
            taffy_tree,
            styles,
            node_map,
            child,
            child_base,
            child_cb,
            out,
            depth + 1,
        );
    }
}
