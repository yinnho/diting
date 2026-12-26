//! Element box build: `build_element` and the normal-flow sibling dispatch.
//!
//! Tables, float zones, the flow column and `layout_solve_rooted` still
//! call `build_element`. `build_normal_sibling` is the same dispatch, for a
//! caller that appends one child at a time. This module names those callers'
//! helpers.

use std::collections::HashMap;

use diting_css::{
    AlignContentMode, ComputedStyle, Display as CssDisplay, PositionMode, TextAlign,
    TextDecorations, TextOverflow, TextTransform, WhiteSpace,
};
use diting_dom::tree::{DomTree, NodeId};
use diting_taffy::prelude::{AlignItems, Display, FlexDirection, JustifyContent};

use crate::composed::{is_suppressed_html_noscript, render_children};
use crate::counters::wrap_q_quotes;
use crate::float_flow;
use crate::float_zone::build_float_zone;
use crate::flow_tree::FlowTree as TaffyTree;
use crate::image::DecodedImage;
use crate::pseudo::append_pseudo_leaves;
use crate::replaced::{build_replaced_leaf, is_replaced_tag, pct_height_resolves};
use crate::style_map::{resolve_sizing_keywords, to_taffy_style};
use crate::table::{TableBuildMeta, build_table};
use crate::text::{self, FontBook};
use crate::text_ctx::{
    ResolvedTextCtx, resolve_text_context, resolve_text_context_for_children_of,
};
use crate::text_run::{
    TextLeaf, blockifies_for_block_child, br_strut_leaf_dir, build_word_leaves,
    collapse_adjacent_sibling_margins, empty_inline_anchor, fix_flex_basis_carry, font_context,
    ifc_white_space, is_alignment_promote, leaf_descent, pin_leaf_widths, run_wrapper_style,
    run_wrapper_style_dir, stretch_block_children_in_aligned_parent, take_shy_run_leaf,
    unwrap_inline_run_wrappers, ws_rank,
};
use crate::text_src::{self, collapse_run_whitespace, trim_run_edge_whitespace};

const MAX_BUILD_DEPTH: usize = 128;

thread_local! {
    static BUILD_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct BuildDepthGuard;
impl Drop for BuildDepthGuard {
    fn drop(&mut self) {
        BUILD_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_element(
    tree: &DomTree,
    id: NodeId,
    styles: &HashMap<NodeId, ComputedStyle>,
    images: &HashMap<NodeId, DecodedImage>,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &mut HashMap<diting_taffy::tree::NodeId, NodeId>,
    flattened: &mut HashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    run_wrappers: &mut std::collections::HashSet<diting_taffy::tree::NodeId>,
    meta: &mut TableBuildMeta,
) -> Option<diting_taffy::tree::NodeId> {
    build_element_with_ctx(
        tree,
        id,
        styles,
        images,
        fonts,
        taffy_tree,
        node_map,
        flattened,
        run_wrappers,
        meta,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_element_with_ctx(
    tree: &DomTree,
    id: NodeId,
    styles: &HashMap<NodeId, ComputedStyle>,
    images: &HashMap<NodeId, DecodedImage>,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &mut HashMap<diting_taffy::tree::NodeId, NodeId>,
    flattened: &mut HashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    run_wrappers: &mut std::collections::HashSet<diting_taffy::tree::NodeId>,
    meta: &mut TableBuildMeta,
    parent_ctx: Option<(NodeId, ResolvedTextCtx)>,
) -> Option<diting_taffy::tree::NodeId> {
    let cur_depth = BUILD_DEPTH.with(|d| d.get());
    if cur_depth >= MAX_BUILD_DEPTH {
        return None;
    }
    BUILD_DEPTH.with(|d| d.set(cur_depth + 1));
    let _depth_guard = BuildDepthGuard;
    // The float environment is a parent-to-child fact: inner reads what
    // the parent decided for THIS element and re-sets it for its own
    // children — restored here so a later sibling never inherits it.
    let env_saved = float_flow::in_env();
    let node = build_element_inner(
        tree,
        id,
        styles,
        images,
        fonts,
        taffy_tree,
        node_map,
        flattened,
        run_wrappers,
        meta,
        parent_ctx,
    );
    float_flow::set_env(env_saved);
    let node = node?;
    append_pseudo_leaves(tree, id, styles, node, fonts, taffy_tree);
    Some(node)
}

// Partition children into block-level elements (direct taffy children)
// and inline runs (text + inline elements). A PURE-text run (only text
// nodes) becomes ONE measured leaf — the same shape blitz gives its
// parley text nodes, whose observable behavior (edge-whitespace collapse,
// greedy wrap, ceiled width) we reproduce in measure_text_leaf. Mixed
// runs fall back to the batch-2b wrapping flex row of word leaves.
pub(crate) enum RunSeg {
    Text(
        String,
        f32,
        bool,
        [u8; 4],
        f32,
        TextDecorations,
        f32,
        bool,
        f32,
        WhiteSpace,
        bool,
        Option<text::HanSlot>,
    ),
    Nodes(Vec<diting_taffy::tree::NodeId>),
}

#[derive(Clone, Copy)]
pub(crate) enum RunOwner<'a> {
    Element {
        id: NodeId,
        style: &'a ComputedStyle,
        elem_ctx: ResolvedTextCtx,
        atomic_container: bool,
        float_host: bool,
        wrap_v2: bool,
    },
    AnonymousColumn {
        font_size: f32,
        lh_elem: f32,
        container_ws: WhiteSpace,
    },
}

struct ChildKind {
    is_text: bool,
    is_br: bool,
    is_replaced: bool,
    is_q: bool,
    display: Option<CssDisplay>,
    inline_level: bool,
    out_of_flow: bool,
}

fn classify_child(
    tree: &DomTree,
    child: NodeId,
    styles: &HashMap<NodeId, ComputedStyle>,
) -> ChildKind {
    let (is_text, is_br, is_replaced, is_q) = tree
        .with_node(child, |n| {
            if n.is_text() {
                (true, false, false, false)
            } else if let Some(e) = n.as_element() {
                let s = e.local.as_str();
                (false, s == "br", is_replaced_tag(s), s == "q")
            } else {
                (false, false, false, false)
            }
        })
        .unwrap_or((false, false, false, false));
    let style = styles.get(&child);
    let display = if !is_text && is_suppressed_html_noscript(tree, child) {
        Some(CssDisplay::None)
    } else {
        style.and_then(|s| s.display).or(if is_text {
            Some(CssDisplay::Inline)
        } else {
            Some(CssDisplay::Block)
        })
    };
    let inline_level =
        matches!(display, Some(CssDisplay::Inline)) && style.is_none_or(|s| s.float_side.is_none());
    let out_of_flow = style.is_some_and(|s| {
        matches!(
            s.position,
            Some(PositionMode::Absolute) | Some(PositionMode::Fixed)
        )
    });
    ChildKind {
        is_text,
        is_br,
        is_replaced,
        is_q,
        display,
        inline_level,
        out_of_flow,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn flush_run_into(
    tree: &DomTree,
    styles: &HashMap<NodeId, ComputedStyle>,
    fonts: &FontBook,
    owner: RunOwner<'_>,
    run_frame: u32,
    run: &mut Vec<RunSeg>,
    direct: &mut Vec<diting_taffy::tree::NodeId>,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    run_wrappers: &mut std::collections::HashSet<diting_taffy::tree::NodeId>,
    clip: Option<NodeId>,
) {
    if run.is_empty() {
        return;
    }
    let mut segs = std::mem::take(run);
    let pending = text_src::drain_pending(run_frame);
    let mut pending_it = pending.iter().copied();
    let is_inline_owner = matches!(
        owner,
        RunOwner::Element { style, .. } if style.display == Some(CssDisplay::Inline)
    );
    let all_text = segs.iter().all(|s| matches!(s, RunSeg::Text(..)));
    let inline_edge_ws = is_inline_owner
        && all_text
        && !segs.iter().any(|s| matches!(s, RunSeg::Text(.., w, _, _) if w.preserves_spaces() || w.preserves_newlines() || w.no_soft_wrap()))
        && segs.iter().any(|s| matches!(s, RunSeg::Text(t, ..) if !t.trim().is_empty()))
        && (segs.first().is_some_and(|s| matches!(s, RunSeg::Text(t, ..) if t.starts_with(char::is_whitespace)))
            || segs.last().is_some_and(|s| matches!(s, RunSeg::Text(t, ..) if t.ends_with(char::is_whitespace))));
    if all_text && !inline_edge_ws {
        let (
            seg_lens,
            text,
            fs,
            bold,
            color,
            lh,
            deco,
            vs,
            mono,
            wsp,
            sc,
            han,
            run_ws,
            preserves_ws,
        ) = if segs.len() == 1 {
            let RunSeg::Text(t, fs, bold, color, lh, deco, vs, mono, wsp, w, sc, han) =
                segs.pop().unwrap()
            else {
                unreachable!()
            };
            let len = t.chars().count() as u32;
            let pres = w.preserves_spaces() || w.preserves_newlines();
            (
                vec![len],
                t,
                fs,
                bold,
                color,
                lh,
                deco,
                vs,
                mono,
                wsp,
                sc,
                han,
                w,
                pres,
            )
        } else {
            let seg_lens: Vec<u32> = segs
                .iter()
                .filter_map(|s| match s {
                    RunSeg::Text(t, ..) => Some(t.chars().count() as u32),
                    _ => None,
                })
                .collect();
            let text = segs
                .iter()
                .map(|s| match s {
                    RunSeg::Text(t, ..) => t.as_str(),
                    _ => "",
                })
                .collect::<String>();
            let RunSeg::Text(_, fs, bold, color, lh, deco, vs, mono, wsp, _, sc, han) = &segs[0]
            else {
                unreachable!()
            };
            let run_ws = segs.iter().fold(WhiteSpace::Normal, |acc, s| match s {
                RunSeg::Text(.., w, _, _) if ws_rank(*w) > ws_rank(acc) => *w,
                _ => acc,
            });
            let pres = segs.iter().any(|s| {
                    matches!(s, RunSeg::Text(.., w, _, _) if w.preserves_spaces() || w.preserves_newlines())
                });
            (
                seg_lens, text, *fs, *bold, *color, *lh, *deco, *vs, *mono, *wsp, *sc, *han,
                run_ws, pres,
            )
        };
        let has_break_marker =
            matches!(owner, RunOwner::Element { .. }) && text.contains('\u{2028}');
        if text.trim().is_empty() && !has_break_marker && !preserves_ws {
            return;
        }
        let (fs, bold, color, lh, deco, vs, mono, wsp, sc, han) =
            (&fs, &bold, &color, &lh, &deco, &vs, &mono, &wsp, &sc, &han);
        let (run_ellipsis, run_clamp, run_align, atomic) = match owner {
            RunOwner::Element { id, style, .. } => {
                // text-overflow / line-clamp act on the OWNING block (#271/#275);
                // text-align is inherited and bakes band-relative alignment (#313).
                let ellipsis = styles.get(&id).is_some_and(|s| {
                    s.clips_descendants() && s.text_overflow == Some(TextOverflow::Ellipsis)
                });
                let clamp = styles.get(&id).and_then(|s| s.clamp_lines());
                let align = styles
                    .get(&id)
                    .and_then(|s| s.physical_text_align())
                    .unwrap_or(TextAlign::Left);
                // An inline ELEMENT's run is the element's box (#313).
                (
                    ellipsis,
                    clamp,
                    align,
                    style.display == Some(CssDisplay::Inline),
                )
            }
            RunOwner::AnonymousColumn { .. } => (false, None, TextAlign::Left, false),
        };
        let tokens = std::cell::RefCell::new(None);
        if crate::web_fonts::has_active_web_fonts() {
            match owner {
                RunOwner::Element { style, .. } => {
                    let cs = clip.and_then(|c| styles.get(&c)).or(Some(style));
                    crate::web_fonts::with_style_web_font(cs, || {
                        let _ = crate::text_run::run_tokens(
                            &text, *fs, *bold, fonts, *mono, *wsp, run_ws, &tokens, *sc, *han,
                        );
                    });
                }
                RunOwner::AnonymousColumn { .. } => {
                    if let Some(target_node) = clip.or_else(|| pending.first().copied()) {
                        crate::web_fonts::with_node_web_font(tree, target_node, styles, || {
                            let _ = crate::text_run::run_tokens(
                                &text, *fs, *bold, fonts, *mono, *wsp, run_ws, &tokens, *sc, *han,
                            );
                        });
                    }
                }
            }
        }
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
                ws: run_ws,
                atomic,
                align: run_align,
                ellipsis: run_ellipsis,
                line_clamp: run_clamp,
                tokens,
                small_caps: *sc,
                han: *han,
                clip_src: clip,
            },
        ) {
            text_src::register(leaf, text_src::seg_ranges(&pending, &seg_lens));
            direct.push(leaf);
        }
        return;
    }
    // A lone plain inline element around the whole run (#314, float
    // hosts only): mount its Run leaf directly instead of wrapping it.
    if let RunOwner::Element { float_host, .. } = owner {
        let content_segs: Vec<&RunSeg> = segs
            .iter()
            .filter(|s| {
                !matches!(s, RunSeg::Text(t, .., w, _, _) if t.trim().is_empty() && !w.preserves_spaces() && !w.preserves_newlines())
            })
            .collect();
        if (float_host || float_flow::in_env())
            && let [RunSeg::Nodes(children)] = &content_segs[..]
            && children.len() == 1
            && matches!(
                taffy_tree.get_node_context(children[0]),
                Some(TextLeaf::Run { ws, .. })
                    if float_host || ws.no_soft_wrap() || ws.preserves_newlines()
            )
        {
            direct.push(children[0]);
            return;
        }
    }
    // #158: the container's own white-space seeds the fold; segment values
    // only pin further (the ranked "any nowrap pins the run" precedent).
    let container_ws = match owner {
        RunOwner::Element { id, .. } => styles
            .get(&id)
            .and_then(|s| s.white_space)
            .unwrap_or(WhiteSpace::Normal),
        RunOwner::AnonymousColumn { container_ws, .. } => container_ws,
    };
    let ws = segs.iter().fold(container_ws, |acc, s| match s {
        RunSeg::Text(.., w, _, _) if ws_rank(*w) > ws_rank(acc) => *w,
        _ => acc,
    });
    if ws.preserves_newlines()
        && segs
            .iter()
            .any(|s| matches!(s, RunSeg::Text(t, ..) if t.contains('\n') || t.contains('\r')))
    {
        crate::pre_run::flush_pre_multiline_run(
            segs,
            pending_it,
            ws,
            fonts,
            direct,
            taffy_tree,
            run_wrappers,
        );
        return;
    }
    let mut leaves: Vec<diting_taffy::tree::NodeId> = Vec::new();
    for seg in segs {
        match seg {
            RunSeg::Text(text, fs, bold, color, lh, deco, vs, mono, wsp, _, sc, han) => {
                let node_opt = pending_it.next();
                text_src::set_cur(node_opt);
                let mut emit_words = || {
                    leaves.extend(build_word_leaves(
                        &text, fs, bold, color, lh, deco, vs, mono, wsp, sc, han, fonts, taffy_tree,
                    ));
                };
                match owner {
                    RunOwner::Element { style, .. } => {
                        let cs = node_opt.and_then(|n| styles.get(&n)).or(Some(style));
                        crate::web_fonts::with_style_web_font(cs, emit_words);
                    }
                    RunOwner::AnonymousColumn { .. } => {
                        if let Some(target_node) = node_opt {
                            crate::web_fonts::with_node_web_font(
                                tree,
                                target_node,
                                styles,
                                emit_words,
                            );
                        } else {
                            emit_words();
                        }
                    }
                }
                text_src::set_cur(None);
            }
            RunSeg::Nodes(nodes) => leaves.extend(nodes),
        }
    }
    collapse_run_whitespace(taffy_tree, &mut leaves);
    if !is_inline_owner {
        trim_run_edge_whitespace(taffy_tree, &mut leaves);
    }
    if !leaves.is_empty() {
        if ws.no_soft_wrap() {
            pin_leaf_widths(taffy_tree, &leaves);
        }
        let is_vert_owner = matches!(
            owner,
            RunOwner::Element { style, .. }
                if crate::style_map::is_vertical_writing_mode(style)
        );
        let mut wstyle = run_wrapper_style_dir(ws, is_vert_owner);
        // #313: the host's center/right text-align rides the wrapper's justify.
        if let RunOwner::Element { id, .. } = owner {
            match styles.get(&id).and_then(|s| s.physical_text_align()) {
                Some(TextAlign::Center) => wstyle.justify_content = JustifyContent::CENTER,
                Some(TextAlign::Right) => wstyle.justify_content = JustifyContent::FLEX_END,
                _ => {}
            }
        }
        if let Ok(wrapper) = taffy_tree.new_with_children(wstyle, &leaves) {
            run_wrappers.insert(wrapper);
            direct.push(wrapper);
        }
    }
}

#[inline(never)]
fn disable_flex_shrink(taffy_tree: &mut TaffyTree<TextLeaf>, node: diting_taffy::tree::NodeId) {
    if let Ok(mut ls) = taffy_tree.style(node).cloned() {
        ls.flex_shrink = 0.0;
        let _ = taffy_tree.set_style(node, ls);
    }
}

/// The non-float child partition shared by `build_element_inner` and
/// `flow_column::build_flow_column`: block-level children mount directly,
/// inline content gathers into runs flushed as measured leaves.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_flow_children(
    tree: &DomTree,
    styles: &HashMap<NodeId, ComputedStyle>,
    images: &HashMap<NodeId, DecodedImage>,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &mut HashMap<diting_taffy::tree::NodeId, NodeId>,
    flattened: &mut HashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    run_wrappers: &mut std::collections::HashSet<diting_taffy::tree::NodeId>,
    meta: &mut TableBuildMeta,
    child_ids: &[NodeId],
    owner: RunOwner<'_>,
    run_frame: u32,
    direct: &mut Vec<diting_taffy::tree::NodeId>,
    run: &mut Vec<RunSeg>,
    run_clip: &mut Option<NodeId>,
) {
    let (font_size, lh_elem, atomic_container, float_host, wrap_v2, parent_ctx, owner_id) =
        match owner {
            RunOwner::Element {
                id,
                elem_ctx,
                atomic_container,
                float_host,
                wrap_v2,
                ..
            } => (
                elem_ctx.font_size,
                elem_ctx.line_height,
                atomic_container,
                float_host,
                wrap_v2,
                Some((id, elem_ctx)),
                Some(id),
            ),
            RunOwner::AnonymousColumn {
                font_size, lh_elem, ..
            } => (font_size, lh_elem, false, false, false, None, None),
        };
    for &child in child_ids {
        let ChildKind {
            is_text,
            is_br,
            is_replaced,
            is_q,
            display: child_display,
            inline_level,
            out_of_flow,
        } = classify_child(tree, child, styles);
        if !is_text && child_display == Some(CssDisplay::None) {
            continue;
        } // hidden: no box, must not cut the run
        if is_br && !out_of_flow {
            // #275: inside an armed clamp the br folds into the run as a U+2028 marker.
            if owner_id.is_some_and(|id| styles.get(&id).is_some_and(|s| s.clamp_lines().is_some()))
            {
                let ctx = resolve_text_context(tree, child, styles, fonts);
                let has_own = styles.contains_key(&child);
                let fs = if has_own { ctx.font_size } else { font_size };
                let lh = if has_own { ctx.line_height } else { lh_elem };
                text_src::note_seg(run_frame, child);
                run.push(RunSeg::Text(
                    "\u{2028}".to_string(),
                    fs,
                    ctx.bold,
                    ctx.color,
                    lh,
                    ctx.decorations,
                    ctx.valign_shift,
                    ctx.mono,
                    ctx.word_spacing,
                    ctx.white_space,
                    ctx.small_caps,
                    ctx.han,
                ));
                continue;
            }
            // #146: flush, then a strut only for an EMPTY ended line.
            let line_has_content = run.iter().any(|seg| match seg {
                RunSeg::Text(t, ..) => !t.trim().is_empty(),
                RunSeg::Nodes(n) if owner_id.is_some() => n.iter().any(|&node| {
                    taffy_tree.get_node_context(node).is_some()
                        || taffy_tree.children(node).is_ok_and(|c| !c.is_empty())
                        || taffy_tree.style(node).is_ok_and(|s| {
                            s.size.width != diting_taffy::prelude::length(0.0)
                                || s.size.height != diting_taffy::prelude::length(0.0)
                        })
                }),
                RunSeg::Nodes(n) => !n.is_empty(),
            });
            flush_run_into(
                tree,
                styles,
                fonts,
                owner,
                run_frame,
                run,
                direct,
                taffy_tree,
                run_wrappers,
                run_clip.take(),
            );
            if !line_has_content && child_display != Some(CssDisplay::None) {
                let (_, _, lh) = font_context(tree, child, styles, fonts);
                let is_vert = matches!(
                    owner,
                    RunOwner::Element { style, .. }
                        if crate::style_map::is_vertical_writing_mode(style)
                );
                if let Some(strut) = br_strut_leaf_dir(taffy_tree, lh, is_vert) {
                    node_map.insert(strut, child);
                    direct.push(strut);
                }
            }
            continue;
        }
        if !is_text && is_replaced {
            let inline_atom = inline_level || child_display == Some(CssDisplay::InlineBlock);
            let floated = wrap_v2
                && styles
                    .get(&child)
                    .is_some_and(|s| s.float_side.is_some() || s.clear_side.is_some());
            let sd = if inline_atom && !atomic_container && !out_of_flow && !floated {
                strut_descent_for(tree, child, styles, fonts)
            } else {
                0.0
            };
            let leaf = build_replaced_leaf(tree, child, styles, images, taffy_tree, node_map, sd);
            if let Some(leaf) = leaf {
                if inline_atom && !atomic_container && !out_of_flow && !floated {
                    // Inline-level replaced atoms inside an anonymous inline-run
                    // flex wrapper must keep their intrinsic/specified width
                    // rather than flex-shrinking to the line width (CSS 2.1 §10.3.2).
                    disable_flex_shrink(taffy_tree, leaf);
                    run.push(RunSeg::Nodes(vec![leaf]));
                } else {
                    flush_run_into(
                        tree,
                        styles,
                        fonts,
                        owner,
                        run_frame,
                        run,
                        direct,
                        taffy_tree,
                        run_wrappers,
                        run_clip.take(),
                    );
                    direct.push(leaf);
                    if floated {
                        float_flow::mark(taffy_tree, leaf, styles.get(&child));
                    }
                }
            }
            continue;
        }
        if is_text {
            let (text, child_parent) = tree
                .with_node(child, |n| {
                    (
                        n.text_content_of_text_node().unwrap_or("").to_string(),
                        n.parent,
                    )
                })
                .unwrap_or_default();
            let has_own = styles.contains_key(&child);
            let ctx = match owner {
                RunOwner::Element { id, elem_ctx, .. } if child_parent == Some(id) && !has_own => {
                    elem_ctx
                }
                _ => resolve_text_context(tree, child, styles, fonts),
            };
            let text = if ctx.text_transform == TextTransform::None {
                text
            } else {
                text::apply_text_transform(&text, ctx.text_transform)
            };
            let fs = if has_own { ctx.font_size } else { font_size };
            let lh = if has_own { ctx.line_height } else { lh_elem };
            *run_clip = Some(child);
            text_src::note_seg(run_frame, child);
            run.push(RunSeg::Text(
                text,
                fs,
                ctx.bold,
                ctx.color,
                lh,
                ctx.decorations,
                ctx.valign_shift,
                ctx.mono,
                ctx.word_spacing,
                ctx.white_space,
                ctx.small_caps,
                ctx.han,
            ));
        } else if child_display == Some(CssDisplay::InlineBlock)
            && !atomic_container
            && !out_of_flow
        {
            if let Some(sub) = build_element_with_ctx(
                tree,
                child,
                styles,
                images,
                fonts,
                taffy_tree,
                node_map,
                flattened,
                run_wrappers,
                meta,
                parent_ctx,
            ) {
                run.push(RunSeg::Nodes(vec![sub]));
            }
        } else if inline_level
            && !atomic_container
            && !out_of_flow
            && !blockifies_for_block_child(tree, child, styles)
        {
            let sub = build_element_with_ctx(
                tree,
                child,
                styles,
                images,
                fonts,
                taffy_tree,
                node_map,
                flattened,
                run_wrappers,
                meta,
                parent_ctx,
            );
            if let Some(sub) = sub {
                let mut sub_children: Vec<_> =
                    taffy_tree.children(sub).unwrap_or_default().to_vec();
                if is_q {
                    wrap_q_quotes(
                        tree,
                        child,
                        "q",
                        styles,
                        fonts,
                        taffy_tree,
                        &mut sub_children,
                    );
                }
                // #313: a pre* inline among OTHER content beside a float explodes at hard breaks.
                let explode = owner_id.is_some()
                    && (float_host || float_flow::in_env())
                    && (run.iter().any(|seg| match seg {
                        RunSeg::Text(tx, .., w, _, _) => {
                            !tx.trim().is_empty() || w.preserves_spaces() || w.preserves_newlines()
                        }
                        RunSeg::Nodes(n) => !n.is_empty(),
                    }) || {
                        let mut past = false;
                        child_ids.iter().any(|&sib| {
                            if sib == child {
                                past = true;
                                return false;
                            }
                            if !past {
                                return false;
                            }
                            if tree.with_node(sib, |n| n.is_text()).unwrap_or(false) {
                                tree.with_node(sib, |n| {
                                    n.text_content_of_text_node()
                                        .is_some_and(|tx| !tx.trim().is_empty())
                                }) == Some(true)
                            } else {
                                styles.get(&sib).is_some_and(|s| {
                                    s.display.unwrap_or(CssDisplay::Block) == CssDisplay::Inline
                                })
                            }
                        })
                    })
                    && styles
                        .get(&child)
                        .and_then(|s| s.white_space)
                        .is_some_and(|w| w.preserves_newlines())
                    && sub_children.len() == 1
                    && matches!(
                        taffy_tree.get_node_context(sub_children[0]),
                        Some(TextLeaf::Run { ws, text, .. })
                            if ws.preserves_newlines() && (text.contains('\n') || text.contains('\r'))
                    );
                if explode {
                    let run_leaf = sub_children[0];
                    let ctx = taffy_tree.get_node_context(run_leaf).cloned();
                    let Some(TextLeaf::Run {
                        text,
                        font_size,
                        bold,
                        color,
                        line_height,
                        decorations,
                        baseline_shift,
                        mono,
                        word_spacing,
                        ws,
                        atomic,
                        align,
                        ellipsis,
                        line_clamp,
                        small_caps,
                        han,
                        clip_src,
                        ..
                    }) = ctx
                    else {
                        unreachable!("explode gated on Run");
                    };
                    let orig_segs = text_src::take_building(run_leaf);
                    let _ = taffy_tree.remove(run_leaf);
                    node_map.remove(&sub);
                    let _ = taffy_tree.remove(sub);
                    let normalized = text.replace("\r\n", "\n").replace("\r", "\n");
                    let lines: Vec<&str> = normalized.split('\n').collect();
                    let mut flat: Vec<diting_taffy::tree::NodeId> = Vec::new();
                    let mut char_at = 0u32;
                    for (i, line) in lines.iter().enumerate() {
                        if i > 0 {
                            flush_run_into(
                                tree,
                                styles,
                                fonts,
                                owner,
                                run_frame,
                                run,
                                direct,
                                taffy_tree,
                                run_wrappers,
                                run_clip.take(),
                            );
                            char_at += 1;
                        }
                        let line_len = line.chars().count() as u32;
                        if let Ok(leaf) = taffy_tree.new_leaf_with_context(
                            float_flow::run_style(),
                            TextLeaf::Run {
                                text: (*line).to_string(),
                                font_size,
                                bold,
                                color,
                                line_height,
                                decorations,
                                baseline_shift,
                                mono,
                                word_spacing,
                                ws,
                                atomic,
                                align,
                                ellipsis,
                                line_clamp,
                                tokens: std::cell::RefCell::new(None),
                                small_caps,
                                han,
                                clip_src,
                            },
                        ) {
                            if let Some(ref segs) = orig_segs {
                                let from = char_at as i64;
                                let to = from + line_len as i64;
                                let sliced: Vec<(NodeId, i32, u32)> = segs
                                    .iter()
                                    .filter_map(|(n, s, l)| {
                                        let seg_a = *s as i64;
                                        let seg_b = seg_a + *l as i64;
                                        if seg_a >= to || seg_b <= from {
                                            return None;
                                        }
                                        let a = (seg_a - from).max(0) as i32;
                                        let b = (seg_b.min(to) - from) as i32;
                                        let len = (b - a).max(0) as u32;
                                        (len > 0).then_some((*n, a, len))
                                    })
                                    .collect();
                                text_src::register(leaf, sliced);
                            }
                            flat.push(leaf);
                            run.push(RunSeg::Nodes(vec![leaf]));
                        }
                        char_at += line_len;
                    }
                    if !flat.is_empty() {
                        flattened.insert(child, flat);
                    }
                } else {
                    node_map.remove(&sub);
                    let _ = taffy_tree.remove(sub);
                    let enclosing_nowrap = match owner {
                        RunOwner::Element { style, .. } => style
                            .white_space
                            .unwrap_or(WhiteSpace::Normal)
                            .no_soft_wrap(),
                        RunOwner::AnonymousColumn { container_ws, .. } => {
                            container_ws.no_soft_wrap()
                        }
                    };
                    let sub_children = unwrap_inline_run_wrappers(
                        taffy_tree,
                        run_wrappers,
                        sub_children,
                        enclosing_nowrap,
                    );
                    let inflow_flat: Vec<_> = sub_children
                        .iter()
                        .copied()
                        .filter(|&n| {
                            !taffy_tree.style(n).is_ok_and(|s| {
                                s.position == diting_taffy::style::Position::Absolute
                                    || s.float != diting_taffy::style::Float::None
                            }) && !node_map
                                .get(&n)
                                .and_then(|d| styles.get(d))
                                .is_some_and(|cs| cs.float_side.is_some())
                        })
                        .collect();
                    if let Some((tn, text, fs, bold, color, lh, deco, vs, mono, wsp, ws, sc, han)) =
                        take_shy_run_leaf(taffy_tree, &sub_children, &inflow_flat)
                    {
                        text_src::note_seg(run_frame, tn);
                        run.push(RunSeg::Text(
                            text, fs, bold, color, lh, deco, vs, mono, wsp, ws, sc, han,
                        ));
                    } else if owner_id.is_none() || !sub_children.is_empty() {
                        run.push(RunSeg::Nodes(sub_children));
                        if !inflow_flat.is_empty() {
                            flattened.insert(child, inflow_flat);
                        }
                    } else if let Some(anchor) =
                        empty_inline_anchor(tree, child, styles, fonts, taffy_tree)
                    {
                        run.push(RunSeg::Nodes(vec![anchor]));
                        flattened.insert(child, vec![anchor]);
                    }
                }
            }
        } else {
            flush_run_into(
                tree,
                styles,
                fonts,
                owner,
                run_frame,
                run,
                direct,
                taffy_tree,
                run_wrappers,
                run_clip.take(),
            );
            if let Some(node) = build_element_with_ctx(
                tree,
                child,
                styles,
                images,
                fonts,
                taffy_tree,
                node_map,
                flattened,
                run_wrappers,
                meta,
                parent_ctx,
            ) {
                if owner_id.is_some() && float_flow::enabled() {
                    float_flow::mark(taffy_tree, node, styles.get(&child));
                }
                direct.push(node);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_element_inner(
    tree: &DomTree,
    id: NodeId,
    styles: &HashMap<NodeId, ComputedStyle>,
    images: &HashMap<NodeId, DecodedImage>,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &mut HashMap<diting_taffy::tree::NodeId, NodeId>,
    flattened: &mut HashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    run_wrappers: &mut std::collections::HashSet<diting_taffy::tree::NodeId>,
    meta: &mut TableBuildMeta,
    parent_ctx: Option<(NodeId, ResolvedTextCtx)>,
) -> Option<diting_taffy::tree::NodeId> {
    // #187: an element missing from the styles map used to fall to
    // ComputedStyle::default(), whose display is None ≠ Some(None) — the
    // gate below passed and raw-text elements (<style>/<script>) laid
    // their text as visible runs (baidu homepage's injected styles
    // surfaced as body text at the top-left). A coverage gap now renders
    // hidden: a blank box beats leaked CSS text. The author-override path
    // (an explicit display present in the map) is untouched.
    let raw_style = styles.get(&id)?;
    if raw_style.display == Some(CssDisplay::None) || is_suppressed_html_noscript(tree, id) {
        return None;
    }
    let style: std::borrow::Cow<'_, ComputedStyle> = if raw_style.display
        == Some(CssDisplay::Inline)
        && (raw_style.float_side.is_some()
            || matches!(
                raw_style.position,
                Some(PositionMode::Absolute | PositionMode::Fixed)
            )
            || blockifies_for_block_child(tree, id, styles))
    {
        let mut blockified = raw_style.clone();
        blockified.display = Some(CssDisplay::Block);
        std::borrow::Cow::Owned(blockified)
    } else {
        std::borrow::Cow::Borrowed(raw_style)
    };
    let elem_kind = tree.with_node(id, |n| {
        n.as_element().map(|e| {
            let t = e.local.as_str();
            (is_replaced_tag(t), t == "button")
        })
    });
    let (is_replaced, is_button) = elem_kind.flatten().unwrap_or((false, false));
    // Reached directly (root, or a replaced element someone recursed into):
    // replaced boxes own no layout children.
    if is_replaced {
        return build_replaced_leaf(tree, id, styles, images, taffy_tree, node_map, 0.0);
    }

    // --- table layout (display:table family) ------------------------------
    // A table dispatches here BEFORE the block/inline partition: its rows
    // are reified as flex rows of cells, never run through the flow logic.
    if style.display == Some(CssDisplay::Table) {
        return build_table(
            tree,
            id,
            &style,
            styles,
            images,
            fonts,
            taffy_tree,
            node_map,
            flattened,
            run_wrappers,
            meta,
        );
    }

    // Shadow hosts render their shadow tree here (composed-tree children;
    // unassigned light children and slot boxes never build).
    // #313: a plain block inside a wrap host's block flow inherits its
    // floats — in CSS only BFC boundaries stop line boxes from owing the
    // ancestor floats a band. A static, non-floated block is such a
    // passthrough; everything else (flex/grid/table, abspos/fixed,
    // floats) starts a fresh context.
    let in_float_env = float_flow::in_env()
        && style.display == Some(CssDisplay::Block)
        && !matches!(
            style.position,
            Some(PositionMode::Absolute) | Some(PositionMode::Fixed)
        )
        && style.float_side.is_none();
    let child_ids: Vec<NodeId> = render_children(tree, id);
    let wrap_v2 = float_flow::eligible(tree, styles, id, &style, &child_ids);
    // Children see the host's floats — or the environment the host itself
    // inherited as a plain block.
    float_flow::set_env(wrap_v2 || in_float_env);
    // #314: beside real floats a lone plain inline element mounts directly
    // (its run leaf then takes the float slots like bare text). Anywhere
    // else the wrapper keeps the span's box content-driven — its own
    // width, scrollWidth overflow — which is the geometry spans owe.
    let float_host = wrap_v2
        && child_ids.iter().any(|cid| {
            styles
                .get(cid)
                .is_some_and(|s| s.float_side.is_some() && s.display != Some(CssDisplay::None))
        });

    // In a flex/grid container every element child is blockified into its own
    // item (CSS flex-item blockification); runs only form in block/inline
    // formatting contexts.
    let atomic_container = matches!(
        style.display,
        Some(CssDisplay::Flex) | Some(CssDisplay::Grid)
    );

    let mut direct: Vec<diting_taffy::tree::NodeId> = Vec::new();
    let mut run: Vec<RunSeg> = Vec::new();
    let mut run_clip: Option<NodeId> = None;
    let run_frame = text_src::new_frame();

    let elem_ctx = match parent_ctx {
        Some((pid, pctx)) if tree.with_node(id, |n| n.parent).flatten() == Some(pid) => {
            pctx.step_element(styles.get(&id), fonts)
        }
        _ => resolve_text_context_for_children_of(tree, id, styles, fonts),
    };
    let font_size = elem_ctx.font_size;
    let lh_elem = elem_ctx.line_height;
    let owner = RunOwner::Element {
        id,
        style: &style,
        elem_ctx,
        atomic_container,
        float_host,
        wrap_v2,
    };

    // --- float zone (batch 8b/8c/8h) -------------------------------------
    // taffy has no floats, so float shapes are REIFIED at tree-build time
    // (upstream obscura-render's build_children_with_float_zone):
    // - A RUN of ≥2 consecutive same-side floats (whitespace between them
    //   allowed) becomes ONE wrapping flex row (8c).
    // - A single float plus following siblings becomes [float | anonymous
    //   flow column]: the column takes the remaining width (8b).
    // - A `clear` sibling ends a zone and stays in normal flow after it.
    // - Zones interleave with normal siblings in DOCUMENT order (8h).
    let is_float_child = |cid: &NodeId| -> bool {
        styles
            .get(cid)
            .is_some_and(|s| s.float_side.is_some() && s.display != Some(CssDisplay::None))
    };
    if !wrap_v2 && style.display != Some(CssDisplay::Inline) && child_ids.iter().any(is_float_child)
    {
        if let Some(done) = build_float_zone(
            tree,
            id,
            styles,
            images,
            fonts,
            taffy_tree,
            node_map,
            flattened,
            run_wrappers,
            meta,
            &style,
            &child_ids,
            atomic_container,
            font_size,
            lh_elem,
            &is_float_child,
            &mut direct,
        ) {
            return Some(done);
        }
    } else {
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
            &child_ids,
            owner,
            run_frame,
            &mut direct,
            &mut run,
            &mut run_clip,
        );
    }
    flush_run_into(
        tree,
        styles,
        fonts,
        owner,
        run_frame,
        &mut run,
        &mut direct,
        taffy_tree,
        run_wrappers,
        run_clip.take(),
    );
    // Sibling margin normalization runs over the FINAL child list of every
    // container (see collapse_adjacent_sibling_margins: fixes the
    // border/padding separation rule taffy's native block collapse lacks,
    // and supplies collapsing for flex stand-in parents).
    collapse_adjacent_sibling_margins(taffy_tree, styles, node_map, &direct);
    // #220: the flex-basis px carry needs this container's main axis —
    // only the parent knows it (see fix_flex_basis_carry).
    fix_flex_basis_carry(taffy_tree, &style, styles, node_map, &direct);

    let pct_h = matches!(
        style.height,
        Some(diting_css::Length::Percent(_) | diting_css::Length::Calc { .. })
    ) && pct_height_resolves(tree, styles, id);
    let mut taffy_style = to_taffy_style(&style, pct_h);
    crate::scrollbars::apply(tree, styles, id, raw_style, &mut taffy_style);
    let btn_box = matches!(
        style.display,
        Some(CssDisplay::Block | CssDisplay::InlineBlock)
    );
    if is_button && btn_box && !(wrap_v2 || in_float_env) {
        if taffy_style.display != Display::Flex {
            taffy_style.display = Display::Flex;
            taffy_style.flex_direction = FlexDirection::Column;
        }
        use AlignContentMode as AC;
        taffy_style.justify_content = match style.align_content {
            Some(AC::FlexStart | AC::Start) => JustifyContent::FLEX_START,
            Some(AC::FlexEnd | AC::End) => JustifyContent::FLEX_END,
            _ => JustifyContent::CENTER,
        };
    }
    // #313: the wrap path keeps the host a plain block container — taffy
    // floats only exist in its block algorithm, and the flex-column promote
    // would demote them to misaligned flex items. Line alignment moves into
    // float_lines: the host's runs carry the physical text-align and shift
    // inside their float slots. A plain block AROUND floats (a centered p
    // beside the host's float, #314 tail) demotes for the same reason:
    // taffy hands the BlockContext only down a block chain, so the promote
    // would cut its lines out of the band — its alignment rides the run
    // wrapper's justify instead.
    let vert_rtl_promoted =
        taffy_style.display == Display::Flex && crate::style_map::is_non_scrolling_vert_rtl(&style);
    if (wrap_v2 || in_float_env) && (is_alignment_promote(&taffy_style) || vert_rtl_promoted) {
        taffy_style.display = Display::Block;
        taffy_style.flex_direction = FlexDirection::default();
        taffy_style.align_items = AlignItems::default();
        taffy_style.justify_content = JustifyContent::default();
    }
    if is_alignment_promote(&taffy_style) {
        let vert_rl = crate::style_map::is_non_scrolling_vert_rl(&style);
        stretch_block_children_in_aligned_parent(taffy_tree, node_map, styles, &direct, vert_rl);
    }
    let node = if direct.is_empty() {
        taffy_tree.new_leaf(taffy_style).ok()?
    } else {
        taffy_tree.new_with_children(taffy_style, &direct).ok()?
    };
    node_map.insert(node, id);
    resolve_sizing_keywords(taffy_tree, node, &style, fonts);
    Some(node)
}

/// Strut descent for an inline-level replaced atom: the descent of the
/// element's inherited font context (the strut IS a zero-width glyph of the
/// line's font). Block-level replaced boxes pass 0.
pub(crate) fn strut_descent_for(
    tree: &DomTree,
    id: NodeId,
    styles: &HashMap<NodeId, ComputedStyle>,
    fonts: &FontBook,
) -> f32 {
    let (fs, bold, _) = font_context(tree, id, styles, fonts);
    // Whole-pixel pad so the padded leaf height survives taffy's integer
    // rounding exactly and collect's subtract-back lands on the true box.
    leaf_descent(fonts, fs, bold).ceil()
}

/// Build one child into its parent's normal-flow child list — the same
/// replaced/text/inline-run/block dispatch as build_element's main loop,
/// factored out so the float-zone branches (8b/8c) can append zone-external
/// siblings without duplicating the body. Runs are flushed internally (the
/// float branches interleave zone rows between siblings, so a shared pending
/// run across calls would misorder).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_normal_sibling(
    child: NodeId,
    tree: &DomTree,
    styles: &HashMap<NodeId, ComputedStyle>,
    images: &HashMap<NodeId, DecodedImage>,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &mut HashMap<diting_taffy::tree::NodeId, NodeId>,
    flattened: &mut HashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    run_wrappers: &mut std::collections::HashSet<diting_taffy::tree::NodeId>,
    meta: &mut TableBuildMeta,
    atomic_container: bool,
    font_size: f32,
    line_height: f32,
    direct: &mut Vec<diting_taffy::tree::NodeId>,
) {
    let ChildKind {
        is_text,
        is_replaced,
        is_q,
        display: child_display,
        inline_level,
        out_of_flow,
        ..
    } = classify_child(tree, child, styles);
    if !is_text && child_display == Some(CssDisplay::None) {
        return;
    } // hidden: no box, must not cut the run
    if !is_text && is_replaced {
        // A replaced element whose display resolves to any inline flavor
        // (UA-sheet inline-block for form controls included) is an inline
        // atom: it joins the text run instead of becoming a block sibling.
        let inline_atom = inline_level || child_display == Some(CssDisplay::InlineBlock);
        if inline_atom && !atomic_container && !out_of_flow {
            let sd = strut_descent_for(tree, child, styles, fonts);
            if let Some(leaf) =
                build_replaced_leaf(tree, child, styles, images, taffy_tree, node_map, sd)
            {
                disable_flex_shrink(taffy_tree, leaf);
                // A lone inline atom still gets the wrapping-run stand-in so
                // it lays out on the text baseline path like the main loop.
                if let Ok(wrapper) = taffy_tree.new_with_children(
                    run_wrapper_style(ifc_white_space(tree, styles, child, false)),
                    &[leaf],
                ) {
                    run_wrappers.insert(wrapper);
                    direct.push(wrapper);
                }
            }
        } else if let Some(leaf) =
            build_replaced_leaf(tree, child, styles, images, taffy_tree, node_map, 0.0)
        {
            direct.push(leaf);
        }
        return;
    }
    if !is_text
        && child_display == Some(CssDisplay::InlineBlock)
        && !atomic_container
        && !out_of_flow
    {
        // Atomic inline-level box (obscura#750 family): keeps its own subtree
        // box and gets the wrapping-run stand-in so it sits on the text line
        // path like a replaced atom, sized shrink-to-fit by the parent run.
        if let Some(sub) = build_element(
            tree,
            child,
            styles,
            images,
            fonts,
            taffy_tree,
            node_map,
            flattened,
            run_wrappers,
            meta,
        ) && let Ok(wrapper) = taffy_tree.new_with_children(
            run_wrapper_style(ifc_white_space(tree, styles, child, false)),
            &[sub],
        ) {
            run_wrappers.insert(wrapper);
            direct.push(wrapper);
        }
        return;
    }
    if is_text
        || (inline_level
            && !atomic_container
            && !out_of_flow
            && !blockifies_for_block_child(tree, child, styles))
    {
        // Text and flattenable inlines become their own measured run here:
        // single-segment runs are the overwhelmingly common case at
        // zone boundaries, and build_word_leaves + the run wrapper reproduce
        // the mixed-run path exactly.
        let mut leaves: Vec<diting_taffy::tree::NodeId> = Vec::new();
        if is_text {
            let text = tree
                .with_node(child, |n| {
                    n.text_content_of_text_node().unwrap_or("").to_string()
                })
                .unwrap_or_default();
            let ctx = resolve_text_context(tree, child, styles, fonts);
            // text-transform folds into the string here so measure and paint
            // agree (批240); the DOM keeps the original text.
            let text = if ctx.text_transform == TextTransform::None {
                text
            } else {
                text::apply_text_transform(&text, ctx.text_transform)
            };
            // Formatting-whitespace-only text generates no box (CSS white-
            // space processing — keeps adjoining block margins adjacent).
            if text.trim().is_empty() {
                return;
            }
            let has_own = styles.contains_key(&child);
            let fs = if has_own { ctx.font_size } else { font_size };
            let lh = if has_own {
                ctx.line_height
            } else {
                line_height
            };
            text_src::set_cur(Some(child));
            crate::web_fonts::with_node_web_font(tree, child, styles, || {
                leaves.extend(build_word_leaves(
                    &text,
                    fs,
                    ctx.bold,
                    ctx.color,
                    lh,
                    ctx.decorations,
                    ctx.valign_shift,
                    ctx.mono,
                    ctx.word_spacing,
                    ctx.small_caps,
                    ctx.han,
                    fonts,
                    taffy_tree,
                ));
            });
            text_src::set_cur(None);
        } else {
            let sub = build_element(
                tree,
                child,
                styles,
                images,
                fonts,
                taffy_tree,
                node_map,
                flattened,
                run_wrappers,
                meta,
            );
            if let Some(sub) = sub {
                let mut sub_children: Vec<_> =
                    taffy_tree.children(sub).unwrap_or_default().to_vec();
                if is_q {
                    wrap_q_quotes(
                        tree,
                        child,
                        "q",
                        styles,
                        fonts,
                        taffy_tree,
                        &mut sub_children,
                    );
                }
                // Flattening removes the sub's taffy node (invalidating its
                // SlotMap key) — drop the stale node_map entry with it.
                node_map.remove(&sub);
                let _ = taffy_tree.remove(sub);
                let enclosing_nowrap = ifc_white_space(tree, styles, child, is_text).no_soft_wrap();
                let sub_children = unwrap_inline_run_wrappers(
                    taffy_tree,
                    run_wrappers,
                    sub_children,
                    enclosing_nowrap,
                );
                leaves.extend(sub_children.clone());
                // The element keeps its DOM identity boxless — the union
                // pass after the collect walk rebuilds a rect from the kids.
                if !sub_children.is_empty() {
                    flattened.insert(child, sub_children);
                }
            }
        }
        if !leaves.is_empty() {
            let ws = ifc_white_space(tree, styles, child, is_text);
            if ws.no_soft_wrap() {
                pin_leaf_widths(taffy_tree, &leaves);
            }
            if let Ok(wrapper) = taffy_tree.new_with_children(run_wrapper_style(ws), &leaves) {
                run_wrappers.insert(wrapper);
                direct.push(wrapper);
            }
        }
        return;
    }
    if let Some(node) = build_element(
        tree,
        child,
        styles,
        images,
        fonts,
        taffy_tree,
        node_map,
        flattened,
        run_wrappers,
        meta,
    ) {
        direct.push(node);
    }
}

#[cfg(test)]
mod tests {
    use diting_css::{CssMediaType, parse_stylesheet_for};
    use diting_dom::tree_sink::parse_html;

    use crate::{PaintItem, compute_styles, layout_dom_with_paint_order_and_images};

    #[test]
    fn button_default_centers_horizontally_and_vertically_and_respects_overrides() {
        let html = r#"<html><head><style>body { margin: 0; }</style></head><body>
            <button id="c" style="width:200px;height:92px;padding:0;border:0">擦除</button>
            <button id="cb" style="display:block;width:200px;height:92px;padding:0;border:0">块钮</button>
            <button id="l" style="width:200px;height:92px;padding:0;border:0;text-align:left;align-content:flex-start">L</button>
            <button id="e" style="width:200px;height:92px;padding:0;border:0;align-content:flex-end">B</button>
        </body></html>"#;
        let tree = parse_html(html);
        let rules =
            parse_stylesheet_for("body { margin: 0; }", (800.0, 400.0), CssMediaType::Screen);
        let styles = compute_styles(&tree, &rules, (800.0, 400.0));
        let (rects, items, _, _, _, _) = layout_dom_with_paint_order_and_images(
            &tree,
            &styles,
            &crate::diting_fonts::font_book(),
            800.0,
            400.0,
            None,
            None,
        );

        let rect_of = |sel: &str| {
            let id = tree.query_selector_all(sel).unwrap()[0];
            *rects.get(&id).unwrap()
        };
        let text_xy = |needle: &str| {
            items
                .iter()
                .find_map(|it| match it {
                    PaintItem::Text { text, x, y, .. } if text.trim() == needle => Some((*x, *y)),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing text {needle:?}"))
        };

        for (sel, label) in [("#c", "擦除"), ("#cb", "块钮")] {
            let r = rect_of(sel);
            let (tx, ty) = text_xy(label);
            let rel_x = tx - r.x;
            let rel_y = ty - r.y;
            assert!(
                rel_x > 60.0 && rel_x < 120.0,
                "{sel} button text horizontally centered in 200px box, got rel_x={rel_x}"
            );
            assert!(
                (30.0..=60.0).contains(&rel_y),
                "{sel} button text vertically centered in 92px box, got rel_y={rel_y}"
            );
        }

        let rl = rect_of("#l");
        let (lx, ly) = text_xy("L");
        let rel_lx = lx - rl.x;
        let rel_ly = ly - rl.y;
        assert!(
            rel_lx <= 2.0,
            "text-align:left override aligns left, got rel_x={rel_lx}"
        );
        assert!(
            rel_ly <= 2.0,
            "align-content:flex-start override aligns top, got rel_y={rel_ly}"
        );

        let re = rect_of("#e");
        let (_, ey) = text_xy("B");
        let rel_ey = ey - re.y;
        assert!(
            rel_ey >= 65.0,
            "align-content:flex-end override aligns bottom, got rel_y={rel_ey}"
        );
    }
}
