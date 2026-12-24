//! Multi-line preserved-newline mixed inline run builder (`<pre>` with inline children).

use diting_css::{TextAlign, WhiteSpace};
use diting_dom::tree::NodeId;

use crate::element_build::RunSeg;
use crate::float_flow;
use crate::flow_tree::FlowTree as TaffyTree;
use crate::text::FontBook;
use crate::text_run::{
    br_strut_leaf, build_word_leaves, pin_leaf_widths, run_wrapper_style, TextLeaf,
};
use crate::text_src;

#[allow(clippy::too_many_arguments)]
fn flush_pre_line(
    ls: &mut Vec<RunSeg>,
    ln: &mut Vec<NodeId>,
    ws: WhiteSpace,
    fonts: &FontBook,
    direct: &mut Vec<diting_taffy::tree::NodeId>,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    run_wrappers: &mut std::collections::HashSet<diting_taffy::tree::NodeId>,
) {
    if ls.is_empty() {
        return;
    }
    let take_segs = std::mem::take(ls);
    let take_nodes = std::mem::take(ln);
    let all_text = take_segs.iter().all(|s| matches!(s, RunSeg::Text(..)));
    if all_text {
        let text: String = take_segs
            .iter()
            .map(|s| match s {
                RunSeg::Text(t, ..) => t.as_str(),
                _ => "",
            })
            .collect();
        let seg_lens: Vec<u32> = take_segs
            .iter()
            .map(|s| match s {
                RunSeg::Text(t, ..) => t.chars().count() as u32,
                _ => 0,
            })
            .collect();
        if let RunSeg::Text(_, fs, bold, color, lh, deco, vs, mono, wsp, w, sc, han) = &take_segs[0]
        {
            if let Ok(leaf) = taffy_tree.new_leaf_with_context(
                float_flow::run_style(),
                TextLeaf::Run {
                    text,
                    font_size: *fs,
                    bold: *bold,
                    color: *color,
                    line_height: *lh,
                    decorations: *deco,
                    baseline_shift: *vs,
                    mono: *mono,
                    word_spacing: *wsp,
                    ws: *w,
                    atomic: false,
                    align: TextAlign::Left,
                    ellipsis: false,
                    line_clamp: None,
                    tokens: std::cell::RefCell::new(None),
                    small_caps: *sc,
                    han: *han,
                    clip_src: take_nodes.first().copied(),
                },
            ) {
                text_src::register(leaf, text_src::seg_ranges(&take_nodes, &seg_lens));
                direct.push(leaf);
            }
        }
        return;
    }
    let mut lvs: Vec<diting_taffy::tree::NodeId> = Vec::new();
    let mut nit = take_nodes.into_iter();
    for sg in take_segs {
        match sg {
            RunSeg::Text(t, fs, bold, color, lh, deco, vs, mono, wsp, _, sc, han) => {
                text_src::set_cur(nit.next());
                lvs.extend(build_word_leaves(
                    &t, fs, bold, color, lh, deco, vs, mono, wsp, sc, han, fonts, taffy_tree,
                ));
                text_src::set_cur(None);
            }
            RunSeg::Nodes(ns) => lvs.extend(ns),
        }
    }
    if !lvs.is_empty() {
        if ws.no_soft_wrap() {
            pin_leaf_widths(taffy_tree, &lvs);
        }
        if let Ok(wrapper) = taffy_tree.new_with_children(run_wrapper_style(ws), &lvs) {
            run_wrappers.insert(wrapper);
            direct.push(wrapper);
        }
    }
}

/// Flush a mixed inline run whose `white-space` preserves newlines (`pre`,
/// `pre-wrap`, `pre-line`, `break-spaces`) by splitting `RunSeg::Text` at `\n`
/// so hard line breaks stack vertically rather than collapsing into a single
/// `NoWrap` horizontal flex row.
#[allow(clippy::too_many_arguments)]
pub(crate) fn flush_pre_multiline_run(
    segs: Vec<RunSeg>,
    mut pending_it: impl Iterator<Item = NodeId>,
    ws: WhiteSpace,
    fonts: &FontBook,
    direct: &mut Vec<diting_taffy::tree::NodeId>,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    run_wrappers: &mut std::collections::HashSet<diting_taffy::tree::NodeId>,
) {
    let mut line_segs: Vec<RunSeg> = Vec::new();
    let mut line_nodes: Vec<NodeId> = Vec::new();
    for seg in segs {
        match seg {
            RunSeg::Text(t, fs, bold, color, lh, deco, vs, mono, wsp, w, sc, han) => {
                let node_opt = pending_it.next();
                let norm = t.replace("\r\n", "\n").replace('\r', "\n");
                if line_segs.is_empty() {
                    if let Some(last_nl) = norm.rfind('\n') {
                        let prefix = &norm[..last_nl];
                        let tail = &norm[last_nl + 1..];
                        if !prefix.is_empty() {
                            if let Some(n) = node_opt {
                                line_nodes.push(n);
                            }
                            line_segs.push(RunSeg::Text(
                                prefix.to_string(),
                                fs,
                                bold,
                                color,
                                lh,
                                deco,
                                vs,
                                mono,
                                wsp,
                                w,
                                sc,
                                han,
                            ));
                            flush_pre_line(
                                &mut line_segs,
                                &mut line_nodes,
                                ws,
                                fonts,
                                direct,
                                taffy_tree,
                                run_wrappers,
                            );
                        } else if let Some(strut) = br_strut_leaf(taffy_tree, lh) {
                            direct.push(strut);
                        }
                        if !tail.is_empty() {
                            if let Some(n) = node_opt {
                                line_nodes.push(n);
                            }
                            line_segs.push(RunSeg::Text(
                                tail.to_string(),
                                fs,
                                bold,
                                color,
                                lh,
                                deco,
                                vs,
                                mono,
                                wsp,
                                w,
                                sc,
                                han,
                            ));
                        }
                        continue;
                    }
                }
                let mut parts = norm.split('\n').peekable();
                while let Some(part) = parts.next() {
                    if !part.is_empty() {
                        if let Some(n) = node_opt {
                            line_nodes.push(n);
                        }
                        line_segs.push(RunSeg::Text(
                            part.to_string(),
                            fs,
                            bold,
                            color,
                            lh,
                            deco,
                            vs,
                            mono,
                            wsp,
                            w,
                            sc,
                            han,
                        ));
                    }
                    if parts.peek().is_some() {
                        if line_segs.is_empty() {
                            if let Some(strut) = br_strut_leaf(taffy_tree, lh) {
                                direct.push(strut);
                            }
                        } else {
                            flush_pre_line(
                                &mut line_segs,
                                &mut line_nodes,
                                ws,
                                fonts,
                                direct,
                                taffy_tree,
                                run_wrappers,
                            );
                        }
                    }
                }
            }
            RunSeg::Nodes(ns) => line_segs.push(RunSeg::Nodes(ns)),
        }
    }
    flush_pre_line(
        &mut line_segs,
        &mut line_nodes,
        ws,
        fonts,
        direct,
        taffy_tree,
        run_wrappers,
    );
}
