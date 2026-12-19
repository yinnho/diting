// Range / inline client-rect geometry ops, backed by diting_layout::text_geom
// (the painted text items re-wrapped with the painter's own breaker).

use diting_dom::DomTree;
#[cfg(feature = "screenshot")]
use diting_dom::NodeId;

#[cfg(feature = "screenshot")]
use super::layout_run::ensure_paint_layout_run;
use super::JsState;

/// `is_text = true`: text-node id + `[from, to)` char offsets -> document-space
/// rects, one per line the span touches.
/// `is_text = false`: element id -> one box per line of an inline element's text
/// (a block/replaced element answers `None`).
#[cfg(feature = "screenshot")]
pub(crate) fn run_typed(
    gs: &JsState,
    dom: &DomTree,
    is_text: bool,
    nid: NodeId,
    from: u32,
    to: u32,
) -> Option<Vec<[f64; 4]>> {
    let epoch = dom.layout_epoch();
    ensure_paint_layout_run(gs, dom, epoch);
    let cache = gs.layout_cache.borrow();
    let (e, run) = cache.as_ref()?;
    if *e != epoch {
        return None;
    }
    let (_, _, styles, items, ..) = run;
    let fonts_arc = diting_layout::diting_fonts::font_book();
    let fonts: &diting_layout::text::FontBook = &fonts_arc;
    let widen = |r: [f32; 4]| {
        [
            f64::from(r[0]),
            f64::from(r[1]),
            f64::from(r[2]),
            f64::from(r[3]),
        ]
    };
    if is_text {
        let mut out = Vec::new();
        for f in diting_layout::text_geom::node_frags(items, fonts, nid) {
            let hit = if from == to {
                f.start <= from && from <= f.end
            } else {
                f.start < to && from < f.end
            };
            if hit {
                out.push(widen(f.sub_rect(fonts, from, to)));
            }
        }
        Some(out)
    } else {
        let inline = styles
            .get(&nid)
            .is_some_and(|s| s.display == Some(diting_css::Display::Inline));
        if !inline {
            return None;
        }
        let mut lines: Vec<[f32; 4]> = Vec::new();
        for d in dom.descendants(nid) {
            if !dom.with_node(d, |n| n.is_text()).unwrap_or(false) {
                continue;
            }
            for f in diting_layout::text_geom::node_frags(items, fonts, d) {
                let r = f.rect();
                match lines.iter_mut().find(|l| (l[1] - r[1]).abs() < 0.5) {
                    Some(l) => {
                        let x0 = l[0].min(r[0]);
                        let x1 = (l[0] + l[2]).max(r[0] + r[2]);
                        l[0] = x0;
                        l[2] = x1 - x0;
                    }
                    None => lines.push(r),
                }
            }
        }
        if lines.is_empty() {
            None
        } else {
            Some(lines.into_iter().map(widen).collect())
        }
    }
}

#[cfg(not(feature = "screenshot"))]
pub(crate) fn run_typed(
    _gs: &JsState,
    _dom: &DomTree,
    _is_text: bool,
    _nid: diting_dom::NodeId,
    _from: u32,
    _to: u32,
) -> Option<Vec<[f64; 4]>> {
    None
}
