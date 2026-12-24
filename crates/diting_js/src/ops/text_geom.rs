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
    let (rects, _, styles, items, ..) = run;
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
        // JS Range offsets are UTF-16 code-unit indices; `text_geom::Frag`
        // indexes by Rust `char`. Per CSSOM View / DOM, a boundary landing on
        // a trailing surrogate widens to include the whole astral character.
        let (from_c, to_c) = dom
            .with_node(nid, |n| {
                n.text_content_of_text_node().map(|s| {
                    let mut u16_pos: u32 = 0;
                    let mut char_count: u32 = 0;
                    let mut mapped_from: Option<u32> = None;
                    let mut mapped_to: Option<u32> = None;
                    for (ci, ch) in s.chars().enumerate() {
                        let ci = ci as u32;
                        let step = ch.len_utf16() as u32;
                        let next_u16 = u16_pos + step;
                        if mapped_from.is_none() && from < next_u16 {
                            mapped_from = Some(ci);
                        }
                        if to > u16_pos {
                            mapped_to = Some(ci + 1);
                        }
                        u16_pos = next_u16;
                        char_count = ci + 1;
                    }
                    let fc = mapped_from.unwrap_or(char_count);
                    let tc = if from == to {
                        fc
                    } else {
                        mapped_to.unwrap_or(0).max(fc)
                    };
                    (fc, tc)
                })
            })
            .flatten()
            .unwrap_or((from, to));
        let mut out = Vec::new();
        for f in diting_layout::text_geom::node_frags(items, fonts, nid) {
            let hit = if from_c == to_c {
                f.start <= from_c && from_c <= f.end
            } else {
                f.start < to_c && from_c < f.end
            };
            if hit {
                out.push(widen(f.sub_rect(fonts, from_c, to_c)));
            }
        }
        if out.is_empty() && to_c > from_c {
            // SVG `<text>` / `<tspan>` / `<textPath>` text nodes aren't laid out
            // as Taffy text leaves — derive the character sub-range proportionally
            // from the compiled SVG element box in `rects`.
            let total_chars = dom
                .with_node(nid, |n| {
                    n.text_content_of_text_node()
                        .map(|s| s.chars().count() as u32)
                })
                .flatten()
                .unwrap_or(0);
            if total_chars > 0 {
                if let Some(parent) = dom.get_node(nid).and_then(|n| n.parent) {
                    let is_svg_txt = dom
                        .with_node(parent, |n| {
                            n.as_element().is_some_and(|e| {
                                e.ns == diting_html5ever::ns!(svg)
                                    && matches!(e.local.as_str(), "text" | "tspan" | "textPath")
                            })
                        })
                        .unwrap_or(false);
                    if is_svg_txt {
                        if let Some(&[rx, ry, rw, rh]) = rects.get(&parent) {
                            let f0 = (from_c.min(total_chars) as f32) / (total_chars as f32);
                            let f1 = (to_c.min(total_chars) as f32) / (total_chars as f32);
                            out.push(widen([rx + rw * f0, ry, rw * (f1 - f0), rh]));
                        }
                    }
                }
            }
        }
        Some(out)
    } else {
        let inline = styles
            .get(&nid)
            .is_some_and(|s| s.display == Some(diting_css::Display::Inline) && !s.display_contents);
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
