//! Batched & top-down inherited text-context resolution for `element_build`,
//! `flow_column`, and `counters`.
//!
//! Previously, every text node ran 9–10 independent upward DOM walks
//! (`font_context`, `color_context`, `decoration_context`, `valign_shift`,
//! `mono_context`, `word_spacing_context`, `small_caps_context`,
//! `text_transform_context`, `han_context`, plus parent `white-space`).
//!
//! This module replaces those repeated walks with:
//! 1. O(1) top-down propagation (`ResolvedTextCtx::step_element`) during the
//!    recursive `build_element` walk (0 upward walks per text node in normal
//!    DOM trees), and
//! 2. A single fused upward walk (`resolve_text_context` /
//!    `resolve_text_context_for_children_of`) for roots, slotted shadow-DOM
//!    nodes, and standalone entry points (`build_normal_sibling`,
//!    `flow_column`, `counters`).

#[cfg(test)]
use std::collections::HashMap;

use diting_css::{
    ComputedStyle, Display as CssDisplay, LineHeightSpec, PositionMode, TextDecorations,
    TextTransform, VerticalAlign, WhiteSpace,
};
use diting_dom::tree::{DomTree, NodeId};

use crate::solve_fixup::StyleLookup;
use crate::text::{self, FontBook};
use crate::text_run::{effective_line_height, font_context};

/// Complete text-shaping and paint context inherited by a text node or inline
/// leaf.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ResolvedTextCtx {
    pub font_size: f32,
    pub bold: bool,
    pub lh_spec: Option<LineHeightSpec>,
    pub line_height: f32,
    pub color: [u8; 4],
    pub decorations: TextDecorations,
    pub valign_shift: f32,
    pub mono: bool,
    pub word_spacing: f32,
    pub white_space: WhiteSpace,
    pub small_caps: bool,
    pub text_transform: TextTransform,
    pub han: Option<text::HanSlot>,
}

#[inline]
fn is_decoration_valign_boundary(s: &ComputedStyle) -> bool {
    s.display == Some(CssDisplay::InlineBlock)
        || matches!(
            s.position,
            Some(PositionMode::Absolute) | Some(PositionMode::Fixed)
        )
        || s.float_side.is_some()
}

impl ResolvedTextCtx {
    /// Advance a parent element's child-text context down to a direct DOM child
    /// element `elem` in O(1) time (zero DOM walks).
    ///
    /// `elem_style` MUST be `styles.get(&elem)` (the un-blockified cascaded
    /// style) so `vertical-align` and boundary semantics match the upward
    /// walks bit-for-bit.
    pub(crate) fn step_element(
        &self,
        elem_style: Option<&ComputedStyle>,
        fonts: &FontBook,
    ) -> Self {
        let Some(s) = elem_style else {
            return Self {
                white_space: WhiteSpace::Normal,
                ..*self
            };
        };
        let parent_fs = self.font_size;
        let font_size = s.font_size.unwrap_or(self.font_size);
        let bold = s.font_weight.map(|fw| fw >= 600).unwrap_or(self.bold);
        let lh_spec = s.line_height.or(self.lh_spec);
        let line_height =
            if font_size == self.font_size && bold == self.bold && lh_spec == self.lh_spec {
                self.line_height
            } else {
                effective_line_height(fonts, lh_spec.as_ref(), font_size, bold)
            };
        let color = s.color.map(|c| [c.0, c.1, c.2, c.3]).unwrap_or(self.color);
        let mono = s
            .font_family
            .as_deref()
            .map(diting_css::wants_monospace)
            .unwrap_or(self.mono);
        let word_spacing = s.word_spacing.unwrap_or(self.word_spacing);
        let small_caps = s.font_variant_caps.unwrap_or(self.small_caps);
        let text_transform = s.text_transform.unwrap_or(self.text_transform);
        // `han_context` stops at the first styled ancestor regardless of
        // whether that ancestor carries a `lang` attribute.
        let han = s.lang.as_deref().and_then(text::han_slot_for_lang);
        let white_space = s.white_space.unwrap_or(WhiteSpace::Normal);

        let is_boundary = is_decoration_valign_boundary(s);
        let mut decorations = if is_boundary {
            TextDecorations::default()
        } else {
            self.decorations
        };
        if let Some(d) = s.text_decoration_line {
            decorations = decorations.union(d);
            if s.is_background_clip_text() {
                decorations.pierce = true;
            }
        }
        let mut valign_shift = if is_boundary { 0.0 } else { self.valign_shift };
        if s.display == Some(CssDisplay::Inline) {
            match s.vertical_align {
                Some(VerticalAlign::Sub) => valign_shift += 0.2 * parent_fs,
                Some(VerticalAlign::Super) => valign_shift += -0.4 * parent_fs,
                Some(VerticalAlign::Length(px)) => valign_shift -= px,
                Some(VerticalAlign::Percent(p)) => valign_shift -= p / 100.0 * line_height,
                _ => {}
            }
        }

        Self {
            font_size,
            bold,
            lh_spec,
            line_height,
            color,
            decorations,
            valign_shift,
            mono,
            word_spacing,
            white_space,
            small_caps,
            text_transform,
            han,
        }
    }
}

/// Resolve the full [`ResolvedTextCtx`] for `id` in ONE single upward DOM walk.
///
/// Exact drop-in equivalent of calling all 10 legacy helpers (`font_context`,
/// `color_context`, `decoration_context`, `valign_shift`, `mono_context`,
/// `word_spacing_context`, `small_caps_context`, `text_transform_context`,
/// `han_context`, plus parent `white-space`) individually on `id`.
pub(crate) fn resolve_text_context<S: StyleLookup>(
    tree: &DomTree,
    id: NodeId,
    styles: &S,
    fonts: &FontBook,
) -> ResolvedTextCtx {
    resolve_upward(tree, id, styles, fonts, false)
}

/// Resolve the [`ResolvedTextCtx`] seen by an unstyled text child whose
/// immediate DOM parent is `elem_id`, in ONE single upward DOM walk starting at
/// `elem_id`.
pub(crate) fn resolve_text_context_for_children_of<S: StyleLookup>(
    tree: &DomTree,
    elem_id: NodeId,
    styles: &S,
    fonts: &FontBook,
) -> ResolvedTextCtx {
    resolve_upward(tree, elem_id, styles, fonts, true)
}

fn resolve_upward<S: StyleLookup>(
    tree: &DomTree,
    start: NodeId,
    styles: &S,
    fonts: &FontBook,
    start_is_strict_ancestor: bool,
) -> ResolvedTextCtx {
    let mut font_size: Option<f32> = None;
    let mut bold: Option<bool> = None;
    let mut lh_spec: Option<LineHeightSpec> = None;
    let mut color: Option<[u8; 4]> = None;
    let mut mono: Option<bool> = None;
    let mut word_spacing: Option<f32> = None;
    let mut small_caps: Option<bool> = None;
    let mut text_transform: Option<TextTransform> = None;
    let mut han: Option<Option<text::HanSlot>> = None;
    let mut decorations = TextDecorations::default();
    let mut valign_shift = 0.0f32;
    let mut pending_sub_super_mult = 0.0f32;
    let mut prop_stopped = false;
    let mut white_space = WhiteSpace::Normal;

    let mut current = Some(start);
    let mut step = 0usize;
    while let Some(nid) = current {
        let is_strict_ancestor = start_is_strict_ancestor || step > 0;
        if let Some(s) = styles.get_style(&nid) {
            if (start_is_strict_ancestor && step == 0) || (!start_is_strict_ancestor && step == 1) {
                white_space = s.white_space.unwrap_or(WhiteSpace::Normal);
            }
            // Any `vertical-align: sub|super` seen on a strict descendant
            // resolves against the nearest ancestor carrying `font_size`.
            if pending_sub_super_mult != 0.0
                && let Some(fs) = s.font_size
            {
                valign_shift += pending_sub_super_mult * fs;
                pending_sub_super_mult = 0.0;
            }
            if font_size.is_none() {
                font_size = s.font_size;
            }
            if bold.is_none() {
                bold = s.font_weight.map(|fw| fw >= 600);
            }
            if lh_spec.is_none() {
                lh_spec = s.line_height;
            }
            if color.is_none() {
                color = s.color.map(|c| [c.0, c.1, c.2, c.3]);
            }
            if mono.is_none() {
                mono = s.font_family.as_deref().map(diting_css::wants_monospace);
            }
            if word_spacing.is_none() {
                word_spacing = s.word_spacing;
            }
            if small_caps.is_none() {
                small_caps = s.font_variant_caps;
            }
            if text_transform.is_none() {
                text_transform = s.text_transform;
            }
            if han.is_none() {
                han = Some(s.lang.as_deref().and_then(text::han_slot_for_lang));
            }
            if !prop_stopped {
                if let Some(d) = s.text_decoration_line {
                    decorations = decorations.union(d);
                    if s.is_background_clip_text() {
                        decorations.pierce = true;
                    }
                }
                if s.display == Some(CssDisplay::Inline) {
                    match s.vertical_align {
                        Some(VerticalAlign::Sub) => pending_sub_super_mult += 0.2,
                        Some(VerticalAlign::Super) => pending_sub_super_mult += -0.4,
                        Some(VerticalAlign::Length(px)) => valign_shift -= px,
                        Some(VerticalAlign::Percent(p)) => {
                            let own_lh = font_context(tree, nid, styles, fonts).2;
                            valign_shift -= p / 100.0 * own_lh;
                        }
                        _ => {}
                    }
                }
                if is_strict_ancestor && is_decoration_valign_boundary(s) {
                    prop_stopped = true;
                }
            }
            if prop_stopped
                && pending_sub_super_mult == 0.0
                && font_size.is_some()
                && bold.is_some()
                && lh_spec.is_some()
                && color.is_some()
                && mono.is_some()
                && word_spacing.is_some()
                && small_caps.is_some()
                && text_transform.is_some()
                && han.is_some()
                && (start_is_strict_ancestor || step >= 1)
            {
                break;
            }
        }
        current = tree.with_node(nid, |n| n.parent).flatten();
        step += 1;
    }
    if pending_sub_super_mult != 0.0 {
        valign_shift += pending_sub_super_mult * 16.0;
    }
    let fs = font_size.unwrap_or(16.0);
    let b = bold.unwrap_or(false);
    let lh = effective_line_height(fonts, lh_spec.as_ref(), fs, b);
    ResolvedTextCtx {
        font_size: fs,
        bold: b,
        lh_spec,
        line_height: lh,
        color: color.unwrap_or([0, 0, 0, 255]),
        decorations,
        valign_shift,
        mono: mono.unwrap_or(false),
        word_spacing: word_spacing.unwrap_or(0.0),
        white_space,
        small_caps: small_caps.unwrap_or(false),
        text_transform: text_transform.unwrap_or(TextTransform::None),
        han: han.flatten(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text_run::{
        color_context, decoration_context, font_context, han_context, mono_context,
        small_caps_context, text_transform_context, valign_shift, word_spacing_context,
    };

    #[test]
    fn single_walk_and_top_down_match_all_legacy_context_walks() {
        let html = r#"
        <html lang="ja">
        <head><style>
            body { color: rgb(10, 20, 30); font-size: 20px; word-spacing: 3px; text-transform: uppercase; }
            .u { text-decoration: underline; }
            .s { text-decoration: line-through; background-clip: text; }
            .ib { display: inline-block; text-decoration: overline; font-family: monospace; font-variant-caps: small-caps; }
            .abs { position: absolute; text-decoration: underline; }
            .pre { white-space: pre; }
            .pct { vertical-align: 50%; }
            .len { vertical-align: 4px; }
        </style></head>
        <body>
            <div class="u">
                plain
                <span class="s"><s><u><sup id="sup1"><sub id="sub1">nested</sub></sup></u></s></span>
                <span class="ib">inside-ib <span class="pct">pct-valign</span></span>
                <span class="abs"><span class="len">abs-len</span></span>
                <pre class="pre"><code>pre-code</code></pre>
            </div>
        </body>
        </html>"#;
        let tree = diting_dom::parse_html(html);
        let rules = diting_css::parse_stylesheet_for(
            html.split("<style>")
                .nth(1)
                .unwrap()
                .split("</style>")
                .next()
                .unwrap(),
            (800.0, 600.0),
            diting_css::CssMediaType::Screen,
        );
        let styles = crate::compute_styles(&tree, &rules, (800.0, 600.0));
        let fonts = crate::diting_fonts::font_book();

        // Walk the DOM top-down, checking both `step_element` and
        // `resolve_text_context` against all 9 legacy functions on every text node.
        fn check_subtree(
            tree: &DomTree,
            elem: NodeId,
            parent_ctx: Option<ResolvedTextCtx>,
            styles: &HashMap<NodeId, ComputedStyle>,
            fonts: &FontBook,
            checked: &mut usize,
        ) {
            let elem_ctx = match parent_ctx {
                Some(p) => p.step_element(styles.get(&elem), fonts),
                None => resolve_text_context_for_children_of(tree, elem, styles, fonts),
            };
            let direct_walk = resolve_text_context_for_children_of(tree, elem, styles, fonts);
            assert_eq!(elem_ctx.font_size, direct_walk.font_size);
            assert_eq!(elem_ctx.bold, direct_walk.bold);
            assert_eq!(elem_ctx.line_height, direct_walk.line_height);
            assert_eq!(elem_ctx.color, direct_walk.color);
            assert_eq!(elem_ctx.decorations, direct_walk.decorations);
            assert!(
                (elem_ctx.valign_shift - direct_walk.valign_shift).abs() < 1e-4,
                "valign mismatch: {} vs {}",
                elem_ctx.valign_shift,
                direct_walk.valign_shift
            );
            assert_eq!(elem_ctx.mono, direct_walk.mono);
            assert_eq!(elem_ctx.word_spacing, direct_walk.word_spacing);
            assert_eq!(elem_ctx.white_space, direct_walk.white_space);
            assert_eq!(elem_ctx.small_caps, direct_walk.small_caps);
            assert_eq!(elem_ctx.text_transform, direct_walk.text_transform);
            assert_eq!(elem_ctx.han, direct_walk.han);

            for child in tree.children(elem) {
                let is_text = tree.with_node(child, |n| n.is_text()).unwrap_or(false);
                if is_text {
                    let legacy_font = font_context(tree, child, styles, fonts);
                    let legacy_col = color_context(tree, child, styles);
                    let legacy_deco = decoration_context(tree, child, styles);
                    let legacy_vs = valign_shift(tree, child, styles, fonts);
                    let legacy_mono = mono_context(tree, child, styles);
                    let legacy_ws = word_spacing_context(tree, child, styles);
                    let legacy_nws = tree
                        .with_node(child, |n| n.parent)
                        .flatten()
                        .and_then(|p| styles.get(&p))
                        .and_then(|s| s.white_space)
                        .unwrap_or(WhiteSpace::Normal);
                    let legacy_sc = small_caps_context(tree, child, styles);
                    let legacy_tt = text_transform_context(tree, child, styles);
                    let legacy_han = han_context(tree, child, styles);

                    let single = resolve_text_context(tree, child, styles, fonts);
                    for actual in [elem_ctx, single] {
                        assert_eq!(
                            (actual.font_size, actual.bold, actual.line_height),
                            legacy_font
                        );
                        assert_eq!(actual.color, legacy_col);
                        assert_eq!(actual.decorations, legacy_deco);
                        assert!((actual.valign_shift - legacy_vs).abs() < 1e-4);
                        assert_eq!(actual.mono, legacy_mono);
                        assert_eq!(actual.word_spacing, legacy_ws);
                        assert_eq!(actual.white_space, legacy_nws);
                        assert_eq!(actual.small_caps, legacy_sc);
                        assert_eq!(actual.text_transform, legacy_tt);
                        assert_eq!(actual.han, legacy_han);
                    }
                    *checked += 1;
                } else if tree.with_node(child, |n| n.is_element()).unwrap_or(false) {
                    check_subtree(tree, child, Some(elem_ctx), styles, fonts, checked);
                }
            }
        }

        let html_el = tree.query_selector("html").unwrap().unwrap();
        let mut checked = 0usize;
        check_subtree(&tree, html_el, None, &styles, &fonts, &mut checked);
        assert!(
            checked >= 5,
            "expected to verify multiple text nodes, got {checked}"
        );
    }
}
