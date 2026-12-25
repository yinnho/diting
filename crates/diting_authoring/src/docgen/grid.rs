//! Shared layout, routing, bounds, audit, and SVG emission helpers for the
//! grid-family docgen adapters (`architecture`, `dataflow`, `lifecycle`,
//! `workflow`).
//!
//! Each family keeps its own vocabulary, geometry constants, and family-only
//! chrome (boundaries, stage frames, band rails, swimlanes/phases/groups);
//! the shared mechanics live here so the four adapters cannot drift.

use std::cmp::Ordering;
use std::collections::HashMap;

use super::checks::{AuditFrame, AuditRoute, AuditScene, Composition, Readability, audit};
use super::graph::{
    COLUMN_COUNT, Corridors, PlacedRoute, Pt, Rect, RouteError, RouteKind, RouteRepair,
    RouteRequest, RouteScene, Side, arrowhead, label_point, label_rect, plan_grid_edge, polyline_d,
};
use super::sigil;
use super::spec::text_units;
use super::svgutil::{esc, fitted_font};
use super::theme::Theme;
use super::tx;

/// Placed edge record shared across the four grid families:
/// `(from_idx, to_idx, polyline points, optional label rect)`.
pub(super) type PlacedEdge = (usize, usize, Vec<Pt>, Option<Rect>);

/// Edge label sizing: `w = max(min, units * 4.9 + 12) px` (tenths).
pub(super) const LABEL_WIDTH_FACTOR: i32 = 49;
pub(super) const LABEL_WIDTH_PAD: i32 = 120;

/// Default node font bounds (tenths): label 10/8, sublabel/tag 7/6.
pub(super) const LABEL_PREFERRED: i32 = 100;
pub(super) const LABEL_MIN: i32 = 80;
pub(super) const SUB_PREFERRED: i32 = 70;
pub(super) const SUB_MIN: i32 = 60;

/// Legend node-swatch geometry (tenths): 14×9 swatch, 3px gap, 24px between items.
pub(super) const LEGEND_SWATCH_W: i32 = 140;
pub(super) const LEGEND_SWATCH_H: i32 = 90;
pub(super) const LEGEND_SWATCH_TEXT_GAP: i32 = 30;
pub(super) const LEGEND_ITEM_GAP: i32 = 240;
pub(super) const LEGEND_X: i32 = 160;
pub(super) const LEGEND_UNITS: i32 = 62;

/// Shared node-kind legend catalog for `architecture` and `workflow`.
pub(super) const KIND_LEGEND_CATALOG: [(&str, &str); 7] = [
    ("frontend", "Frontend"),
    ("backend", "Backend"),
    ("security", "Security"),
    ("messagebus", "Message bus"),
    ("database", "Database"),
    ("cloud", "Cloud"),
    ("external", "External"),
];

// ---------------------------------------------------------------------------
// Canonicalization, edge naming, label sizing
// ---------------------------------------------------------------------------

pub(super) fn index_by_id<'a, T>(
    items: &[&'a T],
    id: impl Fn(&'a T) -> &'a str,
) -> HashMap<&'a str, usize> {
    items
        .iter()
        .enumerate()
        .map(|(i, item)| (id(item), i))
        .collect()
}

pub(super) fn edge_name(id: Option<&str>, from: &str, to: &str) -> String {
    id.map(str::to_string)
        .unwrap_or_else(|| format!("{from}->{to}"))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn cmp_edge_key(
    id_a: Option<&str>,
    from_a: &str,
    to_a: &str,
    label_a: Option<&str>,
    id_b: Option<&str>,
    from_b: &str,
    to_b: &str,
    label_b: Option<&str>,
) -> Ordering {
    id_a.unwrap_or("")
        .cmp(id_b.unwrap_or(""))
        .then_with(|| from_a.cmp(from_b))
        .then_with(|| to_a.cmp(to_b))
        .then_with(|| label_a.unwrap_or("").cmp(label_b.unwrap_or("")))
}

/// Optional 1- or 2-line edge label width (tenths), returning `None` when
/// neither line carries non-whitespace content.
pub(super) fn opt_label_width(
    primary: Option<&str>,
    secondary: Option<&str>,
    min_w: i32,
) -> Option<i32> {
    let has_primary = primary.is_some_and(|s| !s.trim().is_empty());
    let has_secondary = secondary.is_some_and(|s| !s.trim().is_empty());
    if !has_primary && !has_secondary {
        return None;
    }
    let units = text_units(primary.unwrap_or("")).max(text_units(secondary.unwrap_or("")));
    Some((units as i32 * LABEL_WIDTH_FACTOR + LABEL_WIDTH_PAD).max(min_w))
}

/// Required edge label width (tenths) with an optional second line.
pub(super) fn required_label_width(primary: &str, secondary: Option<&str>, min_w: i32) -> i32 {
    let units = text_units(primary).max(secondary.map_or(0, text_units));
    (units as i32 * LABEL_WIDTH_FACTOR + LABEL_WIDTH_PAD).max(min_w)
}

// ---------------------------------------------------------------------------
// Lattice columns, routing, substitution ladders
// ---------------------------------------------------------------------------

pub(super) fn grid_col_xs(origin: i32, pitch: i32) -> [i32; COLUMN_COUNT] {
    let mut xs = [0i32; COLUMN_COUNT];
    for (i, x) in xs.iter_mut().enumerate() {
        *x = origin + i as i32 * pitch;
    }
    xs
}

pub(super) fn placed_routes(
    placed: &[PlacedEdge],
    from_idx: usize,
    to_idx: usize,
) -> Vec<PlacedRoute> {
    placed
        .iter()
        .map(|(pf, pt, points, label)| PlacedRoute {
            points: points.clone(),
            label: *label,
            shares_endpoint: *pf == from_idx || *pf == to_idx || *pt == from_idx || *pt == to_idx,
        })
        .collect()
}

/// Semantic substitution ladder for fixed-grid families (`architecture`,
/// `dataflow`, `lifecycle`): each family's validator only admits its own
/// preset names, and the shared names agree across all three.
pub(super) fn fixed_grid_ladder(route: &str) -> &'static [&'static str] {
    match route {
        "straight" => &["auto"],
        "orthogonal-h" => &["auto", "orthogonal-v"],
        "orthogonal-v" => &["auto", "orthogonal-h"],
        "vertical-channel" => &["bottom-channel", "top-channel", "auto"],
        "drop" => &["bottom-channel", "top-channel"],
        "bottom-channel" => &["top-channel"],
        "top-channel" => &["bottom-channel"],
        "left-channel" => &["right-channel", "auto"],
        "right-channel" => &["left-channel", "auto"],
        _ => &[],
    }
}

/// Semantic substitution ladder for `workflow` (uses `up-channel` instead of
/// `top-channel` and carries backward/outside presets).
pub(super) fn workflow_ladder(route: &str) -> &'static [&'static str] {
    match route {
        "straight" | "outside-right" => &["auto"],
        "return-left" => &["up-channel", "bottom-channel"],
        "drop" => &["bottom-channel", "up-channel"],
        "bottom-channel" => &["up-channel"],
        "up-channel" => &["bottom-channel"],
        _ => &[],
    }
}

pub(super) struct GridEdgeSpec<'a> {
    pub name: String,
    pub from: &'a str,
    pub to: &'a str,
    pub from_side: Option<&'a str>,
    pub to_side: Option<&'a str>,
    pub route: Option<&'a str>,
    pub label_w: Option<i32>,
}

pub(super) struct GridRouteConfig<'a> {
    pub rects: &'a [Rect],
    pub canvas: (i32, i32),
    pub node_index: &'a HashMap<&'a str, usize>,
    pub col_xs: [i32; COLUMN_COUNT],
    pub clears: (i32, i32, i32),
    pub kind_word: &'static str,
    pub preset_hint: &'static str,
    pub infeasible_hint: &'static str,
}

/// Route every edge on a fixed grid (terminal feedback, preset ladder repair).
pub(super) fn route_grid_edges<'a>(
    edges: impl IntoIterator<Item = GridEdgeSpec<'a>>,
    cfg: &GridRouteConfig<'a>,
    col_of: impl Fn(usize) -> u8,
) -> Result<(Vec<PlacedEdge>, Vec<RouteRepair>), Vec<String>> {
    let (top_clear, bottom_clear, side_clear) = cfg.clears;
    let mut placed: Vec<PlacedEdge> = Vec::new();
    let mut repairs: Vec<RouteRepair> = Vec::new();
    for edge in edges {
        let &from_idx = cfg
            .node_index
            .get(edge.from)
            .expect("validated: from resolves");
        let &to_idx = cfg.node_index.get(edge.to).expect("validated: to resolves");
        let scene_placed = placed_routes(&placed, from_idx, to_idx);
        let scene = RouteScene {
            nodes: cfg.rects,
            obstacles: &[],
            placed: &scene_placed,
            canvas: cfg.canvas,
        };
        let (from, to) = (&cfg.rects[from_idx], &cfg.rects[to_idx]);
        let from_col = col_of(from_idx);
        let to_col = col_of(to_idx);
        let req = RouteRequest {
            from_idx,
            to_idx,
            from,
            to,
            from_col,
            to_col,
            forward: to_col > from_col,
            cross_lane: false,
            lane_gap: 200,
            label_width: edge.label_w,
            from_side_authored: edge.from_side.and_then(Side::parse),
            to_side_authored: edge.to_side.and_then(Side::parse),
            route: match edge.route {
                Some(r) if r != "auto" => RouteKind::Preset(r),
                _ => RouteKind::Auto,
            },
            corridors: Corridors {
                lane_gap_y: (from.cy() + to.cy()) / 2,
                top_y: from.y.min(to.y) - top_clear,
                bottom_y: from.bottom().max(to.bottom()) + bottom_clear,
                outside_left_x: from.x.min(to.x) - side_clear,
                outside_right_x: from.right().max(to.right()) + side_clear,
            },
            col_xs: cfg.col_xs,
            primary_ports: None,
        };
        match plan_grid_edge(req, &scene, fixed_grid_ladder) {
            Ok((planned, substituted)) => {
                if let Some((requested, sub)) = substituted {
                    repairs.push(RouteRepair {
                        edge: edge.name,
                        requested: requested.to_string(),
                        substituted: sub.to_string(),
                    });
                }
                let label = edge
                    .label_w
                    .map(|w| label_rect(w, label_point(&planned.points)));
                placed.push((from_idx, to_idx, planned.points, label));
            }
            Err(RouteError::PresetConflict { preset }) => {
                return Err(vec![format!(
                    "{} \"{}\" requests route \"{preset}\" but no verified substitute fits — {}",
                    cfg.kind_word, edge.name, cfg.preset_hint
                )]);
            }
            Err(_) => {
                return Err(vec![format!(
                    "{} \"{}\" has no feasible route between {}",
                    cfg.kind_word, edge.name, cfg.infeasible_hint
                )]);
            }
        }
    }
    Ok((placed, repairs))
}

// ---------------------------------------------------------------------------
// Bounds & composition audit
// ---------------------------------------------------------------------------

pub(super) struct Bounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Bounds {
    pub(super) fn empty() -> Self {
        Self::seeded(i32::MAX, i32::MAX, i32::MIN, i32::MIN)
    }

    pub(super) fn seeded(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    pub(super) fn include_pt(&mut self, x: i32, y: i32) {
        self.left = self.left.min(x);
        self.top = self.top.min(y);
        self.right = self.right.max(x);
        self.bottom = self.bottom.max(y);
    }

    pub(super) fn include_rect(&mut self, r: &Rect) {
        self.include_pt(r.x, r.y);
        self.include_pt(r.right(), r.bottom());
    }

    pub(super) fn include_rects(&mut self, rects: &[Rect]) {
        for r in rects {
            self.include_rect(r);
        }
    }

    pub(super) fn include_placed(&mut self, placed: &[PlacedEdge]) {
        for (_, _, points, label) in placed {
            for &p in points {
                self.include_pt(p.0, p.1);
            }
            if let Some(lr) = label {
                self.include_rect(lr);
            }
        }
    }

    pub(super) fn tuple(&self) -> (i32, i32, i32, i32) {
        (self.left, self.top, self.right, self.bottom)
    }
}

pub(super) fn audit_composition(
    edges: impl IntoIterator<Item = (String, String, String)>,
    placed: &[PlacedEdge],
    frames: &[AuditFrame],
    min_label_font: Option<i32>,
    view_box_w: i32,
) -> Composition {
    let routes: Vec<AuditRoute> = edges
        .into_iter()
        .zip(placed)
        .map(|((name, from, to), (_, _, points, label))| AuditRoute {
            name,
            from,
            to,
            points: points.clone(),
            label: *label,
        })
        .collect();
    audit(&AuditScene {
        routes: &routes,
        frames,
        readability: min_label_font.map(|f| Readability {
            view_box_w,
            min_label_font: f,
        }),
    })
}

// ---------------------------------------------------------------------------
// SVG emission primitives
// ---------------------------------------------------------------------------

pub(super) fn open_svg(view_box: [i32; 2], title: &str) -> String {
    let mut s = String::with_capacity(8192);
    s.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {} {}\" role=\"img\" aria-label=\"{}\">",
        tx(view_box[0]),
        tx(view_box[1]),
        esc(title)
    ));
    s
}

pub(super) fn push_edge_path(
    s: &mut String,
    from: &str,
    to: &str,
    points: &[Pt],
    stroke: &str,
    stroke_w: i32,
    dash: Option<&str>,
) {
    let dash_attr = dash.map_or(String::new(), |d| format!(" stroke-dasharray=\"{d}\""));
    s.push_str(&format!(
        "<path data-from=\"{}\" data-to=\"{}\" d=\"{}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{}\"{}/>",
        esc(from),
        esc(to),
        polyline_d(points),
        stroke,
        tx(stroke_w),
        dash_attr
    ));
    s.push_str(&arrowhead(points, stroke));
}

pub(super) struct NodeStyle {
    pub rx: i32,
    pub sigil_right: bool,
    pub label_reserve: i32,
    pub label_y_off: i32,
    pub label_fonts: (i32, i32),
    pub sub_y_off: i32,
    pub sub_fonts: (i32, i32),
    pub tag_bottom_off: i32,
    pub tag_fonts: (i32, i32),
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_node_box(
    s: &mut String,
    st: &NodeStyle,
    id: &str,
    kind: &str,
    rect: &Rect,
    fill: &str,
    stroke: &str,
    dash: &str,
    step: Option<&str>,
    label: &str,
    sublabel: Option<&str>,
    tag: Option<&str>,
    tag_fill: &str,
    theme: &'static Theme,
) {
    let push_centered = |out: &mut String,
                         text: &str,
                         y: i32,
                         font: i32,
                         fill: &str,
                         bold: bool| {
        let weight = if bold { " font-weight=\"600\"" } else { "" };
        out.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" font-size=\"{}\"{weight} fill=\"{}\" text-anchor=\"middle\">{}</text>",
            tx(rect.cx()), tx(y), tx(font), fill, esc(text)
        ));
    };
    s.push_str(&format!(
        "<g data-node-id=\"{}\"><rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1.5\"{}/>",
        esc(id), tx(rect.x), tx(rect.y), tx(rect.w), tx(rect.h), st.rx, fill, stroke, dash
    ));
    let sigil_x = if st.sigil_right {
        rect.x + rect.w - 170
    } else {
        rect.x + 60
    };
    s.push_str(&sigil::sigil(kind, sigil_x, rect.y + 60, theme));
    if let Some(step) = step.filter(|s| !s.trim().is_empty()) {
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" font-size=\"7\" font-weight=\"700\" fill=\"{}\">{}</text>",
            tx(rect.x + 100),
            tx(rect.y + 140),
            theme.ink_muted,
            esc(step)
        ));
    }
    let lf = fitted_font(
        label,
        rect.w - st.label_reserve,
        st.label_fonts.0,
        st.label_fonts.1,
    );
    push_centered(s, label, rect.y + st.label_y_off, lf, theme.ink, true);
    if let Some(sub) = sublabel.filter(|s| !s.trim().is_empty()) {
        let sf = fitted_font(sub, rect.w, st.sub_fonts.0, st.sub_fonts.1);
        push_centered(s, sub, rect.y + st.sub_y_off, sf, theme.ink_muted, false);
    }
    if let Some(tag) = tag.filter(|t| !t.trim().is_empty()) {
        let tf = fitted_font(tag, rect.w, st.tag_fonts.0, st.tag_fonts.1);
        push_centered(
            s,
            tag,
            rect.y + rect.h - st.tag_bottom_off,
            tf,
            tag_fill,
            false,
        );
    }
    s.push_str("</g>");
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_edge_label_box(
    s: &mut String,
    from: &str,
    to: &str,
    points: &[Pt],
    w: i32,
    primary: Option<&str>,
    secondary: Option<&str>,
    label_fill: &str,
    theme: &Theme,
) {
    let at = label_point(points);
    let secondary = secondary.filter(|t| !t.trim().is_empty());
    let mask = Rect {
        x: at.0 - w / 2,
        y: at.1 - 110,
        w,
        h: if secondary.is_some() { 300 } else { 160 },
    };
    push_edge_label(
        s,
        from,
        to,
        mask,
        primary
            .filter(|t| !t.trim().is_empty())
            .map(|t| (t, (at.0, at.1 + 30), label_fill)),
        secondary.map(|t| (t, (at.0, at.1 + 180), theme.ink_muted)),
        theme,
    );
}

pub(super) fn push_edge_label(
    s: &mut String,
    from: &str,
    to: &str,
    mask: Rect,
    primary: Option<(&str, Pt, &str)>,
    secondary: Option<(&str, Pt, &str)>,
    theme: &Theme,
) {
    let fmt_line = |line: Option<(&str, Pt, &str)>, size: u8| {
        line.map_or(String::new(), |(text, at, fill)| {
            format!(
                "<text x=\"{}\" y=\"{}\" font-size=\"{size}\" fill=\"{}\" text-anchor=\"middle\">{}</text>",
                tx(at.0), tx(at.1), fill, esc(text)
            )
        })
    };
    s.push_str(&format!(
        "<g data-from=\"{}\" data-to=\"{}\"><rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"3\" fill=\"{}\"/>{}{}</g>",
        esc(from), esc(to), tx(mask.x), tx(mask.y), tx(mask.w), tx(mask.h), theme.panel_alt,
        fmt_line(primary, 8), fmt_line(secondary, 6)
    ));
}

pub(super) fn push_node_legend_row<'a>(
    s: &mut String,
    baseline: i32,
    items: impl IntoIterator<Item = (&'a str, &'a str, &'a str, &'a str)>,
    theme: &Theme,
) {
    let mut x = LEGEND_X;
    for (fill, stroke, dash, label) in items {
        push_node_legend_swatch(s, x, baseline, fill, stroke, dash, label, theme);
        x += LEGEND_SWATCH_W
            + LEGEND_SWATCH_TEXT_GAP
            + text_units(label) as i32 * LEGEND_UNITS
            + LEGEND_ITEM_GAP;
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn push_node_legend_swatch(
    s: &mut String,
    x: i32,
    baseline: i32,
    fill: &str,
    stroke: &str,
    dash: &str,
    label: &str,
    theme: &Theme,
) {
    s.push_str(&format!(
        "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"2\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1\"{}/><text x=\"{}\" y=\"{}\" font-size=\"7\" fill=\"{}\">{}</text>",
        tx(x),
        tx(baseline - 80),
        tx(LEGEND_SWATCH_W),
        tx(LEGEND_SWATCH_H),
        fill,
        stroke,
        dash,
        tx(x + LEGEND_SWATCH_W + LEGEND_SWATCH_TEXT_GAP),
        tx(baseline),
        theme.ink_soft,
        esc(label)
    ));
}
