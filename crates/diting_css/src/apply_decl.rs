//! Apply a declaration block onto a `ComputedStyle`.
//!
//! `apply_one` dispatches into the visual and layout families. This module
//! names those appliers, the declaration split, and `var()`.

use crate::apply_layout::{apply_effects, apply_flex_grid, apply_logical_motion, apply_position};
use crate::apply_visual::{
    apply_box_model, apply_display, apply_font_image, apply_paint_text, apply_text_sizing,
};
use crate::computed::ComputedStyle;
use crate::geom::{FontCtx, Length, LineHeightSpec, Sides};
use crate::parsed_decl::{CssWideKeyword, ParsedDeclBlock, parse_declaration_block};

/// The element's used color-scheme, as a dark-branch bool for
/// `light-dark()` (#18). Own tokens decide: a list carrying `dark` without
/// `light` renders dark; anything else declared (light-only, both, normal)
/// renders light — with the persona's prefers-color-scheme=light, "both"
/// resolves light on Chrome-parity machines too. Undeclared walks the
/// ancestor chain via `scheme_dark_hint`. Probed Chrome 145, 2026-11-06.
pub(crate) fn scheme_dark_of(style: &ComputedStyle) -> bool {
    match style.color_scheme.as_deref() {
        Some(list) => {
            let has = |kw: &str| list.split_whitespace().any(|t| t == kw);
            has("dark") && !has("light")
        }
        None => style.scheme_dark_hint,
    }
}

/// Apply declarations to a computed style. Returns whether any recognized
/// property was applied (the @supports leaf-probe contract). Uses the
/// default font context — callers that know the element's font-size (the
/// cascade) use `apply_declarations_with` so em/rem resolve correctly.
pub fn apply_declarations(style: &mut ComputedStyle, declarations: &str) -> bool {
    apply_declarations_with(style, declarations, &FontCtx::default())
}

pub fn apply_declarations_with(
    style: &mut ComputedStyle,
    declarations: &str,
    fonts: &FontCtx,
) -> bool {
    apply_declarations_importance(style, declarations, fonts, Importance::Any, None)
}

/// Which declarations an apply pass admits. The cascade runs the normal
/// pass (stylesheet rules in specificity+order sequence, then inline at the
/// top of normal) before the !important pass — author important beats every
/// author-normal declaration, inline style included (CSS 2.1 §6.4.1). That
/// ordering is what lets a stylesheet's `@media print { transform: none
/// !important }` override the inline `translateX(...)` a carousel script
/// parks on each slide.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Importance {
    /// Only declarations WITHOUT `!important`.
    Normal,
    /// Only declarations WITH `!important` (suffix stripped).
    Important,
    /// Everything — the single-pass posture for standalone callers
    /// (@supports probes, tests) where importance never reorders anything.
    Any,
}

/// Multiply every geometry px in a computed style by `z` — the #120 zoom
/// pass. `Length::Px` (and the px half of `Calc`) only: percentages resolve
/// against the already-scaled parent box at layout, `auto`/keywords carry no
/// magnitude, and font keywords were folded to px by the cascade. Font size
/// scales (text measurement and em-derived children read it after), the px
/// form of line-height scales while number multipliers stay (they multiply
/// the now-scaled font size), and shadow offsets/blur/spread scale. The
/// `zoom`/`zoom_accum` fields themselves are never touched here.
pub fn scale_computed_px(c: &mut ComputedStyle, z: f32) {
    if !z.is_finite() || z <= 0.0 {
        return;
    }
    const MAX_SCALED_PX: f32 = 1e15;
    fn safe_scale(v: f32, z: f32) -> f32 {
        let out = v * z;
        if out.is_finite() {
            out.clamp(-MAX_SCALED_PX, MAX_SCALED_PX)
        } else if v.is_finite() {
            v.signum() * MAX_SCALED_PX
        } else {
            0.0
        }
    }
    fn scale_len(l: &mut Length, z: f32) {
        match l {
            Length::Px(px) => *px = safe_scale(*px, z),
            Length::Calc { px, .. } => *px = safe_scale(*px, z),
            _ => {}
        }
    }
    fn scale_sides(s: &mut Sides, z: f32) {
        for l in [&mut s.top, &mut s.right, &mut s.bottom, &mut s.left]
            .into_iter()
            .flatten()
        {
            scale_len(l, z);
        }
    }
    scale_sides(&mut c.margin, z);
    scale_sides(&mut c.padding, z);
    scale_sides(&mut c.border_width, z);
    for l in [
        &mut c.width,
        &mut c.height,
        &mut c.min_width,
        &mut c.max_width,
        &mut c.min_height,
        &mut c.max_height,
        &mut c.top,
        &mut c.right,
        &mut c.bottom,
        &mut c.left,
        &mut c.flex_basis,
        &mut c.column_gap,
        &mut c.row_gap,
        &mut c.border_radius,
    ]
    .into_iter()
    .flatten()
    {
        scale_len(l, z);
    }
    if let Some(radii) = c.corner_radii.as_mut() {
        for (h, v) in radii.iter_mut() {
            scale_len(h, z);
            scale_len(v, z);
        }
    }
    if let Some(fs) = c.font_size.as_mut() {
        *fs = crate::apply_visual::sanitize_font_size(*fs * z, *fs);
    }
    if let Some(LineHeightSpec::Px(px)) = c.line_height.as_mut() {
        *px = safe_scale(*px, z).max(0.0);
    }
    if let Some(ws) = c.word_spacing.as_mut() {
        *ws = safe_scale(*ws, z);
    }
    if let Some(layers) = c.box_shadow.as_mut() {
        for s in layers.iter_mut() {
            s.dx = safe_scale(s.dx, z);
            s.dy = safe_scale(s.dy, z);
            s.blur = safe_scale(s.blur, z).max(0.0);
            s.spread = safe_scale(s.spread, z);
        }
    }
    if let Some(layers) = c.text_shadow.as_mut() {
        for s in std::sync::Arc::make_mut(layers).iter_mut() {
            s.dx = safe_scale(s.dx, z);
            s.dy = safe_scale(s.dy, z);
            s.blur = safe_scale(s.blur, z).max(0.0);
        }
    }
}

/// The longhand table the css-wide keywords (#218, takumi #1795 lineage)
/// copy at field level: `initial` = un-declare (a fresh default holds None
/// everywhere, and the CSSOM + layout consumers already serve Chrome's
/// initial values for None fields), `inherit` = the parent's field, `unset`
/// = by the inherited bit. Deliberately OUT of the table: `display` (the
/// cascade seeds the UA per-tag value and `display_from_ua` tracks it),
/// `zoom` (the declared/accum twins must stay consistent), `content`/
/// counters/grid placement (generated-content plumbing), `custom` (keywords
/// on `--*` are handled in the custom-property branch), and the pseudos box
/// (a pseudo pair must never copy down from the parent).
macro_rules! css_wide_longhands {
    ($( $name:literal => $field:ident $(.$seg:ident)*, $inh:literal ; )*) => {
        pub(super) fn css_wide_copy_field(
            style: &mut ComputedStyle,
            src: &ComputedStyle,
            name: &str,
        ) -> bool {
            let hit = match name {
                $( $name => {
                    style.$field$(.$seg)* = src.$field$(.$seg)*.clone();
                    true
                } )*
                _ => false,
            };
            // #17: the authored-space twins ride their primaries through
            // css-wide keywords (color:inherit picks up the parent's oklch
            // spelling, initial clears it).
            if hit {
                match name {
                    "color" => style.color_modern = src.color_modern,
                    "background-color" => style.background_color_modern = src.background_color_modern,
                    "border-color" => style.border_color_modern = src.border_color_modern,
                    "grid-template-rows" => {
                        style.grid_rows_specified = src.grid_rows_specified.clone()
                    }
                    "grid-template-columns" => {
                        style.grid_cols_specified = src.grid_cols_specified.clone()
                    }
                    "grid-template-areas" => {
                        style.grid_areas_specified = src.grid_areas_specified.clone()
                    }
                    "display" => {
                        style.display_from_ua = src.display_from_ua;
                        style.display_inline_flex = src.display_inline_flex;
                        style.display_inline_grid = src.display_inline_grid;
                        style.display_inline_table = src.display_inline_table;
                        style.display_contents = src.display_contents;
                        style.display_inline_list_item = src.display_inline_list_item;
                        style.webkit_box = src.webkit_box;
                    }
                    "pointer-events" => {
                        style.pointer_events_bounding_box = src.pointer_events_bounding_box;
                    }
                    _ => {}
                }
            }
            hit
        }

        fn css_wide_is_inherited(name: &str) -> bool {
            match name {
                $( $name => $inh, )*
                _ => false,
            }
        }

        /// Every covered longhand, for `all: initial/inherit/unset`.
        const CSS_WIDE_ALL: &[&str] = &[ $( $name ),* ];
    }
}

css_wide_longhands! {
    // --- inherited (unset behaves like inherit) ---
    "color" => color, true;
    "font-size" => font_size, true;
    "font-weight" => font_weight, true;
    "font-style" => font_style, true;
    "font-stretch" => font_stretch, true;
    "font-width" => font_stretch, true;
    "font-family" => font_family, true;
    "line-height" => line_height, true;
    "word-spacing" => word_spacing, true;
    "white-space" => white_space, true;
    "font-variant-caps" => font_variant_caps, true;
    "font-variant-alternates" => font_variant_alternates, true;
    "font-variant-emoji" => font_variant_emoji, true;
    "font-variant-position" => font_variant_position, true;
    "overflow-wrap" => overflow_wrap, true;
    "word-wrap" => overflow_wrap, true;
    "white-space-collapse" => white_space_collapse, true;
    "writing-mode" => writing_mode, true;
    "text-transform" => text_transform, true;
    "text-align" => text_align, true;
    "text-align-last" => text_align_last, true;
    "direction" => direction, true;
    "list-style-type" => list_style_type, true;
    "list-style-position" => list_style_position_inside, true;
    "quotes" => quotes, true;
    "text-shadow" => text_shadow, true;
    "visibility" => visibility, true;
    "pointer-events" => pointer_events_none, true;
    // --- non-inherited (unset behaves like initial) ---
    "content-visibility" => content_visibility, false;
    "resize" => resize, false;
    "color-scheme" => color_scheme, false;
    "display" => display, false;
    "background-color" => background_color, false;
    "background-image" => background_image, false;
    "mask-image" => mask_image, false;
    "clip-path" => clip_path, false;
    "clip" => clip, false;
    "background-clip" => background_clip, false;
    "box-decoration-break" => box_decoration_clone, false;
    "box-shadow" => box_shadow, false;
    "backdrop-filter" => backdrop_blur, false;
    "-webkit-backdrop-filter" => backdrop_blur, false;
    "filter" => filter, false;
    "perspective" => perspective, false;
    "mix-blend-mode" => mix_blend_mode, false;
    "opacity" => opacity, false;
    "transform" => transform, false;
    "scroll-behavior" => scroll_behavior_smooth, false;
    "translate" => translate_prop, false;
    "rotate" => rotate_prop, false;
    "scale" => scale_prop, false;
    "transform-origin" => transform_origin, false;
    // Logical box longhands (#244): same slots as their physical twins.
    "margin-block-start" => margin.top, false;
    "margin-block-end" => margin.bottom, false;
    "margin-inline-start" => margin.left, false;
    "margin-inline-end" => margin.right, false;
    "padding-block-start" => padding.top, false;
    "padding-block-end" => padding.bottom, false;
    "padding-inline-start" => padding.left, false;
    "padding-inline-end" => padding.right, false;
    "animation" => animation, false;
    "transition" => transition, false;
    "border-radius" => border_radius, false;
    "float" => float_side, false;
    "clear" => clear_side, false;
    "border-collapse" => border_collapse, false;
    "table-layout" => table_layout, false;
    "vertical-align" => vertical_align, false;
    "text-decoration-line" => text_decoration_line, false;
    "text-decoration-style" => text_decoration_style, false;
    "text-decoration-color" => text_decoration_color, false;
    "text-decoration-thickness" => text_decoration_thickness, false;
    "outline-style" => outline_style, false;
    "outline-color" => outline_color, false;
    "outline-width" => outline_width, false;
    "outline-offset" => outline_offset, false;
    "text-overflow" => text_overflow, false;
    "line-clamp" => line_clamp, false;
    "-webkit-line-clamp" => line_clamp, false;
    "position" => position, false;
    "top" => top, false;
    "right" => right, false;
    "bottom" => bottom, false;
    "left" => left, false;
    "z-index" => z_index, false;
    "box-sizing" => box_sizing, false;
    "width" => width, false;
    "height" => height, false;
    "inline-size" => width, false;
    "block-size" => height, false;
    "min-width" => min_width, false;
    "max-width" => max_width, false;
    "min-height" => min_height, false;
    "max-height" => max_height, false;
    "min-inline-size" => min_width, false;
    "max-inline-size" => max_width, false;
    "min-block-size" => min_height, false;
    "max-block-size" => max_height, false;
    "inset-block-start" => top, false;
    "inset-block-end" => bottom, false;
    "inset-inline-start" => left, false;
    "inset-inline-end" => right, false;
    "aspect-ratio" => aspect_ratio, false;
    "object-fit" => object_fit, false;
    "object-position" => object_position, false;
    "scrollbar-width" => scrollbar_width, false;
    "scrollbar-gutter" => scrollbar_gutter, false;
    "scrollbar-color" => scrollbar_color, true;
    "accent-color" => accent_color, true;
    "overflow-x" => overflow_x, false;
    "overflow-y" => overflow_y, false;
    "flex-direction" => flex_direction, false;
    "flex-wrap" => flex_wrap, false;
    "justify-content" => justify_content, false;
    "align-items" => align_items, false;
    "align-content" => align_content, false;
    "align-self" => align_self, false;
    "justify-self" => justify_self, false;
    "justify-items" => justify_items, false;
    "flex-grow" => flex_grow, false;
    "flex-shrink" => flex_shrink, false;
    "flex-basis" => flex_basis, false;
    "column-gap" => column_gap, false;
    "row-gap" => row_gap, false;
    "column-width" => column_width, false;
    "column-count" => column_count, false;
    "column-span" => column_span, false;
    "animation-timeline" => animation_timeline, false;
    "animation-range-start" => animation_range_start, false;
    "animation-range-end" => animation_range_end, false;
    "background-position-x" => background_position_x, false;
    "background-position-y" => background_position_y, false;
    "grid-template-rows" => grid_template_rows, false;
    "grid-template-columns" => grid_template_columns, false;
    "grid-template-areas" => grid_template_areas, false;
    "grid-auto-flow" => grid_auto_flow_specified, false;
    "grid-auto-rows" => grid_auto_rows_specified, false;
    "grid-auto-columns" => grid_auto_cols_specified, false;
    "margin-top" => margin.top, false;
    "margin-right" => margin.right, false;
    "margin-bottom" => margin.bottom, false;
    "margin-left" => margin.left, false;
    "padding-top" => padding.top, false;
    "padding-right" => padding.right, false;
    "padding-bottom" => padding.bottom, false;
    "padding-left" => padding.left, false;
    "border-top-width" => border_width.top, false;
    "border-right-width" => border_width.right, false;
    "border-bottom-width" => border_width.bottom, false;
    "border-left-width" => border_width.left, false;
    "border-style" => border_style, false;
    "border-color" => border_color, false;
}

/// Expand a property name to the longhands a css-wide keyword covers.
/// `None` = not a shorthand in the table: a bare longhand (or anything
/// unknown, so `@supports` stays honest) covers itself.
fn css_wide_expand(name: &str) -> Option<&'static [&'static str]> {
    const PADDING: &[&str] = &[
        "padding-top",
        "padding-right",
        "padding-bottom",
        "padding-left",
    ];
    const MARGIN: &[&str] = &["margin-top", "margin-right", "margin-bottom", "margin-left"];
    const BORDER_WIDTH: &[&str] = &[
        "border-top-width",
        "border-right-width",
        "border-bottom-width",
        "border-left-width",
    ];
    Some(match name {
        "all" => CSS_WIDE_ALL,
        "padding" => PADDING,
        "margin" => MARGIN,
        "border-width" => BORDER_WIDTH,
        "border" => &[
            "border-top-width",
            "border-right-width",
            "border-bottom-width",
            "border-left-width",
            "border-style",
            "border-color",
        ],
        "background" => &[
            "background-color",
            "background-image",
            "background-position-x",
            "background-position-y",
        ],
        "background-position" => &["background-position-x", "background-position-y"],
        "font" => &["font-size", "font-weight", "font-family", "line-height"],
        "flex" => &["flex-grow", "flex-shrink", "flex-basis"],
        "overflow" => &["overflow-x", "overflow-y"],
        "text-decoration" => &[
            "text-decoration-line",
            "text-decoration-style",
            "text-decoration-color",
            "text-decoration-thickness",
        ],
        "outline" => &["outline-style", "outline-color", "outline-width"],
        "columns" => &["column-width", "column-count"],
        "grid" => &[
            "grid-template-rows",
            "grid-template-columns",
            "grid-template-areas",
            "grid-auto-flow",
            "grid-auto-rows",
            "grid-auto-columns",
        ],
        "place-content" => &["align-content", "justify-content"],
        "place-items" => &["align-items", "justify-items"],
        "place-self" => &["align-self", "justify-self"],
        "list-style" => &["list-style-type"],
        // Logical shorthands (#244) expand to their logical longhands (which
        // css_wide_longhands maps onto the physical slots).
        "margin-block" => &["margin-block-start", "margin-block-end"],
        "margin-inline" => &["margin-inline-start", "margin-inline-end"],
        "padding-block" => &["padding-block-start", "padding-block-end"],
        "padding-inline" => &["padding-inline-start", "padding-inline-end"],
        "inset" => &["top", "right", "bottom", "left"],
        "inset-block" => &["inset-block-start", "inset-block-end"],
        "inset-inline" => &["inset-inline-start", "inset-inline-end"],
        _ => return None,
    })
}

/// Apply one css-wide keyword declaration (`initial`/`inherit`/`unset`) by
/// copying fields: inherited posture copies the parent's field (rootless
/// elements and standalone callers fall back to the initial default, which
/// is what Chrome does for `inherit` on the root), otherwise the fresh
/// default. Returns false when no covered longhand matched, so unknown
/// properties keep reporting unapplied.
pub(crate) fn apply_css_wide_keyword(
    style: &mut ComputedStyle,
    name: &str,
    keyword: &str,
    parent: Option<&ComputedStyle>,
) -> bool {
    let initial_src = ComputedStyle::default();
    let is_inherit = keyword.eq_ignore_ascii_case("inherit");
    let is_initial = keyword.eq_ignore_ascii_case("initial");
    // Transition longhands share the boxed `TransitionSpec` slot, so handle
    // CSS-wide keywords per longhand field without clobbering sibling fields.
    if matches!(
        name,
        "transition-property"
            | "transition-duration"
            | "transition-delay"
            | "transition-timing-function"
            | "transition-behavior"
    ) {
        let src_t = if is_inherit {
            parent.and_then(|p| p.transition.as_deref())
        } else {
            None
        };
        let default_spec = || {
            Box::new(crate::TransitionSpec {
                property: None,
                duration: 0.0,
                delay: 0.0,
                easing: crate::Easing::CubicBezier(0.25, 0.1, 0.25, 1.0),
                behavior_allow_discrete: false,
            })
        };
        if is_inherit {
            if let Some(pt) = src_t {
                let dst = style.transition.get_or_insert_with(default_spec);
                match name {
                    "transition-property" => dst.property = pt.property.clone(),
                    "transition-duration" => dst.duration = pt.duration,
                    "transition-delay" => dst.delay = pt.delay,
                    "transition-timing-function" => dst.easing = pt.easing,
                    "transition-behavior" => {
                        dst.behavior_allow_discrete = pt.behavior_allow_discrete
                    }
                    _ => {}
                }
            }
        } else if let Some(dst) = style.transition.as_deref_mut() {
            match name {
                "transition-property" => dst.property = None,
                "transition-duration" => dst.duration = 0.0,
                "transition-delay" => dst.delay = 0.0,
                "transition-timing-function" => {
                    dst.easing = crate::Easing::CubicBezier(0.25, 0.1, 0.25, 1.0);
                }
                "transition-behavior" => dst.behavior_allow_discrete = false,
                _ => {}
            }
        }
        return true;
    }
    if matches!(
        name,
        "animation-name"
            | "animation-duration"
            | "animation-delay"
            | "animation-timing-function"
            | "animation-iteration-count"
            | "animation-fill-mode"
            | "animation-direction"
            | "animation-play-state"
    ) {
        let src_a = if is_inherit {
            parent.and_then(|p| p.animation.as_deref())
        } else {
            None
        };
        if is_inherit {
            if let Some(pa) = src_a {
                let dst = style
                    .animation
                    .get_or_insert_with(|| Box::new(crate::AnimationSpec::default()));
                match name {
                    "animation-name" => dst.name = pa.name.clone(),
                    "animation-duration" => dst.duration = pa.duration,
                    "animation-delay" => dst.delay = pa.delay,
                    "animation-timing-function" => dst.easing = pa.easing,
                    "animation-iteration-count" => dst.iterations = pa.iterations,
                    "animation-fill-mode" => {
                        dst.fill_forwards = pa.fill_forwards;
                        dst.fill_backwards = pa.fill_backwards;
                    }
                    "animation-direction" => dst.direction = pa.direction,
                    "animation-play-state" => dst.paused = pa.paused,
                    _ => {}
                }
            }
        } else if let Some(dst) = style.animation.as_deref_mut() {
            let def = crate::AnimationSpec::default();
            match name {
                "animation-name" => dst.name = def.name,
                "animation-duration" => dst.duration = def.duration,
                "animation-delay" => dst.delay = def.delay,
                "animation-timing-function" => dst.easing = def.easing,
                "animation-iteration-count" => dst.iterations = def.iterations,
                "animation-fill-mode" => {
                    dst.fill_forwards = def.fill_forwards;
                    dst.fill_backwards = def.fill_backwards;
                }
                "animation-direction" => dst.direction = def.direction,
                "animation-play-state" => dst.paused = def.paused,
                _ => {}
            }
        }
        return true;
    }
    let _ = is_initial;
    if matches!(name, "appearance" | "-webkit-appearance") {
        if is_inherit {
            let p_bit = parent.map_or(0, |p| p.ua_chrome_flags & 4);
            style.ua_chrome_flags = (style.ua_chrome_flags & !4) | p_bit;
        } else if matches!(keyword, "revert" | "revert-layer") {
            style.ua_chrome_flags &= !4;
        } else {
            // CSS Basic UI 4 §7.1: initial value of `appearance` is `none`.
            style.ua_chrome_flags |= 4;
        }
        return true;
    }
    if matches!(
        name,
        "break-before" | "page-break-before" | "break-after" | "page-break-after"
    ) {
        let is_before = matches!(name, "break-before" | "page-break-before");
        if is_inherit {
            let pv = parent.and_then(|p| {
                p.rare_layout.as_deref().and_then(|r| {
                    if is_before {
                        r.break_before.clone()
                    } else {
                        r.break_after.clone()
                    }
                })
            });
            if is_before {
                style.rare_layout_mut().break_before = pv;
            } else {
                style.rare_layout_mut().break_after = pv;
            }
        } else if let Some(r) = style.rare_layout.as_deref_mut() {
            if is_before {
                r.break_before = None;
            } else {
                r.break_after = None;
            }
        }
        return true;
    }
    let mut applied = false;
    let single = [name];
    let expanded: &[&str] = css_wide_expand(name).unwrap_or(&single);
    for long in expanded {
        let inherits = keyword == "inherit"
            || (matches!(keyword, "unset" | "revert" | "revert-layer")
                && css_wide_is_inherited(long));
        let src = if inherits {
            parent.unwrap_or(&initial_src)
        } else {
            &initial_src
        };
        if css_wide_copy_field(style, src, long) {
            if *long == "aspect-ratio" {
                style.has_aspect_ratio_val = src.has_aspect_ratio_val;
            }
            if *long == "visibility" {
                if keyword == "initial" {
                    style.visibility = Some(crate::style_kw::Visibility::Visible);
                    style.visibility_declared = true;
                } else {
                    style.visibility_declared = false;
                }
            }
            applied = true;
        }
    }
    if applied {
        if name == "all" {
            if is_inherit {
                style.ua_chrome_flags = parent.map_or(0, |p| p.ua_chrome_flags);
            } else if matches!(keyword, "revert" | "revert-layer") {
                style.ua_chrome_flags = 0;
            } else {
                // `all: initial` / `all: unset` resets appearance/background/border to initial.
                style.ua_chrome_flags |= 1 | 2 | 4;
            }
        } else if matches!(name, "background" | "background-color" | "background-image") {
            if is_inherit {
                let p_bit = parent.map_or(0, |p| p.ua_chrome_flags & 1);
                style.ua_chrome_flags = (style.ua_chrome_flags & !1) | p_bit;
            } else if matches!(keyword, "revert" | "revert-layer") {
                style.ua_chrome_flags &= !1;
            } else {
                style.ua_chrome_flags |= 1;
            }
        } else if name == "border" || name.starts_with("border-") {
            if is_inherit {
                let p_bit = parent.map_or(0, |p| p.ua_chrome_flags & 2);
                style.ua_chrome_flags = (style.ua_chrome_flags & !2) | p_bit;
            } else if matches!(keyword, "revert" | "revert-layer") {
                style.ua_chrome_flags &= !2;
            } else {
                style.ua_chrome_flags |= 2;
            }
        }
    }
    applied
}

fn collect_custom_from_block(
    block: &ParsedDeclBlock,
    imp: Importance,
    out: &mut std::collections::HashMap<String, String>,
) {
    match imp {
        Importance::Normal if !block.has_custom_normal() => return,
        Importance::Important if !block.has_custom_important() => return,
        Importance::Any if !block.has_custom_prop_decl() => return,
        _ => {}
    }
    for decl in block.decls() {
        if !decl.is_custom {
            continue;
        }
        match imp {
            Importance::Normal if decl.important => continue,
            Importance::Important if !decl.important => continue,
            _ => {}
        }
        out.insert(decl.name.clone(), decl.value.clone());
    }
}

pub(crate) fn apply_declarations_importance(
    style: &mut ComputedStyle,
    declarations: &str,
    fonts: &FontCtx,
    imp: Importance,
    parent: Option<&ComputedStyle>,
) -> bool {
    let block = parse_declaration_block(declarations);
    apply_parsed_decls_inner(style, &block, fonts, imp, parent, false)
}

pub(crate) fn apply_parsed_decls_no_custom(
    style: &mut ComputedStyle,
    block: &ParsedDeclBlock,
    fonts: &FontCtx,
    imp: Importance,
    parent: Option<&ComputedStyle>,
) -> bool {
    apply_parsed_decls_inner(style, block, fonts, imp, parent, true)
}

/// Apply one already-`var()`-substituted normal declaration (used by the
/// `revert`/`revert-layer` replay path without re-stringifying/re-splitting).
pub(crate) fn apply_resolved_normal_decl(
    style: &mut ComputedStyle,
    name: &str,
    value: &str,
    fonts: &FontCtx,
    parent: Option<&ComputedStyle>,
) -> bool {
    if let Some(kw) = CssWideKeyword::from_trimmed(value.trim())
        && apply_css_wide_keyword(style, name, kw.as_str(), parent)
    {
        return true;
    }
    apply_one(style, name, value, fonts)
}

fn apply_parsed_decls_inner(
    style: &mut ComputedStyle,
    block: &ParsedDeclBlock,
    fonts: &FontCtx,
    imp: Importance,
    parent: Option<&ComputedStyle>,
    skip_custom: bool,
) -> bool {
    let mut applied = false;
    if !skip_custom {
        let mut raw_custom = std::collections::HashMap::new();
        collect_custom_from_block(block, imp, &mut raw_custom);
        if !raw_custom.is_empty() {
            super::vars::resolve_custom_properties(style, &raw_custom, fonts, parent);
            applied = true;
        }
    }
    match imp {
        Importance::Normal if !block.has_normal_decl() => return applied,
        Importance::Important if !block.has_important_decl() => return applied,
        Importance::Any if !block.has_normal_decl() && !block.has_important_decl() => {
            return applied;
        }
        _ => {}
    }
    let mut custom_snap: Option<crate::CustomProps> = None;
    for decl in block.decls() {
        if decl.is_custom {
            continue;
        }
        match imp {
            Importance::Normal if decl.important => continue,
            Importance::Important if !decl.important => continue,
            _ => {}
        }
        // Normal property: substitute var() references against the custom
        // map (inherited + already-applied declarations). Unresolved without
        // fallback ⇒ invalid-at-computed-value-time (CSS Variables 1 §3.1),
        // which behaves as `unset` on the winning declaration rather than
        // parse-time drop (so an inherited property resets to inherited,
        // clobbering an earlier rule on the same element).
        if decl.has_var {
            let snap = custom_snap.get_or_insert_with(|| style.custom.clone());
            match crate::vars::substitute_vars_cow(&decl.value, snap, 0) {
                Some(v) => {
                    if apply_resolved_normal_decl(style, &decl.name, &v, fonts, parent)
                        || apply_css_wide_keyword(style, &decl.name, "unset", parent)
                    {
                        applied = true;
                    }
                }
                None => {
                    if apply_css_wide_keyword(style, &decl.name, "unset", parent) {
                        applied = true;
                    }
                }
            }
            continue;
        }
        // CSS-wide keywords (#218): initial/inherit/unset/revert/revert-layer
        // resolve by field copy before apply_one ever sees the value.
        if let Some(kw) = decl.css_wide
            && apply_css_wide_keyword(style, &decl.name, kw.as_str(), parent)
        {
            applied = true;
            continue;
        }
        if apply_one(style, &decl.name, &decl.value, fonts) {
            applied = true;
        }
    }
    applied
}

pub(super) fn apply_one(
    style: &mut ComputedStyle,
    name: &str,
    value: &str,
    fonts: &FontCtx,
) -> bool {
    let v = value.trim();
    apply_display(style, name, value, v, fonts)
        .or_else(|| apply_paint_text(style, name, value, v, fonts))
        .or_else(|| apply_font_image(style, name, value, v, fonts))
        .or_else(|| apply_box_model(style, name, value, v, fonts))
        .or_else(|| apply_text_sizing(style, name, value, v, fonts))
        .or_else(|| apply_effects(style, name, value, v, fonts))
        .or_else(|| apply_logical_motion(style, name, value, v, fonts))
        .or_else(|| apply_flex_grid(style, name, value, v, fonts))
        .or_else(|| apply_position(style, name, value, v, fonts))
        .unwrap_or(false)
}
