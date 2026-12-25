//! Lifecycle family adapter: the state machine over three fixed bands.
//!
//! Lane id "main" owns the top phase band (columns 0..=4), "terminal" the
//! bottom outcome band (0..=2); every other lane shares the middle event
//! band (0..=2), separated only by yOffset. Bands are dashed reading
//! guides, not containers — transitions cross them freely. Layout
//! arithmetic is archify's lifecycle renderer (MIT) recast in integer
//! tenths; routing goes through the shared graph engine with per-edge
//! local corridors. The bands are fixed, so router feedback is terminal —
//! a diagnostic, never a loop — and an infeasible authored preset walks
//! the family's substitution ladder first (verified substitutes only,
//! every substitution disclosed).
//!
//! v1 divergences from the reference (kept deliberately): no authored
//! state sizes (band geometry owns them), no authored meta.viewBox (the
//! canvas is measured), and transition labels fit by width formula instead
//! of width-overflow diagnostics.

use std::collections::HashMap;

use super::graph::{PX, Rect, RouteRepair};
use super::grid::{
    Bounds, GridEdgeSpec, GridRouteConfig, LABEL_MIN, LABEL_PREFERRED, NodeStyle, PlacedEdge,
    SUB_MIN, SUB_PREFERRED, audit_composition, cmp_edge_key, edge_name, grid_col_xs, index_by_id,
    open_svg, opt_label_width, push_edge_label_box, push_edge_path, push_node_box,
    push_node_legend_row, route_grid_edges,
};
use super::spec::{
    LifecycleBand, LifecycleLane, LifecycleSpec, LifecycleState, LifecycleTransition,
    lifecycle_band,
};
use super::svgutil::{esc, fitted_font};
use super::theme::{Theme, variant_style_with};
use super::tx;

// ---------------------------------------------------------------------------
// constants (archify px × 10)
// ---------------------------------------------------------------------------

/// Band column origins: phase starts at column 0 of the wide grid, event
/// and outcome share the centered three-column grid.
const PHASE_X0: i32 = 940;
const EVENT_X0: i32 = 4020;
const COL_PITCH: i32 = 1540;
/// Dashed band rails and their titles ("01 / …") at fixed heights.
const RAIL_YS: [i32; 3] = [1120, 2640, 4360];
const RAIL_X: i32 = 720;
/// The phase spine: a solid line riding the phase-state bottoms.
const PHASE_SPINE_TAIL: i32 = 380;
const PHASE_SPINE_MIN_TAIL: i32 = 500;
/// Per-edge local corridors: 28px above the higher endpoint, 34px below the
/// deeper bottom, 36px outside each side.
const TOP_CLEAR: i32 = 280;
const BOTTOM_CLEAR: i32 = 340;
const SIDE_CLEAR: i32 = 360;
/// Transition label minimum width: 32px.
const LABEL_WIDTH_MIN: i32 = 320;
/// Canvas: rails inset 72px each side; the width floor keeps the full
/// phase grid reachable; the height floor keeps the outcome band plus the
/// legend reserve.
const CANVAS_MARGIN: i32 = 880;
const CANVAS_BOTTOM_PAD: i32 = 1220;
const LEGEND_BASELINE_FROM_BOTTOM: i32 = 1000;

/// Legend catalog: state kinds present, in kind order.
const LEGEND_CATALOG: [(&str, &str); 8] = [
    ("start", "Start"),
    ("active", "Active"),
    ("waiting", "Waiting"),
    ("decision", "Decision"),
    ("success", "Success"),
    ("failure", "Failure"),
    ("neutral", "Neutral"),
    ("external", "External"),
];

#[derive(Debug)]
pub struct RenderedLifecycle {
    pub svg: String,
    pub title: String,
    /// ViewBox in px.
    pub view_box: [i32; 2],
    pub lanes: usize,
    pub states: usize,
    pub transitions: usize,
    /// Route presets the engine substituted, in canonical transition order.
    pub repairs: Vec<RouteRepair>,
    /// Composition audit over the placed geometry (profile-independent).
    pub composition: super::checks::Composition,
}

/// The canonicalized document: states sort (band, col, yOffset, id) with
/// band order Phase < Event < Outcome, transitions sort
/// (id, from, to, label, note); lanes keep document order.
struct Canon<'a> {
    title: &'a str,
    lanes: &'a [LifecycleLane],
    states: Vec<&'a LifecycleState>,
    transitions: Vec<&'a LifecycleTransition>,
    state_index: HashMap<&'a str, usize>,
}

fn band_rank(lane: &str) -> u8 {
    match lifecycle_band(lane) {
        LifecycleBand::Phase => 0,
        LifecycleBand::Event => 1,
        LifecycleBand::Outcome => 2,
    }
}

fn canon<'a>(spec: &'a LifecycleSpec) -> Canon<'a> {
    let mut states: Vec<&LifecycleState> = spec.states.iter().collect();
    states.sort_by(|a, b| {
        band_rank(&a.lane)
            .cmp(&band_rank(&b.lane))
            .then(a.col.cmp(&b.col))
            .then(a.y_offset.unwrap_or(0).cmp(&b.y_offset.unwrap_or(0)))
            .then(a.id.cmp(&b.id))
    });
    let mut transitions: Vec<&LifecycleTransition> = spec.transitions.iter().collect();
    transitions.sort_by(|a, b| {
        cmp_edge_key(
            a.id.as_deref(),
            &a.from,
            &a.to,
            a.label.as_deref(),
            b.id.as_deref(),
            &b.from,
            &b.to,
            b.label.as_deref(),
        )
        .then(
            a.note
                .as_deref()
                .unwrap_or("")
                .cmp(b.note.as_deref().unwrap_or("")),
        )
    });
    let state_index = index_by_id(&states, |s| s.id.as_str());
    Canon {
        title: spec.title.trim(),
        lanes: &spec.lanes,
        states,
        transitions,
        state_index,
    }
}

/// Column center for a band cell (tenths).
fn col_x(band: LifecycleBand, col: u8) -> i32 {
    match band {
        LifecycleBand::Phase => PHASE_X0 + col as i32 * COL_PITCH,
        LifecycleBand::Event | LifecycleBand::Outcome => EVENT_X0 + col as i32 * COL_PITCH,
    }
}

/// Render a validated lifecycle spec. Infeasibility is terminal (the bands
/// are fixed): the transition names its dead end and the caller falls the
/// fence back to a code block.
pub fn render_lifecycle(
    spec: &LifecycleSpec,
    theme: &'static Theme,
) -> Result<RenderedLifecycle, Vec<String>> {
    let doc = canon(spec);
    let mut laid = layout(&doc);

    let cfg = GridRouteConfig {
        rects: &laid.rects,
        canvas: (laid.content_w, laid.content_h),
        node_index: &doc.state_index,
        col_xs: grid_col_xs(EVENT_X0, COL_PITCH),
        clears: (TOP_CLEAR, BOTTOM_CLEAR, SIDE_CLEAR),
        kind_word: "transition",
        preset_hint: "move its states to another column or band, or loosen the route",
        infeasible_hint: "its states — spread them across columns or bands, or shorten the label",
    };
    let (placed, repairs) = route_grid_edges(
        doc.transitions.iter().map(|t| GridEdgeSpec {
            name: edge_name(t.id.as_deref(), &t.from, &t.to),
            from: &t.from,
            to: &t.to,
            from_side: t.from_side.as_deref(),
            to_side: t.to_side.as_deref(),
            route: t.route.as_deref(),
            label_w: opt_label_width(t.label.as_deref(), t.note.as_deref(), LABEL_WIDTH_MIN),
        }),
        &cfg,
        |idx| doc.states[idx].col,
    )?;

    let bounds = measured_bounds(&laid, &placed);
    if bounds.0 < 0 || bounds.1 < 0 {
        return Err(vec![
            "lifecycle geometry extends above or left of the viewBox origin — pull the yOffset \
             stack back toward its band"
                .to_string(),
        ]);
    }
    // Final canvas: the lattice floors, grown by whatever the routes
    // actually reach.
    laid.content_w = laid.content_w.max(bounds.2 + CANVAS_MARGIN);
    laid.content_h = laid.content_h.max(bounds.3 + CANVAS_MARGIN);
    laid.legend_baseline = laid.content_h - LEGEND_BASELINE_FROM_BOTTOM;
    let view_box = [laid.content_w, laid.content_h];

    let legend: Vec<usize> = LEGEND_CATALOG
        .iter()
        .enumerate()
        .filter(|(_, (kind, _))| doc.states.iter().any(|s| s.kind == *kind))
        .map(|(i, _)| i)
        .collect();

    let svg = emit_svg(&doc, &laid, &placed, view_box, &legend, theme);

    // Composition audit: the bands are dashed reading guides, not
    // containers, so this family supplies routes but no frames.
    // Readability mirrors the emission's fitted-font call for the primary
    // state label.
    let min_label_font = doc
        .states
        .iter()
        .zip(&laid.rects)
        .map(|(s, rect)| fitted_font(&s.label, rect.w - 160, LABEL_PREFERRED, LABEL_MIN))
        .min();
    let composition = audit_composition(
        doc.transitions.iter().map(|t| {
            (
                edge_name(t.id.as_deref(), &t.from, &t.to),
                t.from.clone(),
                t.to.clone(),
            )
        }),
        &placed,
        &[],
        min_label_font,
        view_box[0],
    );

    Ok(RenderedLifecycle {
        svg,
        title: doc.title.to_string(),
        view_box: [view_box[0] / 10, view_box[1] / 10],
        lanes: doc.lanes.len(),
        states: doc.states.len(),
        transitions: doc.transitions.len(),
        repairs,
        composition,
    })
}

// ---------------------------------------------------------------------------
// fixed-band layout
// ---------------------------------------------------------------------------

struct Laid {
    rects: Vec<Rect>,
    /// Band titles for the three rails.
    band_titles: [String; 3],
    /// Phase spine extent, when the main lane has states.
    spine: Option<(i32, i32)>,
    content_w: i32,
    content_h: i32,
    legend_baseline: i32,
}

fn state_rect(state: &LifecycleState) -> Rect {
    let band = lifecycle_band(&state.lane);
    let (band_y, w, h, _) = band.geometry();
    Rect {
        x: col_x(band, state.col) - w * PX / 2,
        y: band_y * PX - h * PX / 2 + state.y_offset.unwrap_or(0) * PX,
        w: w * PX,
        h: h * PX,
    }
}

/// Lattice floors: the phase grid's right edge and the outcome band's
/// bottom, always reachable even when no state sits there.
fn floor_right() -> i32 {
    col_x(LifecycleBand::Phase, 4) + 590
}

fn floor_bottom() -> i32 {
    let g = LifecycleBand::Outcome.geometry();
    (g.0 + g.2 / 2) * PX
}

fn layout(doc: &Canon) -> Laid {
    let rects: Vec<Rect> = doc.states.iter().map(|&s| state_rect(s)).collect();
    let main_title = doc
        .lanes
        .iter()
        .find(|l| l.id == "main")
        .map(|l| l.label.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Lifecycle phases".to_string());
    let event_titles: Vec<&str> = doc
        .lanes
        .iter()
        .filter(|l| lifecycle_band(&l.id) == LifecycleBand::Event)
        .map(|l| l.label.trim())
        .filter(|s| !s.is_empty())
        .collect();
    let event_title = if event_titles.is_empty() {
        "Interruptions + recovery".to_string()
    } else {
        event_titles.join(" + ")
    };
    let outcome_title = doc
        .lanes
        .iter()
        .find(|l| l.id == "terminal")
        .map(|l| l.label.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Outcomes".to_string());
    let band_titles = [main_title, event_title, outcome_title];
    let spine = doc
        .states
        .iter()
        .filter(|s| s.lane == "main")
        .map(|s| s.col)
        .min()
        .zip(
            doc.states
                .iter()
                .filter(|s| s.lane == "main")
                .map(|s| s.col)
                .max(),
        )
        .map(|(min_c, max_c)| {
            let start = col_x(LifecycleBand::Phase, min_c) + 590;
            let end = (col_x(LifecycleBand::Phase, max_c) + PHASE_SPINE_TAIL)
                .max(start + PHASE_SPINE_MIN_TAIL);
            (start, end)
        });
    // Provisional canvas from the lattice floors; the final viewBox is
    // measured after routing.
    let content_w = floor_right() + CANVAS_MARGIN;
    let content_h = floor_bottom() + CANVAS_BOTTOM_PAD;
    Laid {
        rects,
        band_titles,
        spine,
        content_w,
        content_h,
        legend_baseline: content_h - LEGEND_BASELINE_FROM_BOTTOM,
    }
}

/// (left, top, right, bottom) over states and placed routes/labels; rails
/// are decoration inside the canvas and never extend it.
fn measured_bounds(laid: &Laid, placed: &[PlacedEdge]) -> (i32, i32, i32, i32) {
    let mut b = Bounds::seeded(RAIL_X, i32::MAX, i32::MIN, i32::MIN);
    b.include_rects(&laid.rects);
    b.include_placed(placed);
    if b.top == i32::MAX {
        (b.left, RAIL_YS[0], b.right, RAIL_YS[2])
    } else {
        b.tuple()
    }
}

// ---------------------------------------------------------------------------
// SVG emission
// ---------------------------------------------------------------------------

/// (fill, stroke) per state kind — the reference palette mapped onto the
/// theme's kind slots (start rides frontend, active cloud, waiting database,
/// decision messagebus, success backend, failure security; the unlabeled
/// fallback is the plain slot). External keeps its dashed border.
fn state_palette(theme: &Theme, kind: &str) -> (&'static str, &'static str) {
    let slot = match kind {
        "start" => "frontend",
        "active" => "cloud",
        "waiting" => "database",
        "decision" => "messagebus",
        "success" => "backend",
        "failure" => "security",
        "neutral" => "neutral",
        _ => "plain",
    };
    let colors = theme.node(slot);
    (colors.fill, colors.stroke)
}

fn lifecycle_variant_style(
    theme: &Theme,
    variant: &str,
) -> (&'static str, i32, Option<&'static str>, &'static str) {
    variant_style_with(theme, variant, 20, 11, false, theme.ink_soft)
}

fn emit_svg(
    doc: &Canon,
    laid: &Laid,
    placed: &[PlacedEdge],
    view_box: [i32; 2],
    legend: &[usize],
    theme: &'static Theme,
) -> String {
    let mut s = open_svg(view_box, doc.title);

    // Band rails + titles (dashed guides, behind everything).
    for (bi, &rail_y) in RAIL_YS.iter().enumerate() {
        s.push_str(&format!(
            "<line data-band=\"{}\" x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{}\" stroke-width=\"0.8\" stroke-dasharray=\"3 8\"/>",
            ["phase", "event", "outcome"][bi],
            tx(RAIL_X),
            tx(rail_y),
            tx(view_box[0] - RAIL_X),
            tx(rail_y),
            theme.guide
        ));
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" font-size=\"10\" font-weight=\"600\" fill=\"{}\">{:02} / {}</text>",
            tx(RAIL_X),
            tx(rail_y - 120),
            theme.ink_soft,
            bi + 1,
            esc(&laid.band_titles[bi])
        ));
    }

    // Phase spine along the phase-state bottoms.
    if let Some((start, end)) = laid.spine {
        s.push_str(&format!(
            "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{}\" stroke-width=\"2.2\"/>",
            tx(start),
            tx(1260 + 310),
            tx(end),
            tx(1260 + 310),
            theme.ink
        ));
    }

    // Transition paths + arrowheads.
    for (i, transition) in doc.transitions.iter().enumerate() {
        let (_, _, points, _) = &placed[i];
        let (stroke, stroke_w, dash, _) =
            lifecycle_variant_style(theme, transition.variant.as_deref().unwrap_or("default"));
        push_edge_path(
            &mut s,
            &transition.from,
            &transition.to,
            points,
            stroke,
            stroke_w,
            dash,
        );
    }

    // States.
    const STYLE: NodeStyle = NodeStyle {
        rx: 7,
        // Top-right: the step number owns the top-left in this family.
        sigil_right: true,
        label_reserve: 160,
        label_y_off: 340,
        label_fonts: (LABEL_PREFERRED, LABEL_MIN),
        sub_y_off: 450,
        sub_fonts: (SUB_PREFERRED, SUB_MIN),
        tag_bottom_off: 100,
        tag_fonts: (SUB_PREFERRED, SUB_MIN),
    };
    for (i, state) in doc.states.iter().enumerate() {
        let (fill, stroke) = state_palette(theme, &state.kind);
        let dash = if state.kind == "external" {
            " stroke-dasharray=\"4 3\""
        } else {
            ""
        };
        push_node_box(
            &mut s,
            &STYLE,
            &state.id,
            &state.kind,
            &laid.rects[i],
            fill,
            stroke,
            dash,
            state.step.as_deref(),
            &state.label,
            state.sublabel.as_deref(),
            state.tag.as_deref(),
            theme.ink_muted,
            theme,
        );
    }

    // Transition labels (on top: white mask + label, note beneath).
    for (i, transition) in doc.transitions.iter().enumerate() {
        let Some(w) = opt_label_width(
            transition.label.as_deref(),
            transition.note.as_deref(),
            LABEL_WIDTH_MIN,
        ) else {
            continue;
        };
        let (_, _, _, label_fill) =
            lifecycle_variant_style(theme, transition.variant.as_deref().unwrap_or("default"));
        push_edge_label_box(
            &mut s,
            &transition.from,
            &transition.to,
            &placed[i].2,
            w,
            transition.label.as_deref(),
            transition.note.as_deref(),
            label_fill,
            theme,
        );
    }

    // Legend: state kinds present, as node swatches.
    push_node_legend_row(
        &mut s,
        laid.legend_baseline,
        legend.iter().map(|&idx| {
            let (kind, label) = LEGEND_CATALOG[idx];
            let (fill, stroke) = state_palette(theme, kind);
            let dash = if kind == "external" {
                " stroke-dasharray=\"4 3\""
            } else {
                ""
            };
            (fill, stroke, dash, label)
        }),
        theme,
    );
    s.push_str("</svg>");
    s
}

#[cfg(test)]
mod tests {
    use super::super::theme::LIGHT;
    use super::*;

    const SPEC_JSON: &str = r#"{
        "title": "Deploy",
        "lanes": [
            {"id": "main", "label": "Release phases"},
            {"id": "ops", "label": "Ops"},
            {"id": "terminal", "label": "End states"}
        ],
        "states": [
            {"id": "p1", "type": "start", "label": "Build", "lane": "main", "col": 0, "step": "01"},
            {"id": "e1", "type": "waiting", "label": "Canary", "lane": "ops", "col": 1, "sublabel": "5% traffic"},
            {"id": "o1", "type": "success", "label": "Live", "lane": "terminal", "col": 1}
        ],
        "transitions": [
            {"from": "p1", "to": "e1", "label": "promote"},
            {"from": "e1", "to": "o1", "route": "drop", "label": "pass", "note": "after 15m"}
        ]
    }"#;

    fn spec() -> LifecycleSpec {
        let s: LifecycleSpec = serde_json::from_str(SPEC_JSON).unwrap();
        assert!(super::super::spec::validate_lifecycle(&s).is_empty());
        s
    }

    #[test]
    fn three_band_lifecycle_renders_deterministically() {
        let a = render_lifecycle(&spec(), &LIGHT).unwrap();
        let b = render_lifecycle(&spec(), &LIGHT).unwrap();
        assert_eq!(a.svg, b.svg, "same input, same bytes");
        assert_eq!((a.lanes, a.states, a.transitions), (3, 3, 2));
        assert!(a.repairs.is_empty(), "{:?}", a.repairs);
        // Rails: dashed guides with lane-derived titles.
        assert!(a.svg.contains("stroke-dasharray=\"3 8\""));
        assert!(a.svg.contains("01 / Release phases"));
        assert!(a.svg.contains("02 / Ops"));
        assert!(a.svg.contains("03 / End states"));
        assert!(a.svg.contains("data-node-id=\"e1\""));
        assert!(a.svg.contains("data-from=\"p1\" data-to=\"e1\""));
        // The phase spine rides the phase bottoms (157px).
        assert!(a.svg.contains("y1=\"157\""));
        // Legend lists the kinds present, not the whole catalog.
        assert!(a.svg.contains(">Start<"));
        assert!(a.svg.contains(">Waiting<"));
        assert!(a.svg.contains(">Success<"));
        assert!(!a.svg.contains(">Decision<"));
    }

    #[test]
    fn shuffled_collections_render_identical_bytes() {
        let shuffled: LifecycleSpec = serde_json::from_str(
            r#"{
                "title": "Deploy",
                "lanes": [
                    {"id": "terminal", "label": "End states"},
                    {"id": "main", "label": "Release phases"},
                    {"id": "ops", "label": "Ops"}
                ],
                "states": [
                    {"id": "o1", "type": "success", "label": "Live", "lane": "terminal", "col": 1},
                    {"id": "e1", "type": "waiting", "label": "Canary", "lane": "ops", "col": 1, "sublabel": "5% traffic"},
                    {"id": "p1", "type": "start", "label": "Build", "lane": "main", "col": 0, "step": "01"}
                ],
                "transitions": [
                    {"from": "e1", "to": "o1", "route": "drop", "label": "pass", "note": "after 15m"},
                    {"from": "p1", "to": "e1", "label": "promote"}
                ]
            }"#,
        )
        .unwrap();
        assert!(super::super::spec::validate_lifecycle(&shuffled).is_empty());
        // Lane order is authorial (band titles/numbering), so only the
        // states/transitions shuffle must erase — the doc orders differ,
        // compare against the same lane order instead.
        let same_lanes: LifecycleSpec = serde_json::from_str(
            r#"{
                "title": "Deploy",
                "lanes": [
                    {"id": "main", "label": "Release phases"},
                    {"id": "ops", "label": "Ops"},
                    {"id": "terminal", "label": "End states"}
                ],
                "states": [
                    {"id": "o1", "type": "success", "label": "Live", "lane": "terminal", "col": 1},
                    {"id": "e1", "type": "waiting", "label": "Canary", "lane": "ops", "col": 1, "sublabel": "5% traffic"},
                    {"id": "p1", "type": "start", "label": "Build", "lane": "main", "col": 0, "step": "01"}
                ],
                "transitions": [
                    {"from": "e1", "to": "o1", "route": "drop", "label": "pass", "note": "after 15m"},
                    {"from": "p1", "to": "e1", "label": "promote"}
                ]
            }"#,
        )
        .unwrap();
        assert_eq!(
            render_lifecycle(&spec(), &LIGHT).unwrap().svg,
            render_lifecycle(&same_lanes, &LIGHT).unwrap().svg
        );
    }

    #[test]
    fn drop_between_bands_folds_to_the_vertical_dive() {
        // e1 (event col1) → o1 (outcome col1) share a column center (556),
        // so the drop preset's corridor run collapses and the dive renders
        // as one straight vertical — no repair needed.
        let rendered = render_lifecycle(&spec(), &LIGHT).unwrap();
        let path = rendered
            .svg
            .split("data-from=\"e1\" data-to=\"o1\"")
            .nth(1)
            .unwrap()
            .split("/>")
            .next()
            .unwrap();
        assert!(
            path.contains("M 556 307 L 556 421"),
            "drop dive missing: {path}"
        );
        assert!(rendered.repairs.is_empty());
    }

    #[test]
    fn sigil_owns_the_top_right_corner() {
        // The step number owns the top-left in this family, so the semantic
        // sigil rides the top-right: its translate must track the rect's
        // right edge. e1 is a "waiting" state — its own hourglass shape,
        // borrowing the cloud slot's color.
        let rendered = render_lifecycle(&spec(), &LIGHT).unwrap();
        let g = rendered
            .svg
            .split("data-node-id=\"e1\"")
            .nth(1)
            .unwrap()
            .split("</g>")
            .next()
            .unwrap();
        let field = |k: &str| -> f64 {
            g.split(&format!("{k}=\""))
                .nth(1)
                .unwrap()
                .split('"')
                .next()
                .unwrap()
                .parse()
                .unwrap()
        };
        let (x, y, w) = (field("x"), field("y"), field("width"));
        let t = g
            .split("data-sigil=\"waiting\" transform=\"translate(")
            .nth(1)
            .unwrap()
            .split(')')
            .next()
            .unwrap()
            .split_whitespace()
            .map(|v| v.parse::<f64>().unwrap())
            .collect::<Vec<f64>>();
        assert_eq!(t.len(), 2, "sigil translate malformed: {g}");
        assert!(
            (t[0] - (x + w - 17.0)).abs() < 0.05,
            "sigil x {} not at right edge {}/{}",
            t[0],
            x,
            w
        );
        assert!(
            (t[1] - (y + 6.0)).abs() < 0.05,
            "sigil y {} not at top edge {y}",
            t[1]
        );
    }
}
