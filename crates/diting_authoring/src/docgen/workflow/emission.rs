//! SVG emission for the workflow family.
//!
//! Kept out of the workflow compiler file: layout/routing semantics live in
//! `workflow.rs`; this module turns the already-measured scene into markup.

use super::super::grid::{
    open_svg, push_edge_label, push_edge_path, push_node_box, push_node_legend_swatch, NodeStyle,
    PlacedEdge, KIND_LEGEND_CATALOG,
};
use super::super::svgutil::esc;
use super::super::theme::variant_style_with;
use super::*;

fn workflow_variant_style(
    theme: &Theme,
    variant: &str,
) -> (&'static str, i32, Option<&'static str>, &'static str) {
    variant_style_with(theme, variant, 18, 14, true, theme.ink_soft)
}

pub(super) fn emit_svg(
    doc: &Canon,
    laid: &Laid,
    placed: &[PlacedEdge],
    view_box: [i32; 2],
    legend_rows: &[Vec<(i32, i32, usize)>],
    legend_y: i32,
    theme: &'static Theme,
) -> String {
    let mut s = open_svg(view_box, doc.title);

    // Lanes.
    for (i, lane) in doc.lanes.iter().enumerate() {
        let y = laid.lane_tops[i];
        let h = laid.lane_heights[i];
        let exception = lane.variant.as_deref() == Some("exception");
        let prefix = if exception {
            "EX".to_string()
        } else {
            format!("{:02}", i + 1)
        };
        s.push_str(&format!(
            "<rect data-lane-id=\"{}\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"10\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1\"/>",
            esc(&lane.id),
            tx(LANE_X),
            tx(y),
            tx(laid.lane_w),
            tx(h),
            theme.panel,
            if exception { theme.danger } else { theme.frame }
        ));
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" font-size=\"10\" font-weight=\"600\" fill=\"{}\">{} / {}</text>",
            tx(LANE_X + 140),
            tx(y + 220),
            if exception { theme.danger } else { theme.ink_soft },
            esc(&prefix),
            esc(&lane.label)
        ));
    }

    // Phases.
    for phase in &doc.phases {
        let (x, width) = phase_span(phase, &laid.col_xs);
        let accent = if phase.variant.as_deref() == Some("security") {
            theme.danger
        } else {
            theme.ink_soft
        };
        s.push_str(&format!(
            "<line x1=\"{}\" y1=\"35\" x2=\"{}\" y2=\"35\" stroke=\"{}\" stroke-width=\"1.1\"/>",
            tx(x),
            tx(x + width),
            theme.ink_muted
        ));
        s.push_str(&format!(
            "<rect x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"4\" fill=\"{}\"/>",
            tx(x),
            tx(PHASE_BAND_Y),
            tx(width),
            tx(PHASE_BAND_H),
            theme.panel_alt
        ));
        s.push_str(&format!(
            "<text x=\"{}\" y=\"39\" font-size=\"8\" font-weight=\"600\" fill=\"{}\" text-anchor=\"middle\">{}</text>",
            tx(x + width / 2),
            accent,
            esc(&phase.label)
        ));
    }

    // Groups.
    for group in &doc.groups {
        let security = group.variant.as_deref() == Some("security");
        let Rect {
            x: gx,
            y: fy,
            w: gw,
            h: gh,
        } = group_rect(doc, group, laid);
        s.push_str(&format!(
            "<rect data-group-id=\"{}\" x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\" rx=\"9\" fill=\"{}\" stroke=\"{}\" stroke-width=\"1\"/>",
            esc(&group.id),
            tx(gx),
            tx(fy),
            tx(gw),
            tx(gh),
            if security { theme.panel_danger } else { theme.panel_alt },
            if security { theme.danger } else { theme.guide }
        ));
        s.push_str(&format!(
            "<text x=\"{}\" y=\"{}\" font-size=\"7\" font-weight=\"600\" fill=\"{}\">{}</text>",
            tx(gx + GROUP_LABEL_X_INSET),
            tx(fy + GROUP_LABEL_BASELINE_OFFSET),
            if security {
                theme.danger
            } else {
                theme.ink_soft
            },
            esc(&group.label)
        ));
    }

    // Edge paths + arrowheads.
    for (i, edge) in doc.edges.iter().enumerate() {
        let (_, _, points, _) = &placed[i];
        let (stroke, stroke_w, dash, _) =
            workflow_variant_style(theme, edge.variant.as_deref().unwrap_or("default"));
        push_edge_path(&mut s, &edge.from, &edge.to, points, stroke, stroke_w, dash);
    }

    // Nodes.
    const STYLE: NodeStyle = NodeStyle {
        rx: 6,
        sigil_right: false,
        label_reserve: LABEL_RESERVE,
        label_y_off: 210,
        label_fonts: (LABEL_PREFERRED, LABEL_MIN),
        sub_y_off: 380,
        sub_fonts: (SUB_PREFERRED, SUB_MIN),
        tag_bottom_off: 120,
        tag_fonts: (TAG_PREFERRED, TAG_MIN),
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

    // Edge labels.
    for (i, edge) in doc.edges.iter().enumerate() {
        let Some(label) = &edge.label else { continue };
        let (_, _, points, lrect) = &placed[i];
        let Some(lr) = lrect else { continue };
        let at = label_point(points);
        let (_, _, _, label_fill) =
            workflow_variant_style(theme, edge.variant.as_deref().unwrap_or("default"));
        push_edge_label(
            &mut s,
            &edge.from,
            &edge.to,
            Rect {
                x: lr.x,
                y: lr.y,
                w: lr.w,
                h: 140,
            },
            Some((label, at, label_fill)),
            None,
            theme,
        );
    }

    // Legend.
    if legend_rows.iter().any(|r| !r.is_empty()) {
        for (row, entries) in legend_rows.iter().enumerate() {
            let baseline = legend_y - (legend_rows.len() as i32 - 1 - row as i32) * LEGEND_ROW_H;
            if row == 0 {
                s.push_str(&format!(
                    "<text x=\"{}\" y=\"{}\" font-size=\"7\" font-weight=\"600\" fill=\"{}\">Legend</text>",
                    tx(LEGEND_X),
                    tx(baseline),
                    theme.ink_soft
                ));
            }
            for &(x, _w, idx) in entries {
                let (kind, label) = KIND_LEGEND_CATALOG[idx];
                let swatch = theme.node(kind);
                push_node_legend_swatch(
                    &mut s,
                    x,
                    baseline,
                    swatch.fill,
                    swatch.stroke,
                    "",
                    label,
                    theme,
                );
            }
        }
    }
    s.push_str("</svg>");
    s
}
