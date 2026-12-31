//! diting_css — the cascade: stylesheet parsing (rule splitting + at-rule
//! dispatch incl. @media/@supports/@layer/@container/@keyframes/@property),
//! selector matching against diting_dom, and the computed-style model with
//! inheritance that diting_layout and the CSSOM ops read. Started as a port
//! of upstream obscura-render's CSS layer (render-claim batch 1).

mod color;
mod color_modern;
mod image_text;
pub use color::{
    LinearGradient, canonicalize_specified_color, is_system_color_keyword, parse_color,
    parse_linear_gradient, rgb_css,
};
pub use color_modern::ModernColor;
pub use image_text::computed_image_text;
mod content;
pub use content::{
    ContentValue, CounterStyle, PseudoPair, format_counter_value, parse_content_value,
    parse_counter_modifiers, parse_quotes,
};
mod animation;
#[cfg(test)]
use animation::parse_animation_shorthand;
pub use diting_dom::split_top_level_commas;
mod calc;
pub mod layers;
pub use layers::{
    LayerMerger, LayerPieceData, LayerSnapshot, clear_thread_layer_table, merge_layer_pieces,
};
mod nesting;
pub mod props;
mod props_compute;
pub mod props_syntax;
mod scope;
mod scrollbar;
mod supports;
mod unit_cycles;
mod vars;
#[cfg(test)]
use calc::eval_calc_with;
pub use calc::{eval_math_call, eval_width_expr};
pub use props_compute::{PropComputeCtx, eval_typed_dim};
pub use vars::{is_valid_var_syntax, substitute_vars};
mod anim_sample;
mod apply_border;
mod apply_decl;
mod apply_flex_grid;
mod apply_layout;
mod apply_visual;
mod cascade;
mod cascade_revert;
mod computed;
mod computed_hash;
mod custom_props;
pub mod font_face;
mod font_shorthand;
mod geom;
mod grid_areas;
mod len_parse;
pub use grid_areas::{LaidTrack, explicit_track_line_names, grid_layout_tracks};
mod media;
mod parsed_decl;
mod shadow_parse;
mod sheet;
mod style_kw;
mod supports_cond;
mod text_align;
mod transform;
mod transition;
mod ua;
pub use anim_sample::{sample_css_animation, sample_css_animation_with_ctx};
pub use animation::{KeyframeStop, Keyframes, KeyframesMap};
pub use apply_decl::{apply_declarations, apply_declarations_with, scale_computed_px};
#[cfg(test)]
use apply_decl::{apply_one, css_wide_copy_field};
pub use cascade::{
    SHADOW_ENCAPSULATED_SPEC_BIT, cascade_element, cascade_element_indexed, reapply_var_decls,
    rule_layer_ranks,
};
pub use computed::{ComputedStyle, CounterOps};
pub use custom_props::{
    CustomProps, CustomPropsIter, CustomPropsValues, custom_prop_bloom_bit,
    with_custom_props_eq_memo,
};
pub use font_face::{
    CssFontFaceRule, FontFaceSource, parse_font_face_rules, parse_font_face_sources,
};
#[cfg(test)]
use font_shorthand::parse_font_shorthand;
/// Test convenience: a calc body with no percentage base — what the 22
/// `eval_calc` assertions in `tests.rs` read through `use super::*`.
#[cfg(test)]
fn eval_calc(expr: &str, fonts: &FontCtx) -> Option<Length> {
    eval_calc_with(expr, fonts, None)
}
pub use geom::{Color, CssLength, FontCtx, Length, LineHeightSpec, Sides, SvgPaint, Transform2D};
pub use geom::{DEFAULT_ROOT_FONT_SIZE, DEFAULT_VIEWPORT};
pub use media::{CssMediaType, MediaOverrides, media_query_applies, media_query_applies_with};
pub use parsed_decl::{
    CssWideKeyword, ParsedDecl, ParsedDeclBlock, inline_var_ref_mask, parse_declaration_block,
};
pub use shadow_parse::{
    BoxShadow, MixBlendMode, TextShadow, parse_backdrop_blur, parse_box_shadow,
    parse_mix_blend_mode, parse_text_shadow,
};
#[cfg(test)]
use sheet::parse_container_condition;
#[cfg(test)]
fn parse_stylesheet(css: &str) -> Vec<ParsedRule> {
    // Test convenience: the default 1280×720 screen parse, once the only
    // caller of the old `parse_stylesheet` (the dead `parse_css_rules` op)
    // was deleted. Tests read this via `use super::*`.
    parse_stylesheet_for(css, (1280.0, 720.0), CssMediaType::Screen)
}
pub use layers::with_isolated_layers;
pub use props_syntax::strip_css_comments;
pub use scrollbar::{
    SCROLLBAR_AUTO_PX, SCROLLBAR_THIN_PX, ScrollbarColors, ScrollbarGutter, ScrollbarWidth,
    UsedScrollbar,
};
pub use sheet::{
    ContainerAxis, ContainerCmp, ContainerCondition, ContainerFeature, ContainerRule,
    ContainerType, ParsedRule, collect_selector_attr_names, parse_stylesheet_for,
    parse_stylesheet_full, parse_stylesheet_piece_with_layers, parse_stylesheet_pieces,
    parse_stylesheet_timed, parse_stylesheet_timed_with,
};
pub use style_kw::{
    AlignContentMode, AlignMode, BackgroundClip, BorderCollapse, BorderSides, BorderStyle,
    BoxSizing, ClearSide, ColumnSpan, ContentVisibility, DecoStyle, DecoThick, Display,
    FlexDirection, FlexWrapMode, FloatSide, FontStyle, FontVariantEmoji, FontVariantPosition,
    GridTrack, JustifyMode, ListStyleType, MathNode, ObjectFit, ObjectPositionPart, OutlineStyle,
    Overflow, OverflowWrap, PositionMode, ResizeMode, TableLayout, TextDecorations, TextOverflow,
    TrackSize, VerticalAlign, Visibility, WebkitBoxKind, WhiteSpace, WhiteSpaceCollapse,
    WritingMode, align_content_css, align_mode_css, append_origin_z, column_count_css,
    column_width_css, deco_line_css, deco_style_css, deco_thick_css, justify_mode_css,
    outline_px_css, outline_style_css, overflow_name,
};
pub use supports::supports_declaration;
pub use supports_cond::supports_condition_applies;
pub use text_align::{TextAlign, TextAlignLast, TextDirection, TextTransform};
pub use transform::{
    parse_transform, parse_transform_3d_mat4, parse_transform_with_fonts, parse_transform_with_vp,
};
pub use transition::{
    AnimationSpec, CssTransition, Easing, StepPos, TransitionSpec, TransitionValue,
    parse_easing_token, sample_css_transitions,
};
pub use ua::{
    ua_border, ua_display, ua_font_family, ua_font_size, ua_font_weight, ua_list_style, ua_margin,
    ua_padding, ua_text_align, ua_text_decoration, ua_white_space, wants_monospace,
};
pub use unit_cycles::with_doc_base_url;

fn has_top_level_unquoted_brace(s: &str) -> bool {
    let mut in_quote: Option<char> = None;
    let mut paren = 0i32;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            let _ = chars.next();
            continue;
        }
        if let Some(q) = in_quote {
            if c == q {
                in_quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => in_quote = Some(c),
            '(' => paren += 1,
            ')' => paren = (paren - 1).max(0),
            '{' if paren == 0 => return true,
            _ => {}
        }
    }
    false
}

fn split_decl_colon(decl: &str) -> Option<(&str, &str)> {
    let mut in_quote: Option<char> = None;
    let mut paren = 0i32;
    let mut iter = decl.char_indices();
    while let Some((i, c)) = iter.next() {
        if c == '\\' {
            let _ = iter.next();
            continue;
        }
        if let Some(q) = in_quote {
            if c == q {
                in_quote = None;
            }
            continue;
        }
        match c {
            '\'' | '"' => in_quote = Some(c),
            '(' => paren += 1,
            ')' => paren = (paren - 1).max(0),
            ':' if paren == 0 => return Some((&decl[..i], &decl[i + 1..])),
            _ => {}
        }
    }
    None
}

/// Split a declaration block into (name, value) pairs. Quote-, escape-, and
/// paren-aware; nested `{}` blocks become one dropped chunk rather than
/// leaking into the parent rule (upstream split_declarations semantics).
pub fn split_declarations(css: &str) -> Vec<(String, String)> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut in_quote: Option<char> = None;
    let mut in_comment = false;
    let mut start = 0;
    let mut iter = css.char_indices().peekable();
    while let Some((i, c)) = iter.next() {
        if in_comment {
            if c == '*' && iter.peek().is_some_and(|&(_, n)| n == '/') {
                let _ = iter.next();
                in_comment = false;
            }
            continue;
        }
        if let Some(q) = in_quote {
            if c == '\\' {
                let _ = iter.next();
            } else if c == q {
                in_quote = None;
            }
            continue;
        }
        if c == '/' && iter.peek().is_some_and(|&(_, n)| n == '*') {
            let _ = iter.next();
            in_comment = true;
            continue;
        }
        if c == '\\' {
            let _ = iter.next();
            continue;
        }
        match c {
            '\'' | '"' => in_quote = Some(c),
            '(' | '{' => depth += 1,
            ')' | '}' => depth = (depth - 1).max(0),
            ';' if depth == 0 => {
                parts.push(&css[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&css[start..]);

    parts
        .into_iter()
        .filter_map(|decl| {
            let (name, value) = split_decl_colon(decl)?;
            let name = name.trim();
            if name.starts_with('!') || name.is_empty() {
                return None;
            }
            // Nested-rule chunks (`&:hover { ... }`) split into a bogus
            // (selector, body) pair whose value contains a top-level `{` —
            // drop them for standard properties while preserving custom
            // properties (`--a: { ... }`) and `{...}` inside `var(...)`.
            if !name.starts_with("--") && has_top_level_unquoted_brace(value) {
                return None;
            }
            // Custom property names are case-SENSITIVE (--Main ≠ --main);
            // everything else lowercases.
            let name = if name.starts_with("--") {
                name.to_string()
            } else {
                name.to_ascii_lowercase()
            };
            Some((name, value.trim().to_string()))
        })
        .collect()
}

#[cfg(test)]
mod tests;
