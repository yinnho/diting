//! getComputedStyle value spelling (CSSOM serialization of used/computed values).

#[cfg(feature = "screenshot")]
use super::cssom_used::side_css;
#[cfg(feature = "screenshot")]
pub(crate) use super::cssom_used::{
    PlacedBox, ResolvedExtras, apply_resolved_extras_for_pseudo, cb_inline_for,
    compute_resolved_extras, compute_style_only_extras, content_block_for, placed_box_for,
    used_geometry,
};

/// CSSOM §2.1 "serialize a string": wrap in `"..."`, escape `"` / `\`, replace
/// NUL with U+FFFD, and escape C0/DEL control characters (including `\n`/`\r`)
/// as `\<hex> `.
#[cfg(feature = "screenshot")]
fn serialize_css_string(s: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\0' => out.push('\u{FFFD}'),
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\x01'..='\x1f' | '\x7f' => {
                let _ = write!(out, "\\{:x} ", ch as u32);
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Chrome's UA-sheet display for the tags whose CSSOM value differs from the
/// Block bucket the layout engine gives them. Layout intentionally has no
/// table/list box types, so `td` lays out as a block — but getComputedStyle
/// must still answer like a browser (obscura #771: a table's box type was
/// unreadable over CDP). Only consulted while `display_from_ua` is set.
#[cfg_attr(not(feature = "screenshot"), allow(dead_code))]
pub(super) fn ua_display_cssom(tag: Option<&str>) -> Option<&'static str> {
    match tag? {
        "table" => Some("table"),
        "tr" => Some("table-row"),
        "td" | "th" => Some("table-cell"),
        "thead" | "tbody" | "tfoot" => Some("table-row-group"),
        "col" => Some("table-column"),
        "colgroup" => Some("table-column-group"),
        "caption" => Some("table-caption"),
        "li" => Some("list-item"),
        _ => None,
    }
}

/// Chrome's computed spelling for a timing function (shared by the
/// animation-timing-function and transition-timing-function arms).
#[cfg(feature = "screenshot")]
pub(super) fn easing_cssom(e: diting_css::Easing) -> String {
    use diting_css::Easing;
    match e {
        Easing::Linear => "linear".into(),
        Easing::CubicBezier(0.25, 0.1, 0.25, 1.0) => "ease".into(),
        Easing::CubicBezier(0.42, 0.0, 1.0, 1.0) => "ease-in".into(),
        Easing::CubicBezier(0.0, 0.0, 0.58, 1.0) => "ease-out".into(),
        Easing::CubicBezier(0.42, 0.0, 0.58, 1.0) => "ease-in-out".into(),
        Easing::CubicBezier(a, b, c, d) => format!(
            "cubic-bezier({}, {}, {}, {})",
            format_number(a),
            format_number(b),
            format_number(c),
            format_number(d)
        ),
        Easing::Steps(n, pos) => {
            use diting_css::StepPos;
            match pos {
                StepPos::End | StepPos::JumpEnd => format!("steps({n})"),
                StepPos::Start => format!("steps({n}, start)"),
                StepPos::JumpStart => format!("steps({n}, jump-start)"),
                StepPos::JumpNone => format!("steps({n}, jump-none)"),
                StepPos::JumpBoth => format!("steps({n}, jump-both)"),
            }
        }
    }
}

/// `", lower-roman"`-style suffix for counter()/counters() re-serialization;
/// decimal is the initial value so Chrome omits it.
#[cfg(feature = "screenshot")]
pub(super) fn counter_style_suffix(style: diting_css::CounterStyle) -> String {
    use diting_css::CounterStyle;
    match style {
        CounterStyle::Decimal => String::new(),
        CounterStyle::DecimalLeadingZero => ", decimal-leading-zero".into(),
        CounterStyle::LowerAlpha => ", lower-alpha".into(),
        CounterStyle::UpperAlpha => ", upper-alpha".into(),
        CounterStyle::LowerRoman => ", lower-roman".into(),
        CounterStyle::UpperRoman => ", upper-roman".into(),
    }
}

/// Serialize one property of a cascaded [`ComputedStyle`] in Chrome's
/// computed-value spelling, for the `computed_style` op (getComputedStyle's
/// cascade layer). `None` means "not in the table" — the JS caller falls
/// through to its inline/dimension/default chain, so initial values never
/// shadow a caller that knows better. `cb_inline` is the element's
/// containing-block inline size when the op had geometry (#242): percentage
/// padding/margin arms resolve to Chrome's used px; without it (boxless
/// The property table the `computed_style` snapshot serializes — every
/// property [`computed_style_value`] can spell. Order is irrelevant (the
/// consumer is a JSON object); this list just guarantees the op and the
/// serializer stay in lockstep.
#[cfg(feature = "screenshot")]
pub(crate) const COMPUTED_STYLE_PROPS: &[&str] = &[
    "position",
    "z-index",
    "display",
    "visibility",
    "pointer-events",
    "resize",
    "list-style-position",
    "float",
    "clear",
    "content",
    "box-sizing",
    "background-clip",
    "overflow",
    "overflow-x",
    "overflow-y",
    "border-collapse",
    "table-layout",
    "vertical-align",
    "text-decoration-line",
    "text-decoration-style",
    "text-decoration-color",
    "text-decoration-thickness",
    "outline-style",
    "outline-width",
    "outline-color",
    "outline-offset",
    "accent-color",
    "font-size",
    "font-weight",
    "font-style",
    "min-width",
    "min-height",
    "max-width",
    "max-height",
    "text-align",
    "text-align-last",
    "direction",
    "line-height",
    "word-spacing",
    "text-transform",
    "font-variant-caps",
    "font-variant-alternates",
    "font-variant-emoji",
    "font-variant-position",
    "font-variant",
    "overflow-wrap",
    "white-space-collapse",
    "writing-mode",
    "object-fit",
    "background-position",
    "background-position-x",
    "background-position-y",
    "container-type",
    "container-name",
    "white-space",
    "text-overflow",
    "scrollbar-width",
    "scrollbar-gutter",
    "line-clamp",
    "-webkit-line-clamp",
    "color",
    "color-scheme",
    "background-color",
    "box-shadow",
    "backdrop-filter",
    "-webkit-backdrop-filter",
    "filter",
    "perspective",
    "text-shadow",
    "background-image",
    "mask-image",
    "-webkit-mask-image",
    "clip-path",
    "contain",
    "will-change",
    "transform-style",
    "overflow-clip-margin",
    "break-before",
    "break-after",
    "font-family",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "border-top-width",
    "border-right-width",
    "border-bottom-width",
    "border-left-width",
    "border-top-style",
    "border-right-style",
    "border-bottom-style",
    "border-left-style",
    "border-top-color",
    "border-right-color",
    "border-bottom-color",
    "border-left-color",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "margin-block-start",
    "margin-block-end",
    "margin-inline-start",
    "margin-inline-end",
    "padding-block-start",
    "padding-block-end",
    "padding-inline-start",
    "padding-inline-end",
    "transform-origin",
    "border-radius",
    "flex-direction",
    "flex-wrap",
    "flex-grow",
    "flex-shrink",
    "flex-basis",
    "row-gap",
    "column-gap",
    "column-width",
    "column-count",
    "column-span",
    "grid-template-rows",
    "grid-template-columns",
    "grid-template-areas",
    "grid-auto-flow",
    "grid-auto-rows",
    "grid-auto-columns",
    "grid-row-start",
    "grid-row-end",
    "grid-column-start",
    "grid-column-end",
    "justify-content",
    "justify-items",
    "justify-self",
    "align-content",
    "align-items",
    "align-self",
    "opacity",
    "zoom",
    "transform",
    "animation-name",
    "animation-duration",
    "animation-delay",
    "animation-timing-function",
    "animation-fill-mode",
    "animation-iteration-count",
    "animation-direction",
    "animation-play-state",
    "animation-timeline",
    "animation-range-start",
    "animation-range-end",
    "transition-property",
    "transition-duration",
    "transition-delay",
    "transition-timing-function",
    "transition-behavior",
    "scroll-behavior",
];

/// elements) they keep the declared spelling.
#[cfg(feature = "screenshot")]
pub(crate) fn computed_style_value(
    s: &diting_css::ComputedStyle,
    prop: &str,
    cssom_tag: Option<&str>,
    cb_inline: Option<f32>,
) -> Option<String> {
    computed_box(s, prop, cssom_tag, cb_inline)
        .or_else(|| computed_text(s, prop, cssom_tag, cb_inline))
        .or_else(|| computed_color_spacing(s, prop, cssom_tag, cb_inline))
        .or_else(|| computed_radius_layout(s, prop, cssom_tag, cb_inline))
        .or_else(|| computed_flex_grid(s, prop, cssom_tag, cb_inline))
        .or_else(|| computed_transform_motion(s, prop, cssom_tag, cb_inline))
        .flatten()
}

#[cfg(feature = "screenshot")]
use diting_css::rgb_css as cssom_color;

/// `computed_style_value` slice `position` … `background-clip`; outer `None` =
/// not this slice's property, the caller tries the next one.
#[cfg(feature = "screenshot")]
fn computed_box(
    s: &diting_css::ComputedStyle,
    prop: &str,
    cssom_tag: Option<&str>,
    _cb_inline: Option<f32>,
) -> Option<Option<String>> {
    use diting_css::*;
    Some(match prop {
        "position" => Some(
            match s.position {
                Some(PositionMode::Relative) => "relative",
                Some(PositionMode::Absolute) => "absolute",
                Some(PositionMode::Fixed) => "fixed",
                Some(PositionMode::Sticky) => "sticky",
                _ => "static",
            }
            .into(),
        ),
        "display" => {
            if s.display == Some(Display::None) {
                return Some(Some("none".into()));
            }
            if s.display == Some(Display::Inline) && s.display_contents {
                return Some(Some("contents".into()));
            }
            // CSS 2.2 §9.7, CSS Display 3 §2.7, Flexbox §4, Grid §6.1:
            // out-of-flow positioned (`absolute`/`fixed`), floated, and
            // in-flow children of flex/grid containers (walking through
            // `display: contents` wrappers) have their outer display role
            // blockified in `getComputedStyle`.
            let blockified = matches!(
                s.position,
                Some(diting_css::PositionMode::Absolute | diting_css::PositionMode::Fixed)
            ) || s.float_side.is_some()
                || s.parent_blockifies;
            if s.display_from_ua
                && let Some(ua) = ua_display_cssom(cssom_tag)
            {
                let spell = if blockified && !matches!(ua, "table" | "list-item") {
                    "block"
                } else {
                    ua
                };
                return Some(Some(spell.to_string()));
            }
            Some(
                match s.display {
                    Some(Display::Inline) if s.display_inline_list_item => {
                        if blockified {
                            "list-item"
                        } else {
                            "inline list-item"
                        }
                    }
                    Some(Display::Inline) => {
                        if blockified {
                            "block"
                        } else {
                            "inline"
                        }
                    }
                    Some(Display::InlineBlock) => {
                        if blockified {
                            "block"
                        } else {
                            "inline-block"
                        }
                    }
                    Some(Display::Flex) if !blockified && s.display_inline_flex => "inline-flex",
                    Some(Display::Flex) => "flex",
                    Some(Display::Grid) if !blockified && s.display_inline_grid => "inline-grid",
                    Some(Display::Grid) => "grid",
                    Some(Display::Table) if !blockified && s.display_inline_table => "inline-table",
                    Some(Display::Table) => "table",
                    Some(Display::TableRow) => {
                        if blockified {
                            "block"
                        } else {
                            "table-row"
                        }
                    }
                    Some(Display::TableCell) => {
                        if blockified {
                            "block"
                        } else {
                            "table-cell"
                        }
                    }
                    Some(Display::TableCaption) => {
                        if blockified {
                            "block"
                        } else {
                            "table-caption"
                        }
                    }
                    Some(Display::None) => "none",
                    _ => "block",
                }
                .into(),
            )
        }
        "z-index" => Some(match s.z_index {
            Some(z) => z.to_string(),
            None => "auto".into(),
        }),
        "visibility" => s.visibility.map(|v| {
            match v {
                Visibility::Visible => "visible",
                Visibility::Hidden => "hidden",
                Visibility::Collapse => "collapse",
            }
            .into()
        }),
        "pointer-events" => s.pointer_events_none.then(|| "none".into()),
        "resize" => s.resize.map(|r| {
            match r {
                diting_css::ResizeMode::None => "none",
                diting_css::ResizeMode::Both => "both",
                diting_css::ResizeMode::Horizontal => "horizontal",
                diting_css::ResizeMode::Vertical => "vertical",
                diting_css::ResizeMode::Inline => "inline",
                diting_css::ResizeMode::Block => "block",
            }
            .into()
        }),
        "list-style-position" => Some(
            if s.list_style_position_inside == Some(true) {
                "inside"
            } else {
                "outside"
            }
            .into(),
        ),
        "border-collapse" => Some(
            match s.border_collapse {
                Some(BorderCollapse::Collapse) => "collapse",
                _ => "separate",
            }
            .into(),
        ),
        "table-layout" => Some(
            match s.table_layout {
                Some(TableLayout::Fixed) => "fixed",
                _ => "auto",
            }
            .into(),
        ),
        // Declared values only: undeclared cells keep the JS caller's own
        // default chain (the UA middle behavior at the alignment site isn't
        // a declaration). Chrome's computed value: lengths are absolute px,
        // percentages keep their % shape.
        "vertical-align" => s.vertical_align.map(|va| match va {
            VerticalAlign::Top => "top".to_string(),
            VerticalAlign::Middle => "middle".to_string(),
            VerticalAlign::Bottom => "bottom".to_string(),
            VerticalAlign::Baseline => "baseline".to_string(),
            VerticalAlign::Sub => "sub".to_string(),
            VerticalAlign::Super => "super".to_string(),
            VerticalAlign::Length(px) => format!("{px}px"),
            VerticalAlign::Percent(p) => format!("{p}%"),
        }),
        "text-decoration-line" => Some(diting_css::deco_line_css(s.text_decoration_line)),
        "text-decoration-style" => Some(diting_css::deco_style_css(s.text_decoration_style).into()),
        "text-decoration-thickness" => {
            Some(diting_css::deco_thick_css(s.text_decoration_thickness))
        }
        // Absent when the color is currentcolor.
        "text-decoration-color" => s.text_decoration_color.as_ref().map(cssom_color),
        "outline-style" => Some(diting_css::outline_style_css(s.outline_style).into()),
        "outline-width" => Some(diting_css::outline_px_css(s.outline_width, "3px")),
        "outline-offset" => Some(diting_css::outline_px_css(s.outline_offset, "0px")),
        // Absent when the color is currentcolor.
        "outline-color" => s.outline_color.as_ref().map(cssom_color),
        "accent-color" => Some(
            s.accent_color
                .as_ref()
                .map(cssom_color)
                .unwrap_or_else(|| "auto".into()),
        ),
        "float" => Some(
            match s.float_side {
                Some(FloatSide::Left) => "left",
                Some(FloatSide::Right) => "right",
                None => "none",
            }
            .into(),
        ),
        "clear" => Some(
            match s.clear_side {
                Some(ClearSide::Left) => "left",
                Some(ClearSide::Right) => "right",
                Some(ClearSide::Both) => "both",
                Some(ClearSide::InlineStart) => "inline-start",
                Some(ClearSide::InlineEnd) => "inline-end",
                None => "none",
            }
            .into(),
        ),
        // Chrome's computed value is the declared keyword itself (not a used
        // value), so the CSS initial surfaces as content-box.
        // Strings stay quoted and counter() stays functional (#19). A bare
        // attr() quotes content_resolved; a host without it keeps attr(name).
        "content" => Some(match &s.content {
            Some(ContentValue::Str(t)) => serialize_css_string(t),
            Some(ContentValue::Attr(name)) => match s.content_resolved.as_deref() {
                Some(text) => serialize_css_string(text),
                None => format!("attr({})", name),
            },
            Some(ContentValue::Counter { name, style }) => {
                format!("counter({}{})", name, counter_style_suffix(*style))
            }
            Some(ContentValue::Counters { name, sep, style }) => format!(
                "counters({}, {}{})",
                name,
                serialize_css_string(sep),
                counter_style_suffix(*style)
            ),
            Some(ContentValue::OpenQuote) => "open-quote".into(),
            Some(ContentValue::CloseQuote) => "close-quote".into(),
            Some(ContentValue::NoQuote { close }) => {
                if *close {
                    "no-close-quote".into()
                } else {
                    "no-open-quote".into()
                }
            }
            Some(ContentValue::List(parts)) => parts
                .iter()
                .map(|p| match p {
                    ContentValue::Str(t) => serialize_css_string(t),
                    ContentValue::Attr(name) => format!("attr({})", name),
                    ContentValue::Counter { name, style } => {
                        format!("counter({}{})", name, counter_style_suffix(*style))
                    }
                    ContentValue::Counters { name, sep, style } => format!(
                        "counters({}, {}{})",
                        name,
                        serialize_css_string(sep),
                        counter_style_suffix(*style)
                    ),
                    ContentValue::OpenQuote => "open-quote".into(),
                    ContentValue::CloseQuote => "close-quote".into(),
                    ContentValue::NoQuote { close } => if *close {
                        "no-close-quote"
                    } else {
                        "no-open-quote"
                    }
                    .into(),
                    ContentValue::List(_) => "normal".into(),
                })
                .collect::<Vec<_>>()
                .join(" "),
            None => "normal".into(),
        }),
        "box-sizing" => Some(
            match s.box_sizing {
                Some(BoxSizing::BorderBox) => "border-box",
                _ => "content-box",
            }
            .into(),
        ),
        "background-clip" => Some(
            match s.background_clip {
                Some(BackgroundClip::PaddingBox) => "padding-box",
                Some(BackgroundClip::ContentBox) => "content-box",
                Some(BackgroundClip::Text) => "text",
                Some(BackgroundClip::BorderBox) | None => "border-box",
            }
            .into(),
        ),
        _ => return None,
    })
}

/// `computed_style_value` slice `overflow` … `line-clamp`; outer `None` =
/// not this slice's property, the caller tries the next one.
#[cfg(feature = "screenshot")]
fn computed_text(
    s: &diting_css::ComputedStyle,
    prop: &str,
    _cssom_tag: Option<&str>,
    _cb_inline: Option<f32>,
) -> Option<Option<String>> {
    use diting_css::*;
    Some(match prop {
        "overflow" => {
            let (x, y) = s.resolved_overflow();
            Some(if x == y {
                diting_css::overflow_name(x).into()
            } else {
                format!(
                    "{} {}",
                    diting_css::overflow_name(x),
                    diting_css::overflow_name(y)
                )
            })
        }
        "overflow-x" => {
            let (x, _) = s.resolved_overflow();
            Some(diting_css::overflow_name(x).into())
        }
        "overflow-y" => {
            let (_, y) = s.resolved_overflow();
            Some(diting_css::overflow_name(y).into())
        }
        "font-size" => s.font_size.map(|f| format!("{}px", f)),
        "font-weight" => s.font_weight.map(|w| w.to_string()),
        "font-style" => Some(match s.font_style {
            Some(FontStyle::Italic) => "italic".into(),
            Some(FontStyle::Oblique(deg)) => {
                if (deg - 14.0).abs() < 1e-3 {
                    "oblique".into()
                } else {
                    format!("oblique {}deg", format_number(deg))
                }
            }
            _ => "normal".into(),
        }),
        "min-width" | "min-height" => {
            let (slot, expr) = if prop == "min-width" {
                (&s.min_width, &s.min_width_expr)
            } else {
                (&s.min_height, &None)
            };
            Some(if let Some(e) = expr.as_deref() {
                e.to_string()
            } else {
                match slot {
                    None | Some(Length::Auto) => "0px".into(),
                    Some(Length::Px(v)) => format!("{}px", format_number(*v)),
                    Some(Length::Percent(p)) => format!("{}%", format_number(*p)),
                    Some(Length::Calc { percent, px }) => {
                        super::cssom_used::format_calc_pct_px(*percent, *px)
                    }
                    Some(Length::MinContent) => "min-content".into(),
                    Some(Length::MaxContent) => "max-content".into(),
                    Some(Length::FitContent) => "fit-content".into(),
                }
            })
        }
        "max-width" | "max-height" => {
            let (slot, expr) = if prop == "max-width" {
                (&s.max_width, &s.max_width_expr)
            } else {
                (&s.max_height, &None)
            };
            Some(if let Some(e) = expr.as_deref() {
                e.to_string()
            } else {
                match slot {
                    None | Some(Length::Auto) => "none".into(),
                    Some(Length::Px(v)) => format!("{}px", format_number(*v)),
                    Some(Length::Percent(p)) => format!("{}%", format_number(*p)),
                    Some(Length::Calc { percent, px }) => {
                        super::cssom_used::format_calc_pct_px(*percent, *px)
                    }
                    Some(Length::MinContent) => "min-content".into(),
                    Some(Length::MaxContent) => "max-content".into(),
                    Some(Length::FitContent) => "fit-content".into(),
                }
            })
        }
        "text-align" => Some(
            match s.text_align {
                Some(TextAlign::Center) => "center",
                Some(TextAlign::Right) => "right",
                // #188-3: start/end stay LOGICAL in the computed style —
                // Chrome reports them verbatim (measured: undeclared
                // reports "start" too, the css-text-3 initial value);
                // consume-time resolution flips the painted side, not
                // this face.
                Some(TextAlign::Start) | None => "start",
                Some(TextAlign::End) => "end",
                Some(TextAlign::Left) => "left",
                // #214: parsed/reported verbatim; the stretch itself is not
                // painted (consumed as start by layout).
                Some(TextAlign::Justify) => "justify",
            }
            .into(),
        ),
        "text-align-last" => Some(
            match s.text_align_last {
                Some(diting_css::TextAlignLast::Start) => "start",
                Some(diting_css::TextAlignLast::End) => "end",
                Some(diting_css::TextAlignLast::Left) => "left",
                Some(diting_css::TextAlignLast::Right) => "right",
                Some(diting_css::TextAlignLast::Center) => "center",
                Some(diting_css::TextAlignLast::Justify) => "justify",
                Some(diting_css::TextAlignLast::Auto) | None => "auto",
            }
            .into(),
        ),
        "direction" => Some(
            match s.direction {
                Some(diting_css::TextDirection::Rtl) => "rtl",
                _ => "ltr",
            }
            .into(),
        ),
        "line-height" => Some(match s.line_height {
            Some(LineHeightSpec::Number(n)) => {
                let fs = s.font_size.unwrap_or(diting_css::DEFAULT_ROOT_FONT_SIZE);
                format!("{}px", format_number(n * fs))
            }
            Some(LineHeightSpec::Px(v)) => format!("{}px", format_number(v)),
            _ => "normal".into(),
        }),
        "word-spacing" => Some(match s.word_spacing {
            Some(v) => format!("{}px", format_number(v)),
            None => "normal".into(),
        }),
        "font-variant-caps" => Some(match s.font_variant_caps {
            Some(true) => "small-caps".into(),
            _ => "normal".into(),
        }),
        // Declared-only (`color` posture): unset returns None so the JS
        // caller's default chain serves the initial — and the innerText walk
        // can tell a declared `none` (resets inheritance) from unset (keeps
        // the ancestor's transform). Same divergence-from-Chrome posture as
        // the other inherited props here (white-space).
        "text-transform" => s.text_transform.map(|t| match t {
            TextTransform::Uppercase => "uppercase".into(),
            TextTransform::Lowercase => "lowercase".into(),
            TextTransform::Capitalize => "capitalize".into(),
            TextTransform::None => "none".into(),
        }),
        "font-variant" => Some(match s.font_variant_caps {
            Some(true) => "small-caps".into(),
            _ => "normal".into(),
        }),
        "container-type" => Some(
            match s.container_type {
                diting_css::ContainerType::InlineSize => "inline-size",
                diting_css::ContainerType::Size => "size",
                _ => "normal",
            }
            .into(),
        ),
        "container-name" => Some(s.container_name.clone().unwrap_or_else(|| "none".into())),
        "white-space" => Some(
            match s.white_space {
                Some(diting_css::WhiteSpace::Nowrap) => "nowrap",
                Some(diting_css::WhiteSpace::Pre) => "pre",
                Some(diting_css::WhiteSpace::PreWrap) => "pre-wrap",
                Some(diting_css::WhiteSpace::PreLine) => "pre-line",
                Some(diting_css::WhiteSpace::BreakSpaces) => "break-spaces",
                _ => "normal",
            }
            .into(),
        ),
        "text-overflow" => Some(
            match s.text_overflow {
                Some(diting_css::TextOverflow::Ellipsis) => "ellipsis",
                _ => "clip",
            }
            .into(),
        ),
        "scrollbar-width" => Some(
            match s.scrollbar_width_kw() {
                diting_css::ScrollbarWidth::Auto => "auto",
                diting_css::ScrollbarWidth::Thin => "thin",
                diting_css::ScrollbarWidth::None => "none",
            }
            .into(),
        ),
        "scrollbar-gutter" => Some(
            match s.scrollbar_gutter_kw() {
                g if g.stable && g.both_edges => "stable both-edges",
                g if g.stable => "stable",
                _ => "auto",
            }
            .into(),
        ),
        // #271: both spellings answer from the one slot; Chrome serializes
        // the number bare ("2") and the initial as "none".
        "line-clamp" | "-webkit-line-clamp" => Some(match s.line_clamp {
            Some(n) => n.to_string(),
            None => "none".into(),
        }),
        _ => return None,
    })
}

/// `computed_style_value` slice `color` … `transform-origin`; outer `None` =
/// not this slice's property, the caller tries the next one.
#[cfg(feature = "screenshot")]
fn computed_color_spacing(
    s: &diting_css::ComputedStyle,
    prop: &str,
    _cssom_tag: Option<&str>,
    cb_inline: Option<f32>,
) -> Option<Option<String>> {
    use diting_css::*;
    let color = |c: &Color| cssom_color(c);
    Some(match prop {
        // #17: modern colour functions keep their authored space in the
        // computed value (oklch(0.7 0.1 200), color(srgb …)); legacy forms
        // collapse to rgb()/rgba().
        "color" => Some(match s.color_modern {
            Some(m) => m.to_css(),
            None => s.color.as_ref().map(color)?,
        }),
        "background-color" => Some(match s.background_color_modern {
            Some(m) => m.to_css(),
            None => s.background_color.as_ref().map(color)?,
        }),
        // #18: declared tokens verbatim, both undeclared and `normal` (and
        // `unset`/`initial`) report the initial "normal".
        "color-scheme" => Some(s.color_scheme.clone().unwrap_or_else(|| "normal".into())),
        // Raw author token stream (var() already substituted by the cascade);
        // unset stays absent so the JS initial (`none`) serves it. Colour
        // stops re-serialize to Chrome's computed spelling (#17).
        "background-image" => s.background_image.as_deref().map(computed_image_text),
        // #22: mask-image rides the same stop re-serialization; the initial
        // is `none` (Chrome answers none — not "" — when nothing declared).
        "mask-image" | "-webkit-mask-image" => Some(match s.mask_image.as_deref() {
            Some(v) => computed_image_text(v),
            None => "none".to_string(),
        }),
        // #24: clip-path raw store, declared spelling verbatim (Chrome
        // normalizes shape whitespace/case; the declared form of real pages
        // already matches) and `none` for the initial/unset.
        "clip-path" => Some(s.clip_path.clone().unwrap_or_else(|| "none".into())),
        "contain" => Some(
            s.rare_layout
                .as_deref()
                .and_then(|r| r.contain_raw.clone())
                .unwrap_or_else(|| "none".into()),
        ),
        "will-change" => Some(
            s.rare_layout
                .as_deref()
                .and_then(|r| r.will_change.clone())
                .unwrap_or_else(|| "auto".into()),
        ),
        "transform-style" => Some(if s.transform_style_preserve_3d {
            "preserve-3d".into()
        } else {
            "flat".into()
        }),
        "overflow-clip-margin" => Some(
            s.rare_layout
                .as_deref()
                .and_then(|r| r.overflow_clip_margin.clone())
                .unwrap_or_else(|| "0px".into()),
        ),
        "break-before" => Some(
            s.rare_layout
                .as_deref()
                .and_then(|r| r.break_before.clone())
                .unwrap_or_else(|| "auto".into()),
        ),
        "break-after" => Some(
            s.rare_layout
                .as_deref()
                .and_then(|r| r.break_after.clone())
                .unwrap_or_else(|| "auto".into()),
        ),
        // Same posture as background-image: the author's stack, verbatim.
        "font-family" => s.font_family.as_deref().map(str::to_string),
        // Padding/margin longhands: Chrome reports the used px — percentage
        // and calc sides resolve against the containing-block inline size
        // the op supplies (#242); without geometry the declared spelling
        // stays (the old posture — resolving needs a containing block this
        // layer has no geometry for). Unset is 0.
        "padding-top" => Some(side_css_used(&s.padding.top, cb_inline)),
        "padding-right" => Some(side_css_used(&s.padding.right, cb_inline)),
        "padding-bottom" => Some(side_css_used(&s.padding.bottom, cb_inline)),
        "padding-left" => Some(side_css_used(&s.padding.left, cb_inline)),
        // Border widths ride the same path so the iframe viewport math in
        // bootstrap can peel the UA 2px border off the measured border box.
        // Chrome answers 0px whenever the style is none/hidden — the width
        // keyword stays declared but the used border is gone (`border: none`
        // on a webtop iframe must not shrink its document's viewport).
        "border-top-width" => Some(if s.border_style_side(0).is_some() {
            side_css(&s.border_width.top)
        } else {
            "0px".into()
        }),
        "border-right-width" => Some(if s.border_style_side(1).is_some() {
            side_css(&s.border_width.right)
        } else {
            "0px".into()
        }),
        "border-bottom-width" => Some(if s.border_style_side(2).is_some() {
            side_css(&s.border_width.bottom)
        } else {
            "0px".into()
        }),
        "border-left-width" => Some(if s.border_style_side(3).is_some() {
            side_css(&s.border_width.left)
        } else {
            "0px".into()
        }),
        "border-top-style" | "border-right-style" | "border-bottom-style" | "border-left-style" => {
            let side = match prop {
                "border-top-style" => 0,
                "border-right-style" => 1,
                "border-bottom-style" => 2,
                _ => 3,
            };
            Some(
                match s.border_style_side(side) {
                    Some(BorderStyle::Solid) => "solid",
                    Some(BorderStyle::Dashed) => "dashed",
                    Some(BorderStyle::Dotted) => "dotted",
                    Some(BorderStyle::Double) => "double",
                    None => "none",
                }
                .into(),
            )
        }
        "border-top-color" | "border-right-color" | "border-bottom-color" | "border-left-color" => {
            let side = match prop {
                "border-top-color" => 0,
                "border-right-color" => 1,
                "border-bottom-color" => 2,
                _ => 3,
            };
            let (bc, bcm) = s.border_color_side(side);
            Some(match bcm.or(s.color_modern) {
                Some(m) => m.to_css(),
                None => match bc.or(s.color) {
                    Some(c) => color(&c),
                    None => "rgb(0, 0, 0)".into(),
                },
            })
        }
        "margin-top" => Some(side_css_used(&s.margin.top, cb_inline)),
        "margin-right" => Some(side_css_used(&s.margin.right, cb_inline)),
        "margin-bottom" => Some(side_css_used(&s.margin.bottom, cb_inline)),
        "margin-left" => Some(side_css_used(&s.margin.left, cb_inline)),
        // #244: logical box longhands serve from the same slots as their
        // physical twins — horizontal-tb maps block→top/bottom, inline→
        // left/right. Our direction face doesn't mirror inline flow, so
        // inline-start=left is the self-consistent mapping (Chrome under
        // rtl maps inline-start to right; that flips only when our inline
        // layout mirrors).
        "margin-block-start" => Some(side_css_used(&s.margin.top, cb_inline)),
        "margin-block-end" => Some(side_css_used(&s.margin.bottom, cb_inline)),
        "margin-inline-start" => Some(side_css_used(&s.margin.left, cb_inline)),
        "margin-inline-end" => Some(side_css_used(&s.margin.right, cb_inline)),
        "padding-block-start" => Some(side_css_used(&s.padding.top, cb_inline)),
        "padding-block-end" => Some(side_css_used(&s.padding.bottom, cb_inline)),
        "padding-inline-start" => Some(side_css_used(&s.padding.left, cb_inline)),
        "padding-inline-end" => Some(side_css_used(&s.padding.right, cb_inline)),
        // No border box (display:none, mock layout): Chrome keeps the
        // specified x/y and omits a zero z, so the initial is "50% 50%".
        // A laid-out box overwrites this with used px in `used_geometry`.
        "transform-origin" => Some({
            let spell = |l: &Length| match l {
                Length::Px(v) => format!("{}px", format_number(*v)),
                Length::Percent(p) => format!("{}%", format_number(*p)),
                _ => "50%".to_string(),
            };
            let (x, y, z) = s.transform_origin.unwrap_or((
                Length::Percent(50.0),
                Length::Percent(50.0),
                Length::Px(0.0),
            ));
            diting_css::append_origin_z(format!("{} {}", spell(&x), spell(&y)), &z)
        }),
        _ => return None,
    })
}

/// `computed_style_value` slice `border-radius` … `flex-direction`; outer `None` =
/// not this slice's property, the caller tries the next one.
#[cfg(feature = "screenshot")]
fn computed_radius_layout(
    s: &diting_css::ComputedStyle,
    prop: &str,
    _cssom_tag: Option<&str>,
    _cb_inline: Option<f32>,
) -> Option<Option<String>> {
    use diting_css::*;
    let color = |c: &Color| cssom_color(c);
    Some(match prop {
        // Chrome's computed border-radius collapses equal corners (up to the
        // shortest form that round-trips); elliptical corners serialize with
        // the slash form. Percent stays percent — resolving against the box
        // is a used value this layer has no geometry for, and "12%" is closer
        // to truth than the JS mask's "0px".
        "border-radius" => Some({
            let spell = |l: &Length| match l {
                Length::Px(v) => format!("{}px", format_number(*v)),
                Length::Percent(p) => format!("{}%", format_number(*p)),
                // Keyword lengths never parse into a corner radius; the
                // fallback just keeps the arm total.
                _ => "0px".to_string(),
            };
            match &s.corner_radii {
                Some([(tl_x, tl_y), (tr_x, tr_y), (br_x, br_y), (bl_x, bl_y)]) => {
                    let x = format!(
                        "{} {} {} {}",
                        spell(tl_x),
                        spell(tr_x),
                        spell(br_x),
                        spell(bl_x)
                    );
                    let y = format!(
                        "{} {} {} {}",
                        spell(tl_y),
                        spell(tr_y),
                        spell(br_y),
                        spell(bl_y)
                    );
                    if x == y {
                        // Circular corners: collapse like Chrome (a b / a b /
                        // a b c d → a / a b / a b c d).
                        let parts: Vec<&str> = x.split(' ').collect();
                        let [a, b, c, d] = [parts[0], parts[1], parts[2], parts[3]];

                        if c == a && d == b {
                            if a == b {
                                a.to_string()
                            } else {
                                format!("{a} {b}")
                            }
                        } else {
                            format!("{a} {b} {c} {d}")
                        }
                    } else {
                        format!("{x} / {y}")
                    }
                }
                None => "0px".to_string(),
            }
        }),
        // Chrome's computed box-shadow: one entry per layer (first-declared
        // first), each "inset? color dx dy blur spread"; unset serializes
        // as "none".
        "box-shadow" => Some(match &s.box_shadow {
            None => "none".to_string(),
            Some(layers) => layers
                .iter()
                .map(|l| {
                    let c = color(&l.color);
                    let inset = if l.inset { "inset " } else { "" };
                    format!(
                        "{inset}{} {}px {}px {}px {}px",
                        c,
                        format_number(l.dx),
                        format_number(l.dy),
                        format_number(l.blur),
                        format_number(l.spread)
                    )
                })
                .collect::<Vec<_>>()
                .join(", "),
        }),
        // Chrome's computed backdrop-filter: "blur(<length>)" or "none".
        "backdrop-filter" | "-webkit-backdrop-filter" => Some(match s.backdrop_blur {
            None => "none".to_string(),
            Some(px) => format!("blur({}px)", format_number(px)),
        }),
        // Chrome echoes the computed filter/perspective list; v1 models the
        // position face only (#316), so the authored value echoes verbatim.
        "filter" | "perspective" => {
            let raw = if prop.eq_ignore_ascii_case("filter") {
                &s.filter
            } else {
                &s.perspective
            };
            Some(raw.clone().unwrap_or_else(|| "none".into()))
        }
        // Chrome's computed text-shadow: "color dx dy blur" per layer
        // (first-declared first); unset serializes as "none".
        "text-shadow" => Some(match &s.text_shadow {
            None => "none".to_string(),
            Some(layers) => layers
                .iter()
                .map(|l| {
                    format!(
                        "{} {}px {}px {}px",
                        color(&l.color),
                        format_number(l.dx),
                        format_number(l.dy),
                        format_number(l.blur)
                    )
                })
                .collect::<Vec<_>>()
                .join(", "),
        }),
        "flex-direction" => Some(
            match s.flex_direction {
                Some(FlexDirection::RowReverse) => "row-reverse",
                Some(FlexDirection::Column) => "column",
                Some(FlexDirection::ColumnReverse) => "column-reverse",
                _ => "row",
            }
            .into(),
        ),
        _ => return None,
    })
}

#[cfg(feature = "screenshot")]
fn grid_specified(s: &diting_css::ComputedStyle, prop: &str) -> Option<String> {
    let (slot, initial) = match prop {
        "grid-template-rows" => (&s.grid_rows_specified, "none"),
        "grid-template-columns" => (&s.grid_cols_specified, "none"),
        "grid-template-areas" => (&s.grid_areas_specified, "none"),
        "grid-auto-flow" => (&s.grid_auto_flow_specified, "row"),
        "grid-auto-rows" => (&s.grid_auto_rows_specified, "auto"),
        "grid-auto-columns" => (&s.grid_auto_cols_specified, "auto"),
        "grid-row-start" => (&s.grid_row_start, "auto"),
        "grid-row-end" => (&s.grid_row_end, "auto"),
        "grid-column-start" => (&s.grid_column_start, "auto"),
        "grid-column-end" => (&s.grid_column_end, "auto"),
        _ => return None,
    };
    Some(slot.clone().unwrap_or_else(|| initial.to_string()))
}

/// `computed_style_value` slice `flex-wrap` … `transform`; outer `None` =
/// not this slice's property, the caller tries the next one.
#[cfg(feature = "screenshot")]
fn computed_flex_grid(
    s: &diting_css::ComputedStyle,
    prop: &str,
    _cssom_tag: Option<&str>,
    _cb_inline: Option<f32>,
) -> Option<Option<String>> {
    use diting_css::*;
    Some(match prop {
        "flex-wrap" => Some(
            match s.flex_wrap {
                Some(FlexWrapMode::Wrap) => "wrap",
                _ => "nowrap",
            }
            .into(),
        ),
        "flex-grow" => Some(format_number(s.flex_grow.unwrap_or(0.0))),
        "flex-shrink" => Some(format_number(s.flex_shrink.unwrap_or(1.0))),
        "flex-basis" => Some(match &s.flex_basis {
            None => "auto".into(),
            Some(Length::Px(v)) => format!("{}px", format_number(*v)),
            Some(Length::Percent(p)) => format!("{}%", format_number(*p)),
            Some(Length::MinContent) => "min-content".into(),
            Some(Length::MaxContent) => "max-content".into(),
            Some(Length::FitContent) => "fit-content".into(),
            Some(Length::Calc { .. }) => return Some(None),
            Some(Length::Auto) => "auto".into(),
        }),
        // Gap longhands. None is the initial `normal`, not 0px. The
        // shorthand is row then column (CSS gap grammar).
        "column-width" => Some(diting_css::column_width_css(s.column_width)),
        "column-count" => Some(diting_css::column_count_css(s.column_count)),
        "column-span" => Some(
            match s.column_span {
                Some(ColumnSpan::All) => "all",
                _ => "none",
            }
            .into(),
        ),
        "object-fit" => Some(
            match s.object_fit {
                Some(ObjectFit::Contain) => "contain",
                Some(ObjectFit::Cover) => "cover",
                Some(ObjectFit::None) => "none",
                Some(ObjectFit::ScaleDown) => "scale-down",
                _ => "fill",
            }
            .into(),
        ),
        "background-position" => Some(format!(
            "{} {}",
            s.background_position_x.as_deref().unwrap_or("0%"),
            s.background_position_y.as_deref().unwrap_or("0%")
        )),
        "background-position-x" => Some(
            s.background_position_x
                .clone()
                .unwrap_or_else(|| "0%".into()),
        ),
        "background-position-y" => Some(
            s.background_position_y
                .clone()
                .unwrap_or_else(|| "0%".into()),
        ),
        "font-variant-alternates" => Some(
            s.font_variant_alternates
                .clone()
                .unwrap_or_else(|| "normal".into()),
        ),
        "font-variant-emoji" => Some(
            match s.font_variant_emoji {
                Some(FontVariantEmoji::Text) => "text",
                Some(FontVariantEmoji::Emoji) => "emoji",
                Some(FontVariantEmoji::Unicode) => "unicode",
                _ => "normal",
            }
            .into(),
        ),
        "font-variant-position" => Some(
            match s.font_variant_position {
                Some(FontVariantPosition::Sub) => "sub",
                Some(FontVariantPosition::Super) => "super",
                _ => "normal",
            }
            .into(),
        ),
        "overflow-wrap" => Some(
            match s.overflow_wrap {
                Some(OverflowWrap::BreakWord) => "break-word",
                Some(OverflowWrap::Anywhere) => "anywhere",
                _ => "normal",
            }
            .into(),
        ),
        "white-space-collapse" => Some(
            match s.white_space_collapse {
                Some(WhiteSpaceCollapse::Preserve) => "preserve",
                Some(WhiteSpaceCollapse::PreserveBreaks) => "preserve-breaks",
                Some(WhiteSpaceCollapse::PreserveSpaces) => "preserve-spaces",
                Some(WhiteSpaceCollapse::BreakSpaces) => "break-spaces",
                _ => "collapse",
            }
            .into(),
        ),
        "writing-mode" => Some(
            match s.writing_mode {
                Some(WritingMode::VerticalRl) => "vertical-rl",
                Some(WritingMode::VerticalLr) => "vertical-lr",
                Some(WritingMode::SidewaysRl) => "sideways-rl",
                Some(WritingMode::SidewaysLr) => "sideways-lr",
                _ => "horizontal-tb",
            }
            .into(),
        ),
        "grid-template-rows"
        | "grid-template-columns"
        | "grid-template-areas"
        | "grid-auto-flow"
        | "grid-auto-rows"
        | "grid-auto-columns"
        | "grid-row-start"
        | "grid-row-end"
        | "grid-column-start"
        | "grid-column-end" => grid_specified(s, prop),
        "row-gap" | "column-gap" => {
            let slot = if prop == "row-gap" {
                &s.row_gap
            } else {
                &s.column_gap
            };
            Some(match slot {
                None => "normal".into(),
                Some(Length::Px(v)) => format!("{}px", format_number(*v)),
                Some(Length::Percent(p)) => format!("{}%", format_number(*p)),
                Some(Length::Calc { percent, px }) => {
                    super::cssom_used::format_calc_pct_px(*percent, *px)
                }
                _ => "normal".into(),
            })
        }
        // Unset justify/align-content and items are `normal`. Self longhands
        // unset to `auto`. `start`/`end` stay those keywords.
        "justify-content" => Some(diting_css::justify_mode_css(s.justify_content, "normal")),
        "justify-items" => Some(diting_css::justify_mode_css(s.justify_items, "normal")),
        "justify-self" => Some(diting_css::justify_mode_css(s.justify_self, "auto")),
        "align-items" => Some(diting_css::align_mode_css(s.align_items, "normal")),
        "align-self" => Some(diting_css::align_mode_css(s.align_self, "auto")),
        "align-content" => Some(diting_css::align_content_css(s.align_content).into()),
        // Animation batch A: opacity is non-inherited with initial 1; Chrome
        // spells the computed number bare ("1", "0.5781"). Undeclared still
        // answers here — "1" IS the initial value, so no caller chain can
        // know better.
        "opacity" => Some(format_number(s.opacity.unwrap_or(1.0))),
        // #120 zoom: Chrome reports the COMPUTED factor — inherited, so a
        // zoomed wrapper's descendants all answer the ancestor's number.
        // Always a bare number (initial 1); the geometry scaling itself
        // already lives in the px values this table reports.
        "zoom" => Some(format_number(s.zoom.unwrap_or(1.0))),
        // Animation batch B / affine batch: the Transform2D serializes as
        // its full CSS matrix (a b c d tx ty) — rotate/skew/matrix join the
        // same composition now. No transform (or `none`) computes to "none";
        // a percentage translate resolves against the element's own border
        // box — a used value this snapshot layer has no box for — so those
        // stay absent and the JS inline chain answers instead of a wrong
        // matrix (GSAP writes inline, so tween state always reflects).
        "transform" => match (&s.transform, &s.transform_3d) {
            (Some(t), _) => match (t.tx, t.ty) {
                (Length::Px(tx), Length::Px(ty)) => Some(format!(
                    "matrix({}, {}, {}, {}, {}, {})",
                    format_number(t.a),
                    format_number(t.b),
                    format_number(t.c),
                    format_number(t.d),
                    format_number(tx),
                    format_number(ty)
                )),
                _ => None,
            },
            (None, Some(m)) => {
                let parts: Vec<String> = m
                    .iter()
                    .map(|&v| {
                        let clean = if v.abs() < 1e-12 { 0.0 } else { v };
                        format_number(clean as f32)
                    })
                    .collect();
                Some(format!("matrix3d({})", parts.join(", ")))
            }
            (None, None) => Some("none".into()),
        },
        _ => return None,
    })
}

/// `computed_style_value` slice `animation-name` … `transition-timing-function`; outer `None` =
/// not this slice's property, the caller tries the next one.
#[cfg(feature = "screenshot")]
fn computed_transform_motion(
    s: &diting_css::ComputedStyle,
    prop: &str,
    _cssom_tag: Option<&str>,
    _cb_inline: Option<f32>,
) -> Option<Option<String>> {
    use diting_css::*;
    Some(match prop {
        // CSS animation longhands resolved from the shorthand's AnimationSpec
        // (the engine stores only the shorthand — parse_animation_shorthand).
        // Chrome spells durations in bare seconds ("0.1s"); direction and
        // play-state are unmodeled in the sampler, so they report their
        // initials ("normal", "running") like every other unmodeled longhand.
        "animation-name" => Some(
            s.animation
                .as_ref()
                .map(|a| {
                    if a.name.is_empty() {
                        "none".into()
                    } else {
                        a.name.clone()
                    }
                })
                .unwrap_or_else(|| "none".into()),
        ),
        "animation-duration" => Some(format!(
            "{}s",
            format_number(s.animation.as_ref().map(|a| a.duration).unwrap_or(0.0))
        )),
        "animation-delay" => Some(format!(
            "{}s",
            format_number(s.animation.as_ref().map(|a| a.delay).unwrap_or(0.0))
        )),
        "animation-timing-function" => Some(easing_cssom(
            s.animation
                .as_ref()
                .map(|a| a.easing)
                .unwrap_or(Easing::CubicBezier(0.25, 0.1, 0.25, 1.0)),
        )),
        "animation-fill-mode" => Some(
            match s
                .animation
                .as_ref()
                .map(|a| (a.fill_forwards, a.fill_backwards))
            {
                Some((true, true)) => "both",
                Some((true, false)) => "forwards",
                Some((false, true)) => "backwards",
                _ => "none",
            }
            .into(),
        ),
        "animation-iteration-count" => Some(match s.animation.as_ref().map(|a| a.iterations) {
            Some(v) if v.is_infinite() => "infinite".into(),
            Some(v) => format_number(v),
            None => "1".into(),
        }),
        "animation-direction" => Some(
            match s.animation.as_ref().map(|a| a.direction) {
                Some(1) => "reverse",
                Some(2) => "alternate",
                Some(3) => "alternate-reverse",
                _ => "normal",
            }
            .into(),
        ),
        "animation-play-state" => Some(
            match s.animation.as_ref().map(|a| a.paused) {
                Some(true) => "paused",
                _ => "running",
            }
            .into(),
        ),
        "animation-timeline" => Some(
            s.animation_timeline
                .as_deref()
                .unwrap_or("auto")
                .to_string(),
        ),
        "animation-range-start" => Some(
            s.animation_range_start
                .as_deref()
                .unwrap_or("normal")
                .to_string(),
        ),
        "animation-range-end" => Some(
            s.animation_range_end
                .as_deref()
                .unwrap_or("normal")
                .to_string(),
        ),
        // CSS transition longhands from the shorthand's TransitionSpec. Chrome
        // spells an unset transition-property "all" (the initial), and the
        // spec table's "none" keyword only appears when declared.
        "transition-property" => Some(
            s.transition
                .as_ref()
                .and_then(|t| t.property.clone())
                .unwrap_or_else(|| "all".into()),
        ),
        "transition-duration" => Some(format!(
            "{}s",
            format_number(s.transition.as_ref().map(|t| t.duration).unwrap_or(0.0))
        )),
        "transition-delay" => Some(format!(
            "{}s",
            format_number(s.transition.as_ref().map(|t| t.delay).unwrap_or(0.0))
        )),
        "transition-timing-function" => Some(easing_cssom(
            s.transition
                .as_ref()
                .map(|t| t.easing)
                .unwrap_or(Easing::CubicBezier(0.25, 0.1, 0.25, 1.0)),
        )),
        "transition-behavior" => Some(
            if s.transition
                .as_ref()
                .is_some_and(|t| t.behavior_allow_discrete)
            {
                "allow-discrete"
            } else {
                "normal"
            }
            .into(),
        ),
        "scroll-behavior" => Some(if s.scroll_behavior_smooth {
            "smooth".into()
        } else {
            "auto".into()
        }),
        _ => return None,
    })
}

/// Minimal float spelling: integral values print without a fraction (Chrome
/// reports `24px`, not `24.00px`).
#[cfg(feature = "screenshot")]
pub(super) fn format_number(v: f32) -> String {
    if (v - v.round()).abs() < f32::EPSILON {
        format!("{}", v as i64)
    } else {
        format!("{}", v)
    }
}

/// One side of a padding/margin shorthand in Chrome's computed spelling.
/// Unset sides are `0px` (the CSS initial for both properties).
#[cfg(feature = "screenshot")]
/// #242: used-value spelling for one padding/margin side. Chrome answers
/// used px from getComputedStyle once layout has run: a percentage side
/// resolves against the containing-block inline size, calc folds its two
/// halves. Without a containing block (boxless elements, pseudo cascades
/// on a boxless host) the declared spelling stays.
pub(super) fn side_css_used(l: &Option<diting_css::Length>, cb_inline: Option<f32>) -> String {
    use diting_css::Length;
    match (l, cb_inline) {
        (Some(Length::Percent(p)), Some(cb)) => format!("{}px", format_number(p * cb / 100.0)),
        (Some(Length::Calc { percent, px }), Some(cb)) => {
            format!("{}px", format_number(percent * cb / 100.0 + px))
        }
        _ => side_css(l),
    }
}
