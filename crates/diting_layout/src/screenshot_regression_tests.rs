//! Layout & paint regression tests migrated from the retired
//! `diting-browser/src/screenshot.rs` offline re-parse pipeline so every
//! table, opacity, rotated-inline-background, and range-slider invariant stays
//! locked directly against `diting_layout`.

use crate::{
    Rect, compute_styles, diting_fonts, layout_dom, layout_dom_with_paint, paint,
    without_classic_scrollbars,
};

fn html_rects(
    html: &str,
    selector: &str,
    selector_all: bool,
    vw: f32,
    vh: f32,
    extra_css: Option<&str>,
) -> Result<Vec<Rect>, String> {
    let tree = diting_dom::tree_sink::parse_html(html);
    let mut css = String::new();
    if let Ok(style_els) = tree.query_selector_all("style") {
        for el in style_els {
            css.push_str(&tree.text_content(el));
            css.push('\n');
        }
    }
    if let Some(extra) = extra_css {
        css.push_str(extra);
    }
    let rules = diting_css::parse_stylesheet_for(&css, (vw, vh), diting_css::CssMediaType::Screen);
    let styles = compute_styles(&tree, &rules, (vw, vh));
    let matched = tree
        .query_selector_all(selector)
        .map_err(|e| format!("invalid selector {selector:?}: {e}"))?;
    let ids: Vec<_> = if selector_all {
        matched
    } else {
        matched.into_iter().take(1).collect()
    };
    let rects = layout_dom(&tree, &styles, &diting_fonts::font_book(), vw, vh);
    Ok(ids.iter().filter_map(|id| rects.get(id).copied()).collect())
}

fn render_rgba(html: &str, w: usize, h: usize) -> Vec<u8> {
    let tree = diting_dom::tree_sink::parse_html(html);
    let mut css = String::new();
    if let Ok(style_els) = tree.query_selector_all("style") {
        for el in style_els {
            css.push_str(&tree.text_content(el));
            css.push('\n');
        }
    }
    let rules = diting_css::parse_stylesheet_for(
        &css,
        (w as f32, h as f32),
        diting_css::CssMediaType::Screen,
    );
    let styles = compute_styles(&tree, &rules, (w as f32, h as f32));
    let fonts = diting_fonts::font_book();
    let (_rects, items) = without_classic_scrollbars(|| {
        layout_dom_with_paint(&tree, &styles, &fonts, w as f32, h as f32)
    });
    let mut canvas = paint::Canvas::new_filled(w, h, [255, 255, 255, 255]);
    paint::execute(&items, &fonts, &mut canvas);
    canvas.data
}

fn count_color(rgba: &[u8], pred: impl Fn((u8, u8, u8)) -> bool) -> usize {
    rgba.as_chunks::<4>()
        .0
        .iter()
        .filter(|px| pred((px[0], px[1], px[2])))
        .count()
}

#[test]
fn diting_element_rects_from_html() {
    let html = r##"<html><head><style>
        #target { position: absolute; left: 100px; top: 150px; width: 60px; height: 40px; }
        .it { position: absolute; width: 30px; height: 30px; }
    </style></head><body style="margin:0">
        <div id="target"></div>
        <div class="it" id="a" style="left:10px;top:20px"></div>
        <div class="it" id="b" style="left:50px;top:60px"></div>
    </body></html>"##;

    let one = html_rects(html, "#target", false, 800.0, 600.0, None).expect("rects");
    assert_eq!(one.len(), 1);
    assert!((one[0].x - 100.0).abs() <= 1.0 && (one[0].y - 150.0).abs() <= 1.0);
    assert!((one[0].width - 60.0).abs() <= 1.0 && (one[0].height - 40.0).abs() <= 1.0);

    let all = html_rects(html, ".it", true, 800.0, 600.0, None).expect("all");
    assert_eq!(all.len(), 2);
    assert!((all[0].x - 10.0).abs() <= 1.0 && (all[1].x - 50.0).abs() <= 1.0);

    assert!(
        html_rects(html, "#nope", true, 800.0, 600.0, None)
            .expect("empty ok")
            .is_empty()
    );
    assert!(html_rects(html, "###", true, 800.0, 600.0, None).is_err());

    let overridden = html_rects(
        html,
        "#a",
        false,
        800.0,
        600.0,
        Some("#a { height: 90px; }"),
    )
    .expect("extra");
    assert_eq!(overridden.len(), 1);
    assert!((overridden[0].x - 10.0).abs() <= 1.0);
    assert!((overridden[0].height - 90.0).abs() <= 1.0);
}

#[test]
fn table_cells_sit_side_by_side_with_columns_aligned_across_rows() {
    let html = r##"<html><head><style>
        body { margin: 0; }
        table { border-collapse: collapse; }
        td { padding: 0; font-size: 16px; }
    </style></head><body>
        <table>
            <tr><td id="a1" style="width:120px">alpha</td><td id="a2">b</td></tr>
            <tr><td id="b1">x</td><td id="b2">y</td></tr>
        </table>
    </body></html>"##;
    let rects = html_rects(html, "td", true, 800.0, 600.0, None).expect("rects");
    assert_eq!(rects.len(), 4);
    assert!(rects[0].x < rects[1].x);
    assert!((rects[0].y - rects[1].y).abs() <= 1.0);
    assert!(rects[2].y > rects[0].y + rects[0].height - 1.0);
    assert!((rects[2].x - rects[0].x).abs() <= 1.0);
    assert!((rects[3].x - rects[1].x).abs() <= 1.0);
    assert!((rects[2].width - rects[0].width).abs() <= 1.0);
    assert!((rects[3].width - rects[1].width).abs() <= 1.0);
}

#[test]
fn table_shrink_to_fits_its_content_instead_of_full_width() {
    let html = r##"<html><head><style>
        body { margin: 0; }
        td { padding: 0; }
    </style></head><body>
        <table><tr><td><div style="width:100px;height:40px"></div></td></tr></table>
    </body></html>"##;
    let table = html_rects(html, "table", false, 800.0, 600.0, None).expect("table");
    assert_eq!(table.len(), 1);
    assert!((table[0].width - 100.0).abs() <= 1.0);
}

#[test]
fn authored_table_width_distributes_over_columns() {
    let html = r##"<html><head><style>
        body { margin: 0; }
        table { width: 360px; border-collapse: collapse; }
        td { padding: 0; height: 20px; }
    </style></head><body>
        <table>
            <tr><td id="l1" style="width:120px">a</td><td id="r1" style="width:60px">b</td></tr>
            <tr><td id="l2">c</td><td id="r2">d</td></tr>
        </table>
    </body></html>"##;
    let l1 = html_rects(html, "#l1", false, 800.0, 600.0, None).expect("l1")[0];
    let r1 = html_rects(html, "#r1", false, 800.0, 600.0, None).expect("r1")[0];
    let l2 = html_rects(html, "#l2", false, 800.0, 600.0, None).expect("l2")[0];
    let r2 = html_rects(html, "#r2", false, 800.0, 600.0, None).expect("r2")[0];
    assert!((l1.x + l1.width - r1.x).abs() <= 1.0);
    assert!((l1.width + r1.width - 360.0).abs() <= 1.0);
    assert!((l2.x - l1.x).abs() <= 1.0 && (r2.x - r1.x).abs() <= 1.0);
    assert!((l2.width - l1.width).abs() <= 1.0 && (r2.width - r1.width).abs() <= 1.0);
}

#[test]
fn border_collapse_zero_gap_and_separate_two_px_gap() {
    let gap = |mode: &str| {
        let html = format!(
            r##"<html><head><style>
            body {{ margin: 0; }}
            table {{ border-collapse: {mode}; }}
            td {{ width: 100px; height: 40px; padding: 0; }}
        </style></head><body>
            <table><tr><td id="l">a</td><td id="r">b</td></tr></table>
        </body></html>"##
        );
        let l = html_rects(&html, "#l", false, 800.0, 600.0, None).expect("l")[0];
        let r = html_rects(&html, "#r", false, 800.0, 600.0, None).expect("r")[0];
        r.x - (l.x + l.width)
    };
    assert!(gap("collapse").abs() <= 0.5);
    assert!((gap("separate") - 2.0).abs() <= 0.5);
}

#[test]
fn thead_tbody_flatten_into_rows() {
    let html = r##"<html><head><style>
        body { margin: 0; }
        table { border-collapse: collapse; }
        td, th { padding: 0; height: 20px; }
    </style></head><body>
        <table>
            <thead><tr><th id="h">head</th></tr></thead>
            <tbody><tr><td id="b">body</td></tr></tbody>
        </table>
    </body></html>"##;
    let h = html_rects(html, "#h", false, 800.0, 600.0, None).expect("h")[0];
    let b = html_rects(html, "#b", false, 800.0, 600.0, None).expect("b")[0];
    assert!(b.y > h.y + 1.0);
    assert!((h.x - b.x).abs() <= 1.0);
    assert!((h.width - b.width).abs() <= 1.0);
}

#[test]
fn colspan_cell_spans_the_columns_it_covers() {
    let html = r##"<html><head><style>
        body { margin: 0; }
        table { border-collapse: collapse; }
        td { padding: 0; font-size: 0; line-height: 0; }
        div { display: inline-block; }
    </style></head><body>
        <table>
            <tr><td colspan="2" id="wide"><div style="width:150px;height:20px"></div></td></tr>
            <tr><td id="c1"><div style="width:100px;height:20px"></div></td><td id="c2"><div style="width:50px;height:20px"></div></td></tr>
        </table>
    </body></html>"##;
    let wide = html_rects(html, "#wide", false, 800.0, 600.0, None).expect("wide")[0];
    let c1 = html_rects(html, "#c1", false, 800.0, 600.0, None).expect("c1")[0];
    let c2 = html_rects(html, "#c2", false, 800.0, 600.0, None).expect("c2")[0];
    assert!((wide.x - c1.x).abs() <= 1.0);
    assert!((wide.width - (c1.width + c2.width)).abs() <= 2.0);
    assert!((wide.x + wide.width - (c2.x + c2.width)).abs() <= 1.0);
}

#[test]
fn rowspan_cell_spans_the_rows_it_covers() {
    let html = r##"<html><head><style>
        body { margin: 0; }
        table { border-collapse: collapse; }
        td { padding: 0; font-size: 0; line-height: 0; }
        div { display: inline-block; }
    </style></head><body>
        <table>
            <tr><td rowspan="2" id="tall"><div style="width:40px;height:80px"></div></td><td id="r1"><div style="width:40px;height:30px"></div></td></tr>
            <tr><td id="r2"><div style="width:40px;height:30px"></div></td></tr>
        </table>
    </body></html>"##;
    let tall = html_rects(html, "#tall", false, 800.0, 600.0, None).expect("tall")[0];
    let r1 = html_rects(html, "#r1", false, 800.0, 600.0, None).expect("r1")[0];
    let r2 = html_rects(html, "#r2", false, 800.0, 600.0, None).expect("r2")[0];
    assert!((tall.y - r1.y).abs() <= 1.0);
    assert!((tall.height - (r1.height + r2.height)).abs() <= 2.0);
    assert!((tall.y + tall.height - (r2.y + r2.height)).abs() <= 1.0);
    assert!((r1.x - r2.x).abs() <= 1.0 && r2.x >= tall.x + tall.width - 1.0);
}

#[test]
fn rowspan_and_colspan_combined() {
    let html = r##"<html><head><style>
        body { margin: 0; }
        table { border-collapse: collapse; }
        td { padding: 0; font-size: 0; line-height: 0; }
        div { display: inline-block; }
    </style></head><body>
        <table>
            <tr><td rowspan="2" colspan="2" id="big"><div style="width:90px;height:90px"></div></td><td id="a"><div style="width:30px;height:30px"></div></td></tr>
            <tr><td id="b"><div style="width:30px;height:30px"></div></td></tr>
            <tr><td id="c"><div style="width:30px;height:30px"></div></td><td id="d"><div style="width:60px;height:30px"></div></td><td id="e"><div style="width:30px;height:30px"></div></td></tr>
        </table>
    </body></html>"##;
    let big = html_rects(html, "#big", false, 800.0, 600.0, None).expect("big")[0];
    let a = html_rects(html, "#a", false, 800.0, 600.0, None).expect("a")[0];
    let c = html_rects(html, "#c", false, 800.0, 600.0, None).expect("c")[0];
    let d = html_rects(html, "#d", false, 800.0, 600.0, None).expect("d")[0];
    let e = html_rects(html, "#e", false, 800.0, 600.0, None).expect("e")[0];
    assert!((big.x - c.x).abs() <= 1.0);
    assert!((big.width - (c.width + d.width)).abs() <= 2.0);
    assert!((a.x - e.x).abs() <= 1.0);
    assert!((big.height - 90.0).abs() <= 2.0);
    assert!((c.y - (big.y + big.height)).abs() <= 1.0);
}

#[test]
fn caption_renders_above_the_table() {
    let html = r##"<html><head><style>
        body { margin: 0; }
        table { border-collapse: collapse; }
        td { padding: 0; height: 20px; width: 100px; }
    </style></head><body>
        <table>
            <caption id="cap">Quarterly figures</caption>
            <tr><td id="c1">a</td><td id="c2">b</td></tr>
        </table>
    </body></html>"##;
    let cap = html_rects(html, "#cap", false, 800.0, 600.0, None).expect("cap")[0];
    let c1 = html_rects(html, "#c1", false, 800.0, 600.0, None).expect("c1")[0];
    let c2 = html_rects(html, "#c2", false, 800.0, 600.0, None).expect("c2")[0];
    assert!(cap.height >= 10.0);
    assert!(c1.y >= cap.y + cap.height - 1.0);
    assert!((cap.width - (c2.x + c2.width - c1.x)).abs() <= 2.0);
}

#[test]
fn table_layout_fixed_pins_first_row_column_widths() {
    let rect = |layout: &str, id: &str| {
        let html = format!(
            r##"<html><head><style>
            body {{ margin: 0; }}
            table {{ width: 300px; table-layout: {layout}; border-collapse: collapse; }}
            td {{ padding: 0; height: 20px; }}
        </style></head><body>
            <table>
                <tr><td id="a1" style="width:100px">a</td><td id="b1">b</td></tr>
                <tr><td id="a2">much wider content in row two</td><td id="b2">y</td></tr>
            </table>
        </body></html>"##
        );
        html_rects(&html, id, false, 800.0, 600.0, None).expect(id)[0]
    };
    let (a1, b1, a2) = (
        rect("fixed", "#a1"),
        rect("fixed", "#b1"),
        rect("fixed", "#a2"),
    );
    assert!((a1.width - 100.0).abs() <= 1.0);
    assert!((a2.width - a1.width).abs() <= 1.0);
    assert!((b1.width - 200.0).abs() <= 2.0);
    assert!(rect("auto", "#a1").width > 140.0);
}

#[test]
fn fixed_layout_honors_colgroup_col_widths() {
    let html = r##"<html><head><style>
        body { margin: 0; }
        table { width: 300px; table-layout: fixed; border-collapse: collapse; }
        td { padding: 0; height: 20px; }
    </style></head><body>
        <table>
            <colgroup><col width="60"><col></colgroup>
            <tr><td id="a1" style="width:120px">a</td><td id="b1">b</td></tr>
            <tr><td id="a2">long content that wants a wide column</td><td id="b2">y</td></tr>
        </table>
    </body></html>"##;
    let a1 = html_rects(html, "#a1", false, 800.0, 600.0, None).expect("a1")[0];
    let a2 = html_rects(html, "#a2", false, 800.0, 600.0, None).expect("a2")[0];
    let b1 = html_rects(html, "#b1", false, 800.0, 600.0, None).expect("b1")[0];
    assert!((a1.width - 60.0).abs() <= 1.0);
    assert!((a2.width - 60.0).abs() <= 1.0);
    assert!((b1.width - 240.0).abs() <= 2.0);
}

#[test]
fn td_width_attribute_hints_the_column() {
    let width = |cell: &str, id: &str| {
        let html = format!(
            r##"<html><head><style>
            body {{ margin: 0; }}
            table {{ width: 300px; table-layout: fixed; border-collapse: collapse; }}
            td {{ padding: 0; height: 20px; }}
        </style></head><body>
            <table><tr><td {cell} id="a">a</td><td id="b">b</td></tr></table>
        </body></html>"##
        );
        html_rects(&html, id, false, 800.0, 600.0, None).expect(id)[0].width
    };
    assert!((width(r#"width="80""#, "#a") - 80.0).abs() <= 1.0);
    assert!((width(r#"width="80" style="width:120px""#, "#a") - 120.0).abs() <= 1.0);
}

#[test]
fn collapsed_borders_halve_where_adjacent_cells_meet() {
    let html = r##"<html><head><style>
        body { margin: 0; }
        table { border-collapse: collapse; }
        td { width: 100px; height: 40px; padding: 0; border: 4px solid black; }
    </style></head><body>
        <table><tr><td id="l">a</td><td id="r">b</td></tr></table>
    </body></html>"##;
    let l = html_rects(html, "#l", false, 800.0, 600.0, None).expect("l")[0];
    let r = html_rects(html, "#r", false, 800.0, 600.0, None).expect("r")[0];
    assert!((r.x - (l.x + l.width)).abs() <= 1.0);
}

#[test]
fn td_and_tr_height_and_valign_attributes() {
    let td_html = r##"<html><head><style>
        body { margin: 0; }
        table { width: 100px; border-collapse: collapse; }
        td { padding: 0; font-size: 0; line-height: 0; }
    </style></head><body>
        <table><tr><td id="c" height="55">&nbsp;</td></tr></table>
    </body></html>"##;
    let c = html_rects(td_html, "#c", false, 800.0, 600.0, None).expect("c")[0];
    assert!((c.height - 55.0).abs() <= 1.0 && (c.width - 100.0).abs() <= 1.0);

    let tr_html = r##"<html><head><style>
        body { margin: 0; }
        table { border-collapse: collapse; }
        td { padding: 0; }
    </style></head><body>
        <table><tr height="70"><td id="c">x</td></tr></table>
    </body></html>"##;
    let tr_c = html_rects(tr_html, "#c", false, 800.0, 600.0, None).expect("tr")[0];
    assert!((tr_c.height - 70.0).abs() <= 1.0);

    let mk_valign = |valign: &str| {
        format!(
            r##"<html><head><style>
        body {{ margin: 0; }}
        table {{ border-collapse: collapse; }}
        td {{ padding: 0; height: 110px; }}
    </style></head><body>
        <table><tr><td {valign}><div id="d" style="width:50px;height:20px"></div></td></tr></table>
    </body></html>"##
        )
    };
    let top = html_rects(
        &mk_valign("valign=\"top\""),
        "div",
        false,
        800.0,
        600.0,
        None,
    )
    .unwrap()[0];
    let mid = html_rects(&mk_valign(""), "div", false, 800.0, 600.0, None).unwrap()[0];
    let bot = html_rects(
        &mk_valign("valign=\"bottom\""),
        "div",
        false,
        800.0,
        600.0,
        None,
    )
    .unwrap()[0];
    assert!(top.y <= 1.0);
    assert!((mid.y - 45.0).abs() <= 1.5);
    assert!((bot.y - 90.0).abs() <= 1.5);

    let css_wins = r##"<html><head><style>
        body { margin: 0; }
        table { border-collapse: collapse; }
        td { padding: 0; height: 110px; vertical-align: top; }
    </style></head><body>
        <table><tr><td valign="bottom"><div id="d" style="width:50px;height:20px"></div></td></tr></table>
    </body></html>"##;
    assert!(html_rects(css_wins, "#d", false, 800.0, 600.0, None).unwrap()[0].y <= 1.0);
}

#[test]
fn rotated_inline_background_paints_its_band() {
    let html = r#"<html><head><style>
        body { margin: 0; }
        #rot { transform: rotate(90deg); width: 200px; height: 40px; }
        #hl { background: #ffcc00; font-size: 20px; color: #000; }
    </style></head><body>
        <div id="rot"><span id="hl">MMMMMMMMMM</span></div>
    </body></html>"#;
    let px = render_rgba(html, 220, 180);
    let is_yellow = |(r, g, b): (u8, u8, u8)| r > 230 && g > 180 && b < 80;
    let mut yellow_cols = Vec::new();
    let mut max_row = 0usize;
    for y in 0..180 {
        for x in 0..220 {
            let i = (y * 220 + x) * 4;
            if is_yellow((px[i], px[i + 1], px[i + 2])) {
                yellow_cols.push(x);
                max_row = max_row.max(y);
            }
        }
    }
    assert!(yellow_cols.len() > 500);
    assert!(yellow_cols.iter().all(|&x| (90..122).contains(&x)));
    assert!(max_row > 60);
}

#[test]
fn css_opacity_zero_hides_text_in_static_paint() {
    let html = r#"<html><head><style>
        html, body { margin: 0; width: 300px; height: 200px; background: #000000; }
        .h { color: #FFFFFF; font-size: 28px; opacity: 0; }
        .half { color: #FFFFFF; font-size: 28px; opacity: 0.5; }
    </style></head><body><div class="h">HIDDEN</div><div class="half">HALF</div></body></html>"#;
    let px = render_rgba(html, 300, 200);
    assert_eq!(
        count_color(&px, |(r, g, b)| r as u32 + g as u32 + b as u32 > 600),
        0
    );
    let gray = count_color(&px, |(r, g, b)| {
        r > 80 && g > 80 && b > 80 && r as u32 + g as u32 + b as u32 <= 600
    });
    assert!(gray > 50);
}

#[test]
fn range_slider_paints_track_fill_thumb_from_attributes() {
    let geometry = |attrs: &str| -> (Option<(i64, i64)>, i64, i64, i64) {
        let html = format!(
            r#"<html><head><style>body {{ margin: 0; }} input {{ width: 120px; }}</style></head><body><input type="range" {attrs}></body></html>"#
        );
        let px = render_rgba(&html, 160, 60);
        let gray_family = |x: u8, center: u8| (x as i32 - center as i32).abs() <= 10;
        let mut cols = Vec::new();
        for y in 0..60u32 {
            for x in 0..160u32 {
                let i = ((y * 160 + x) * 4) as usize;
                cols.push((x, px[i], px[i + 1], px[i + 2]));
            }
        }
        let span = |center: u8| -> Option<(i64, i64)> {
            let mut hits = Vec::new();
            for x in 0..160u32 {
                let n = cols
                    .iter()
                    .filter(|&&(cx, r, g, b)| {
                        cx == x
                            && gray_family(r, center)
                            && gray_family(g, center)
                            && gray_family(b, center)
                    })
                    .count();
                if n >= 2 {
                    hits.push(x);
                }
            }
            if hits.is_empty() {
                None
            } else {
                Some((
                    *hits.iter().min().unwrap() as i64,
                    *hits.iter().max().unwrap() as i64,
                ))
            }
        };
        let (fill_x0, fill_x1) = span(118).expect("fill span");
        let ink: Vec<u32> = cols
            .iter()
            .filter(|&&(_, r, g, b)| r < 60 && g < 60 && b < 60)
            .map(|&(x, _, _, _)| x)
            .collect();
        let thumb_cx = ink.iter().map(|&x| x as f64).sum::<f64>() / ink.len() as f64;
        (span(203), thumb_cx as i64, fill_x0, fill_x1)
    };

    let (trailing, thumb, fx0, fx1) = geometry("min=\"0\" max=\"1000\" value=\"300\"");
    let (tt0, tt1) = trailing.expect("trailing track");
    assert!((5..=9).contains(&fx0));
    assert!((thumb - 39).abs() <= 2);
    assert!(fx1 <= thumb + 2);
    assert!(tt0 >= thumb + 4 && (108..=114).contains(&tt1));

    let (trailing, thumb, fx0, fx1) = geometry("min=\"0\" max=\"1000\" value=\"2000\"");
    assert!((thumb - 113).abs() <= 3);
    assert!((5..=9).contains(&fx0) && (103..=108).contains(&fx1));
    assert!(trailing.is_none());

    let (_, thumb, _, _) = geometry("value=\"25\"");
    assert!((thumb - 34).abs() <= 2);
}
