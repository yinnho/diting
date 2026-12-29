// Classic scrollbar reservation: boxes, gutters and the viewport.
use std::collections::HashMap;

use diting_css::{ComputedStyle, CssMediaType, UsedScrollbar, parse_stylesheet_for};
use diting_dom::tree::NodeId;
use diting_dom::tree_sink::parse_html;

use crate::{Rect, compute_styles, layout_collect, layout_solve};

struct Run {
    tree: diting_dom::tree::DomTree,
    solved: crate::SolvedGeometry,
    rects: HashMap<NodeId, Rect>,
}

fn run(html: &str) -> Run {
    // The cascade takes its stylesheet separately: lift the <style> text.
    let css = html
        .split("<style>")
        .skip(1)
        .filter_map(|p| p.split("</style>").next())
        .collect::<Vec<_>>()
        .join("\n");
    let tree = parse_html(html);
    let rules = parse_stylesheet_for(&css, (800.0, 600.0), CssMediaType::Screen);
    let styles: HashMap<NodeId, ComputedStyle> = compute_styles(&tree, &rules, (800.0, 600.0));
    let fonts = crate::diting_fonts::font_book();
    let solved = layout_solve(&tree, &styles, &fonts, 800.0, 600.0, None, None);
    let (rects, ..) = layout_collect(&tree, &styles, &fonts, &solved, 800.0);
    Run {
        tree,
        solved,
        rects,
    }
}

impl Run {
    fn id(&self, sel: &str) -> NodeId {
        self.tree.query_selector(sel).unwrap().unwrap()
    }
    fn rect(&self, sel: &str) -> Rect {
        self.rects[&self.id(sel)]
    }
    fn used(&self, sel: &str) -> Option<UsedScrollbar> {
        self.solved.used_scrollbars.get(&self.id(sel)).copied()
    }
}

const HEAD: &str = "<style>html,body{margin:0}</style>";

#[test]
fn overflow_scroll_reserves_a_15px_bar_on_both_axes() {
    let r = run(&format!(
        "{HEAD}<div id=a style='width:200px;height:100px;overflow:scroll'><div id=c style='width:100%;height:100%'></div></div>"
    ));
    let u = r.used("#a").expect("scroll box reserves");
    assert_eq!((u.right, u.bottom, u.left, u.top), (15.0, 15.0, 0.0, 0.0));
    assert!(u.vertical && u.horizontal);
    let c = r.rect("#c");
    assert_eq!((c.width, c.height), (185.0, 85.0));
    assert_eq!(r.rect("#a").width, 200.0);
}

#[test]
fn overflow_auto_reserves_only_once_content_overflows() {
    let fits = run(&format!(
        "{HEAD}<div id=a style='width:200px;height:100px;overflow:auto'><div style='height:20px'></div></div>"
    ));
    assert!(fits.used("#a").is_none(), "no overflow, no bar");
    let tall = run(&format!(
        "{HEAD}<div id=a style='width:200px;height:100px;overflow:auto'><div id=c style='height:300px'></div></div>"
    ));
    let u = tall.used("#a").expect("tall content grows a vertical bar");
    assert!(u.vertical && !u.horizontal);
    assert_eq!((u.right, u.bottom), (15.0, 0.0));
    assert_eq!(
        tall.rect("#c").width,
        185.0,
        "content lays out beside the bar"
    );
}

#[test]
fn a_vertical_bar_can_push_content_into_horizontal_overflow() {
    // 190px content fits a 200px box until a 15px bar takes 15 of it.
    let r = run(&format!(
        "{HEAD}<div id=a style='width:200px;height:100px;overflow:auto'><div style='width:190px;height:300px'></div></div>"
    ));
    let u = r.used("#a").unwrap();
    assert!(u.vertical && u.horizontal, "{u:?}");
}

#[test]
fn thin_and_none_widths() {
    let r = run(&format!(
        "{HEAD}<div id=t style='width:200px;height:100px;overflow:scroll;scrollbar-width:thin'></div>\
         <div id=n style='width:200px;height:100px;overflow:scroll;scrollbar-width:none'></div>"
    ));
    let t = r.used("#t").unwrap();
    assert_eq!((t.right, t.bottom), (10.0, 10.0));
    assert!(r.used("#n").is_none());
}

#[test]
fn stable_gutter_reserves_without_a_bar_and_both_edges_mirrors_it() {
    let r = run(&format!(
        "{HEAD}<div id=a style='width:200px;height:100px;overflow:auto;scrollbar-gutter:stable'><div id=c style='height:20px'></div></div>\
         <div id=b style='width:200px;height:100px;overflow:auto;scrollbar-gutter:stable both-edges'><div id=d style='height:20px'></div></div>"
    ));
    let a = r.used("#a").unwrap();
    assert_eq!((a.right, a.left), (15.0, 0.0));
    assert!(!a.vertical);
    assert_eq!(r.rect("#c").width, 185.0);
    let b = r.used("#b").unwrap();
    assert_eq!((b.right, b.left), (15.0, 15.0));
    let d = r.rect("#d");
    assert_eq!((d.x, d.width), (15.0, 170.0));
}

#[test]
fn rtl_puts_the_vertical_bar_on_the_left() {
    let r = run(&format!(
        "{HEAD}<div id=a style='direction:rtl;width:200px;height:100px;overflow:scroll'></div>"
    ));
    let u = r.used("#a").unwrap();
    assert_eq!((u.left, u.right, u.bottom), (15.0, 0.0, 15.0));
}

#[test]
fn viewport_bars_shrink_the_initial_containing_block() {
    let r = run(&format!(
        "{HEAD}<div style='width:200vw;height:200vh'></div>"
    ));
    let html = r.id("html");
    let u = r.solved.used_scrollbars[&html];
    assert!(u.vertical && u.horizontal);
    assert_eq!((u.right, u.bottom), (15.0, 15.0));
    assert_eq!(r.rects[&html].width, 785.0);
}

#[test]
fn hidden_viewport_overflow_shows_no_bars() {
    let r = run(&format!(
        "{HEAD}<style>html{{overflow:hidden}}</style><div style='height:2000px'></div>"
    ));
    assert!(!r.solved.used_scrollbars.contains_key(&r.id("html")));
    assert_eq!(r.rects[&r.id("html")].width, 800.0);
}

#[test]
fn short_pages_keep_the_full_width() {
    let r = run(&format!("{HEAD}<p>hello</p>"));
    assert!(r.solved.used_scrollbars.is_empty());
    assert_eq!(r.rects[&r.id("html")].width, 800.0);
}

#[test]
fn percent_height_root_resolves_against_the_reduced_viewport() {
    let r = run(
        "<style>html,body{margin:0;height:100%}#w{width:1600px;height:50%}</style><div id=w></div>",
    );
    let u = r.solved.used_scrollbars[&r.id("html")];
    assert_eq!((u.right, u.bottom), (0.0, 15.0));
    let (h, b, w) = (r.rect("html"), r.rect("body"), r.rect("#w"));
    eprintln!("html {h:?} body {b:?} w {w:?}");
    assert_eq!((h.height, b.height, w.height), (585.0, 585.0, 292.5));
}

#[test]
fn hidden_scrollbars_suppress_bars_while_preserving_stable_gutters() {
    let r = crate::with_scrollbars_hidden(true, || {
        run(&format!(
            "{HEAD}<div style='width:100vw;height:2000px'></div>\
             <div id=s style='width:200px;height:100px;overflow:scroll'><div id=sc style='width:100%;height:100%'></div></div>\
             <div id=g style='width:200px;height:100px;overflow:scroll;scrollbar-gutter:stable both-edges'><div id=gc style='width:100%;height:100%'></div></div>"
        ))
    });
    assert!(
        !r.solved.used_scrollbars.contains_key(&r.id("html")),
        "viewport bars suppressed"
    );
    assert_eq!(r.rect("html").width, 800.0);
    assert!(r.used("#s").is_none(), "overflow:scroll bar suppressed");
    assert_eq!((r.rect("#sc").width, r.rect("#sc").height), (200.0, 100.0));
    let g = r
        .used("#g")
        .expect("stable both-edges gutter still reserves inline edges");
    assert!(!g.vertical && !g.horizontal);
    assert_eq!((g.left, g.right, g.bottom, g.top), (15.0, 15.0, 0.0, 0.0));
    assert_eq!((r.rect("#gc").width, r.rect("#gc").height), (170.0, 100.0));
}

#[test]
fn annotate_styles_shared_shares_arc_ptr_eq_for_unannotated_nodes() {
    use std::sync::Arc;

    let html = "<style>\
        html,body{margin:0}\
        #plain{width:120px;height:40px;color:blue}\
        #scroller{width:200px;height:100px;overflow:scroll}\
        #pseudo_host{width:80px;height:20px}\
        #pseudo_host::before{content:'x';display:block;width:140px;height:50px}\
    </style>\
    <div id=plain>plain</div>\
    <div id=scroller><div style='height:200px'></div></div>\
    <div id=pseudo_host></div>";
    let css = html
        .split("<style>")
        .skip(1)
        .filter_map(|p| p.split("</style>").next())
        .collect::<Vec<_>>()
        .join("\n");
    let tree = parse_html(html);
    let rules = parse_stylesheet_for(&css, (800.0, 600.0), CssMediaType::Screen);
    let kf = diting_css::KeyframesMap::new();
    let mut style_tree = crate::StyleTree::new(None);
    style_tree.recalc_incremental(&tree, &rules, &kf, None, &[], (800.0, 600.0), None);
    let base = style_tree.styles();

    let fonts = crate::diting_fonts::font_book();
    let solved = layout_solve(&tree, base, &fonts, 800.0, 600.0, None, None);

    let mut annotated = base.clone();
    solved.annotate_styles_shared(&mut annotated);

    let plain = tree.query_selector("#plain").unwrap().unwrap();
    let scroller = tree.query_selector("#scroller").unwrap().unwrap();
    let pseudo_host = tree.query_selector("#pseudo_host").unwrap().unwrap();

    assert!(
        Arc::ptr_eq(&base[&plain], &annotated[&plain]),
        "unannotated node must share exact Arc with StyleTree::styles()"
    );
    assert!(
        !Arc::ptr_eq(&base[&scroller], &annotated[&scroller]),
        "scroll container must copy-on-write on used_scrollbar annotation"
    );
    assert!(base[&scroller].used_scrollbar.is_none());
    assert!(annotated[&scroller].used_scrollbar.is_some());
    assert!(
        !Arc::ptr_eq(&base[&pseudo_host], &annotated[&pseudo_host]),
        "pseudo host must copy-on-write on overflow_extent annotation"
    );
    assert!(
        base[&pseudo_host]
            .pseudos
            .as_ref()
            .and_then(|p| p.overflow_extent)
            .is_none()
    );
    assert!(
        annotated[&pseudo_host]
            .pseudos
            .as_ref()
            .and_then(|p| p.overflow_extent)
            .is_some()
    );

    // Re-annotating already-annotated styles must not allocate again.
    let mut reannotated = annotated.clone();
    solved.annotate_styles_shared(&mut reannotated);
    assert!(Arc::ptr_eq(&annotated[&plain], &reannotated[&plain]));
    assert!(Arc::ptr_eq(&annotated[&scroller], &reannotated[&scroller]));
    assert!(Arc::ptr_eq(
        &annotated[&pseudo_host],
        &reannotated[&pseudo_host]
    ));
}
