//! The box-paint passes of `element_box` (background, border, replaced
//! content). These passes name the walk frame they share and the paint
//! helpers they call.

use diting_css::{ComputedStyle, ObjectFit, ObjectPositionPart, TextDirection};
use diting_dom::tree::NodeId;

use super::{Ctx, Out, Xf, with_alpha};
use crate::Rect;
use crate::paint_items::{FormRun, FormWidget, PaintItem, TextGradient};
use crate::replaced::object_paint_rect;
use crate::solve_fixup::StyleLookup;
use crate::style_map::side_px;
use crate::svg;
use crate::text_run::{clamp_corner_radii, color_context, font_context, form_control_run};

/// Shared surface paint for both element boxes and pseudo-element boxes:
/// backdrop-filter, outer box-shadows, background-color, linear-gradient
/// (with optional `background-clip: text` handoff), and inset box-shadows.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_box_surface(
    out: &mut Out,
    st: Option<&ComputedStyle>,
    bg: Option<diting_css::Color>,
    alpha: f32,
    bg_rect: Rect,
    child_xf: Xf,
    radii: [(f32, f32); 4],
    rect: Rect,
    text_gradient: Option<&mut Option<(TextGradient, [f32; 6])>>,
) {
    if !(alpha > 0.0 && rect.width > 0.0 && rect.height > 0.0) {
        return;
    }
    if let Some(blur) = st.and_then(|s| s.backdrop_blur).filter(|b| *b > 0.0) {
        out.items.push(PaintItem::BackdropFilter {
            rect: bg_rect,
            radii,
            blur,
        });
    }
    if let Some(shadows) = st.and_then(|s| s.box_shadow.as_ref()) {
        for sh in shadows.iter().rev().filter(|sh| !sh.inset) {
            out.items.push(PaintItem::BoxShadow {
                rect: bg_rect,
                color: with_alpha([sh.color.0, sh.color.1, sh.color.2, sh.color.3], alpha),
                radii,
                dx: sh.dx,
                dy: sh.dy,
                blur: sh.blur,
                spread: sh.spread,
                inset: false,
            });
        }
    }
    if let Some(c) = bg.filter(|c| c.3 != 0) {
        let color = with_alpha([c.0, c.1, c.2, c.3], alpha);
        if radii.iter().all(|r| *r == radii[0]) {
            out.items.push(PaintItem::Bg {
                rect: bg_rect,
                color,
                radius: radii[0].0,
            });
        } else {
            out.items.push(PaintItem::BgCorner {
                rect: bg_rect,
                color,
                radii,
            });
        }
    }
    if let Some(g) = st
        .and_then(|s| s.background_image.as_deref())
        .and_then(diting_css::parse_linear_gradient)
    {
        if let Some(tg_slot) =
            text_gradient.filter(|_| st.is_some_and(|s| s.is_background_clip_text()))
        {
            *tg_slot = Some((
                TextGradient {
                    area: bg_rect,
                    stops: g
                        .stops
                        .iter()
                        .map(|(p, c)| (*p, [c.0, c.1, c.2, c.3]))
                        .collect(),
                    css_deg: g.css_deg,
                    clone_per_line: st.is_some_and(|s| s.box_decoration_clone),
                    clone_lines: Vec::new(),
                },
                child_xf.to_array(),
            ));
        } else {
            let stops = g
                .stops
                .iter()
                .map(|(p, c)| (*p, with_alpha([c.0, c.1, c.2, c.3], alpha)))
                .collect();
            out.items.push(PaintItem::BgGradient {
                rect: bg_rect,
                stops,
                css_deg: g.css_deg,
                radii,
            });
        }
    }
    if let Some(shadows) = st.and_then(|s| s.box_shadow.as_ref()) {
        for sh in shadows.iter().rev().filter(|sh| sh.inset) {
            out.items.push(PaintItem::BoxShadow {
                rect: bg_rect,
                color: with_alpha([sh.color.0, sh.color.1, sh.color.2, sh.color.3], alpha),
                radii,
                dx: sh.dx,
                dy: sh.dy,
                blur: sh.blur,
                spread: sh.spread,
                inset: true,
            });
        }
    }
}

/// Background pass of `element_box`: delegates to [`paint_box_surface`].
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_background<S: StyleLookup>(
    cx: &Ctx<'_, S>,
    out: &mut Out,
    dom_id: &NodeId,
    alpha: f32,
    bg: Option<diting_css::Color>,
    bg_rect: Rect,
    child_xf: Xf,
    radii: [(f32, f32); 4],
    rect: Rect,
    text_gradient: &mut Option<(TextGradient, [f32; 6])>,
) {
    paint_box_surface(
        out,
        cx.styles.get_style(dom_id),
        bg,
        alpha,
        bg_rect,
        child_xf,
        radii,
        rect,
        Some(text_gradient),
    );
}

/// Shared border emission for element boxes and pseudo-element boxes.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_border_style(
    out: &mut Out,
    style: &ComputedStyle,
    alpha: f32,
    bg_rect: Rect,
    child_xf: Xf,
    prebake: bool,
    radii: [(f32, f32); 4],
    halve: Option<&[bool; 4]>,
) {
    if style.border_style.is_none() {
        return;
    }
    let (kx, ky) = if prebake {
        (child_xf.a, child_xf.d)
    } else {
        (1.0, 1.0)
    };
    let mut widths = [
        side_px(style.border_width.top) * ky,
        side_px(style.border_width.right) * kx,
        side_px(style.border_width.bottom) * ky,
        side_px(style.border_width.left) * kx,
    ];
    if let Some(h) = halve {
        for (i, w) in widths.iter_mut().enumerate() {
            if h[i] {
                *w /= 2.0;
            }
        }
    }
    if widths.iter().any(|w| *w > 0.0) {
        let color = style
            .border_color
            .or(style.color)
            .map(|c| with_alpha([c.0, c.1, c.2, c.3], alpha))
            .unwrap_or([0, 0, 0, 255]);
        out.items.push(PaintItem::Border {
            rect: bg_rect,
            widths,
            color,
            radii,
        });
    }
}

/// Border pass of `element_box`: per-side widths, styles and colors, rounded
/// by the box radii.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_border<S: StyleLookup>(
    cx: &Ctx<'_, S>,
    out: &mut Out,
    dom_id: &NodeId,
    alpha: f32,
    bg_rect: Rect,
    child_xf: Xf,
    prebake: bool,
    radii: [(f32, f32); 4],
    st: Option<&ComputedStyle>,
) {
    if let Some(style) = st {
        paint_border_style(
            out,
            style,
            alpha,
            bg_rect,
            child_xf,
            prebake,
            radii,
            cx.collapsed_edges.get(dom_id),
        );
    }
}

/// Replaced-content pass of `element_box` (moved out verbatim): decoded
/// images, canvas/video frames, svg and form-control faces inside the
/// box's content rect.
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_replaced<S: StyleLookup>(
    cx: &Ctx<'_, S>,
    out: &mut Out,
    dom_id: &NodeId,
    alpha: f32,
    bg_rect: Rect,
    child_xf: Xf,
    prebake: bool,
    rect: Rect,
    radii: [(f32, f32); 4],
) {
    let Ctx {
        tree,
        styles,
        fonts,
        images,
        ..
    } = *cx;
    // svg: the subtree compiles to paint ops here — never the
    // image path, never the placeholder (an empty svg still
    // renders its element box, matching Chrome).
    let is_svg = tree
        .with_node(*dom_id, |n| {
            n.as_element().map(|e| e.local.to_string() == "svg")
        })
        .flatten()
        .unwrap_or(false);
    if is_svg {
        let st = styles.get_style(dom_id);
        let root_zoom = st
            .map(|s| s.zoom_accum)
            .filter(|z| z.is_finite() && *z > 0.0)
            .unwrap_or(1.0);
        let xf_scale = if prebake {
            (child_xf.a.abs() * child_xf.d.abs()).sqrt()
        } else {
            1.0
        };
        let user_scale = root_zoom * xf_scale;
        let side_px = |l: &Option<diting_css::Length>, base: f32| match l {
            Some(diting_css::Length::Px(v)) if v.is_finite() => *v,
            Some(diting_css::Length::Percent(p)) if p.is_finite() => p * base / 100.0,
            _ => 0.0,
        };
        let has_b = st.is_some_and(|s| s.border_style.is_some());
        let bl = if has_b {
            st.map_or(0.0, |s| side_px(&s.border_width.left, bg_rect.width))
        } else {
            0.0
        };
        let br = if has_b {
            st.map_or(0.0, |s| side_px(&s.border_width.right, bg_rect.width))
        } else {
            0.0
        };
        let bt = if has_b {
            st.map_or(0.0, |s| side_px(&s.border_width.top, bg_rect.height))
        } else {
            0.0
        };
        let bb = if has_b {
            st.map_or(0.0, |s| side_px(&s.border_width.bottom, bg_rect.height))
        } else {
            0.0
        };
        let pl = st.map_or(0.0, |s| side_px(&s.padding.left, bg_rect.width));
        let pr = st.map_or(0.0, |s| side_px(&s.padding.right, bg_rect.width));
        let pt = st.map_or(0.0, |s| side_px(&s.padding.top, bg_rect.height));
        let pb = st.map_or(0.0, |s| side_px(&s.padding.bottom, bg_rect.height));
        let content_rect = Rect {
            x: bg_rect.x + bl + pl,
            y: bg_rect.y + bt + pt,
            width: (bg_rect.width - bl - br - pl - pr).max(0.0),
            height: (bg_rect.height - bt - bb - pt - pb).max(0.0),
        };
        let vp_unzoomed = (
            content_rect.width / root_zoom,
            content_rect.height / root_zoom,
        );
        let doc_vp = (cx.viewport_width, cx.viewport_height);
        let render = std::sync::Arc::new(svg::compile_svg_with_fonts(
            tree,
            styles,
            fonts,
            *dom_id,
            user_scale,
            vp_unzoomed,
            doc_vp,
        ));
        // Publish SVG descendant bounding boxes into layout rects so JS
        // getBoundingClientRect() / getClientRects() / Range.getClientRects()
        // see real SVG object geometry in document coordinates.
        let (s, vbx, vby, ox, oy) = match render.view_box {
            Some((vx, vy, vw, vh)) if vw > 0.0 && vh > 0.0 => {
                let s = (content_rect.width / vw).min(content_rect.height / vh);
                (
                    s,
                    vx,
                    vy,
                    content_rect.x + (content_rect.width - vw * s) / 2.0,
                    content_rect.y + (content_rect.height - vh * s) / 2.0,
                )
            }
            _ => (render.user_scale, 0.0, 0.0, content_rect.x, content_rect.y),
        };
        for &(cid, [ux, uy, uw, uh]) in &render.node_boxes {
            if let Some(&([lx, ly, lw, lh], lm)) = render.node_local.get(&cid) {
                // Compose SVG user-space transform with viewBox->screen affine
                // so both `rects` (gBCR) and `local_geom` (getBoxQuads) map the
                // true local corners without double-AABB inflation.
                let vb_xf = Xf {
                    a: s,
                    b: 0.0,
                    c: 0.0,
                    d: s,
                    e: ox - vbx * s,
                    f: oy - vby * s,
                };
                let loc_xf = Xf {
                    a: lm[0],
                    b: lm[1],
                    c: lm[2],
                    d: lm[3],
                    e: lm[4],
                    f: lm[5],
                };
                let full_xf = if prebake {
                    Xf::compose(vb_xf, loc_xf)
                } else {
                    Xf::compose(Xf::compose(child_xf, vb_xf), loc_xf)
                };
                let loc_r = Rect {
                    x: lx,
                    y: ly,
                    width: lw,
                    height: lh,
                };
                let screen_r = full_xf.map_rect(loc_r);
                out.rects.insert(cid, screen_r);
                out.paint_order.push(cid);
                out.local_geom.insert(cid, (loc_r, full_xf.to_array()));
            } else {
                let local_r = Rect {
                    x: ox + (ux - vbx) * s,
                    y: oy + (uy - vby) * s,
                    width: uw * s,
                    height: uh * s,
                };
                let screen_r = if prebake {
                    local_r
                } else {
                    child_xf.map_rect(local_r)
                };
                out.rects.insert(cid, screen_r);
                out.paint_order.push(cid);
                out.local_geom
                    .insert(cid, (screen_r, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]));
            }
        }
        out.items.push(PaintItem::Svg {
            rect: bg_rect,
            render,
            alpha,
        });
    } else if let Some(img) = images.get(dom_id).filter(|i| i.has_pixels()) {
        let st = styles.get_style(dom_id);
        let fit = st.and_then(|s| s.object_fit).unwrap_or(ObjectFit::Fill);
        let pos = st
            .and_then(|s| s.object_position.as_deref().copied())
            .unwrap_or((
                ObjectPositionPart::Percent(50.0),
                ObjectPositionPart::Percent(50.0),
            ));
        let len_px = |l: &Option<diting_css::Length>, base: f32| match l {
            Some(diting_css::Length::Px(v)) if v.is_finite() => *v,
            Some(diting_css::Length::Percent(p)) if p.is_finite() => p * base / 100.0,
            _ => 0.0,
        };
        let has_b = st.is_some_and(|s| s.border_style.is_some());
        let (bl, br, bt, bb) = if has_b {
            (
                st.map_or(0.0, |s| len_px(&s.border_width.left, rect.width)),
                st.map_or(0.0, |s| len_px(&s.border_width.right, rect.width)),
                st.map_or(0.0, |s| len_px(&s.border_width.top, rect.height)),
                st.map_or(0.0, |s| len_px(&s.border_width.bottom, rect.height)),
            )
        } else {
            (0.0, 0.0, 0.0, 0.0)
        };
        let pl = st.map_or(0.0, |s| len_px(&s.padding.left, rect.width));
        let pr = st.map_or(0.0, |s| len_px(&s.padding.right, rect.width));
        let pt = st.map_or(0.0, |s| len_px(&s.padding.top, rect.height));
        let pb = st.map_or(0.0, |s| len_px(&s.padding.bottom, rect.height));
        let content_local = Rect {
            x: rect.x + bl + pl,
            y: rect.y + bt + pt,
            width: (rect.width - bl - br - pl - pr).max(0.0),
            height: (rect.height - bt - bb - pt - pb).max(0.0),
        };
        // The blit destination per object-fit/position (batch 5c); `clip_rect`
        // is the content box (equals `bg_rect` when border & padding are 0) so
        // replaced content never paints over its border/padding and `cover`
        // clips strictly to the content box.
        let op_rect =
            object_paint_rect(content_local, img.width as f32, img.height as f32, fit, pos);
        let (clip_rect, paint_rect) = if prebake {
            (child_xf.map_rect(content_local), child_xf.map_rect(op_rect))
        } else {
            (content_local, op_rect)
        };
        let has_radius = radii.iter().any(|&(rx, ry)| rx > 0.0 && ry > 0.0);
        if has_radius {
            let (sx, sy) = if prebake {
                (child_xf.a.abs(), child_xf.d.abs())
            } else {
                (1.0, 1.0)
            };
            let (il, ir, it, ib) = (
                (bl + pl) * sx,
                (br + pr) * sx,
                (bt + pt) * sy,
                (bb + pb) * sy,
            );
            let inner = clamp_corner_radii(
                [
                    ((radii[0].0 - il).max(0.0), (radii[0].1 - it).max(0.0)),
                    ((radii[1].0 - ir).max(0.0), (radii[1].1 - it).max(0.0)),
                    ((radii[2].0 - ir).max(0.0), (radii[2].1 - ib).max(0.0)),
                    ((radii[3].0 - il).max(0.0), (radii[3].1 - ib).max(0.0)),
                ],
                clip_rect.width,
                clip_rect.height,
            );
            if inner.iter().any(|&(rx, ry)| rx > 0.0 && ry > 0.0) {
                out.items.push(PaintItem::ClipRounded {
                    rect: clip_rect,
                    radii: inner,
                });
                out.items.push(PaintItem::Image {
                    rect: clip_rect,
                    paint_rect,
                    image: img.clone(),
                    alpha,
                });
                out.items.push(PaintItem::PopClip);
            } else {
                out.items.push(PaintItem::Image {
                    rect: clip_rect,
                    paint_rect,
                    image: img.clone(),
                    alpha,
                });
            }
        } else {
            out.items.push(PaintItem::Image {
                rect: clip_rect,
                paint_rect,
                image: img.clone(),
                alpha,
            });
        }
    } else {
        // Alt text is an <img> concept only (batch 7a): video/
        // iframe/canvas placeholders are the bare box. Form
        // controls (input/textarea) paint the text they show —
        // the dirty value, parsed default, or gray placeholder.
        let is_img = tree
            .with_node(*dom_id, |n| {
                n.as_element().map(|e| e.local.to_string() == "img")
            })
            .flatten()
            .unwrap_or(false);
        let alt = if is_img {
            tree.with_node(*dom_id, |n| n.get_attribute("alt").map(|v| v.to_string()))
                .flatten()
                .map(|text| {
                    let (font_size, bold, lh) = font_context(tree, *dom_id, styles, fonts);
                    (
                        text,
                        font_size,
                        bold,
                        lh,
                        color_context(tree, *dom_id, styles),
                    )
                })
        } else {
            form_control_run(tree, *dom_id, styles, fonts)
        };
        // Checkable inputs resolve their widget here (dirty
        // mirror beats the parsed attribute — the JS getter's
        // precedence) so the paint executor stays tree-free.
        let widget = tree
            .with_node(*dom_id, |n| {
                let is_input = n
                    .as_element()
                    .map(|e| e.local.as_str() == "input")
                    .unwrap_or(false);
                if !is_input {
                    return None;
                }
                let ty = n
                    .get_attribute("type")
                    .map(|v| v.to_ascii_lowercase())
                    .unwrap_or_default();
                let checked = n
                    .live_checked()
                    .unwrap_or_else(|| n.get_attribute("checked").is_some());
                match ty.as_str() {
                    "checkbox" => Some(FormWidget::Checkbox { checked }),
                    "radio" => Some(FormWidget::Radio { checked }),
                    "range" => {
                        // Fraction of the inset track the thumb
                        // sits at: live value (dirty mirror of a
                        // click) over the value attribute, over
                        // the spec default (min+max)/2. min/max
                        // fall back to 0/100; max<=min pins the
                        // thumb at the start (the spec clamps
                        // value to min).
                        let num = |name: &str, def: f32| {
                            n.get_attribute(name)
                                .and_then(|v| v.parse::<f32>().ok())
                                .unwrap_or(def)
                        };
                        let (min, max) = (num("min", 0.0), num("max", 100.0));
                        let value = n
                            .live_value()
                            .or_else(|| n.get_attribute("value"))
                            .and_then(|v| v.parse::<f32>().ok())
                            .unwrap_or((min + max) / 2.0);
                        let fraction = if max > min {
                            ((value - min) / (max - min)).clamp(0.0, 1.0)
                        } else {
                            0.0
                        };
                        Some(FormWidget::Range { fraction })
                    }
                    _ => None,
                }
            })
            .flatten();
        // The control's run layout kind: same tag/type split the
        // widget arm uses, but for the text-carrying controls —
        // checkables take the widget path instead.
        let form = if widget.is_none() {
            tree.with_node(*dom_id, |n| {
                let local = n
                    .as_element()
                    .map(|e| e.local.to_string())
                    .unwrap_or_default();
                match local.as_str() {
                    "textarea" => Some(FormRun::Textarea),
                    "select" => Some(FormRun::Select),
                    "input" => {
                        let ty = n
                            .get_attribute("type")
                            .map(|v| v.to_ascii_lowercase())
                            .unwrap_or_default();
                        match ty.as_str() {
                            "button" | "submit" | "reset" => Some(FormRun::Button),
                            // checkbox/radio never reach here
                            // (widget took them); every other type
                            // is a text-like single-line control.
                            _ => Some(FormRun::Input),
                        }
                    }
                    _ => None,
                }
            })
            .flatten()
        } else {
            None
        };
        // Caret: the focused text-entry control's typing
        // cursor, at the recorded selection's anchor. Resolved
        // here — collect time — because paint keeps no tree
        // access; same posture as checkedness and the run kind
        // above. min(start,end): a non-collapsed range paints
        // the anchor side (Chrome paints the focus node; the
        // direction mirror is not recorded, so the anchor is
        // the deterministic stand-in).
        let caret = if matches!(form, Some(FormRun::Input) | Some(FormRun::Textarea))
            && tree.focused_node() == Some(*dom_id)
            && tree.selection().is_some_and(|(nid, _, _)| nid == *dom_id)
        {
            tree.selection().map(|(_, start, end)| {
                let live = tree
                    .with_node(*dom_id, |n| n.live_value().map(|v| v.to_string()))
                    .flatten();
                // The value the JS getter would report: dirty
                // mirror first, then the parsed default
                // (attribute for input, child text for
                // textarea).
                let value = if matches!(form, Some(FormRun::Textarea)) {
                    live.unwrap_or_else(|| tree.text_content(*dom_id))
                } else {
                    live.or_else(|| {
                        tree.with_node(*dom_id, |n| n.get_attribute("value").map(|v| v.to_string()))
                            .flatten()
                    })
                    .unwrap_or_default()
                };
                let ink = color_context(tree, *dom_id, styles);
                (start.min(end).min(value.chars().count()), ink)
            })
        } else {
            None
        };
        // An empty value with no placeholder leaves the run
        // None — but a caret still needs the control's font
        // metrics to stand in a line box, so synthesize an
        // empty run for it (the rasterizer blits nothing for
        // empty text; only the caret consumes the metrics).
        let alt = if alt.is_none() && caret.is_some() {
            let (font_size, bold, lh) = font_context(tree, *dom_id, styles, fonts);
            Some((
                String::new(),
                font_size,
                bold,
                lh,
                caret.map(|(_, ink)| ink).unwrap_or_default(),
            ))
        } else {
            alt
        };
        // RTL value anchoring (#188-3, blitz#981): resolved at
        // collect time like the caret (paint keeps no tree
        // access); Select/Button stay physical.
        let form_rtl = matches!(form, Some(FormRun::Input) | Some(FormRun::Textarea))
            && styles
                .get_style(dom_id)
                .is_some_and(|s| s.direction == Some(TextDirection::Rtl));
        // Form controls drop their UA white-box + gray-border shell whenever
        // the author explicitly styled `background` (including `transparent`/
        // `none`), `border` (including `none`/`0`), or `appearance: none`.
        // Non-form replaced placeholders (missing/unloaded media) still paint
        // the gray fallback whenever there is no opaque authored background.
        let form = match form {
            Some(FormRun::Select)
                if styles
                    .get_style(dom_id)
                    .is_some_and(|s| (s.ua_chrome_flags & 4) != 0) =>
            {
                Some(FormRun::SelectPlain)
            }
            other => other,
        };
        let fill_placeholder = if form.is_some() {
            styles.get_style(dom_id).is_none_or(|s| {
                s.ua_chrome_flags == 0
                    && s.background_color.is_none_or(|c| c.3 == 0)
                    && s.background_image.is_none()
            })
        } else {
            styles
                .get_style(dom_id)
                .and_then(|s| s.background_color)
                .is_none_or(|c| c.3 == 0)
        };
        out.items.push(PaintItem::Replaced {
            rect: bg_rect,
            alt,
            fill_placeholder,
            alpha,
            widget,
            form,
            caret,
            form_rtl,
        });
    }
}
