//! Architecture family adapter: the deployment view over a row/col grid.
//!
//! Components are (row, col) cells on a lattice whose knobs (cols, cell
//! size, gaps) the author may tune; every coordinate is derived — the
//! zero-coordinate rule wins over the reference's free-placement escape
//! hatch, so authored `pos`/`size` are deliberately not part of the
//! contract. Boundaries are containment frames computed from `wraps`
//! member lists and painted behind everything; inter-boundary connections
//! cross them freely. Routing goes through the shared graph engine with
//! per-edge local corridors. The grid is fixed, so router feedback is
//! terminal — a diagnostic, never a loop — and an infeasible authored
//! preset walks the family's substitution ladder first (verified
//! substitutes only, every substitution disclosed).
//!
//! v1 divergences from the reference (kept deliberately): no boundary
//! label masking/push-up when a member sits under the label, no
//! title-composition convergence, no deployment-ownership nesting.

use std::collections::HashMap;

use super::graph::{Rect, RouteRepair};
use super::grid::{
    Bounds, GridEdgeSpec, GridRouteConfig, KIND_LEGEND_CATALOG, LABEL_MIN, LABEL_PREFERRED,
    NodeStyle, PlacedEdge, SUB_MIN, SUB_PREFERRED, audit_composition, cmp_edge_key, edge_name,
    grid_col_xs, index_by_id, open_svg, opt_label_width, push_edge_label_box, push_edge_path,
    push_node_box, push_node_legend_row, route_grid_edges,
};
use super::spec::{ArchBoundary, ArchComponent, ArchConnection, ArchLayout, ArchitectureSpec};
use super::svgutil::{esc, fitted_font};
use super::theme::{Theme, variant_style};
use super::tx;

// ---------------------------------------------------------------------------
// constants (archify px × 10)
// ---------------------------------------------------------------------------

const ORIGIN_X: i32 = 400;
const ORIGIN_Y: i32 = 800;
const DEFAULT_CELL_W: i32 = 1300;
const DEFAULT_CELL_H: i32 = 640;
const DEFAULT_GAP_X: i32 = 300;
const DEFAULT_GAP_Y: i32 = 400;
/// Boundary frame: 30px pad at the sides and below, 30px above (min 22px),
/// plus 20px of label room at the bottom.
const BOUNDARY_PAD: i32 = 300;
const BOUNDARY_TOP_PAD_MIN: i32 = 220;
const BOUNDARY_BOTTOM_EXTRA: i32 = 200;
/// Per-edge local corridors: 28px above the higher endpoint, 34px below the
/// deeper bottom, 36px outside each side.
const TOP_CLEAR: i32 = 280;
const BOTTOM_CLEAR: i32 = 340;
const SIDE_CLEAR: i32 = 360;
/// Connection label minimum width: 32px.
const LABEL_WIDTH_MIN: i32 = 320;
const CANVAS_MARGIN: i32 = 400;
const LEGEND_DROP: i32 = 440;

#[derive(Debug)]
pub struct RenderedArchitecture {
    pub svg: String,
    pub title: String,
    /// ViewBox in px.
    pub view_box: [i32; 2],
    pub components: usize,
    pub boundaries: usize,
    pub connections: usize,
    /// Route presets the engine substituted, in canonical connection order.
    pub repairs: Vec<RouteRepair>,
    /// Composition audit over the placed geometry (profile-independent).
    pub composition: super::checks::Composition,
}

/// The canonicalized document: components sort (row, col, id), connections
/// sort (id, from, to, label); boundaries keep document order for wrap
/// resolution and are re-sorted by computed frame in the layout.
struct Canon<'a> {
    title: &'a str,
    components: Vec<&'a ArchComponent>,
    boundaries: &'a [ArchBoundary],
    connections: Vec<&'a ArchConnection>,
    component_index: HashMap<&'a str, usize>,
}

fn canon<'a>(spec: &'a ArchitectureSpec) -> Canon<'a> {
    let mut components: Vec<&ArchComponent> = spec.components.iter().collect();
    components.sort_by(|a, b| {
        a.row
            .cmp(&b.row)
            .then(a.col.cmp(&b.col))
            .then(a.id.cmp(&b.id))
    });
    let mut connections: Vec<&ArchConnection> = spec.connections.iter().collect();
    connections.sort_by(|a, b| {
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
    });
    let component_index = index_by_id(&components, |c| c.id.as_str());
    Canon {
        title: spec.title.trim(),
        components,
        boundaries: &spec.boundaries,
        connections,
        component_index,
    }
}

/// Render a validated architecture spec. Infeasibility is terminal (the
/// grid is fixed): the connection names its dead end and the caller falls
/// the fence back to a code block.
pub fn render_architecture(
    spec: &ArchitectureSpec,
    theme: &'static Theme,
) -> Result<RenderedArchitecture, Vec<String>> {
    let doc = canon(spec);
    let laid = layout(&doc, &spec.layout);

    let cfg = GridRouteConfig {
        rects: &laid.rects,
        canvas: (laid.content_w, laid.content_h),
        node_index: &doc.component_index,
        col_xs: grid_col_xs(ORIGIN_X, laid.pitch_x),
        clears: (TOP_CLEAR, BOTTOM_CLEAR, SIDE_CLEAR),
        kind_word: "connection",
        preset_hint: "move its components to other cells, or loosen the route",
        infeasible_hint: "its components — spread them across cells, or shorten the label",
    };
    let (placed, repairs) = route_grid_edges(
        doc.connections.iter().map(|c| GridEdgeSpec {
            name: edge_name(c.id.as_deref(), &c.from, &c.to),
            from: &c.from,
            to: &c.to,
            from_side: c.from_side.as_deref(),
            to_side: c.to_side.as_deref(),
            route: c.route.as_deref(),
            label_w: opt_label_width(c.label.as_deref(), None, LABEL_WIDTH_MIN),
        }),
        &cfg,
        |idx| doc.components[idx].col.min(5),
    )?;

    let bounds = measured_bounds(&laid, &placed);
    if bounds.0 < 0 || bounds.1 < 0 {
        return Err(vec![
            "architecture geometry extends above or left of the viewBox origin — the grid origin \
             or a boundary pad underflowed"
                .to_string(),
        ]);
    }
    let view_box = [
        laid.content_w.max(bounds.2 + CANVAS_MARGIN),
        laid.content_h.max(bounds.3 + CANVAS_MARGIN),
    ];

    let legend: Vec<usize> = KIND_LEGEND_CATALOG
        .iter()
        .enumerate()
        .filter(|(_, (kind, _))| doc.components.iter().any(|c| c.kind == *kind))
        .map(|(i, _)| i)
        .collect();

    let svg = emit_svg(&doc, &laid, &placed, view_box, &legend, theme);

    // Composition audit: boundaries are the containers a connection may
    // cross perpendicularly but never borrow as a corridor. Readability
    // mirrors the emission's fitted-font call for the primary component
    // label (boundary captions are auxiliary, like the reference's context
    // text, and are deliberately outside the node-text floor).
    let frames: Vec<super::checks::AuditFrame> = laid
        .boundaries
        .iter()
        .map(|b| super::checks::AuditFrame {
            kind: "boundary",
            label: b.label.clone(),
            rect: b.rect,
            radius: 90,
        })
        .collect();
    let min_label_font = doc
        .components
        .iter()
        .zip(&laid.rects)
        .map(|(c, rect)| fitted_font(&c.label, rect.w - 160, LABEL_PREFERRED, LABEL_MIN))
        .min();
    let composition = audit_composition(
        doc.connections.iter().map(|c| {
            (
                edge_name(c.id.as_deref(), &c.from, &c.to),
                c.from.clone(),
                c.to.clone(),
            )
        }),
        &placed,
        &frames,
        min_label_font,
        view_box[0],
    );

    Ok(RenderedArchitecture {
        svg,
        title: doc.title.to_string(),
        view_box: [view_box[0] / 10, view_box[1] / 10],
        components: doc.components.len(),
        boundaries: doc.boundaries.len(),
        connections: doc.connections.len(),
        repairs,
        composition,
    })
}

// ---------------------------------------------------------------------------
// grid layout
// ---------------------------------------------------------------------------

struct LaidBoundary {
    rect: Rect,
    label: String,
    security: bool,
}

struct Laid {
    pitch_x: i32,
    rects: Vec<Rect>,
    boundaries: Vec<LaidBoundary>,
    content_w: i32,
    content_h: i32,
    legend_baseline: i32,
}

fn layout(doc: &Canon, spec_layout: &Option<ArchLayout>) -> Laid {
    // Authored knobs are px (×10 into tenths); the defaults above are already
    // tenths.
    let cell_w = spec_layout
        .as_ref()
        .and_then(|l| l.cell_w)
        .map_or(DEFAULT_CELL_W, |px| px * 10);
    let cell_h = spec_layout
        .as_ref()
        .and_then(|l| l.cell_h)
        .map_or(DEFAULT_CELL_H, |px| px * 10);
    let gap_x = spec_layout
        .as_ref()
        .and_then(|l| l.gap_x)
        .map_or(DEFAULT_GAP_X, |px| px * 10);
    let gap_y = spec_layout
        .as_ref()
        .and_then(|l| l.gap_y)
        .map_or(DEFAULT_GAP_Y, |px| px * 10);
    let pitch_x = cell_w + gap_x;
    let pitch_y = cell_h + gap_y;
    let rects: Vec<Rect> = doc
        .components
        .iter()
        .map(|c| Rect {
            x: ORIGIN_X + c.col as i32 * pitch_x,
            y: ORIGIN_Y + c.row as i32 * pitch_y,
            w: cell_w,
            h: cell_h,
        })
        .collect();

    // Boundary frames wrap their members, label room included.
    let mut boundaries: Vec<LaidBoundary> = Vec::new();
    for boundary in doc.boundaries {
        let mut b = Bounds::empty();
        for id in &boundary.wraps {
            if let Some(&idx) = doc.component_index.get(id.as_str()) {
                b.include_rect(&rects[idx]);
            }
        }
        if b.left == i32::MAX {
            continue; // validated away; skip defensively
        }
        let pad = boundary.pad.unwrap_or(BOUNDARY_PAD / 10) * 10;
        let top_pad = pad.max(BOUNDARY_TOP_PAD_MIN);
        boundaries.push(LaidBoundary {
            rect: Rect {
                x: b.left - pad,
                y: b.top - top_pad,
                w: b.right - b.left + 2 * pad,
                h: b.bottom - b.top + top_pad + BOUNDARY_BOTTOM_EXTRA,
            },
            label: boundary.label.trim().to_string(),
            security: boundary.kind == "security-group",
        });
    }
    boundaries.sort_by(|a, b| {
        a.rect
            .x
            .cmp(&b.rect.x)
            .then(a.rect.y.cmp(&b.rect.y))
            .then(a.label.cmp(&b.label))
    });

    // Provisional canvas from the lattice; the final viewBox is measured
    // after routing.
    let content_right = boundaries
        .iter()
        .map(|b| b.rect.right())
        .chain(rects.iter().map(Rect::right))
        .max()
        .unwrap_or(ORIGIN_X + cell_w);
    let content_bottom = boundaries
        .iter()
        .map(|b| b.rect.bottom())
        .chain(rects.iter().map(Rect::bottom))
        .max()
        .unwrap_or(ORIGIN_Y + cell_h);
    let legend_baseline = content_bottom + LEGEND_DROP;
    Laid {
        pitch_x,
        rects,
        boundaries,
        content_w: content_right + CANVAS_MARGIN,
        content_h: legend_baseline + LEGEND_DROP,
        legend_baseline,
    }
}

/// (left, top, right, bottom) over components, boundaries, and placed
/// routes/labels.
fn measured_bounds(laid: &Laid, placed: &[PlacedEdge]) -> (i32, i32, i32, i32) {
    let mut b = Bounds::empty();
    b.include_rects(&laid.rects);
    for boundary in &laid.boundaries {
        b.include_rect(&boundary.rect);
    }
    b.include_placed(placed);
    if b.left == i32::MAX {
        (ORIGIN_X, ORIGIN_Y, ORIGIN_X, ORIGIN_Y)
    } else {
        b.tuple()
    }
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

    // Boundary frames (behind everything: connections cross them freely).
    for boundary in &laid.boundaries {
        let (fill, stroke) = if boundary.security {
            (theme.panel_danger, theme.danger)
        } else {
            (theme.panel, theme.guide)
        };
        let dash_attr = if boundary.security {
            ""
        } else {
            " stroke-dasharray=\"6 4\""
        };
        s.push_str(&format!(
            "<rect data-boundary-label=\"{}\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"9\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1\"{}/>",
            esc(&boundary.label),
            tx(boundary.rect.x),
            tx(boundary.rect.y),
            tx(boundary.rect.w),
            tx(boundary.rect.h),
            fill,
            stroke,
            dash_attr
        ));
    }

    // Connection paths + arrowheads.
    for (i, connection) in doc.connections.iter().enumerate() {
        let (_, _, points, _) = &placed[i];
        let (stroke, stroke_w, dash, _) =
            variant_style(theme, connection.variant.as_deref().unwrap_or("default"));
        push_edge_path(
            &mut s,
            &connection.from,
            &connection.to,
            points,
            stroke,
            stroke_w,
            dash,
        );
    }

    // Components.
    const STYLE: NodeStyle = NodeStyle {
        rx: 6,
        sigil_right: false,
        label_reserve: 160,
        label_y_off: 340,
        label_fonts: (LABEL_PREFERRED, LABEL_MIN),
        sub_y_off: 450,
        sub_fonts: (SUB_PREFERRED, SUB_MIN),
        tag_bottom_off: 100,
        tag_fonts: (SUB_PREFERRED, SUB_MIN),
    };
    for (i, component) in doc.components.iter().enumerate() {
        let colors = theme.node(&component.kind);
        push_node_box(
            &mut s,
            &STYLE,
            &component.id,
            &component.kind,
            &laid.rects[i],
            colors.fill,
            colors.stroke,
            "",
            None,
            &component.label,
            component.sublabel.as_deref(),
            component.tag.as_deref(),
            colors.text,
            theme,
        );
    }

    // Connection labels (on top: white mask + label).
    for (i, connection) in doc.connections.iter().enumerate() {
        let Some(w) = opt_label_width(connection.label.as_deref(), None, LABEL_WIDTH_MIN) else {
            continue;
        };
        let (_, _, _, label_fill) =
            variant_style(theme, connection.variant.as_deref().unwrap_or("default"));
        push_edge_label_box(
            &mut s,
            &connection.from,
            &connection.to,
            &placed[i].2,
            w,
            connection.label.as_deref(),
            None,
            label_fill,
            theme,
        );
    }

    // Boundary labels last, so lines never strike them out.
    for boundary in &laid.boundaries {
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" font-size=\"7\" font-weight=\"600\" fill=\"{}\">{}</text>",
            tx(boundary.rect.x + 100),
            tx(boundary.rect.y + 160),
            if boundary.security {
                theme.danger
            } else {
                theme.ink_soft
            },
            esc(&boundary.label)
        ));
    }

    // Legend: component kinds present, as node swatches.
    push_node_legend_row(
        &mut s,
        laid.legend_baseline,
        legend.iter().map(|&idx| {
            let (kind, label) = KIND_LEGEND_CATALOG[idx];
            let swatch = theme.node(kind);
            (swatch.fill, swatch.stroke, "", label)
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
        "title": "Deployment",
        "components": [
            {"id": "web", "type": "frontend", "label": "Web", "row": 0, "col": 0},
            {"id": "cdn", "type": "cloud", "label": "CDN", "row": 0, "col": 1},
            {"id": "db", "type": "database", "label": "DB", "row": 0, "col": 2},
            {"id": "api", "type": "backend", "label": "API", "row": 1, "col": 2}
        ],
        "boundaries": [
            {"kind": "security-group", "label": "Edge", "wraps": ["web"]},
            {"kind": "region", "label": "VPC", "wraps": ["api", "db"]}
        ],
        "connections": [
            {"from": "web", "to": "cdn", "route": "orthogonal-h"},
            {"from": "web", "to": "api", "label": "https"},
            {"from": "cdn", "to": "api", "label": "cache miss"},
            {"from": "api", "to": "db", "label": "sql", "variant": "dashed"}
        ]
    }"#;

    fn spec() -> ArchitectureSpec {
        let s: ArchitectureSpec = serde_json::from_str(SPEC_JSON).unwrap();
        assert!(super::super::spec::validate_architecture(&s).is_empty());
        s
    }

    #[test]
    fn deployment_grid_renders_deterministically() {
        let a = render_architecture(&spec(), &LIGHT).unwrap();
        let b = render_architecture(&spec(), &LIGHT).unwrap();
        assert_eq!(a.svg, b.svg, "same input, same bytes");
        assert_eq!((a.components, a.boundaries, a.connections), (4, 2, 4));
        assert!(a.repairs.is_empty(), "{:?}", a.repairs);
        // Boundaries paint behind, carry their label, and the security one
        // is solid red while the region is dashed.
        assert!(a.svg.contains("data-boundary-label=\"VPC\""));
        assert!(a.svg.contains("data-boundary-label=\"Edge\""));
        assert!(a.svg.contains("stroke-dasharray=\"6 4\""));
        assert!(a.svg.contains("data-node-id=\"web\""));
        assert!(a.svg.contains("data-from=\"web\" data-to=\"api\""));
        // VPC right edge 520px + 40px margin → 560px wide; content bottom
        // 268px + legend 44+44 → 356px tall.
        assert_eq!(a.view_box, [560, 356], "{:?}", a.view_box);
        // Legend lists the four kinds present, not the whole catalog.
        assert!(a.svg.contains(">Frontend<"));
        assert!(a.svg.contains(">Backend<"));
        assert!(a.svg.contains(">Database<"));
        assert!(a.svg.contains(">Cloud<"));
        assert!(!a.svg.contains(">Message bus<"));
    }

    #[test]
    fn shuffled_collections_render_identical_bytes() {
        let shuffled: ArchitectureSpec = serde_json::from_str(
            r#"{
                "title": "Deployment",
                "components": [
                    {"id": "api", "type": "backend", "label": "API", "row": 1, "col": 2},
                    {"id": "db", "type": "database", "label": "DB", "row": 0, "col": 2},
                    {"id": "cdn", "type": "cloud", "label": "CDN", "row": 0, "col": 1},
                    {"id": "web", "type": "frontend", "label": "Web", "row": 0, "col": 0}
                ],
                "boundaries": [
                    {"kind": "region", "label": "VPC", "wraps": ["api", "db"]},
                    {"kind": "security-group", "label": "Edge", "wraps": ["web"]}
                ],
                "connections": [
                    {"from": "api", "to": "db", "label": "sql", "variant": "dashed"},
                    {"from": "cdn", "to": "api", "label": "cache miss"},
                    {"from": "web", "to": "api", "label": "https"},
                    {"from": "web", "to": "cdn", "route": "orthogonal-h"}
                ]
            }"#,
        )
        .unwrap();
        assert!(super::super::spec::validate_architecture(&shuffled).is_empty());
        assert_eq!(
            render_architecture(&spec(), &LIGHT).unwrap().svg,
            render_architecture(&shuffled, &LIGHT).unwrap().svg
        );
    }

    #[test]
    fn orthogonal_h_honors_the_single_bend() {
        // web → cdn are row neighbors: the orthogonal-h preset collapses to
        // one straight horizontal segment (no intermediate bend points).
        let rendered = render_architecture(&spec(), &LIGHT).unwrap();
        let path = rendered
            .svg
            .split("data-from=\"web\" data-to=\"cdn\"")
            .nth(1)
            .unwrap()
            .split("/>")
            .next()
            .unwrap();
        assert!(
            path.contains("M 170 112 L 200 112"),
            "orthogonal-h shape missing: {path}"
        );
        assert!(rendered.repairs.is_empty());
    }
}
