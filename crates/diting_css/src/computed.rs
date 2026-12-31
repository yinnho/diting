//! `ComputedStyle`: the cascade's per-element result.
//!
//! The type stays re-exported from the crate root. This module names the
//! keyword and length types the fields are written in.

use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;

use crate::color_modern::ModernColor;
use crate::computed_hash::{
    hash_content_value, hash_f32, hash_grid_tracks, hash_length, hash_opt_disc, hash_opt_f32,
    hash_opt_font_style, hash_opt_length, hash_opt_line_height, hash_opt_vertical_align,
    hash_sides,
};
use crate::content::{ContentValue, PseudoPair};
use crate::custom_props::CustomProps;
use crate::geom::{Color, Length, LineHeightSpec, Sides, SvgPaint, Transform2D};
use crate::sheet::ContainerType;
use crate::style_kw::{
    AlignContentMode, AlignMode, BackgroundClip, BorderCollapse, BorderSides, BorderStyle,
    BoxSizing, ClearSide, ColumnSpan, DecoStyle, DecoThick, Display, FlexDirection, FlexWrapMode,
    FloatSide, FontStyle, FontVariantEmoji, FontVariantPosition, GridTrack, JustifyMode,
    ListStyleType, ObjectFit, ObjectPositionPart, OutlineStyle, Overflow, OverflowWrap,
    PositionMode, TableLayout, TextDecorations, TextOverflow, VerticalAlign, WebkitBoxKind,
    WhiteSpace, WhiteSpaceCollapse, WritingMode,
};
use crate::text_align::{TextAlign, TextAlignLast, TextDirection, TextTransform};
use crate::transition::{AnimationSpec, TransitionSpec, add_len, mul_len};
use crate::{BoxShadow, MixBlendMode, TextShadow};

/// Compact 8-byte storage for `counter-reset` / `counter-increment` lists:
/// `None` when empty (the 99.9% case), boxed Vec when populated (8 B inline vs
/// 24 B `Vec` or 16 B `Box<[_]>`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Hash)]
#[allow(clippy::box_collection)]
pub struct CounterOps(Option<Box<Vec<(String, i32)>>>);

impl CounterOps {
    #[inline]
    pub fn as_slice(&self) -> &[(String, i32)] {
        self.0.as_deref().map_or(&[], Vec::as_slice)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.0.as_deref().is_none_or(Vec::is_empty)
    }
}

impl Deref for CounterOps {
    type Target = [(String, i32)];

    #[inline]
    fn deref(&self) -> &Self::Target {
        self.as_slice()
    }
}

impl From<Vec<(String, i32)>> for CounterOps {
    fn from(v: Vec<(String, i32)>) -> Self {
        if v.is_empty() {
            Self(None)
        } else {
            Self(Some(Box::new(v)))
        }
    }
}

/// The computed values this slice models. Deliberately tiny: enough to lock
/// cascade ordering, specificity, inline override, and inheritance semantics.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ComputedStyle {
    /// Outer display role. `None` means "not declared anywhere".
    pub display: Option<Display>,
    /// True while `display` still holds the cascade's UA-default fill
    /// (`Some(ua_display(tag))`). The CSSOM layer reports Chrome's per-tag
    /// UA display for those tags (table→table, li→list-item, ...) without
    /// the layout engine needing table/list box types (obscura #771).
    pub display_from_ua: bool,
    /// True when authored `display: inline-flex` mapped onto `Display::Flex`.
    pub display_inline_flex: bool,
    /// True when authored `display: inline-grid` mapped onto `Display::Grid`
    /// so Markdown export can distinguish inline-grid (inline boundaries) from
    /// block-level grid (block children) without changing taffy layout.
    pub display_inline_grid: bool,
    /// True when authored `display: inline-table` mapped onto `Display::Table`.
    pub display_inline_table: bool,
    /// True when authored `display: contents` mapped onto `Display::Inline`
    /// so callers can distinguish boxless contents wrappers from inline boxes.
    pub display_contents: bool,
    /// True when authored `display: inline list-item` mapped onto `Display::Inline`.
    pub display_inline_list_item: bool,
    /// True when the nearest box-generating ancestor (propagating through
    /// `display: contents` wrappers per CSS Display 3 §2.7) is a flex or grid
    /// container, blockifying this element's computed outer display role.
    pub parent_blockifies: bool,
    pub color: Option<Color>,
    /// Authored-space twins of the three colour slots (#17): Chrome's
    /// computed value keeps modern colour functions in their own space
    /// (`oklch(0.7 0.1 200)`), so the CSSOM face needs the tag alongside
    /// the sRGB bytes. `None` = legacy spelling (rgb()/rgba()).
    pub color_modern: Option<ModernColor>,
    /// `color-scheme` (#18): authored tokens (`light dark`), lowercased,
    /// non-inherited per spec; `None` = undeclared (gCS reports `normal`).
    pub color_scheme: Option<String>,
    /// The ancestor-resolved used scheme for this element HAD it declared no
    /// `color-scheme` of its own (#18): `light-dark()` with no own
    /// declaration walks the tree (Chrome: a root `dark` flips descendants),
    /// while the page default is LIGHT — prefers-color-scheme never reaches
    /// a `normal` page (probed Chrome 145, 2026-11-06).
    pub scheme_dark_hint: bool,
    /// SVG paint properties (svg v1). Deliberately NON-inherited here: the
    /// svg subtree compiler does paint inheritance itself, because CSS
    /// presentation-attribute priority (own CSS > own attr > inherited CSS)
    /// needs to distinguish "declared on this element" from "inherited",
    /// which a merged ComputedStyle can't. `None` = nothing declared on this
    /// element; the svg compiler seeds unset chains with the SVG initial
    /// values (fill black, stroke none, width 1).
    pub svg_fill: Option<SvgPaint>,
    pub svg_stroke: Option<SvgPaint>,
    pub svg_stroke_width: Option<f32>,
    pub svg_dasharray: Option<Box<Vec<f32>>>,
    /// `stroke-dashoffset` (animation input): the dash phase shift, in the
    /// same user units as the dasharray. The svg compiler folds it into the
    /// stroke so `stroke-dashoffset` keyframes produce the self-draw effect.
    pub svg_dashoffset: Option<f32>,
    pub background_color: Option<Color>,
    pub background_color_modern: Option<ModernColor>,
    /// Bitmask tracking author CSS that overrides UA form-control chrome
    /// (bit 0: `background`/`background-color`, bit 1: `border*`, bit 2: `appearance: none`).
    pub ua_chrome_flags: u8,
    /// `box-shadow` layers (blitz#349 family, v1), non-inherited; first
    /// layer paints on top (CSS paint order). `None` = `none`.
    pub box_shadow: Option<Box<Vec<BoxShadow>>>,
    /// `text-shadow` layers (blitz#271 family), INHERITED (copied down in
    /// `cascade_element` like `color`); first layer paints on top.
    /// `None` = `none`.
    pub text_shadow: Option<Arc<Vec<TextShadow>>>,
    /// `backdrop-filter: blur(<length>)` (blitz#901 family), v1 blur-only,
    /// NON-inherited: the px blur radius applied to whatever painted
    /// beneath the element's border box before its own background. `None`
    /// = `none`.
    pub backdrop_blur: Option<f32>,
    /// `filter` (raw value, v1 position face): non-inherited. A non-none
    /// filter makes the element the containing block for its fixed AND
    /// absolute descendants (#316), like a transform; rendering the effects
    /// is later work. `None` = `none`.
    pub filter: Option<String>,
    /// `perspective` (raw value, v1 position face): same hijack semantics
    /// as filter. `None` = `none`.
    pub perspective: Option<String>,
    /// `mix-blend-mode` (#222), non-inherited: `None` = `normal`. A
    /// non-normal value establishes a stacking context and opens a blend
    /// bracket around the element's whole rendering at collect time.
    pub mix_blend_mode: Option<MixBlendMode>,
    /// Shorthand sides in CSS order (top right bottom left), already expanded.
    pub margin: Sides,
    pub padding: Sides,
    /// Uniform border (batch 4b): per-side widths, ONE color and ONE style
    /// for all sides — per-side colors/styles are later batches. A border
    /// lays out (content inset) and paints only when `border_style` is set
    /// to a line style; `none`/`hidden` (or unset, the CSS initial) mean no
    /// border. Widths accept the keywords thin/medium/thick (1/3/5px).
    pub border_width: Sides,
    pub border_color: Option<Color>,
    pub border_color_modern: Option<ModernColor>,
    pub border_style: Option<BorderStyle>,
    pub border_sides: Option<Box<BorderSides>>,
    /// Authored box size (non-inherited): px (em/rem resolved) or %.
    /// Interpretation (content-box vs border-box edges) is `box_sizing`'s
    /// call — the layout layer does the edge mapping at taffy hand-off.
    pub width: Option<Length>,
    /// Percent-bearing math for width/min-width/max-width that only layout
    /// can evaluate (see `calc::pct_math`); the Length slot holds a placeholder.
    pub width_expr: Option<std::sync::Arc<str>>,
    pub min_width_expr: Option<std::sync::Arc<str>>,
    pub max_width_expr: Option<std::sync::Arc<str>>,
    pub height: Option<Length>,
    /// `box-sizing` (non-inherited; the `*` reset idiom sets it per element).
    /// `None` = the CSS initial `content-box`.
    pub box_sizing: Option<BoxSizing>,
    /// `background-clip` (non-inherited; `None` = initial `border-box`).
    pub background_clip: Option<BackgroundClip>,
    /// `box-decoration-break: clone` (non-inherited, initial `slice`).
    /// V1 consumer: the inline background-clip: text fill, where clone
    /// restarts the gradient at every wrapped line (each line fragment is
    /// its own box). Block fragmentation effects are out of scope.
    pub box_decoration_clone: bool,
    /// Font size in px (absolute keywords/units resolved by the caller's sheet
    /// context; here we accept px/em/% where em resolves against parent).
    pub font_size: Option<f32>,
    pub font_weight: Option<u16>,
    pub font_style: Option<FontStyle>,
    pub font_stretch: Option<f32>,
    /// Inherited: nearest ancestor's declared value, `None` = `normal`.
    pub line_height: Option<LineHeightSpec>,
    /// Inherited: extra space added to each rendered word-separator (the
    /// collapsed " " token's advance, CSS Text §7.1). `None` = `normal`
    /// (no extra); negative values tighten.
    pub word_spacing: Option<f32>,
    /// Inherited: `font-variant-caps` synthesis (`small-caps`). `None` =
    /// unset (inherits as `normal`). Synthesized small caps render lowercase
    /// runs as uppercase glyphs at 70% of the font size (Blink's synthesis
    /// ratio); true capitals and caseless chars keep the full size.
    pub font_variant_caps: Option<bool>,
    pub font_variant_alternates: Option<String>,
    pub font_variant_emoji: Option<FontVariantEmoji>,
    pub font_variant_position: Option<FontVariantPosition>,
    pub overflow_wrap: Option<OverflowWrap>,
    pub white_space_collapse: Option<WhiteSpaceCollapse>,
    pub writing_mode: Option<WritingMode>,
    /// Inherited: `text-transform` case mapping applied to the rendered text
    /// runs — measure and paint both consume the same transformed string,
    /// while the DOM keeps the original (textContent is untouched, Chrome's
    /// contract). `None` = unset (inherits as `none`); a declared `None`
    /// variant resets an inherited transform.
    pub text_transform: Option<TextTransform>,
    /// Queryable-container marker + name (css-conditional-5). Marker only —
    /// no containment behavior is modeled.
    pub container_type: ContainerType,
    pub container_name: Option<String>,
    /// Inherited: `nowrap` disables wrapping for inline runs inside this box.
    /// `None` = `normal`.
    pub white_space: Option<WhiteSpace>,
    /// Inherited, attribute-derived (#139): the nearest ancestor's
    /// `lang`/`xml:lang` attribute. Not a cascade property — author rules
    /// never write it; the text layer maps it to the run's Han-unification
    /// font slot (`diting_layout::text::han`).
    pub lang: Option<Arc<str>>,
    /// `text-overflow` (non-inherited): the marker a clipping box draws over
    /// overflowing inline content. `None` = `clip`.
    pub text_overflow: Option<TextOverflow>,
    /// `line-clamp` / `-webkit-line-clamp` (non-inherited, both names write
    /// this slot): keep at most N line boxes, ellipsize the Nth. Count-only
    /// by design (takumi #1965): the clamp never consults the box's content
    /// height, so N lines that sum a hair past a rounded height all stay.
    /// `None` = `none`. Chrome only HONORS the clamp on the legacy
    /// `-webkit-box` display with vertical orient — see [`Self::clamp_lines`].
    pub line_clamp: Option<u32>,
    /// `display: -webkit-box` / `-webkit-inline-box` (#275), non-inherited:
    /// which legacy-flexbox display the cascade declared. Layout maps both
    /// to plain Block/InlineBlock geometry, but the flag arms the clamp.
    pub webkit_box: Option<WebkitBoxKind>,
    /// `-webkit-box-orient: vertical` (or its `block-axis` synonym), parsed
    /// independently of `display` so declaration order never matters — the
    /// clamp gate reads the conjunction at layout time.
    pub webkit_box_vertical: bool,
    pub text_align: Option<TextAlign>,
    /// Inline base direction (#188-3, blitz#981): `direction: ltr|rtl`,
    /// inherited; the `dir` attribute hint fills the same slot below author
    /// declarations. `None` = ltr (the initial value), never "unset" —
    /// an inherited rtl survives as Some(Rtl) down the subtree.
    pub direction: Option<TextDirection>,
    /// Per-axis overflow (css-overflow-3). `None` = not declared (visible
    /// initial); the `overflow` shorthand writes both axes, so it clobbers
    /// prior longhands the way a real shorthand does. The §3.1 pair rule
    /// (visible + non-visible coerces the visible side to auto) applies on
    /// read in [`ComputedStyle::resolved_overflow`].
    pub overflow_x: Option<Overflow>,
    pub overflow_y: Option<Overflow>,
    /// `scrollbar-width` (non-inherited); `None` = `auto`.
    pub scrollbar_width: Option<crate::ScrollbarWidth>,
    /// `scrollbar-gutter` (non-inherited); `None` = `auto`.
    pub scrollbar_gutter: Option<crate::ScrollbarGutter>,
    /// `scrollbar-color` (inherited): (thumb, track); `None` = `auto`.
    pub scrollbar_color: Option<(Color, Color)>,
    /// `accent-color` (inherited): explicit color; `None` = `auto`.
    pub accent_color: Option<Color>,
    /// Layout's post-solve verdict for this scroll container (never set by
    /// the cascade; see [`crate::UsedScrollbar`]).
    pub used_scrollbar: Option<crate::UsedScrollbar>,
    /// `text-align-last` (#214, blitz#998), inherited; None = the initial
    /// `auto` (defer to text-align). Paint consumes it via
    /// [`ComputedStyle::physical_text_align_last`] as a per-run last-line
    /// offset.
    pub text_align_last: Option<TextAlignLast>,
    // --- flex/grid pass-through (batch 2c): px/fr-only, non-inherited ---
    pub flex_direction: Option<FlexDirection>,
    pub flex_wrap: Option<FlexWrapMode>,
    /// Real flex/grid alignment — separate from `text_align`, which only
    /// addresses inline content (upstream keeps them distinct too).
    pub justify_content: Option<JustifyMode>,
    pub align_items: Option<AlignMode>,
    /// `align-content` — cross-axis distribution of wrapped lines (flex) or
    /// tracks (grid). Mapped only for flex/grid containers, where Chrome
    /// applies it; block containers ignore it. `None` = unset (`normal`,
    /// which computes stretch-like on flex/grid) — only an author
    /// declaration yields a keyword.
    pub align_content: Option<AlignContentMode>,
    /// Item-side self-alignment (#188-2, blitz#977): `align-self` and
    /// `justify-self` on the item. `None` = auto/normal/unset — defer to the
    /// container's items-level default. Consumed by the out-of-flow
    /// static-position pass (an abspos box is "the sole item of its flow
    /// parent", so its own self-alignment resolves there); in-flow items
    /// ride the container's `align_items`/`justify_content` as before.
    pub align_self: Option<AlignMode>,
    pub justify_self: Option<JustifyMode>,
    /// `justify-items` on a grid container — the inline-axis default an
    /// item's `justify-self: auto` falls back to. Flexbox ignores it.
    pub justify_items: Option<JustifyMode>,
    pub flex_grow: Option<f32>,
    pub flex_shrink: Option<f32>,
    /// Length-percentage (`auto` stays None — the initial value).
    pub flex_basis: Option<Length>,
    pub column_gap: Option<Length>,
    pub row_gap: Option<Length>,
    /// `column-width`. `None` is `auto`. A length is absolute px (em/rem/vw
    /// already folded). The multicol layout itself is not modeled.
    pub column_width: Option<Length>,
    /// `column-count`. `None` is `auto`. `Some(n)` is an integer ≥ 1.
    pub column_count: Option<u32>,
    pub column_span: Option<ColumnSpan>,
    pub animation_timeline: Option<Box<str>>,
    pub animation_range_start: Option<Box<str>>,
    pub animation_range_end: Option<Box<str>>,
    pub background_position_x: Option<String>,
    pub background_position_y: Option<String>,
    /// Track list (px / rem / fr / auto / minmax). `None` = not declared.
    pub grid_template_columns: Option<Box<Vec<GridTrack>>>,
    pub grid_template_rows: Option<Box<Vec<GridTrack>>>,
    /// Specified spellings for getComputedStyle. `None` is the initial
    /// (`none`, `row`, or `auto`). Tracks above stay the layout form;
    /// `repeat()` is kept here so the computed value can round-trip.
    pub grid_rows_specified: Option<String>,
    pub grid_cols_specified: Option<String>,
    pub grid_areas_specified: Option<String>,
    pub grid_auto_flow_specified: Option<String>,
    pub grid_auto_rows_specified: Option<String>,
    pub grid_auto_cols_specified: Option<String>,
    /// `grid-template-areas` cell matrix, rows of names (`.` = null cell).
    /// Non-rectangular declarations are dropped — the spec makes them
    /// invalid — so the layout side can trust the shape.
    pub grid_template_areas: Option<Box<Vec<Vec<String>>>>,
    /// Named area an item is placed into (`grid-area: <name>`); resolves to
    /// the area's implicit `<name>-start`/`<name>-end` grid lines.
    pub grid_area: Option<Box<str>>,
    /// Computed `grid-row` / `grid-column` lines. `None` is `auto`.
    /// A number is the line (`2`), `span N` spans tracks.
    pub grid_row_start: Option<String>,
    pub grid_row_end: Option<String>,
    pub grid_column_start: Option<String>,
    pub grid_column_end: Option<String>,
    // --- positioning + size clamps (batch 2d), non-inherited ---
    pub position: Option<PositionMode>,
    /// Inset offsets (top/right/bottom/left): px or %.
    pub top: Option<Length>,
    pub right: Option<Length>,
    pub bottom: Option<Length>,
    pub left: Option<Length>,
    pub min_width: Option<Length>,
    pub max_width: Option<Length>,
    pub min_height: Option<Length>,
    pub max_height: Option<Length>,
    /// Declared aspect ratio (width/height); `auto` stays None.
    pub aspect_ratio: Option<f32>,
    /// True when `aspect-ratio` declared a `<ratio>` component (including
    /// degenerate ratios such as `0/1` or `auto 0/1`), so CSS Sizing 4
    /// preserves `min-width/min-height: auto`.
    pub has_aspect_ratio_val: bool,
    /// Replaced-content fit (batch 5c), non-inherited; initial Fill.
    pub object_fit: Option<ObjectFit>,
    /// (x, y) object-position parts, non-inherited; initial 50%/50%.
    pub object_position: Option<Box<(ObjectPositionPart, ObjectPositionPart)>>,
    /// `z-index` (batch 6a), non-inherited; None = auto. Only meaningful on
    /// positioned elements (flex/grid-item support is a later batch).
    pub z_index: Option<i32>,
    /// `zoom` (#120): the element's computed zoom factor — declared here or
    /// inherited (Chrome makes zoom an inherited property); `None` = the
    /// initial 1. Non-standard, but Tmall-class publish UIs size their whole
    /// panel in design coordinates and set `zoom: viewport/1280` on the
    /// wrapper; without honoring it every box renders at design size and the
    /// form overflows the viewport.
    pub zoom: Option<f32>,
    /// The zoom THIS element declares (never inherited; `None` = no
    /// declaration of its own). The accumulated factor a subtree renders
    /// at is the ancestors' product times this — NOT `zoom` above, which
    /// already carries the inherited value and would double-count it.
    pub zoom_declared: Option<f32>,
    /// Accumulated zoom factor for THIS node (ancestors' product × own),
    /// filled by compute_styles' tree walk — 1.0 outside zoom subtrees.
    /// Geometry px in this ComputedStyle are ALREADY scaled by it (the same
    /// walk), so layout/paint read px as-is; only sizes that never pass
    /// through the cascade (replaced-element naturals) multiply by it
    /// themselves.
    pub zoom_accum: f32,
    /// `opacity` (animation batch A), non-inherited; None = 1 (the initial
    /// value) so untouched subtrees skip alpha work entirely. The paint pass
    /// multiplies it into everything the element's subtree emits — color
    /// alphas for Bg/Border/Text, an explicit item alpha for Image/Svg/
    /// Replaced — which matches Chrome's group compositing for fades.
    pub opacity: Option<f32>,
    /// `transform` function list (animation batch B; obscura #740 lineage,
    /// widened in the affine batch): translate/translate3d/translateX/
    /// translateY, scale/scaleX/scaleY, rotate/skewX/skewY and matrix
    /// composed into one 2D affine. Percentages resolve against the
    /// element's own border-box size at collect time; the map moves paint,
    /// gBCR and hit testing but NOT the layout box (Chrome semantics:
    /// transforms never affect layout).
    pub transform: Option<Transform2D>,
    /// 3D `transform` column-major 4x4 matrix when the transform list uses 3D
    /// functions (`perspective`, `rotateX`, `rotateY`, non-planar `matrix3d`).
    /// Boxed to keep `ComputedStyle` compact on deep recursive layout stacks.
    pub transform_3d: Option<Box<[f64; 16]>>,
    /// CSSOM View `scroll-behavior`: `true` = `smooth`, `false` = `auto`.
    pub scroll_behavior_smooth: bool,
    /// CSS Transforms L2 individual `translate` property (#140): (x, y) with
    /// px/percent/0 slots — percent resolves against the element's own border
    /// box at collect time, same as the transform-list translate. v1 is 2D:
    /// a third (z) component invalidates the declaration.
    pub translate_prop: Option<Box<(Length, Length)>>,
    /// Individual `rotate` property (#140): Z-axis angle in degrees. 3D axis
    /// forms (`rotate: x 45deg`) are dropped — same 2D posture as the
    /// transform list.
    pub rotate_prop: Option<f32>,
    /// Individual `scale` property (#140): (x, y); `scale: 2` is (2, 2).
    pub scale_prop: Option<(f32, f32)>,
    /// `transform-origin` (#244): (x, y, z). Keywords normalize to
    /// percentages at parse. x/y percentages resolve against the border box
    /// at collect time; z is an absolute length (0 when omitted). The 2D
    /// pivot uses x/y only.
    pub transform_origin: Option<(Length, Length, Length)>,
    /// Parsed `animation` shorthand (CSS animations batch). The cascade
    /// only stores it; `sample_css_animation` resolves it against the
    /// stylesheet's `@keyframes` table at a time the caller supplies, then
    /// overrides opacity/transform/stroke-dashoffset in place.
    pub animation: Option<Box<AnimationSpec>>,
    /// Parsed `transition` shorthand (CSS transitions batch). Like the
    /// animation shorthand the cascade only stores it; the JS face diffs a
    /// tracked property and registers a `CssTransition` with the engine,
    /// and `sample_css_transitions` resolves registered entries against the
    /// virtual clock. Comma lists collapse to the first entry.
    pub transition: Option<Box<TransitionSpec>>,
    /// When the element has an `animation` and also declares `--*` custom
    /// properties referencing `var(...)`, retain the winning raw token streams
    /// so post-animation sampling can re-substitute `var(--animated)`.
    pub raw_custom_with_var: Option<Box<Vec<(String, String)>>>,
    /// Uniform circular `border-radius` (batch 6b): ONE length/percentage
    /// applied to all four corners (the 1-value syntax — by far the most
    /// common form). Percentages resolve against the box width. Per-corner
    /// and elliptical (`rx ry`) radii are a later batch.
    pub border_radius: Option<Length>,
    /// Per-corner radii (batch 7c), CSS corner order (top-left, top-right,
    /// bottom-right, bottom-left), each an (rx, ry) pair — rx resolves
    /// against the box width, ry against its height (the elliptical form).
    /// `None` when no border-radius is declared; the uniform 1-value case
    /// fills all four pairs identically.
    pub corner_radii: Option<[(Length, Length); 4]>,
    /// `float` (batch 8a), non-inherited; None = none (the initial value).
    pub float_side: Option<FloatSide>,
    /// `clear`, non-inherited; None = none.
    pub clear_side: Option<ClearSide>,
    /// `background-image` longhand, kept as the raw (already var()-substituted)
    /// token stream — gradients/urls don't feed layout, so there is no parsed
    /// form; this exists so the CSSOM reports author-set images instead of
    /// the `none` initial. The `background` shorthand does NOT fill it (v1).
    pub background_image: Option<Box<str>>,
    /// `mask-image`, same raw-token posture as `background_image` (#22): the
    /// paint slice doesn't rasterize masks, the field exists so the CSSOM
    /// reports the computed spelling (stops re-serialized #17-style) instead
    /// of echoing the declared inline text. The `mask` shorthand fills it
    /// (gradient tokens only, like `background`).
    pub mask_image: Option<Box<str>>,
    /// `clip-path`, raw-token posture again (#24): no clip rasterization
    /// behind it, the field exists so the CSSOM reports the declared shape
    /// and answers the `none` initial instead of the echo's empty string.
    pub clip_path: Option<String>,
    /// Legacy `clip: rect(...)` (CSS 2.1 §11.1.2 / CSS Masking 1), non-inherited;
    /// `None` = `auto`.
    pub clip: Option<Box<str>>,
    /// `font-family`, raw author token stream (same posture as
    /// `background_image`): this slice resolves fonts at raster time from
    /// the default stack, so there is no parsed form — the field exists so
    /// the CSSOM reports the author's stack (inherited, like the spec) and
    /// downstream exporters can name real typefaces.
    pub font_family: Option<Arc<str>>,
    /// `border-collapse` (table layout): collapse = adjacent cell borders
    /// merge (we realize this as zero cell gaps), separate = the HTML
    /// default 2px `border-spacing`. `None` = not declared (separate).
    pub border_collapse: Option<BorderCollapse>,
    /// `border-spacing` (table layout, inherited): `(horizontal, vertical)` px.
    /// `None` = UA default `(2.0, 2.0)`.
    pub border_spacing: Option<(f32, f32)>,
    /// `caption-side` (table layout, inherited): `true` = `bottom`, `false` = `top`.
    pub caption_side_bottom: bool,
    /// `table-layout` (table layout): `fixed` = column widths come from
    /// authored sources only (colgroup/col attributes, first-row cell
    /// widths) and later-row content never widens a column; `auto` = the
    /// initial content-measured layout. `None` = not declared (auto).
    pub table_layout: Option<TableLayout>,
    /// `list-style-type`, INHERITED (every browser UA sheet declares it on
    /// the list containers and li picks it up through inheritance). `None`
    /// = nothing declared anywhere — the CSS initial `disc` applies at the
    /// marker use site. `Some(None)` is the author reset (`list-style:
    /// none`), which suppresses the marker.
    pub list_style_type: Option<ListStyleType>,
    /// `list-style-position`, INHERITED (`Some(true)` = `inside`,
    /// `Some(false)` / `None` = `outside`).
    pub list_style_position_inside: Option<bool>,
    /// `vertical-align` on table cells (blitz#508); None = not declared
    /// (the UA middle default applies at the cell alignment site). The
    /// valign attribute feeds the same slot as a presentational hint, so
    /// an author declaration outranks the attribute by construction.
    pub vertical_align: Option<VerticalAlign>,
    /// `text-decoration-line` declared on THIS element (never inherited —
    /// propagation to inline descendants happens at paint-collect time).
    /// `Some(empty set)` is meaningful: `text-decoration: none` on a u/s/a
    /// clears the UA decoration.
    pub text_decoration_line: Option<TextDecorations>,
    /// `text-decoration-style`. `None` is the initial `solid`.
    pub text_decoration_style: Option<DecoStyle>,
    /// Explicit `text-decoration-color`. `None` is currentcolor, which the
    /// shorthand omits even after it resolves to the used color.
    pub text_decoration_color: Option<Color>,
    /// `text-decoration-thickness`. `None` is the initial `auto`.
    pub text_decoration_thickness: Option<DecoThick>,
    /// `outline-style`. `None` is the initial `none` (`hidden` computes to
    /// the same keyword).
    pub outline_style: Option<OutlineStyle>,
    /// Explicit `outline-color`. `None` is currentcolor, which the snapshot
    /// omits so the shorthand can follow the used color.
    pub outline_color: Option<Color>,
    /// `outline-width`. `None` is the initial `medium` (3px).
    pub outline_width: Option<Length>,
    /// `outline-offset`. `None` is the initial `0px`. The `outline` shorthand
    /// does not reset this.
    pub outline_offset: Option<Length>,
    /// Custom properties (`--*`), which DO inherit: the var() substitution
    /// source. Values are stored raw (author tokens) — !important stripped at
    /// insertion; resolution to colors/lengths happens at use sites. Stored as
    /// a persistent `Arc`-linked parent chain ([`CustomProps`]) so inheritance
    /// is O(1) and per-element overrides push a tiny local overlay instead of
    /// cloning the full ancestor map.
    pub custom: CustomProps,
    /// `content` (generated content batch): only pseudo boxes read it.
    /// `attr()` stays unresolved here — the host's attributes live outside
    /// this module — and resolves at the cascade's visit site.
    pub content: Option<ContentValue>,
    /// The flattened text of `content` after the cascade's visit resolved
    /// counters/quotes/attr() against the walk state — the box builder's
    /// face. The symbolic `content` above stays untouched for the CSSOM
    /// computed-value face (#19: Chrome's gCS ::before serves
    /// `counter(c) ". "` while the rendered box shows `2. `).
    pub content_resolved: Option<Box<str>>,
    /// `counter-reset: <name> [<int>]? ...` — non-inherited; empty is
    /// also what `none` parses to.
    pub counter_reset: CounterOps,
    /// `counter-increment: <name> [<int>]? ...` — defaults to +1 per name.
    pub counter_increment: CounterOps,
    /// `quotes: <pair>+` flattened `[open, close, open, close, ...]` —
    /// inherited. `None` = the UA default pair; `Some(empty)` = `quotes:
    /// none` (open-quote/close-quote render nothing).
    pub quotes: Option<Arc<Vec<String>>>,
    /// Generated-content pseudos keyed on the HOST element (the cascade's
    /// visit fills them; layout synthesizes the boxes). `None` = no matching
    /// pseudo rule — the overwhelmingly common case, zero cost.
    pub pseudos: Option<Box<PseudoPair>>,
    /// `visibility` (CSS 2.1 §11.2), inherited; `visibility_declared` tracks
    /// whether this element itself declared `visibility` (so a child's
    /// `visibility: visible` can override an ancestor's `visibility: hidden`).
    pub visibility: Option<crate::style_kw::Visibility>,
    pub visibility_declared: bool,
    /// `content-visibility` (CSS Containment 2), non-inherited.
    pub content_visibility: Option<crate::style_kw::ContentVisibility>,
    /// `pointer-events` (UI Events / SVG2), inherited (`true` = `none`, `false` = hit-testable).
    pub pointer_events_none: bool,
    /// `pointer-events: bounding-box | all` (SVG2), inherited; lets SVG
    /// container elements (`<g>`, nested `<svg>`) and transparent regions hit-test
    /// by bounding box.
    pub pointer_events_bounding_box: bool,
    /// `resize` (CSS Basic UI L3), non-inherited.
    pub resize: Option<crate::style_kw::ResizeMode>,
    /// `contain` layout/paint containment flags (CSS Containment 2), non-inherited.
    pub contain_layout: bool,
    pub contain_paint: bool,
    /// `will-change` creates a containing block for `position: fixed`/`absolute`
    /// descendants when listing `transform`/`perspective`/`filter`/`backdrop-filter`/`contain`
    /// (CSS Will Change Level 1 §2.2), non-inherited.
    pub will_change_cb: bool,
    /// `transform-style: preserve-3d` (CSS Transforms L2), non-inherited.
    pub transform_style_preserve_3d: bool,
    /// Rare non-inherited raw computed spellings (`contain`, `will-change`,
    /// `overflow-clip-margin`) boxed off the hot `ComputedStyle` struct.
    pub rare_layout: Option<Box<RareLayoutStrings>>,
}

/// Boxed storage for rare non-inherited string-valued layout/containment properties.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RareLayoutStrings {
    pub contain_raw: Option<String>,
    pub will_change: Option<String>,
    pub overflow_clip_margin: Option<String>,
    pub break_before: Option<String>,
    pub break_after: Option<String>,
}

impl ComputedStyle {
    pub fn rare_layout_mut(&mut self) -> &mut RareLayoutStrings {
        self.rare_layout.get_or_insert_with(Default::default)
    }
}

impl ComputedStyle {
    /// The line-clamp face Chrome actually ships (#275, CDP-pinned on 155):
    /// `-webkit-line-clamp` only acts on the legacy `-webkit-box` display
    /// with `-webkit-box-orient: vertical` — plain blocks, flex containers
    /// and horizontal boxes all ignore the clamp, and `overflow` plays no
    /// part. Returns the clamped line count when that face is armed.
    pub fn clamp_lines(&self) -> Option<u32> {
        self.line_clamp
            .filter(|_| self.webkit_box.is_some() && self.webkit_box_vertical)
    }

    /// css-overflow-3 §3.1 pair rule: if one axis is neither `visible` nor
    /// `clip`, `visible` computes to `auto` and `clip` computes to `hidden`.
    /// Pairing `visible` with `clip` keeps both axes uncoerced.
    #[inline]
    pub fn resolved_overflow(&self) -> (Overflow, Overflow) {
        let x = self.overflow_x.unwrap_or(Overflow::Visible);
        let y = self.overflow_y.unwrap_or(Overflow::Visible);
        let is_vis_or_clip = |o: Overflow| matches!(o, Overflow::Visible | Overflow::Clip);
        if is_vis_or_clip(x) && is_vis_or_clip(y) {
            return (x, y);
        }
        let coerce = |o: Overflow| match o {
            Overflow::Visible => Overflow::Auto,
            Overflow::Clip => Overflow::Hidden,
            other => other,
        };
        (coerce(x), coerce(y))
    }

    /// The single-value merge the coarse internal consumers classify with
    /// (any-axis clip, viewport propagation): the strongest axis wins
    /// (scroll > auto > hidden > clip > visible).
    #[inline]
    pub fn effective_overflow(&self) -> Overflow {
        let (x, y) = self.resolved_overflow();
        let rank = |o: Overflow| match o {
            Overflow::Scroll => 4,
            Overflow::Auto => 3,
            Overflow::Hidden => 2,
            Overflow::Clip => 1,
            Overflow::Visible => 0,
        };
        if rank(x) >= rank(y) { x } else { y }
    }

    /// True when either axis clips descendants' paint (the paint clip gates
    /// read through this).
    #[inline]
    pub fn clips_descendants(&self) -> bool {
        self.overflow_x.is_some_and(|o| o != Overflow::Visible)
            || self.overflow_y.is_some_and(|o| o != Overflow::Visible)
    }

    /// True when this element establishes a containing block for `position: fixed`
    /// (and `position: absolute`) descendants per CSS Transforms / Filter Effects /
    /// CSS Containment / CSS Will Change.
    #[inline]
    pub fn creates_fixed_containing_block(&self) -> bool {
        self.effective_transform().is_some()
            || self.filter.is_some()
            || self.perspective.is_some()
            || self.backdrop_blur.is_some()
            || self.contain_layout
            || self.contain_paint
            || self.will_change_cb
    }
}

/// The final transform of an element folds the three CSS Transforms L2
/// individual properties around the `transform` list (#140):
/// `translate ∘ rotate ∘ scale ∘ transform` — the individual properties are
/// applied AFTER the list, exactly the spec's concatenation order.
///
/// Composes outward from the list's affine (each individual property wraps
/// the accumulated matrix): scale multiplies the linear part and the slots
/// stay symbolic; rotate mixes the slots' axes, so a percent slot — which
/// can't ride a rotated map — makes the whole composition give up on the
/// individual properties and keep the plain list (a rare combination; the
/// honest alternative is dropping the declaration, which is worse).
/// translate lands outermost and just adds.
impl ComputedStyle {
    /// Consume-time physical alignment (#188-3, blitz#981): start/end —
    /// and the undeclared initial, which IS start (css-text-3) — resolve
    /// against the element's own base direction. The computed style keeps
    /// the logical keyword (Chrome reports start/end verbatim); only
    /// layout's consume sites (to_taffy_style) call this.
    pub fn physical_text_align(&self) -> Option<TextAlign> {
        let rtl = self.direction == Some(TextDirection::Rtl);
        match self.text_align {
            Some(TextAlign::Start) | None => Some(if rtl {
                TextAlign::Right
            } else {
                TextAlign::Left
            }),
            Some(TextAlign::End) => Some(if rtl {
                TextAlign::Left
            } else {
                TextAlign::Right
            }),
            other => other,
        }
    }

    /// Consume-time physical LAST-line alignment (#214, blitz#998): `auto`
    /// — the initial — defers to `text-align` (no override, so None);
    /// start/end resolve against direction like [`Self::physical_text_align`].
    /// `justify` consumes as None too: there is no stretch machinery to
    /// justify the last line against (the computed face still reports the
    /// keyword verbatim).
    pub fn physical_text_align_last(&self) -> Option<TextAlign> {
        let rtl = self.direction == Some(TextDirection::Rtl);
        match self.text_align_last {
            None | Some(TextAlignLast::Auto) | Some(TextAlignLast::Justify) => None,
            Some(TextAlignLast::Left) => Some(TextAlign::Left),
            Some(TextAlignLast::Right) => Some(TextAlign::Right),
            Some(TextAlignLast::Center) => Some(TextAlign::Center),
            Some(TextAlignLast::Start) => Some(if rtl {
                TextAlign::Right
            } else {
                TextAlign::Left
            }),
            Some(TextAlignLast::End) => Some(if rtl {
                TextAlign::Left
            } else {
                TextAlign::Right
            }),
        }
    }

    #[inline]
    pub fn effective_transform(&self) -> Option<Transform2D> {
        if self.translate_prop.is_none() && self.rotate_prop.is_none() && self.scale_prop.is_none()
        {
            return self.transform;
        }
        self.effective_transform_individual()
    }

    #[cold]
    #[inline(never)]
    fn effective_transform_individual(&self) -> Option<Transform2D> {
        let mut m = self.transform.unwrap_or(Transform2D {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: Length::Px(0.0),
            ty: Length::Px(0.0),
        });
        if let Some((sx, sy)) = self.scale_prop {
            m.a *= sx;
            m.c *= sx;
            m.b *= sy;
            m.d *= sy;
            m.tx = mul_len(m.tx, sx);
            m.ty = mul_len(m.ty, sy);
        }
        if let Some(deg) = self.rotate_prop {
            let rad = deg.to_radians();
            let (sin, cos) = rad.sin_cos();
            // Percent slots can't ride a rotated axis map (add_len would mix
            // units) — the rare rotate+percent-translate combination keeps
            // the plain transform list instead of dropping everything.
            let (tx_px, ty_px) = match (m.tx, m.ty) {
                (Length::Px(x), Length::Px(y)) => (x, y),
                _ => return self.transform,
            };
            let (a, b, c, d) = (m.a, m.b, m.c, m.d);
            m.a = cos * a - sin * b;
            m.b = sin * a + cos * b;
            m.c = cos * c - sin * d;
            m.d = sin * c + cos * d;
            m.tx = Length::Px(cos * tx_px - sin * ty_px);
            m.ty = Length::Px(sin * tx_px + cos * ty_px);
        }
        if let Some(&(tx, ty)) = self.translate_prop.as_deref() {
            // Outermost: adds without passing through the linear part.
            // Mixed-unit slots (list px + property percent) can't compose —
            // same give-up posture as the rotate arm.
            match (add_len(m.tx, tx), add_len(m.ty, ty)) {
                (Some(x), Some(y)) => {
                    m.tx = x;
                    m.ty = y;
                }
                _ => return self.transform,
            }
        }
        Some(m)
    }

    /// Forget paint-only fields so two cascades can be compared for "would
    /// the box tree come out the same". The solve reads geometry, fonts,
    /// and generated content; color, shadows, opacity, and transforms do
    /// not move boxes (transforms are applied at collect). A field left
    /// intact is compared — a new layout input cannot hide inside this
    /// strip. Paint fields forgotten here only cost an extra solve.
    #[inline]
    pub fn is_background_clip_text(&self) -> bool {
        self.background_clip == Some(BackgroundClip::Text)
    }

    #[inline]
    pub fn border_style_side(&self, side: usize) -> Option<BorderStyle> {
        match self.border_sides.as_ref() {
            Some(bs) => bs.styles[side],
            None => self.border_style,
        }
    }

    #[inline]
    pub fn border_color_side(&self, side: usize) -> (Option<Color>, Option<ModernColor>) {
        match self.border_sides.as_ref() {
            Some(bs) => (bs.colors[side], bs.colors_modern[side]),
            None => (self.border_color, self.border_color_modern),
        }
    }

    pub fn ensure_border_sides(&mut self) -> &mut BorderSides {
        let (st, col, cm) = (
            self.border_style,
            self.border_color,
            self.border_color_modern,
        );
        self.border_sides.get_or_insert_with(|| {
            Box::new(BorderSides {
                styles: [st; 4],
                colors: [col; 4],
                colors_modern: [cm; 4],
            })
        })
    }

    pub fn strip_paint_for_solve_eq(&mut self) {
        let fixed_cb = self.creates_fixed_containing_block();
        self.scrollbar_color = None;
        self.accent_color = None;
        self.used_scrollbar = None;
        self.color = None;
        self.color_modern = None;
        self.color_scheme = None;
        self.scheme_dark_hint = false;
        self.svg_fill = None;
        self.svg_stroke = None;
        self.svg_stroke_width = None;
        self.svg_dasharray = None;
        self.svg_dashoffset = None;
        self.background_color = None;
        self.background_color_modern = None;
        self.ua_chrome_flags = 0;
        self.border_color = None;
        self.border_color_modern = None;
        if let Some(bs) = self.border_sides.as_mut() {
            bs.colors = [None; 4];
            bs.colors_modern = [None; 4];
            if bs.styles.iter().all(|&st| st == self.border_style) {
                self.border_sides = None;
            }
        }
        self.box_shadow = None;
        self.text_shadow = None;
        self.backdrop_blur = None;
        self.mix_blend_mode = None;
        self.background_clip = None;
        self.box_decoration_clone = false;
        self.opacity = None;
        self.transform = None;
        self.transform_3d = None;
        self.translate_prop = None;
        self.rotate_prop = None;
        self.scale_prop = None;
        self.transform_origin = None;
        self.animation = None;
        self.animation_timeline = None;
        self.animation_range_start = None;
        self.animation_range_end = None;
        self.background_position_x = None;
        self.background_position_y = None;
        self.column_span = None;
        self.font_variant_alternates = None;
        self.font_variant_emoji = None;
        self.font_variant_position = None;
        self.transition = None;
        self.border_radius = None;
        self.corner_radii = None;
        self.object_fit = None;
        self.object_position = None;
        self.z_index = None;
        self.background_image = None;
        self.mask_image = None;
        self.clip_path = None;
        self.clip = None;
        self.text_decoration_line = None;
        self.text_decoration_style = None;
        self.text_decoration_color = None;
        self.text_decoration_thickness = None;
        self.outline_style = None;
        self.outline_color = None;
        self.outline_width = None;
        self.outline_offset = None;
        self.pointer_events_none = false;
        self.pointer_events_bounding_box = false;
        self.resize = None;
        self.rare_layout = None;
        self.custom = Default::default();
        self.raw_custom_with_var = None;
        if fixed_cb && !self.creates_fixed_containing_block() {
            // Preserve the 1-bit fixed/absolute containing-block boundary
            // (from transform / backdrop-filter) so styles with differing
            // `creates_fixed_containing_block()` never compare equal, matching
            // `hash_layout_fields`.
            self.transform = Some(Transform2D {
                a: 1.0,
                b: 0.0,
                c: 0.0,
                d: 1.0,
                tx: Length::Px(0.0),
                ty: Length::Px(0.0),
            });
        }
        if let Some(pair) = self.pseudos.as_mut() {
            pair.overflow_extent = None;
            if let Some(before) = pair.before.as_mut() {
                before.strip_paint_for_solve_eq();
            }
            if let Some(after) = pair.after.as_mut() {
                after.strip_paint_for_solve_eq();
            }
        }
    }

    /// Feed every layout-relevant (non-paint) field into `h`.
    ///
    /// Uses exhaustive destructuring so adding a new field to `ComputedStyle`
    /// requires explicitly classifying it as layout-hashed or paint-ignored,
    /// matching [`Self::strip_paint_for_solve_eq`] without cloning the style.
    pub fn hash_layout_fields<H: Hasher>(&self, h: &mut H) {
        let ComputedStyle {
            display,
            display_from_ua,
            display_inline_flex,
            display_inline_grid,
            display_inline_table,
            display_contents,
            display_inline_list_item,
            parent_blockifies,
            color: _,
            color_modern: _,
            color_scheme: _,
            scheme_dark_hint: _,
            svg_fill: _,
            svg_stroke: _,
            svg_stroke_width: _,
            svg_dasharray: _,
            svg_dashoffset: _,
            background_color: _,
            background_color_modern: _,
            ua_chrome_flags: _,
            box_shadow: _,
            text_shadow: _,
            backdrop_blur: _,
            filter,
            perspective,
            mix_blend_mode: _,
            margin,
            padding,
            border_width,
            border_color: _,
            border_color_modern: _,
            border_style,
            border_sides,
            width,
            width_expr,
            min_width_expr,
            max_width_expr,
            height,
            box_sizing,
            background_clip: _,
            box_decoration_clone: _,
            font_size,
            font_weight,
            font_style,
            font_stretch,
            line_height,
            word_spacing,
            font_variant_caps,
            font_variant_alternates: _,
            font_variant_emoji: _,
            font_variant_position: _,
            overflow_wrap,
            white_space_collapse,
            writing_mode,
            text_transform,
            container_type,
            container_name,
            white_space,
            lang,
            text_overflow,
            line_clamp,
            webkit_box,
            webkit_box_vertical,
            text_align,
            direction,
            overflow_x,
            overflow_y,
            scrollbar_width,
            scrollbar_gutter,
            scrollbar_color: _,
            accent_color: _,
            used_scrollbar: _,
            text_align_last,
            flex_direction,
            flex_wrap,
            justify_content,
            align_items,
            align_content,
            align_self,
            justify_self,
            justify_items,
            flex_grow,
            flex_shrink,
            flex_basis,
            column_gap,
            row_gap,
            column_width,
            column_count,
            column_span: _,
            animation_timeline: _,
            animation_range_start: _,
            animation_range_end: _,
            background_position_x: _,
            background_position_y: _,
            grid_template_columns,
            grid_template_rows,
            grid_rows_specified,
            grid_cols_specified,
            grid_areas_specified,
            grid_auto_flow_specified,
            grid_auto_rows_specified,
            grid_auto_cols_specified,
            grid_template_areas,
            grid_area,
            grid_row_start,
            grid_row_end,
            grid_column_start,
            grid_column_end,
            position,
            top,
            right,
            bottom,
            left,
            min_width,
            max_width,
            min_height,
            max_height,
            aspect_ratio,
            has_aspect_ratio_val,
            object_fit: _,
            object_position: _,
            z_index: _,
            zoom,
            zoom_declared,
            zoom_accum,
            opacity: _,
            transform: _,
            transform_3d: _,
            scroll_behavior_smooth,
            translate_prop: _,
            rotate_prop: _,
            scale_prop: _,
            transform_origin: _,
            animation: _,
            transition: _,
            raw_custom_with_var: _,
            border_radius: _,
            corner_radii: _,
            float_side,
            clear_side,
            background_image: _,
            mask_image: _,
            clip_path: _,
            clip: _,
            font_family,
            border_collapse,
            border_spacing,
            caption_side_bottom,
            table_layout,
            list_style_type,
            list_style_position_inside,
            vertical_align,
            text_decoration_line: _,
            text_decoration_style: _,
            text_decoration_color: _,
            text_decoration_thickness: _,
            outline_style: _,
            outline_color: _,
            outline_width: _,
            outline_offset: _,
            custom: _,
            content,
            content_resolved,
            counter_reset,
            counter_increment,
            quotes,
            pseudos,
            visibility,
            visibility_declared,
            content_visibility,
            pointer_events_none: _,
            pointer_events_bounding_box: _,
            resize: _,
            contain_layout,
            contain_paint,
            will_change_cb,
            transform_style_preserve_3d,
            rare_layout: _,
        } = self;

        #[inline(always)]
        fn sides_any(s: Sides) -> bool {
            s.top.is_some() || s.right.is_some() || s.bottom.is_some() || s.left.is_some()
        }
        let zoom_bits = if *zoom_accum == 0.0 {
            0.0f32.to_bits()
        } else if zoom_accum.is_nan() {
            f32::NAN.to_bits()
        } else {
            zoom_accum.to_bits()
        };
        let gutter_bits: u64 = match scrollbar_gutter {
            None => 0,
            Some(g) => 4 | ((g.stable as u64) << 1) | (g.both_edges as u64),
        };
        let fvc_bits: u64 = match font_variant_caps {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        };
        let lspi_bits: u64 = match list_style_position_inside {
            None => 0,
            Some(false) => 1,
            Some(true) => 2,
        };
        let w0: u64 = (*contain_layout as u64)
            | ((*contain_paint as u64) << 1)
            | ((*will_change_cb as u64) << 2)
            | ((*transform_style_preserve_3d as u64) << 3)
            | ((*display_from_ua as u64) << 4)
            | ((*display_inline_flex as u64) << 5)
            | ((*display_inline_grid as u64) << 6)
            | ((*display_inline_table as u64) << 7)
            | ((*display_contents as u64) << 8)
            | ((*display_inline_list_item as u64) << 9)
            | ((*parent_blockifies as u64) << 10)
            | ((*webkit_box_vertical as u64) << 11)
            | ((*has_aspect_ratio_val as u64) << 12)
            | ((*scroll_behavior_smooth as u64) << 13)
            | ((*caption_side_bottom as u64) << 14)
            | ((*visibility_declared as u64) << 15)
            | (gutter_bits << 16)
            | (fvc_bits << 19)
            | (lspi_bits << 21)
            | ((self.creates_fixed_containing_block() as u64) << 23)
            | ((zoom_bits as u64) << 32);

        let w1: u64 = (border_style.is_some() as u64)
            | ((box_sizing.is_some() as u64) << 1)
            | ((overflow_wrap.is_some() as u64) << 2)
            | ((white_space_collapse.is_some() as u64) << 3)
            | ((writing_mode.is_some() as u64) << 4)
            | ((text_transform.is_some() as u64) << 5)
            | ((white_space.is_some() as u64) << 6)
            | ((text_overflow.is_some() as u64) << 7)
            | ((webkit_box.is_some() as u64) << 8)
            | ((text_align.is_some() as u64) << 9)
            | ((direction.is_some() as u64) << 10)
            | ((overflow_x.is_some() as u64) << 11)
            | ((overflow_y.is_some() as u64) << 12)
            | ((scrollbar_width.is_some() as u64) << 13)
            | ((text_align_last.is_some() as u64) << 14)
            | ((flex_direction.is_some() as u64) << 15)
            | ((flex_wrap.is_some() as u64) << 16)
            | ((justify_content.is_some() as u64) << 17)
            | ((align_items.is_some() as u64) << 18)
            | ((align_content.is_some() as u64) << 19)
            | ((align_self.is_some() as u64) << 20)
            | ((justify_self.is_some() as u64) << 21)
            | ((justify_items.is_some() as u64) << 22)
            | ((position.is_some() as u64) << 23)
            | ((float_side.is_some() as u64) << 24)
            | ((clear_side.is_some() as u64) << 25)
            | ((border_collapse.is_some() as u64) << 26)
            | ((table_layout.is_some() as u64) << 27)
            | ((list_style_type.is_some() as u64) << 28)
            | ((visibility.is_some() as u64) << 29)
            | ((content_visibility.is_some() as u64) << 30)
            | ((font_weight.is_some() as u64) << 31)
            | ((font_style.is_some() as u64) << 32)
            | ((line_height.is_some() as u64) << 33)
            | ((vertical_align.is_some() as u64) << 34)
            | ((font_stretch.is_some() as u64) << 35)
            | ((word_spacing.is_some() as u64) << 36)
            | ((flex_grow.is_some() as u64) << 37)
            | ((flex_shrink.is_some() as u64) << 38)
            | ((aspect_ratio.is_some() as u64) << 39)
            | ((zoom.is_some() as u64) << 40)
            | ((zoom_declared.is_some() as u64) << 41)
            | ((sides_any(*margin) as u64) << 42)
            | ((sides_any(*padding) as u64) << 43)
            | ((sides_any(*border_width) as u64) << 44)
            | ((height.is_some() as u64) << 45)
            | ((flex_basis.is_some() as u64) << 46)
            | ((column_gap.is_some() as u64) << 47)
            | ((row_gap.is_some() as u64) << 48)
            | ((column_width.is_some() as u64) << 49)
            | ((top.is_some() as u64) << 50)
            | ((right.is_some() as u64) << 51)
            | ((bottom.is_some() as u64) << 52)
            | ((left.is_some() as u64) << 53)
            | ((min_width.is_some() as u64) << 54)
            | ((max_width.is_some() as u64) << 55)
            | ((min_height.is_some() as u64) << 56)
            | ((max_height.is_some() as u64) << 57);

        let w2: u64 = (filter.is_some() as u64)
            | ((perspective.is_some() as u64) << 1)
            | ((border_sides.is_some() as u64) << 2)
            | ((width_expr.is_some() as u64) << 3)
            | ((min_width_expr.is_some() as u64) << 4)
            | ((max_width_expr.is_some() as u64) << 5)
            | ((container_name.is_some() as u64) << 6)
            | ((lang.is_some() as u64) << 7)
            | ((line_clamp.is_some() as u64) << 8)
            | ((column_count.is_some() as u64) << 9)
            | ((grid_template_columns.is_some() as u64) << 10)
            | ((grid_template_rows.is_some() as u64) << 11)
            | ((grid_rows_specified.is_some() as u64) << 12)
            | ((grid_cols_specified.is_some() as u64) << 13)
            | ((grid_areas_specified.is_some() as u64) << 14)
            | ((grid_auto_flow_specified.is_some() as u64) << 15)
            | ((grid_auto_rows_specified.is_some() as u64) << 16)
            | ((grid_auto_cols_specified.is_some() as u64) << 17)
            | ((grid_template_areas.is_some() as u64) << 18)
            | ((grid_area.is_some() as u64) << 19)
            | ((grid_row_start.is_some() as u64) << 20)
            | ((grid_row_end.is_some() as u64) << 21)
            | ((grid_column_start.is_some() as u64) << 22)
            | ((grid_column_end.is_some() as u64) << 23)
            | ((font_family.is_some() as u64) << 24)
            | ((border_spacing.is_some() as u64) << 25)
            | ((content.is_some() as u64) << 26)
            | ((content_resolved.is_some() as u64) << 27)
            | ((!counter_reset.is_empty() as u64) << 28)
            | ((!counter_increment.is_empty() as u64) << 29)
            | ((quotes.is_some() as u64) << 30)
            | ((pseudos.is_some() as u64) << 31);

        w0.hash(h);
        w1.hash(h);
        w2.hash(h);
        std::mem::discriminant(container_type).hash(h);
        hash_opt_disc(display, h);
        hash_opt_length(*width, h);
        hash_opt_f32(*font_size, h);

        macro_rules! hd {
            ($($opt:expr),* $(,)?) => {
                $(if let Some(x) = $opt { std::mem::discriminant(x).hash(h); })*
            };
        }
        macro_rules! hf {
            ($($opt:expr),* $(,)?) => {
                $(if let Some(v) = *$opt { hash_f32(v, h); })*
            };
        }
        macro_rules! hl {
            ($($opt:expr),* $(,)?) => {
                $(if let Some(l) = *$opt { hash_length(l, h); })*
            };
        }
        macro_rules! ho {
            ($($opt:expr),* $(,)?) => {
                $(if let Some(x) = $opt { x.hash(h); })*
            };
        }

        if w1 != 0 {
            if (w1 & 0x0000_00ff) != 0 {
                hd!(
                    border_style,
                    box_sizing,
                    overflow_wrap,
                    white_space_collapse,
                    writing_mode,
                    text_transform,
                    white_space,
                    text_overflow,
                );
            }
            if (w1 & 0x0000_7f00) != 0 {
                hd!(
                    webkit_box,
                    text_align,
                    direction,
                    overflow_x,
                    overflow_y,
                    scrollbar_width,
                    text_align_last,
                );
            }
            if (w1 & 0x007f_8000) != 0 {
                hd!(
                    flex_direction,
                    flex_wrap,
                    justify_content,
                    align_items,
                    align_content,
                    align_self,
                    justify_self,
                    justify_items,
                );
            }
            if (w1 & 0x7f80_0000) != 0 {
                hd!(
                    position,
                    float_side,
                    clear_side,
                    border_collapse,
                    table_layout,
                    list_style_type,
                    visibility,
                    content_visibility,
                );
            }
            if (w1 & (0xfu64 << 31)) != 0 {
                if let Some(w) = *font_weight {
                    w.hash(h);
                }
                if font_style.is_some() {
                    hash_opt_font_style(*font_style, h);
                }
                if line_height.is_some() {
                    hash_opt_line_height(*line_height, h);
                }
                if vertical_align.is_some() {
                    hash_opt_vertical_align(*vertical_align, h);
                }
            }
            if (w1 & (0x7fu64 << 35)) != 0 {
                hf!(
                    font_stretch,
                    word_spacing,
                    flex_grow,
                    flex_shrink,
                    aspect_ratio,
                    zoom,
                    zoom_declared
                );
            }
            if (w1 & (0x7u64 << 42)) != 0 {
                if (w1 & (1u64 << 42)) != 0 {
                    hash_sides(*margin, h);
                }
                if (w1 & (1u64 << 43)) != 0 {
                    hash_sides(*padding, h);
                }
                if (w1 & (1u64 << 44)) != 0 {
                    hash_sides(*border_width, h);
                }
            }
            if (w1 & (0x1fffu64 << 45)) != 0 {
                hl!(
                    height,
                    flex_basis,
                    column_gap,
                    row_gap,
                    column_width,
                    top,
                    right,
                    bottom,
                    left,
                    min_width,
                    max_width,
                    min_height,
                    max_height,
                );
            }
        }

        if w2 != 0 {
            if (w2 & 0x3ff) != 0 {
                ho!(filter, perspective);
                if let Some(b) = border_sides {
                    b.styles
                        .map(|s| s.map(|v| std::mem::discriminant(&v)))
                        .hash(h);
                }
                ho!(
                    width_expr,
                    min_width_expr,
                    max_width_expr,
                    container_name,
                    lang
                );
                if let Some(x) = *line_clamp {
                    x.hash(h);
                }
                if let Some(x) = *column_count {
                    x.hash(h);
                }
            }
            if (w2 & (0x3fffu64 << 10)) != 0 {
                if grid_template_columns.is_some() {
                    hash_grid_tracks(grid_template_columns.as_deref(), h);
                }
                if grid_template_rows.is_some() {
                    hash_grid_tracks(grid_template_rows.as_deref(), h);
                }
                ho!(
                    grid_rows_specified,
                    grid_cols_specified,
                    grid_areas_specified,
                    grid_auto_flow_specified,
                    grid_auto_rows_specified,
                    grid_auto_cols_specified,
                    grid_template_areas,
                    grid_area,
                    grid_row_start,
                    grid_row_end,
                    grid_column_start,
                    grid_column_end,
                );
            }
            if (w2 & (0xffu64 << 24)) != 0 {
                ho!(font_family);
                if let Some((x, y)) = *border_spacing {
                    (x.to_bits(), y.to_bits()).hash(h);
                }
                if let Some(cv) = content {
                    hash_content_value(cv, h);
                }
                ho!(content_resolved);
                if !counter_reset.is_empty() {
                    counter_reset.hash(h);
                }
                if !counter_increment.is_empty() {
                    counter_increment.hash(h);
                }
                ho!(quotes);
                if let Some(pair) = pseudos {
                    let pmask = (pair.before.is_some() as u8) | ((pair.after.is_some() as u8) << 1);
                    pmask.hash(h);
                    if let Some(b) = &pair.before {
                        b.hash_layout_fields(h);
                    }
                    if let Some(a) = &pair.after {
                        a.hash_layout_fields(h);
                    }
                }
            }
        }
    }

    /// 64-bit layout-only fingerprint (ignores paint-only fields).
    pub fn layout_fingerprint(&self) -> u64 {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.hash_layout_fields(&mut h);
        h.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paint_diff_matches_for_solve_width_diff_does_not() {
        let mut paint_a = ComputedStyle {
            color: Some(crate::Color(0, 0, 0, 255)),
            width: Some(crate::Length::Px(100.0)),
            ..ComputedStyle::default()
        };
        let mut paint_b = paint_a.clone();
        paint_b.color = Some(crate::Color(255, 0, 0, 255));
        paint_b.border_color = Some(crate::Color(0, 255, 0, 255));
        paint_b.opacity = Some(0.5);
        assert_eq!(paint_a.layout_fingerprint(), paint_b.layout_fingerprint());
        paint_a.strip_paint_for_solve_eq();
        paint_b.strip_paint_for_solve_eq();
        assert_eq!(paint_a, paint_b);

        let mut wide = ComputedStyle {
            width: Some(crate::Length::Px(240.0)),
            ..ComputedStyle::default()
        };
        assert_ne!(paint_a.layout_fingerprint(), wide.layout_fingerprint());
        wide.strip_paint_for_solve_eq();
        assert_ne!(paint_a, wide);

        // -0.0 and +0.0 normalize identically, matching PartialEq.
        let neg_zero = ComputedStyle {
            width: Some(crate::Length::Px(-0.0)),
            ..ComputedStyle::default()
        };
        let pos_zero = ComputedStyle {
            width: Some(crate::Length::Px(0.0)),
            ..ComputedStyle::default()
        };
        assert_eq!(neg_zero.layout_fingerprint(), pos_zero.layout_fingerprint());
    }

    #[test]
    fn computed_style_stays_compact() {
        let cs_sz = std::mem::size_of::<ComputedStyle>();
        assert!(
            cs_sz <= 1760,
            "ComputedStyle regressed past 1760 B budget (was 2072 B before Track M1 compaction): got {cs_sz} B"
        );
        assert!(
            std::mem::size_of::<CounterOps>() == 8,
            "CounterOps must stay pointer-sized (8 B)"
        );
        assert!(
            std::mem::size_of::<Option<ContentValue>>() <= 40,
            "Option<ContentValue> regressed past 40 B: got {} B",
            std::mem::size_of::<Option<ContentValue>>()
        );
    }

    #[test]
    fn packed_hash_layout_fields_distinguishes_all_buckets_and_ignores_paint() {
        let base = ComputedStyle::default();
        let base_fp = base.layout_fingerprint();

        // Paint-only mutations must not alter layout_fingerprint.
        let mut paint = base.clone();
        paint.color = Some(Color(10, 20, 30, 255));
        paint.background_color = Some(Color(40, 50, 60, 255));
        paint.opacity = Some(0.4);
        paint.z_index = Some(9);
        assert_eq!(base_fp, paint.layout_fingerprint());

        type Mutator = fn(&mut ComputedStyle);
        let cases: &[(&str, Mutator)] = &[
            ("contain_layout", |s| s.contain_layout = true),
            ("visibility_declared", |s| s.visibility_declared = true),
            ("scrollbar_gutter", |s| {
                s.scrollbar_gutter = Some(crate::ScrollbarGutter {
                    stable: true,
                    both_edges: false,
                });
            }),
            ("font_variant_caps", |s| s.font_variant_caps = Some(true)),
            ("list_style_position_inside", |s| {
                s.list_style_position_inside = Some(true);
            }),
            ("zoom_accum", |s| s.zoom_accum = 1.5),
            ("position", |s| s.position = Some(PositionMode::Absolute)),
            ("flex_direction", |s| {
                s.flex_direction = Some(FlexDirection::Column);
            }),
            ("font_weight", |s| s.font_weight = Some(700)),
            ("flex_grow", |s| s.flex_grow = Some(2.0)),
            ("margin_top", |s| s.margin.top = Some(Length::Px(8.0))),
            ("height_calc", |s| {
                s.height = Some(Length::Calc {
                    percent: 100.0,
                    px: -32.0,
                });
            }),
            ("filter", |s| s.filter = Some("blur(2px)".into())),
            ("grid_cols", |s| {
                s.grid_cols_specified = Some("1fr 1fr".into())
            }),
            ("border_spacing", |s| s.border_spacing = Some((4.0, 2.0))),
            ("counter_reset", |s| {
                s.counter_reset = vec![("c".into(), 1)].into();
            }),
            ("pseudos", |s| {
                let before = ComputedStyle {
                    width: Some(Length::Px(12.0)),
                    ..ComputedStyle::default()
                };
                s.pseudos = Some(Box::new(PseudoPair {
                    before: Some(before),
                    after: None,
                    overflow_extent: None,
                }));
            }),
        ];
        for &(label, mutate) in cases {
            let mut s = base.clone();
            mutate(&mut s);
            assert_ne!(
                base_fp,
                s.layout_fingerprint(),
                "layout_fingerprint must detect change in {label}"
            );
        }
    }

    #[test]
    fn p1_26_fixed_containing_block_toggles_change_layout_fingerprint_and_solve_eq() {
        let mut base = ComputedStyle::default();
        let mut tf1 = ComputedStyle {
            transform: Some(Transform2D {
                a: 1.0,
                b: 0.0,
                c: 0.0,
                d: 1.0,
                tx: Length::Px(10.0),
                ty: Length::Px(0.0),
            }),
            ..ComputedStyle::default()
        };
        let mut tf2 = ComputedStyle {
            transform: Some(Transform2D {
                a: 1.0,
                b: 0.0,
                c: 0.0,
                d: 1.0,
                tx: Length::Px(50.0),
                ty: Length::Px(0.0),
            }),
            ..ComputedStyle::default()
        };
        let mut bd = ComputedStyle {
            backdrop_blur: Some(6.0),
            ..ComputedStyle::default()
        };
        let mut flt = ComputedStyle {
            filter: Some("blur(2px)".into()),
            ..ComputedStyle::default()
        };
        let mut ind_tr = ComputedStyle {
            translate_prop: Some(Box::new((Length::Px(12.0), Length::Px(0.0)))),
            ..ComputedStyle::default()
        };

        // Toggling CB creation off <-> on MUST change layout_fingerprint and solve_eq.
        assert_ne!(base.layout_fingerprint(), tf1.layout_fingerprint());
        assert_ne!(base.layout_fingerprint(), bd.layout_fingerprint());
        assert_ne!(base.layout_fingerprint(), flt.layout_fingerprint());
        assert_ne!(base.layout_fingerprint(), ind_tr.layout_fingerprint());

        // Changing transform while staying a fixed CB stays paint-only.
        assert_eq!(tf1.layout_fingerprint(), tf2.layout_fingerprint());

        base.strip_paint_for_solve_eq();
        tf1.strip_paint_for_solve_eq();
        tf2.strip_paint_for_solve_eq();
        bd.strip_paint_for_solve_eq();
        flt.strip_paint_for_solve_eq();
        ind_tr.strip_paint_for_solve_eq();

        assert_ne!(base, tf1);
        assert_ne!(base, bd);
        assert_ne!(base, flt);
        assert_ne!(base, ind_tr);
        assert_eq!(tf1, tf2);
        assert_eq!(tf1, bd);
        assert_eq!(tf1, ind_tr);
    }
}
