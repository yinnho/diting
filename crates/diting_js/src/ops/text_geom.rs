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
        let parent_style = dom
            .get_node(nid)
            .and_then(|n| n.parent)
            .and_then(|p| styles.get(&p));
        let mut out = Vec::new();
        super::fonts::with_doc_web_fonts(gs, dom, 0, || {
            diting_layout::web_fonts::with_style_web_font(parent_style, || {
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
            });
        });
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
        let own_st = styles.get(&nid)?;
        let inline =
            own_st.display == Some(diting_css::Display::Inline) && !own_st.display_contents;
        if !inline {
            return None;
        }
        let is_inflow_block = |id: NodeId| {
            styles.get(&id).is_some_and(|s| {
                !s.display_contents
                    && matches!(
                        s.display,
                        Some(
                            diting_css::Display::Block
                                | diting_css::Display::Flex
                                | diting_css::Display::Grid
                                | diting_css::Display::Table
                        ) | None
                    )
                    && !matches!(
                        s.position,
                        Some(diting_css::PositionMode::Absolute | diting_css::PositionMode::Fixed)
                    )
                    && s.float_side.is_none()
            })
        };
        // CSS 2.1 §9.2.1.1 (ib-split): an inline split around in-flow block
        // children produces leading/trailing inline fragments around each block.
        let direct_kids = dom.children(nid);
        let first_blk = direct_kids
            .iter()
            .copied()
            .find(|&c| dom.with_node(c, |n| n.is_element()).unwrap_or(false) && is_inflow_block(c));
        let last_blk =
            direct_kids.iter().rev().copied().find(|&c| {
                dom.with_node(c, |n| n.is_element()).unwrap_or(false) && is_inflow_block(c)
            });
        if let (Some(fb), Some(lb)) = (first_blk, last_blk) {
            if let (Some(&[fx, fy, _, _]), Some(&[lx, ly, _, lh])) =
                (rects.get(&fb), rects.get(&lb))
            {
                let mut frags: Vec<[f32; 4]> = Vec::new();
                let mut seen_blk = false;
                let mut has_pre_text = false;
                let mut has_post_text = false;
                for &c in &direct_kids {
                    let is_blk =
                        dom.with_node(c, |n| n.is_element()).unwrap_or(false) && is_inflow_block(c);
                    if is_blk {
                        if !seen_blk && !has_pre_text {
                            frags.push([fx, fy, 0.0, 0.0]);
                        }
                        seen_blk = true;
                        continue;
                    }
                    let mut seg_nodes = vec![c];
                    seg_nodes.extend(dom.descendants(c));
                    for d in seg_nodes {
                        if !dom.with_node(d, |n| n.is_text()).unwrap_or(false) {
                            continue;
                        }
                        for f in diting_layout::text_geom::node_frags(items, fonts, d) {
                            if seen_blk {
                                has_post_text = true;
                            } else {
                                has_pre_text = true;
                            }
                            frags.push(f.rect());
                        }
                    }
                }
                if !has_post_text {
                    frags.push([lx, ly + lh, 0.0, 0.0]);
                }
                if !frags.is_empty() {
                    return Some(frags.into_iter().map(widen).collect());
                }
            }
        }

        let own_fs = own_st.font_size.unwrap_or(16.0);
        let own_bold = own_st.font_weight.unwrap_or(400) >= 600;
        let (own_asc, own_content_h) = super::fonts::with_doc_web_fonts(gs, dom, 0, || {
            diting_layout::web_fonts::with_style_web_font(Some(own_st), || {
                fonts
                    .metrics(own_fs, own_bold)
                    .map(|m| (m.ascent, m.ascent + m.descent))
                    .unwrap_or((own_fs * 0.8, own_fs))
            })
        });
        let mut lines: Vec<[f32; 4]> = Vec::new();
        super::fonts::with_doc_web_fonts(gs, dom, 0, || {
            for d in dom.descendants(nid) {
                if !dom.with_node(d, |n| n.is_text()).unwrap_or(false) {
                    continue;
                }
                // Compute vertical-align baseline shift introduced by descendant
                // inline elements strictly inside `nid` (so `<sub style="vertical-align:sub">`
                // does not shift or resize its ancestor `<span>`'s own inline box).
                let mut extra_valign_y = 0.0f32;
                let mut cur = dom.get_node(d).and_then(|n| n.parent);
                let mut diff_inline_child = false;
                while let Some(anc) = cur {
                    if anc == nid {
                        break;
                    }
                    if let Some(ast) = styles.get(&anc) {
                        if ast.display == Some(diting_css::Display::Inline) {
                            match ast.vertical_align {
                                Some(diting_css::VerticalAlign::Sub) => {
                                    let pfs = dom
                                        .get_node(anc)
                                        .and_then(|n| n.parent)
                                        .and_then(|p| styles.get(&p))
                                        .and_then(|s| s.font_size)
                                        .unwrap_or(own_fs);
                                    extra_valign_y += 0.2 * pfs;
                                    diff_inline_child = true;
                                }
                                Some(diting_css::VerticalAlign::Super) => {
                                    let pfs = dom
                                        .get_node(anc)
                                        .and_then(|n| n.parent)
                                        .and_then(|p| styles.get(&p))
                                        .and_then(|s| s.font_size)
                                        .unwrap_or(own_fs);
                                    extra_valign_y -= 0.4 * pfs;
                                    diff_inline_child = true;
                                }
                                Some(diting_css::VerticalAlign::Length(px)) if px != 0.0 => {
                                    extra_valign_y -= px;
                                    diff_inline_child = true;
                                }
                                Some(diting_css::VerticalAlign::Percent(p)) if p != 0.0 => {
                                    let fs = ast.font_size.unwrap_or(own_fs);
                                    extra_valign_y -= (p / 100.0) * fs * 1.2;
                                    diff_inline_child = true;
                                }
                                _ => {}
                            }
                            if ast.font_size.is_some_and(|fs| (fs - own_fs).abs() > 0.01) {
                                diff_inline_child = true;
                            }
                        }
                    }
                    cur = dom.get_node(anc).and_then(|n| n.parent);
                }
                let p_st = dom
                    .get_node(d)
                    .and_then(|n| n.parent)
                    .and_then(|p| styles.get(&p));
                diting_layout::web_fonts::with_style_web_font(p_st, || {
                    for f in diting_layout::text_geom::node_frags(items, fonts, d) {
                        let mut r = f.rect();
                        if diff_inline_child {
                            r[1] -= extra_valign_y;
                            r[3] = own_content_h;
                        }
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
                });
            }
        });
        if !lines.is_empty() {
            return Some(lines.into_iter().map(widen).collect());
        }
        // Inline element with no text descendants but wrapping atomic inline
        // descendants (`display: inline-block` / replaced): per CSS 2.1 §10.6.1,
        // the inline box's height is its own font's content height, not the
        // atomic child's height (`getClientRects-inline-atomic-child.html`).
        let has_atomic_child = dom.descendants(nid).into_iter().any(|d| {
            styles
                .get(&d)
                .is_some_and(|s| s.display == Some(diting_css::Display::InlineBlock))
        });
        if has_atomic_child {
            if let Some(&[rx, ry, rw, rh]) = rects.get(&nid) {
                let y = ry + rh - own_asc;
                return Some(vec![widen([rx, y, rw, own_content_h])]);
            }
        }
        None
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
