//! Element box build: `build_element` and the normal-flow sibling dispatch.
//!
//! Tables, float zones, the flow column and `layout_solve_rooted` still
//! call `build_element`. `build_normal_sibling` is the same dispatch, for a
//! caller that appends one child at a time. This module names those callers'
//! helpers.

mod run_flush;
use run_flush::disable_flex_shrink;
pub(crate) use run_flush::{
    ChildKind, RunOwner, RunSeg, TaffyStyleCache, classify_child, flush_run_into, strut_descent_for,
};

use std::collections::HashMap;

use diting_css::{
    AlignContentMode, ComputedStyle, Display as CssDisplay, PositionMode, TextTransform, WhiteSpace,
};
use diting_dom::tree::{DomTree, NodeId};
use diting_taffy::prelude::{AlignItems, Display, FlexDirection, JustifyContent};

use crate::counters::wrap_q_quotes;
use crate::float_flow;
use crate::float_zone::build_float_zone;
use crate::flow_tree::FlowTree as TaffyTree;
use crate::image::DecodedImage;
use crate::pseudo::{append_pseudo_leaves, splice_pseudo_leaves_into_children};
use crate::replaced::{build_replaced_leaf, is_replaced_tag, pct_height_resolves};
use crate::solve_fixup::{StyleLookup, render_children_fast};
use crate::style_map::resolve_sizing_keywords;
use crate::table::{TableBuildMeta, build_table};
use crate::text::{self, FontBook};
use crate::text_ctx::{
    ResolvedTextCtx, resolve_text_context, resolve_text_context_for_children_of,
};
use crate::text_run::{
    TextLeaf, blockifies_for_block_child, br_strut_leaf_dir, build_word_leaves,
    collapse_adjacent_sibling_margins, empty_inline_anchor, fix_flex_basis_carry, font_context,
    ifc_white_space, is_alignment_promote, pin_leaf_widths, run_wrapper_style,
    stretch_block_children_in_aligned_parent, take_shy_run_leaf, unwrap_inline_run_wrappers,
};
use crate::text_src;

const MAX_BUILD_DEPTH: usize = 128;

thread_local! {
    static BUILD_DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct BuildDepthRestore(usize);
impl Drop for BuildDepthRestore {
    fn drop(&mut self) {
        BUILD_DEPTH.with(|d| d.set(self.0));
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_element<S: StyleLookup>(
    tree: &DomTree,
    id: NodeId,
    styles: &S,
    images: &HashMap<NodeId, DecodedImage>,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &mut HashMap<diting_taffy::tree::NodeId, NodeId>,
    flattened: &mut HashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    run_wrappers: &mut std::collections::HashSet<diting_taffy::tree::NodeId>,
    meta: &mut TableBuildMeta,
) -> Option<diting_taffy::tree::NodeId> {
    build_element_with_flags(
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
        true,
    )
}

#[derive(Clone, Copy)]
struct BuildFlags {
    page_has_floats: bool,
    track_floats: bool,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn build_element_with_flags<S: StyleLookup>(
    tree: &DomTree,
    id: NodeId,
    styles: &S,
    images: &HashMap<NodeId, DecodedImage>,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &mut HashMap<diting_taffy::tree::NodeId, NodeId>,
    flattened: &mut HashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    run_wrappers: &mut std::collections::HashSet<diting_taffy::tree::NodeId>,
    meta: &mut TableBuildMeta,
    page_has_floats: bool,
) -> Option<diting_taffy::tree::NodeId> {
    let base_depth = BUILD_DEPTH.with(|d| d.get());
    let flags = BuildFlags {
        page_has_floats,
        track_floats: page_has_floats || float_flow::wrap_all() || float_flow::in_env(),
    };
    let mut style_cache = TaffyStyleCache::default();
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
        false,
        base_depth,
        flags,
        None,
        &mut style_cache,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_element_with_ctx<S: StyleLookup>(
    tree: &DomTree,
    id: NodeId,
    styles: &S,
    images: &HashMap<NodeId, DecodedImage>,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &mut HashMap<diting_taffy::tree::NodeId, NodeId>,
    flattened: &mut HashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    run_wrappers: &mut std::collections::HashSet<diting_taffy::tree::NodeId>,
    meta: &mut TableBuildMeta,
    parent_ctx: Option<(NodeId, ResolvedTextCtx)>,
    skip_blockify_check: bool,
    depth: usize,
    flags: BuildFlags,
    known: Option<(&ComputedStyle, Option<NodeId>, bool)>,
    style_cache: &mut TaffyStyleCache,
) -> Option<diting_taffy::tree::NodeId> {
    if depth >= MAX_BUILD_DEPTH {
        return None;
    }
    // The float environment is a parent-to-child fact: inner reads what
    // the parent decided for THIS element and re-sets it for its own
    // children — restored here so a later sibling never inherits it.
    let env_saved = if flags.track_floats {
        float_flow::in_env()
    } else {
        false
    };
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
        skip_blockify_check,
        depth + 1,
        flags,
        known,
        style_cache,
    );
    if flags.track_floats {
        float_flow::set_env(env_saved);
    }
    node
}

/// Build ONLY the child Taffy nodes of a pseudoless flattened `display: inline`
/// element (`<span>`/`<a>`/`<label>`), skipping `to_taffy_style`, Taffy `Node`
/// creation/removal, `node_map` insert/remove, and `scrollbars::apply`.
#[allow(clippy::too_many_arguments)]
fn build_flattened_inline_children<S: StyleLookup>(
    tree: &DomTree,
    id: NodeId,
    styles: &S,
    images: &HashMap<NodeId, DecodedImage>,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &mut HashMap<diting_taffy::tree::NodeId, NodeId>,
    flattened: &mut HashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    run_wrappers: &mut std::collections::HashSet<diting_taffy::tree::NodeId>,
    meta: &mut TableBuildMeta,
    parent_ctx: Option<(NodeId, ResolvedTextCtx)>,
    depth: usize,
    flags: BuildFlags,
    known_style: Option<&ComputedStyle>,
    known_parent: Option<Option<NodeId>>,
    style_cache: &mut TaffyStyleCache,
) -> Option<Vec<diting_taffy::tree::NodeId>> {
    if depth >= MAX_BUILD_DEPTH {
        return None;
    }
    let raw_style = match known_style {
        Some(s) => s,
        None => styles.get_style(&id)?,
    };
    if raw_style.display == Some(CssDisplay::None) {
        return None;
    }
    let child_ids = render_children_fast(tree, id);
    if child_ids.is_empty() {
        return Some(Vec::new());
    }
    let (env_saved, wrap_v2) = if flags.track_floats {
        let saved = float_flow::in_env();
        let w = float_flow::wrap_all()
            && float_flow::eligible_with_display(
                tree,
                styles,
                id,
                raw_style,
                CssDisplay::Inline,
                &child_ids,
            );
        float_flow::set_env(w);
        (saved, w)
    } else {
        (false, false)
    };
    let mut direct: Vec<diting_taffy::tree::NodeId> = Vec::new();
    let mut run: Vec<RunSeg> = Vec::new();
    let mut run_clip: Option<NodeId> = None;
    let run_frame = text_src::new_frame();
    let elem_ctx = match parent_ctx {
        Some((pid, pctx))
            if known_parent.unwrap_or_else(|| tree.with_node(id, |n| n.parent).flatten())
                == Some(pid) =>
        {
            pctx.step_element(Some(raw_style), fonts)
        }
        _ => resolve_text_context_for_children_of(tree, id, styles, fonts),
    };
    let owner = RunOwner::Element {
        id,
        style: raw_style,
        eff_display: CssDisplay::Inline,
        elem_ctx,
        atomic_container: false,
        float_host: false,
        wrap_v2,
    };
    build_flow_children_inner(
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
        depth + 1,
        flags,
        style_cache,
    );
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
    if flags.track_floats {
        float_flow::set_env(env_saved);
    }
    Some(direct)
}

/// The non-float child partition shared by `build_element_inner` and
/// `flow_column::build_flow_column`: block-level children mount directly,
/// inline content gathers into runs flushed as measured leaves.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_flow_children<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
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
    let base_depth = BUILD_DEPTH.with(|d| d.get());
    let mut style_cache = TaffyStyleCache::default();
    build_flow_children_inner(
        tree,
        styles,
        images,
        fonts,
        taffy_tree,
        node_map,
        flattened,
        run_wrappers,
        meta,
        child_ids,
        owner,
        run_frame,
        direct,
        run,
        run_clip,
        base_depth,
        BuildFlags {
            page_has_floats: true,
            track_floats: true,
        },
        &mut style_cache,
    );
}

#[allow(clippy::too_many_arguments)]
fn build_flow_children_inner<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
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
    depth: usize,
    flags: BuildFlags,
    style_cache: &mut TaffyStyleCache,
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
    let owner_ws_can_drop_empty = match owner {
        RunOwner::Element {
            eff_display,
            elem_ctx,
            ..
        } => {
            eff_display != CssDisplay::Inline
                && !elem_ctx.white_space.preserves_spaces()
                && !elem_ctx.white_space.preserves_newlines()
        }
        RunOwner::AnonymousColumn { container_ws, .. } => {
            !container_ws.preserves_spaces() && !container_ws.preserves_newlines()
        }
    };
    for (idx, &child) in child_ids.iter().enumerate() {
        let ChildKind {
            is_text,
            is_br,
            is_replaced,
            is_q,
            is_button,
            parent: child_parent,
            text: child_text,
            style: child_style,
            display: child_display,
            inline_level,
            out_of_flow,
        } = classify_child(
            tree,
            child,
            styles,
            owner_ws_can_drop_empty && run.is_empty(),
            atomic_container,
            child_ids.get(idx + 1).copied(),
        );
        if !is_text && child_display == Some(CssDisplay::None) {
            continue;
        } // hidden: no box, must not cut the run
        if is_br && !out_of_flow {
            // #275: inside an armed clamp the br folds into the run as a U+2028 marker.
            if matches!(owner, RunOwner::Element { style, .. } if style.clamp_lines().is_some()) {
                let ctx = resolve_text_context(tree, child, styles, fonts);
                let has_own = child_style.is_some();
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
                        || !taffy_tree.children_slice(node).is_empty()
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
                && child_style.is_some_and(|s| s.float_side.is_some() || s.clear_side.is_some());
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
                        float_flow::mark(taffy_tree, leaf, child_style);
                    }
                }
            }
            continue;
        }
        if is_text {
            let text = child_text.unwrap_or_default();
            let has_own = child_style.is_some();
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
                false,
                depth,
                flags,
                child_style.map(|s| (s, child_parent, is_button)),
                style_cache,
            ) {
                run.push(RunSeg::Nodes(vec![sub]));
            }
        } else if inline_level
            && !atomic_container
            && !out_of_flow
            && !blockifies_for_block_child(tree, child, styles)
        {
            let has_pseudos = child_style.is_some_and(|s| s.pseudos.is_some());
            let mut sub_children_opt = if !has_pseudos {
                build_flattened_inline_children(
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
                    depth,
                    flags,
                    child_style,
                    Some(child_parent),
                    style_cache,
                )
            } else {
                build_element_with_ctx(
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
                    true,
                    depth,
                    flags,
                    child_style.map(|s| (s, child_parent, is_button)),
                    style_cache,
                )
                .map(|sub| {
                    node_map.remove(&sub);
                    taffy_tree.take_children_and_remove(sub)
                })
            };
            if let Some(mut sub_children) = sub_children_opt.take() {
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
                let explode = flags.track_floats
                    && owner_id.is_some()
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
                                styles.get_style(&sib).is_some_and(|s| {
                                    s.display.unwrap_or(CssDisplay::Block) == CssDisplay::Inline
                                })
                            }
                        })
                    })
                    && styles
                        .get_style(&child)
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
                    if sub_children.is_empty() {
                        if owner_id.is_none() {
                            run.push(RunSeg::Nodes(sub_children));
                        } else if let Some(anchor) =
                            empty_inline_anchor(tree, child, styles, fonts, taffy_tree)
                        {
                            run.push(RunSeg::Nodes(vec![anchor]));
                            flattened.insert(child, vec![anchor]);
                        }
                    } else {
                        let is_inflow = |n: diting_taffy::tree::NodeId| {
                            !taffy_tree.style(n).is_ok_and(|s| {
                                s.position == diting_taffy::style::Position::Absolute
                                    || s.float != diting_taffy::style::Float::None
                            }) && (!flags.page_has_floats
                                || !node_map
                                    .get(&n)
                                    .and_then(|d| styles.get_style(d))
                                    .is_some_and(|cs| cs.float_side.is_some()))
                        };
                        let inflow_flat: Vec<_> = if sub_children.iter().all(|&n| is_inflow(n)) {
                            sub_children.clone()
                        } else {
                            sub_children
                                .iter()
                                .copied()
                                .filter(|&n| is_inflow(n))
                                .collect()
                        };
                        if let Some((
                            tn,
                            text,
                            fs,
                            bold,
                            color,
                            lh,
                            deco,
                            vs,
                            mono,
                            wsp,
                            ws,
                            sc,
                            han,
                        )) = take_shy_run_leaf(taffy_tree, &sub_children, &inflow_flat)
                        {
                            text_src::note_seg(run_frame, tn);
                            run.push(RunSeg::Text(
                                text, fs, bold, color, lh, deco, vs, mono, wsp, ws, sc, han,
                            ));
                        } else {
                            run.push(RunSeg::Nodes(sub_children));
                            if !inflow_flat.is_empty() {
                                flattened.insert(child, inflow_flat);
                            }
                        }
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
                false,
                depth,
                flags,
                child_style.map(|s| (s, child_parent, is_button)),
                style_cache,
            ) {
                if flags.page_has_floats && owner_id.is_some() && float_flow::enabled() {
                    float_flow::mark(taffy_tree, node, child_style);
                }
                direct.push(node);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_element_inner<S: StyleLookup>(
    tree: &DomTree,
    id: NodeId,
    styles: &S,
    images: &HashMap<NodeId, DecodedImage>,
    fonts: &FontBook,
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node_map: &mut HashMap<diting_taffy::tree::NodeId, NodeId>,
    flattened: &mut HashMap<NodeId, Vec<diting_taffy::tree::NodeId>>,
    run_wrappers: &mut std::collections::HashSet<diting_taffy::tree::NodeId>,
    meta: &mut TableBuildMeta,
    parent_ctx: Option<(NodeId, ResolvedTextCtx)>,
    skip_blockify_check: bool,
    depth: usize,
    flags: BuildFlags,
    known: Option<(&ComputedStyle, Option<NodeId>, bool)>,
    style_cache: &mut TaffyStyleCache,
) -> Option<diting_taffy::tree::NodeId> {
    // #187: an element missing from the styles map used to fall to
    // ComputedStyle::default(), whose display is None ≠ Some(None) — the
    // gate below passed and raw-text elements (<style>/<script>) laid
    // their text as visible runs (baidu homepage's injected styles
    // surfaced as body text at the top-left). A coverage gap now renders
    // hidden: a blank box beats leaked CSS text. The author-override path
    // (an explicit display present in the map) is untouched.
    let (raw_style, is_button, elem_parent) = match known {
        Some((st, ep, btn)) => {
            if st.display == Some(CssDisplay::None) {
                return None;
            }
            (st, btn, ep)
        }
        None => {
            let st = styles.get_style(&id)?;
            if st.display == Some(CssDisplay::None) {
                return None;
            }
            let (is_noscript, is_replaced, is_button, elem_parent) = tree
                .with_node(id, |n| {
                    let (ns, rep, btn) = n.as_element().map_or((false, false, false), |e| {
                        let t = e.local.as_str();
                        (
                            t == "noscript" && &*e.ns == "http://www.w3.org/1999/xhtml",
                            is_replaced_tag(t),
                            t == "button",
                        )
                    });
                    (ns, rep, btn, n.parent)
                })
                .unwrap_or((false, false, false, None));
            if is_noscript {
                return None;
            }
            if is_replaced {
                return build_replaced_leaf(tree, id, styles, images, taffy_tree, node_map, 0.0);
            }
            (st, is_button, elem_parent)
        }
    };
    let blockified = raw_style.display == Some(CssDisplay::Inline)
        && (raw_style.float_side.is_some()
            || matches!(
                raw_style.position,
                Some(PositionMode::Absolute | PositionMode::Fixed)
            )
            || (!skip_blockify_check && blockifies_for_block_child(tree, id, styles)));
    let eff_display = if blockified {
        CssDisplay::Block
    } else {
        raw_style.display.unwrap_or(CssDisplay::Block)
    };

    // --- table layout (display:table family) ------------------------------
    // A table dispatches here BEFORE the block/inline partition: its rows
    // are reified as flex rows of cells, never run through the flow logic.
    if eff_display == CssDisplay::Table {
        let prev = BUILD_DEPTH.with(|d| d.replace(depth));
        let _restore = BuildDepthRestore(prev);
        return build_table(
            tree,
            id,
            raw_style,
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
    let in_float_env = flags.track_floats
        && float_flow::in_env()
        && eff_display == CssDisplay::Block
        && !matches!(
            raw_style.position,
            Some(PositionMode::Absolute) | Some(PositionMode::Fixed)
        )
        && raw_style.float_side.is_none();
    let child_ids = render_children_fast(tree, id);
    let mut direct: Vec<diting_taffy::tree::NodeId> = Vec::new();
    let wrap_v2 = if child_ids.is_empty() {
        flags.track_floats
            && float_flow::wrap_all()
            && float_flow::eligible_with_display(tree, styles, id, raw_style, eff_display, &[])
    } else {
        let is_float_child = |cid: &NodeId| -> bool {
            styles
                .get_style(cid)
                .is_some_and(|s| s.float_side.is_some() && s.display != Some(CssDisplay::None))
        };
        let has_float_child = flags.page_has_floats && child_ids.iter().any(is_float_child);
        let wrap_v2 = flags.track_floats
            && (has_float_child || float_flow::wrap_all())
            && float_flow::eligible_with_display(
                tree,
                styles,
                id,
                raw_style,
                eff_display,
                &child_ids,
            );
        if flags.track_floats {
            // Children see the host's floats — or the environment the host itself
            // inherited as a plain block.
            float_flow::set_env(wrap_v2 || in_float_env);
        }
        // #314: beside real floats a lone plain inline element mounts directly
        // (its run leaf then takes the float slots like bare text). Anywhere
        // else the wrapper keeps the span's box content-driven — its own
        // width, scrollWidth overflow — which is the geometry spans owe.
        let float_host = wrap_v2 && has_float_child;

        // In a flex/grid container every element child is blockified into its own
        // item (CSS flex-item blockification); runs only form in block/inline
        // formatting contexts.
        let atomic_container = matches!(eff_display, CssDisplay::Flex | CssDisplay::Grid);
        if atomic_container || child_ids.len() >= 8 {
            direct.reserve(child_ids.len());
        }

        let mut run: Vec<RunSeg> = Vec::new();
        let mut run_clip: Option<NodeId> = None;
        let run_frame = text_src::new_frame();

        let elem_ctx = match parent_ctx {
            Some((pid, pctx)) if elem_parent == Some(pid) => {
                pctx.step_element(Some(raw_style), fonts)
            }
            _ => resolve_text_context_for_children_of(tree, id, styles, fonts),
        };
        let font_size = elem_ctx.font_size;
        let lh_elem = elem_ctx.line_height;
        let owner = RunOwner::Element {
            id,
            style: raw_style,
            eff_display,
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
        if !wrap_v2 && eff_display != CssDisplay::Inline && has_float_child {
            let prev = BUILD_DEPTH.with(|d| d.replace(depth));
            let _restore = BuildDepthRestore(prev);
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
                raw_style,
                eff_display,
                &child_ids,
                atomic_container,
                font_size,
                lh_elem,
                &is_float_child,
                &mut direct,
            ) {
                if raw_style.pseudos.is_some() {
                    append_pseudo_leaves(tree, id, styles, done, fonts, taffy_tree);
                }
                return Some(done);
            }
        } else {
            build_flow_children_inner(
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
                depth,
                flags,
                style_cache,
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
        if direct.len() >= 2 {
            collapse_adjacent_sibling_margins(taffy_tree, styles, node_map, &direct);
        }
        // #220: the flex-basis px carry needs this container's main axis —
        // only the parent knows it (see fix_flex_basis_carry).
        if !direct.is_empty() && raw_style.display == Some(CssDisplay::Flex) {
            fix_flex_basis_carry(taffy_tree, raw_style, styles, node_map, &direct);
        }
        wrap_v2
    };

    let pct_h = matches!(
        raw_style.height,
        Some(diting_css::Length::Percent(_) | diting_css::Length::Calc { .. })
    ) && pct_height_resolves(tree, styles, id);
    let mut taffy_style = style_cache.get_or_build(raw_style, eff_display, pct_h);
    crate::scrollbars::apply(tree, styles, id, raw_style, &mut taffy_style);
    let btn_box = matches!(eff_display, CssDisplay::Block | CssDisplay::InlineBlock);
    if is_button && btn_box && !(wrap_v2 || in_float_env) {
        if taffy_style.display != Display::Flex {
            taffy_style.display = Display::Flex;
            taffy_style.flex_direction = FlexDirection::Column;
        }
        use AlignContentMode as AC;
        taffy_style.justify_content = match raw_style.align_content {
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
    let promoted = is_alignment_promote(&taffy_style, raw_style);
    let vert_rtl_promoted = crate::style_map::is_vert_rtl_promote(&taffy_style, raw_style);
    if (wrap_v2 || in_float_env) && (promoted || vert_rtl_promoted) {
        taffy_style.display = Display::Block;
        taffy_style.flex_direction = FlexDirection::default();
        taffy_style.align_items = AlignItems::default();
        taffy_style.justify_content = JustifyContent::default();
    } else if promoted && !direct.is_empty() {
        let vert_rl = crate::style_map::is_non_scrolling_vert_rl(raw_style);
        stretch_block_children_in_aligned_parent(taffy_tree, node_map, styles, &direct, vert_rl);
    }
    let has_sizing_kw = matches!(
        raw_style.width,
        Some(
            diting_css::Length::MinContent
                | diting_css::Length::MaxContent
                | diting_css::Length::FitContent
        )
    ) || matches!(
        raw_style.min_width,
        Some(
            diting_css::Length::MinContent
                | diting_css::Length::MaxContent
                | diting_css::Length::FitContent
        )
    ) || matches!(
        raw_style.max_width,
        Some(
            diting_css::Length::MinContent
                | diting_css::Length::MaxContent
                | diting_css::Length::FitContent
        )
    );
    let deferred_pseudos = raw_style.pseudos.is_some() && has_sizing_kw;
    if raw_style.pseudos.is_some() && !deferred_pseudos {
        splice_pseudo_leaves_into_children(id, raw_style, &mut direct, fonts, taffy_tree);
    }
    let node = if direct.is_empty() {
        taffy_tree.new_leaf(taffy_style).ok()?
    } else {
        taffy_tree
            .new_with_owned_children(taffy_style, direct)
            .ok()?
    };
    node_map.insert(node, id);
    if has_sizing_kw {
        resolve_sizing_keywords(taffy_tree, node, raw_style, fonts);
    }
    if deferred_pseudos {
        append_pseudo_leaves(tree, id, styles, node, fonts, taffy_tree);
    }
    Some(node)
}

/// Build one child into its parent's normal-flow child list — the same
/// replaced/text/inline-run/block dispatch as build_element's main loop,
/// factored out so the float-zone branches (8b/8c) can append zone-external
/// siblings without duplicating the body. Runs are flushed internally (the
/// float branches interleave zone rows between siblings, so a shared pending
/// run across calls would misorder).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_normal_sibling<S: StyleLookup>(
    child: NodeId,
    tree: &DomTree,
    styles: &S,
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
        text: child_text,
        style: child_style,
        display: child_display,
        inline_level,
        out_of_flow,
        ..
    } = classify_child(tree, child, styles, false, atomic_container, None);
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
            let text = child_text.unwrap_or_default();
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
            let has_own = child_style.is_some();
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
            let has_pseudos = child_style.is_some_and(|s| s.pseudos.is_some());
            let base_depth = BUILD_DEPTH.with(|d| d.get());
            let sub_children_opt = if !has_pseudos {
                build_flattened_inline_children(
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
                    None,
                    base_depth,
                    BuildFlags {
                        page_has_floats: true,
                        track_floats: true,
                    },
                    child_style,
                    None,
                    &mut TaffyStyleCache::default(),
                )
            } else {
                build_element(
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
                )
                .map(|sub| {
                    node_map.remove(&sub);
                    taffy_tree.take_children_and_remove(sub)
                })
            };
            if let Some(mut sub_children) = sub_children_opt {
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
