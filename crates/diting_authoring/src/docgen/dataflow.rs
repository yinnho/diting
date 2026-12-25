//! Dataflow family adapter: the stage pipeline over a fixed (stage, row)
//! lattice.
//!
//! Stages (2..=5) are vertical composition frames at a fixed pitch; nodes
//! are (stage, row) cells with yOffset as the one stacking escape hatch;
//! flows connect them. Layout arithmetic is archify's dataflow renderer
//! (MIT) recast in integer tenths; routing goes through the shared graph
//! engine with per-edge local corridors. A fixed grid has no gap to widen,
//! so router feedback is terminal here — a diagnostic, never a loop — and
//! an infeasible authored preset walks the family's substitution ladder
//! first (verified substitutes only, every substitution disclosed).
//!
//! v1 divergences from the reference (kept deliberately): no authored node
//! sizes, no authored meta.viewBox (the canvas is measured), no port
//! fan-out spreading, and flow labels fit by width formula instead of
//! width-overflow diagnostics.

use std::collections::HashMap;

use super::graph::{PX, Rect, RouteRepair};
use super::grid::{
    Bounds, GridEdgeSpec, GridRouteConfig, LABEL_MIN, LABEL_PREFERRED, LEGEND_ITEM_GAP,
    LEGEND_SWATCH_TEXT_GAP, LEGEND_UNITS, LEGEND_X, NodeStyle, PlacedEdge, SUB_MIN, SUB_PREFERRED,
    audit_composition, cmp_edge_key, edge_name, grid_col_xs, index_by_id, open_svg,
    push_edge_label_box, push_edge_path, push_node_box, required_label_width, route_grid_edges,
};
use super::spec::{DataflowFlow, DataflowNode, DataflowSpec, text_units};
use super::svgutil::{esc, fitted_font};
use super::theme::{Theme, variant_style};
use super::tx;

// ---------------------------------------------------------------------------
// constants (archify px × 10)
// ---------------------------------------------------------------------------

/// Frame top; stage titles ride at y=68 inside it.
const STAGE_Y: i32 = 460;
const STAGE_TITLE_Y: i32 = 680;
/// Frames span stageX ± 84px, rounded 10px.
const STAGE_FRAME_PAD: i32 = 840;
const STAGE_FRAME_RX: i32 = 100;
const LEFT_X: i32 = 1000;
const COL_GAP: i32 = 2150;
const NODE_W: i32 = 1120;
const NODE_H: i32 = 580;
const ROW_YS: [i32; 5] = [1280, 2420, 3560, 4700, 5840];
/// Frame bottom = deepest node bottom + 40px; the legend rides 26px lower.
const FRAME_BOTTOM_PAD: i32 = 400;
const LEGEND_DROP: i32 = 260;
const LEGEND_BASELINE_PAD: i32 = 200;
const CANVAS_MARGIN: i32 = 160;
/// Per-edge local corridors — the reference's channel arithmetic: 24px above
/// the higher endpoint, 26px below the deeper bottom, 20px outside each side.
const TOP_CLEAR: i32 = 240;
const BOTTOM_CLEAR: i32 = 260;
const SIDE_CLEAR: i32 = 200;
/// Flow label minimum width: 34px.
const LABEL_WIDTH_MIN: i32 = 340;
/// Legend: 20px line swatch.
const LEGEND_LINE_SWATCH_W: i32 = 200;

/// Legend catalog: flow variants present, in variant order.
const LEGEND_CATALOG: [(&str, &str); 4] = [
    ("default", "Default"),
    ("emphasis", "Emphasis"),
    ("security", "Security"),
    ("dashed", "Dashed"),
];

#[derive(Debug)]
pub struct RenderedDataflow {
    pub svg: String,
    pub title: String,
    /// ViewBox in px.
    pub view_box: [i32; 2],
    pub stages: usize,
    pub nodes: usize,
    pub flows: usize,
    /// Route presets the engine substituted, in canonical flow order.
    pub repairs: Vec<RouteRepair>,
    /// Composition audit over the placed geometry (profile-independent).
    pub composition: super::checks::Composition,
}

/// The canonicalized document: nodes sort (stage, row, yOffset, id), flows
/// sort (id, from, to, label); stages keep document order — array index IS
/// the stage number.
struct Canon<'a> {
    title: &'a str,
    stages: &'a [super::spec::DataflowStage],
    nodes: Vec<&'a DataflowNode>,
    flows: Vec<&'a DataflowFlow>,
    node_index: HashMap<&'a str, usize>,
}

fn canon<'a>(spec: &'a DataflowSpec) -> Canon<'a> {
    let mut nodes: Vec<&DataflowNode> = spec.nodes.iter().collect();
    nodes.sort_by(|a, b| {
        a.stage
            .cmp(&b.stage)
            .then(a.row.cmp(&b.row))
            .then(a.y_offset.unwrap_or(0).cmp(&b.y_offset.unwrap_or(0)))
            .then(a.id.cmp(&b.id))
    });
    let mut flows: Vec<&DataflowFlow> = spec.flows.iter().collect();
    flows.sort_by(|a, b| {
        cmp_edge_key(
            a.id.as_deref(),
            &a.from,
            &a.to,
            Some(a.label.as_str()),
            b.id.as_deref(),
            &b.from,
            &b.to,
            Some(b.label.as_str()),
        )
    });
    let node_index = index_by_id(&nodes, |n| n.id.as_str());
    Canon {
        title: spec.title.trim(),
        stages: &spec.stages,
        nodes,
        flows,
        node_index,
    }
}

/// Render a validated dataflow spec. Infeasibility is terminal (no feedback
/// loop on a fixed grid): the flow names its dead end and the caller falls
/// the fence back to a code block.
pub fn render_dataflow(
    spec: &DataflowSpec,
    theme: &'static Theme,
) -> Result<RenderedDataflow, Vec<String>> {
    let doc = canon(spec);
    let laid = layout(&doc);

    let cfg = GridRouteConfig {
        rects: &laid.rects,
        canvas: (laid.content_w, laid.content_h),
        node_index: &doc.node_index,
        col_xs: grid_col_xs(LEFT_X, COL_GAP),
        clears: (TOP_CLEAR, BOTTOM_CLEAR, SIDE_CLEAR),
        kind_word: "flow",
        preset_hint: "spread its endpoints across stages or rows, or loosen the route",
        infeasible_hint: "its endpoints — spread them across stages or rows, or shorten the label",
    };
    let (placed, repairs) = route_grid_edges(
        doc.flows.iter().map(|f| GridEdgeSpec {
            name: edge_name(f.id.as_deref(), &f.from, &f.to),
            from: &f.from,
            to: &f.to,
            from_side: f.from_side.as_deref(),
            to_side: f.to_side.as_deref(),
            route: f.route.as_deref(),
            label_w: Some(required_label_width(
                &f.label,
                f.classification.as_deref(),
                LABEL_WIDTH_MIN,
            )),
        }),
        &cfg,
        |idx| doc.nodes[idx].stage,
    )?;

    let bounds = measured_bounds(&laid, &placed);
    if bounds.0 < 0 || bounds.1 < 0 {
        return Err(vec![
            "dataflow geometry extends above or left of the viewBox origin — pull the yOffset \
             stack back toward its row"
                .to_string(),
        ]);
    }
    let view_box = [
        laid.content_w.max(bounds.2 + CANVAS_MARGIN),
        laid.content_h.max(bounds.3 + CANVAS_MARGIN),
    ];

    let legend: Vec<usize> = LEGEND_CATALOG
        .iter()
        .enumerate()
        .filter(|(_, (variant, _))| {
            doc.flows
                .iter()
                .any(|f| f.variant.as_deref().unwrap_or("default") == *variant)
        })
        .map(|(i, _)| i)
        .collect();

    let svg = emit_svg(&doc, &laid, &placed, view_box, &legend, theme);

    // Composition audit: stage frames are the containers a flow may cross
    // perpendicularly but never borrow as a corridor. Readability mirrors
    // the emission's fitted-font call for the primary node label.
    let frames: Vec<super::checks::AuditFrame> = (0..doc.stages.len())
        .map(|i| super::checks::AuditFrame {
            kind: "stage",
            label: doc.stages[i].label.clone(),
            rect: stage_frame(i, &laid),
            radius: STAGE_FRAME_RX,
        })
        .collect();
    let min_label_font = doc
        .nodes
        .iter()
        .map(|n| fitted_font(&n.label, NODE_W - 160, LABEL_PREFERRED, LABEL_MIN))
        .min();
    let composition = audit_composition(
        doc.flows.iter().map(|f| {
            (
                edge_name(f.id.as_deref(), &f.from, &f.to),
                f.from.clone(),
                f.to.clone(),
            )
        }),
        &placed,
        &frames,
        min_label_font,
        view_box[0],
    );

    Ok(RenderedDataflow {
        svg,
        title: doc.title.to_string(),
        view_box: [view_box[0] / 10, view_box[1] / 10],
        stages: doc.stages.len(),
        nodes: doc.nodes.len(),
        flows: doc.flows.len(),
        repairs,
        composition,
    })
}

// ---------------------------------------------------------------------------
// fixed-grid layout
// ---------------------------------------------------------------------------

fn stage_x(i: usize) -> i32 {
    LEFT_X + i as i32 * COL_GAP
}

/// A stage's frame rect, centered on the stage's column lattice. Shared by
/// emission and the composition audit so the two cannot drift.
fn stage_frame(i: usize, laid: &Laid) -> Rect {
    Rect {
        x: stage_x(i) - STAGE_FRAME_PAD,
        y: STAGE_Y,
        w: STAGE_FRAME_PAD * 2,
        h: laid.frame_bottom - STAGE_Y,
    }
}

struct Laid {
    rects: Vec<Rect>,
    content_w: i32,
    content_h: i32,
    frame_bottom: i32,
    legend_baseline: i32,
}

fn layout(doc: &Canon) -> Laid {
    let rects: Vec<Rect> = doc
        .nodes
        .iter()
        .map(|n| Rect {
            x: stage_x(n.stage as usize) - NODE_W / 2,
            y: ROW_YS[n.row as usize] + n.y_offset.unwrap_or(0) * PX,
            w: NODE_W,
            h: NODE_H,
        })
        .collect();
    let last_stage = doc.stages.len().saturating_sub(1);
    let content_w = stage_x(last_stage) + STAGE_FRAME_PAD + CANVAS_MARGIN;
    let deepest = rects
        .iter()
        .map(|r| r.bottom())
        .max()
        .unwrap_or(STAGE_Y + 4000);
    let frame_bottom = deepest + FRAME_BOTTOM_PAD;
    let legend_baseline = frame_bottom + LEGEND_DROP;
    let content_h = legend_baseline + LEGEND_BASELINE_PAD;
    Laid {
        rects,
        content_w,
        content_h,
        frame_bottom,
        legend_baseline,
    }
}

/// (left, top, right, bottom) over every drawn thing.
fn measured_bounds(laid: &Laid, placed: &[PlacedEdge]) -> (i32, i32, i32, i32) {
    // The frames are drawn content: seed with their edges, not the canvas
    // floor (the viewBox add of CANVAS_MARGIN would double-count it).
    let mut b = Bounds::seeded(
        LEFT_X - STAGE_FRAME_PAD,
        STAGE_Y,
        laid.content_w - CANVAS_MARGIN,
        laid.frame_bottom,
    );
    b.include_rects(&laid.rects);
    b.include_placed(placed);
    b.tuple()
}

// ---------------------------------------------------------------------------
// SVG emission
// ---------------------------------------------------------------------------

fn emit_svg(
    doc: &Canon,
    laid: &Laid,
    placed: &[PlacedEdge],
    view_box: [i32; 2],
    legend: &[usize],
    theme: &'static Theme,
) -> String {
    let mut s = open_svg(view_box, doc.title);

    // Stage frames + titles (behind everything: frames contain their nodes,
    // so flows paint over the frame, never around it).
    for (i, stage) in doc.stages.iter().enumerate() {
        let Rect { x, y, w, h } = stage_frame(i, laid);
        s.push_str(&format!(
            "<rect data-stage=\"{i}\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"{}\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1\"/>",
            tx(x),
            tx(y),
            tx(w),
            tx(h),
            tx(STAGE_FRAME_RX),
            theme.panel,
            theme.frame
        ));
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" font-size=\"9\" font-weight=\"600\" fill=\"{}\" text-anchor=\"middle\">{:02} / {}</text>",
            tx(x + STAGE_FRAME_PAD),
            tx(STAGE_TITLE_Y),
            theme.ink_soft,
            i + 1,
            esc(stage.label.trim())
        ));
    }

    // Flow paths + arrowheads.
    for (i, flow) in doc.flows.iter().enumerate() {
        let (_, _, points, _) = &placed[i];
        let (stroke, stroke_w, dash, _) =
            variant_style(theme, flow.variant.as_deref().unwrap_or("default"));
        push_edge_path(&mut s, &flow.from, &flow.to, points, stroke, stroke_w, dash);
    }

    // Nodes.
    const STYLE: NodeStyle = NodeStyle {
        rx: 6,
        sigil_right: false,
        label_reserve: 160,
        label_y_off: 210,
        label_fonts: (LABEL_PREFERRED, LABEL_MIN),
        sub_y_off: 370,
        sub_fonts: (SUB_PREFERRED, SUB_MIN),
        tag_bottom_off: 110,
        tag_fonts: (SUB_PREFERRED, SUB_MIN),
    };
    for (i, node) in doc.nodes.iter().enumerate() {
        let colors = theme.node(&node.kind);
        push_node_box(
            &mut s,
            &STYLE,
            &node.id,
            &node.kind,
            &laid.rects[i],
            colors.fill,
            colors.stroke,
            "",
            None,
            &node.label,
            node.sublabel.as_deref(),
            node.tag.as_deref(),
            colors.text,
            theme,
        );
    }

    // Flow labels (on top: white mask + label, classification beneath).
    for (i, flow) in doc.flows.iter().enumerate() {
        let w = required_label_width(&flow.label, flow.classification.as_deref(), LABEL_WIDTH_MIN);
        let (_, _, _, label_fill) =
            variant_style(theme, flow.variant.as_deref().unwrap_or("default"));
        push_edge_label_box(
            &mut s,
            &flow.from,
            &flow.to,
            &placed[i].2,
            w,
            Some(&flow.label),
            flow.classification.as_deref(),
            label_fill,
            theme,
        );
    }

    // Legend: flow variants present, as line swatches.
    if !legend.is_empty() {
        let mut x = LEGEND_X;
        for &idx in legend {
            let (variant, label) = LEGEND_CATALOG[idx];
            let (stroke, width, dash, _) = variant_style(theme, variant);
            let dash_attr = dash.map_or(String::new(), |d| format!(" stroke-dasharray=\"{d}\""));
            s.push_str(&format!(
                "<line x1=\"{}\" y1=\"{}\" x2=\"{}\" y2=\"{}\" stroke=\"{}\" stroke-width=\"{}\"{}/><text x=\"{}\" y=\"{}\" font-size=\"7\" fill=\"{}\">{}</text>",
                tx(x),
                tx(laid.legend_baseline - 30),
                tx(x + LEGEND_LINE_SWATCH_W),
                tx(laid.legend_baseline - 30),
                stroke,
                tx(width),
                dash_attr,
                tx(x + LEGEND_LINE_SWATCH_W + LEGEND_SWATCH_TEXT_GAP),
                tx(laid.legend_baseline),
                theme.ink_soft,
                esc(label)
            ));
            x += LEGEND_LINE_SWATCH_W
                + LEGEND_SWATCH_TEXT_GAP
                + text_units(label) as i32 * LEGEND_UNITS
                + LEGEND_ITEM_GAP;
        }
    }
    s.push_str("</svg>");
    s
}

#[cfg(test)]
mod tests {
    use super::super::theme::LIGHT;
    use super::*;

    const SPEC_JSON: &str = r#"{
        "title": "Pipeline",
        "stages": [
            {"label": "Ingest"},
            {"label": "Process"},
            {"label": "Serve"}
        ],
        "nodes": [
            {"id": "edge", "type": "frontend", "label": "Edge", "stage": 0, "row": 0},
            {"id": "queue", "type": "messagebus", "label": "Queue", "stage": 1, "row": 1, "tag": "Kafka"},
            {"id": "worker", "type": "backend", "label": "Worker", "stage": 1, "row": 3},
            {"id": "cache", "type": "database", "label": "Cache", "stage": 2, "row": 2, "sublabel": "redis"}
        ],
        "flows": [
            {"from": "edge", "to": "queue", "label": "events"},
            {"from": "queue", "to": "worker", "label": "consume", "variant": "dashed"},
            {"from": "worker", "to": "cache", "label": "get/set", "variant": "emphasis"}
        ]
    }"#;

    fn spec() -> DataflowSpec {
        let s: DataflowSpec = serde_json::from_str(SPEC_JSON).unwrap();
        assert!(super::super::spec::validate_dataflow(&s).is_empty());
        s
    }

    #[test]
    fn stage_pipeline_renders_deterministically() {
        let a = render_dataflow(&spec(), &LIGHT).unwrap();
        let b = render_dataflow(&spec(), &LIGHT).unwrap();
        assert_eq!(a.svg, b.svg, "same input, same bytes");
        assert_eq!((a.stages, a.nodes, a.flows), (3, 4, 3));
        assert!(a.repairs.is_empty(), "{:?}", a.repairs);
        assert!(a.svg.contains("data-stage=\"0\""));
        assert!(a.svg.contains("01 / Ingest"));
        assert!(a.svg.contains("data-node-id=\"queue\""));
        assert!(a.svg.contains("data-from=\"edge\" data-to=\"queue\""));
        assert!(a.svg.contains("stroke-dasharray=\"6 4\""));
        // 3 stages → 100 + 2*215 + 84 + 16 = 630px wide; rows to 3 → 470 +
        // 58 + 40 + 26 + 20 = 614px tall.
        assert_eq!(a.view_box, [630, 614], "{:?}", a.view_box);
        // Legend lists the variants present (default implied, dashed,
        // emphasis) but not security.
        assert!(a.svg.contains(">Dashed<"));
        assert!(a.svg.contains(">Emphasis<"));
        assert!(!a.svg.contains(">Security<"));
    }

    #[test]
    fn shuffled_collections_render_identical_bytes() {
        let shuffled: DataflowSpec = serde_json::from_str(
            r#"{
                "title": "Pipeline",
                "stages": [
                    {"label": "Ingest"},
                    {"label": "Process"},
                    {"label": "Serve"}
                ],
                "nodes": [
                    {"id": "cache", "type": "database", "label": "Cache", "stage": 2, "row": 2, "sublabel": "redis"},
                    {"id": "worker", "type": "backend", "label": "Worker", "stage": 1, "row": 3},
                    {"id": "queue", "type": "messagebus", "label": "Queue", "stage": 1, "row": 1, "tag": "Kafka"},
                    {"id": "edge", "type": "frontend", "label": "Edge", "stage": 0, "row": 0}
                ],
                "flows": [
                    {"from": "worker", "to": "cache", "label": "get/set", "variant": "emphasis"},
                    {"from": "edge", "to": "queue", "label": "events"},
                    {"from": "queue", "to": "worker", "label": "consume", "variant": "dashed"}
                ]
            }"#,
        )
        .unwrap();
        assert!(super::super::spec::validate_dataflow(&shuffled).is_empty());
        assert_eq!(
            render_dataflow(&spec(), &LIGHT).unwrap().svg,
            render_dataflow(&shuffled, &LIGHT).unwrap().svg
        );
    }

    #[test]
    fn stacked_cell_vertical_channel_is_repaired_and_disclosed() {
        // Two nodes sharing stage 0 row 2, stacked 66px apart (the minimum
        // legal clearance): every vertical-channel shape degenerates to an
        // 8px straight run or a U-turn, so the ladder walks to auto — the
        // sideways dogleg around the stack.
        let s: DataflowSpec = serde_json::from_str(
            r#"{
                "title": "Stack",
                "stages": [{"label": "One"}, {"label": "Two"}],
                "nodes": [
                    {"id": "a", "type": "backend", "label": "A", "stage": 0, "row": 2},
                    {"id": "b", "type": "backend", "label": "B", "stage": 0, "row": 2, "yOffset": 66}
                ],
                "flows": [
                    {"from": "a", "to": "b", "label": "fan out", "route": "vertical-channel"}
                ]
            }"#,
        )
        .unwrap();
        assert!(super::super::spec::validate_dataflow(&s).is_empty());
        let rendered = render_dataflow(&s, &LIGHT).unwrap();
        assert_eq!(rendered.repairs.len(), 1, "{:?}", rendered.repairs);
        assert_eq!(rendered.repairs[0].edge, "a->b");
        assert_eq!(rendered.repairs[0].requested, "vertical-channel");
        assert_eq!(rendered.repairs[0].substituted, "auto");
        // The substitute really is a dogleg, not the degenerate straight.
        let path = rendered
            .svg
            .split("data-from=\"a\" data-to=\"b\"")
            .nth(1)
            .unwrap()
            .split("/>")
            .next()
            .unwrap();
        assert!(path.matches('L').count() >= 2, "route too straight: {path}");
    }

    #[test]
    fn top_channel_blocked_by_a_raised_node_substitutes_bottom_channel() {
        // A middle node pulled up 80px sits in the top channel's path, so
        // the run below the stack takes over — disclosed.
        let s: DataflowSpec = serde_json::from_str(
            r#"{
                "title": "Wide",
                "stages": [{"label": "One"}, {"label": "Two"}, {"label": "Three"}],
                "nodes": [
                    {"id": "a", "type": "backend", "label": "A", "stage": 0, "row": 2},
                    {"id": "m", "type": "database", "label": "M", "stage": 1, "row": 2, "yOffset": -80},
                    {"id": "b", "type": "backend", "label": "B", "stage": 2, "row": 2}
                ],
                "flows": [
                    {"from": "a", "to": "b", "label": "wide", "route": "top-channel"}
                ]
            }"#,
        )
        .unwrap();
        assert!(super::super::spec::validate_dataflow(&s).is_empty());
        let rendered = render_dataflow(&s, &LIGHT).unwrap();
        assert_eq!(rendered.repairs.len(), 1, "{:?}", rendered.repairs);
        assert_eq!(rendered.repairs[0].requested, "top-channel");
        assert_eq!(rendered.repairs[0].substituted, "bottom-channel");
        // The bottom run rides 26px under the row-2 bottoms (414px).
        let path = rendered
            .svg
            .split("data-from=\"a\" data-to=\"b\"")
            .nth(1)
            .unwrap()
            .split("/>")
            .next()
            .unwrap();
        assert!(
            path.contains("L 100 440 L 530 440"),
            "bottom channel run missing: {path}"
        );
    }
}
