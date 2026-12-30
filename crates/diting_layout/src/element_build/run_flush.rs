//! Inline run partitioning types (`RunSeg`, `RunOwner`) and `flush_run_into`
//! (split out of `element_build.rs`).

use diting_css::{
    ComputedStyle, Display as CssDisplay, PositionMode, TextAlign, TextDecorations, TextOverflow,
    WhiteSpace,
};
use diting_dom::tree::{DomTree, NodeId};
use diting_taffy::prelude::{JustifyContent, Style};
use rustc_hash::FxHashMap;

use crate::float_flow;
use crate::flow_tree::FlowTree as TaffyTree;
use crate::replaced::is_replaced_tag;
use crate::solve_fixup::StyleLookup;
use crate::style_map::to_taffy_style_with_display;
use crate::text::{self, FontBook};
use crate::text_ctx::ResolvedTextCtx;
use crate::text_run::{
    TextLeaf, build_word_leaves, font_context, leaf_descent, pin_leaf_widths,
    run_wrapper_style_dir, ws_rank,
};
use crate::text_src::{self, collapse_run_whitespace, trim_run_edge_whitespace};

/// Per-build memo for `to_taffy_style_with_display`, keyed by
/// `(raw_style as *const ComputedStyle as usize, eff_display, pct_h)`.
/// Sound for the lifetime of one `build_element_with_flags` pass because
/// `styles` is immutably borrowed for the entire pass.
#[derive(Default)]
pub(crate) struct TaffyStyleCache {
    map: FxHashMap<(usize, u8), Style>,
}

impl TaffyStyleCache {
    #[inline]
    pub(crate) fn get_or_build(
        &mut self,
        raw_style: &ComputedStyle,
        display: CssDisplay,
        pct_h: bool,
    ) -> Style {
        let tag = match display {
            CssDisplay::Block => 0,
            CssDisplay::Inline => 1,
            CssDisplay::InlineBlock => 2,
            CssDisplay::Flex => 3,
            CssDisplay::Grid => 4,
            CssDisplay::Table => 5,
            CssDisplay::TableRow => 6,
            CssDisplay::TableCell => 7,
            CssDisplay::TableCaption => 8,
            CssDisplay::None => 9,
        } | ((pct_h as u8) << 6);
        let key = (raw_style as *const ComputedStyle as usize, tag);
        if let Some(cached) = self.map.get(&key) {
            return cached.clone();
        }
        let built = to_taffy_style_with_display(raw_style, display, pct_h);
        if self.map.len() < 1024 {
            self.map.insert(key, built.clone());
        }
        built
    }
}

#[inline(never)]
pub(super) fn disable_flex_shrink(
    taffy_tree: &mut TaffyTree<TextLeaf>,
    node: diting_taffy::tree::NodeId,
) {
    let _ = taffy_tree.with_style_mut(node, |ls| {
        ls.flex_shrink = 0.0;
    });
}

/// Strut descent for an inline-level replaced atom: the descent of the
/// element's inherited font context (the strut IS a zero-width glyph of the
/// line's font). Block-level replaced boxes pass 0.
pub(crate) fn strut_descent_for<S: StyleLookup>(
    tree: &DomTree,
    id: NodeId,
    styles: &S,
    fonts: &FontBook,
) -> f32 {
    let (fs, bold, _) = font_context(tree, id, styles, fonts);
    // Whole-pixel pad so the padded leaf height survives taffy's integer
    // rounding exactly and collect's subtract-back lands on the true box.
    leaf_descent(fonts, fs, bold).ceil()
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
        eff_display: CssDisplay,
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

pub(crate) struct ChildKind<'a> {
    pub(crate) is_text: bool,
    pub(crate) is_br: bool,
    pub(crate) is_replaced: bool,
    pub(crate) is_q: bool,
    pub(crate) is_button: bool,
    pub(crate) parent: Option<NodeId>,
    pub(crate) text: Option<String>,
    pub(crate) style: Option<&'a ComputedStyle>,
    pub(crate) display: Option<CssDisplay>,
    pub(crate) inline_level: bool,
    pub(crate) out_of_flow: bool,
}

impl ChildKind<'_> {
    #[inline]
    fn skipped(parent: Option<NodeId>) -> Self {
        Self {
            is_text: false,
            is_br: false,
            is_replaced: false,
            is_q: false,
            is_button: false,
            parent,
            text: None,
            style: None,
            display: Some(CssDisplay::None),
            inline_level: false,
            out_of_flow: false,
        }
    }
}

/// True iff every byte in `s` is CSS ASCII whitespace (`SP`, `HT`, `LF`, `CR`, `FF`).
/// Preserves non-ASCII characters such as `&nbsp;` (`U+00A0`), which `str::trim()` strips.
#[inline]
fn is_css_ascii_whitespace(s: &str) -> bool {
    s.bytes()
        .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0C))
}

pub(crate) fn classify_child<'a, S: StyleLookup>(
    tree: &DomTree,
    child: NodeId,
    styles: &'a S,
    skip_empty_ws: bool,
    atomic_container: bool,
    next_child: Option<NodeId>,
) -> ChildKind<'a> {
    let view = tree.read_view();
    let Some(n) = view.get(child) else {
        return ChildKind::skipped(None);
    };
    let parent = n.parent;
    if n.is_text() {
        let raw = n.text_content_of_text_node().unwrap_or("");
        let style = styles.get_style(&child);
        if skip_empty_ws && style.is_none() && is_css_ascii_whitespace(raw) {
            let next_flushes = match next_child {
                None => true,
                Some(nc) => view.get(nc).is_some_and(|nn| {
                    if let Some(el) = nn.as_element() {
                        if atomic_container {
                            return true;
                        }
                        let t = el.local.as_str();
                        t != "br"
                            && !is_replaced_tag(t)
                            && styles.get_style(&nc).is_some_and(|s| {
                                !matches!(
                                    s.display,
                                    Some(
                                        CssDisplay::None
                                            | CssDisplay::Inline
                                            | CssDisplay::InlineBlock
                                    )
                                )
                            })
                    } else {
                        false
                    }
                }),
            };
            if next_flushes {
                return ChildKind::skipped(parent);
            }
        }
        return ChildKind {
            is_text: true,
            is_br: false,
            is_replaced: false,
            is_q: false,
            is_button: false,
            parent,
            text: Some(raw.to_string()),
            style,
            display: style.and_then(|s| s.display).or(Some(CssDisplay::Inline)),
            inline_level: style.is_none_or(|s| {
                matches!(s.display, None | Some(CssDisplay::Inline)) && s.float_side.is_none()
            }),
            out_of_flow: style.is_some_and(|s| {
                matches!(
                    s.position,
                    Some(PositionMode::Absolute | PositionMode::Fixed)
                )
            }),
        };
    }
    let Some(e) = n.as_element() else {
        // Comments, PIs, doctypes never generate boxes and must not split runs.
        return ChildKind::skipped(parent);
    };
    let s = e.local.as_str();
    let is_noscript = s == "noscript" && &*e.ns == "http://www.w3.org/1999/xhtml";
    let (is_br, is_replaced, is_q, is_button) =
        (s == "br", is_replaced_tag(s), s == "q", s == "button");
    drop(view);
    let style = if is_noscript {
        None
    } else {
        styles.get_style(&child)
    };
    let display = if is_noscript || style.is_none() {
        Some(CssDisplay::None)
    } else {
        style.and_then(|st| st.display).or(Some(CssDisplay::Block))
    };
    let inline_level =
        matches!(display, Some(CssDisplay::Inline)) && style.is_none_or(|s| s.float_side.is_none());
    let out_of_flow = style.is_some_and(|s| {
        matches!(
            s.position,
            Some(PositionMode::Absolute | PositionMode::Fixed)
        )
    });
    ChildKind {
        is_text: false,
        is_br,
        is_replaced,
        is_q,
        is_button,
        parent,
        text: None,
        style,
        display,
        inline_level,
        out_of_flow,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn flush_run_into<S: StyleLookup>(
    tree: &DomTree,
    styles: &S,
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
        RunOwner::Element {
            eff_display: CssDisplay::Inline,
            ..
        }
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
        if is_css_ascii_whitespace(&text) && !has_break_marker && !preserves_ws {
            return;
        }
        let (fs, bold, color, lh, deco, vs, mono, wsp, sc, han) =
            (&fs, &bold, &color, &lh, &deco, &vs, &mono, &wsp, &sc, &han);
        let (run_ellipsis, run_clamp, run_align, atomic) = match owner {
            RunOwner::Element {
                style, eff_display, ..
            } => {
                // text-overflow / line-clamp act on the OWNING block (#271/#275);
                // text-align is inherited and bakes band-relative alignment (#313).
                let ellipsis = style.clips_descendants()
                    && style.text_overflow == Some(TextOverflow::Ellipsis);
                let clamp = style.clamp_lines();
                let align = style.physical_text_align().unwrap_or(TextAlign::Left);
                // An inline ELEMENT's run is the element's box (#313).
                (ellipsis, clamp, align, eff_display == CssDisplay::Inline)
            }
            RunOwner::AnonymousColumn { .. } => (false, None, TextAlign::Left, false),
        };
        let tokens = std::cell::RefCell::new(None);
        if crate::web_fonts::has_active_web_fonts() {
            match owner {
                RunOwner::Element { style, .. } => {
                    let cs = clip.and_then(|c| styles.get_style(&c)).or(Some(style));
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
        RunOwner::Element { style, .. } => style.white_space.unwrap_or(WhiteSpace::Normal),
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
                if !crate::web_fonts::has_active_web_fonts() {
                    emit_words();
                } else {
                    match owner {
                        RunOwner::Element { style, .. } => {
                            let cs = node_opt.and_then(|n| styles.get_style(&n)).or(Some(style));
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
        if let RunOwner::Element { style, .. } = owner {
            match style.physical_text_align() {
                Some(TextAlign::Center) => wstyle.justify_content = JustifyContent::CENTER,
                Some(TextAlign::Right) => wstyle.justify_content = JustifyContent::FLEX_END,
                _ => {}
            }
        }
        if let Ok(wrapper) = taffy_tree.new_with_owned_children(wstyle, leaves) {
            run_wrappers.insert(wrapper);
            direct.push(wrapper);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn classify_child_preserves_nbsp_and_skips_css_ascii_whitespace() {
        let tree = diting_dom::parse_html("<div>&nbsp;</div>");
        let div = tree.query_selector("div").unwrap().unwrap();
        let nbsp_node = tree.children(div)[0];
        let styles: HashMap<NodeId, ComputedStyle> = HashMap::new();

        let ck = classify_child(&tree, nbsp_node, &styles, true, false, None);
        assert!(
            ck.is_text,
            "&nbsp; (U+00A0) must not be stripped as whitespace"
        );
        assert_eq!(ck.text.as_deref(), Some("\u{00A0}"));

        // Pure CSS ASCII whitespace before end-of-container is still skipped.
        let ws_tree = diting_dom::parse_html("<div> \t\n\r\x0C </div>");
        let ws_div = ws_tree.query_selector("div").unwrap().unwrap();
        let ws_node = ws_tree.children(ws_div)[0];
        let ws_ck = classify_child(&ws_tree, ws_node, &styles, true, false, None);
        assert!(!ws_ck.is_text);
        assert!(ws_ck.text.is_none());
        assert_eq!(ws_ck.display, Some(CssDisplay::None));
    }
}
