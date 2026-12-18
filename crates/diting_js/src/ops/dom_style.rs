// dom_cmd 样式三族：sheets/geometry/scroll_style + style 写路径判定 — split out of the god file (ratchet, #75).

#[cfg(feature = "screenshot")]
use std::collections::HashMap;

use diting_dom::{DomTree, NodeId};

#[cfg(feature = "screenshot")]
use super::cssom_value;
#[cfg(feature = "screenshot")]
use super::dom::parse_nid;
use super::dom::DomCmd;
#[cfg(feature = "screenshot")]
use super::dom_style_snap::inner_text_style_json;
#[cfg(feature = "screenshot")]
pub(super) use super::hit_test::hit_test_point_impl;
#[cfg(feature = "screenshot")]
use super::layout_run::{
    ensure_layout_run, ensure_paint_layout_run, iframe_layout_run, is_element_scroller,
    is_in_viewport_fixed_subtree, is_viewport_fixed, parse_iframe_viewport, sticky_shifts,
};
use super::text_geom;
use super::JsState;

#[cfg(feature = "screenshot")]
pub(super) fn border_sides_px(style: &diting_css::ComputedStyle) -> [f32; 4] {
    if style.border_style.is_none() {
        return [0.0; 4];
    }
    let side = |l: Option<diting_css::Length>| match l {
        Some(diting_css::Length::Px(v)) => v.max(0.0),
        _ => 0.0,
    };
    [
        side(style.border_width.top),
        side(style.border_width.right),
        side(style.border_width.bottom),
        side(style.border_width.left),
    ]
}

#[cfg(feature = "screenshot")]
fn padding_sides_px(style: &diting_css::ComputedStyle) -> [f32; 4] {
    let side = |l: Option<diting_css::Length>| match l {
        Some(diting_css::Length::Px(v)) => v.max(0.0),
        _ => 0.0,
    };
    [
        side(style.padding.top),
        side(style.padding.right),
        side(style.padding.bottom),
        side(style.padding.left),
    ]
}

#[cfg(feature = "screenshot")]
pub(super) fn is_non_replaced_inline(
    dom: &DomTree,
    nid: NodeId,
    style: &diting_css::ComputedStyle,
) -> bool {
    if style.display != Some(diting_css::Display::Inline)
        || style.display_contents
        || style.display_inline_list_item
        || matches!(
            style.position,
            Some(diting_css::PositionMode::Absolute | diting_css::PositionMode::Fixed)
        )
        || style.float_side.is_some()
        || style.parent_blockifies
    {
        return false;
    }
    let tag = dom
        .with_node(nid, |n| {
            n.as_element()
                .map(|e| e.local.to_ascii_lowercase().to_string())
        })
        .flatten();
    let Some(t) = tag.as_deref() else {
        return false;
    };
    if style.display_from_ua && cssom_value::ua_display_cssom(Some(t)).is_some() {
        return false;
    }
    !matches!(
        t,
        "img"
            | "input"
            | "button"
            | "select"
            | "textarea"
            | "canvas"
            | "video"
            | "iframe"
            | "object"
            | "embed"
            | "svg"
            | "audio"
            | "progress"
            | "meter"
    )
}

#[cfg(feature = "screenshot")]
fn fmt_f32_array(vals: &[f32]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(vals.len() * 8 + 2);
    s.push('[');
    for (i, &v) in vals.iter().enumerate() {
        if i > 0 {
            s.push(',');
        }
        let _ = write!(s, "{}", if v.is_finite() { v } else { 0.0 });
    }
    s.push(']');
    s
}

/// `op_dom` family: external stylesheets, resource timings, CSS rule parsing.
pub(crate) fn dom_cmd_sheets(
    gs: &JsState,
    _dom: &DomTree,
    cmd: &str,
    arg1: String,
    arg2: String,
) -> DomCmd {
    Ok(match cmd {
        // External stylesheet bodies (absolute URL → CSS text) fetched at
        // navigation. document.styleSheets reads this to build real
        // CSSStyleSheet entries for <link rel=stylesheet> elements — the
        // fetch itself lives in Page's navigation pipeline, this is the
        // retention side.
        "ext_sheets" => {
            let map = gs.ext_sheets.borrow();
            let mut obj = serde_json::Map::with_capacity(map.len());
            for (k, v) in map.iter() {
                obj.insert(k.clone(), serde_json::Value::String(v.clone()));
            }
            serde_json::Value::Object(obj).to_string()
        }
        // Real per-request resource timings (#126): epoch-stamped fetch
        // records from the navigation pipeline. The JS side converts them
        // into the resource clock and merges with its own fetch/XHR
        // entries; requests without a real measurement never appear.
        "resource_timings" => {
            let list = gs.resource_timings.borrow();
            serde_json::to_string(
                &list
                    .iter()
                    .map(|r| {
                        serde_json::json!({
                            "name": r.name,
                            "initiatorType": r.initiator,
                            "start": r.start_epoch_ms,
                            "duration": r.duration_ms,
                            "status": r.status,
                            "bodySize": r.body_size,
                            "renderBlocking": r.render_blocking,
                        })
                    })
                    .collect::<Vec<_>>(),
            )
            .unwrap_or_else(|_| "[]".to_string())
        }
        // clearResourceTimings(): the buffer spans BOTH faces (Rust-recorded
        // subresources + JS-recorded fetch/XHR), so the clear crosses too.
        "resource_timings_clear" => {
            gs.resource_timings.borrow_mut().clear();
            "true".to_string()
        }
        // Stylesheet body for a link that entered the live document (or
        // re-href'd inside it) after navigation — fetched by the bootstrap's
        // dynamic-link loader and parked here so both layout_run_all's
        // cascade join and document.styleSheets see it. The layout cache
        // must drop: a new sheet can flip any rule match, which the tree
        // epoch cannot express (same reasoning as the attribute-write
        // commands at the top of this dispatcher).
        "ext_sheet_put" => {
            const MAX_EXT_SHEETS: usize = 2048;
            const MAX_EXT_SHEET_BYTES: usize = 8 * 1024 * 1024;
            const MAX_EXT_SHEETS_TOTAL_BYTES: usize = 64 * 1024 * 1024;
            if let Some(rest) = arg1.strip_prefix("\u{0}link_unclaim:") {
                if let Ok(raw) = rest.parse::<u32>() {
                    gs.sheet_link_claims.borrow_mut().remove(&NodeId::new(raw));
                }
                return Ok("null".to_string());
            }
            if arg2.is_empty()
                && (arg1.starts_with("\u{0}adopted_shadow:")
                    || arg1.starts_with("\u{0}style:")
                    || arg1.starts_with("\u{0}link:")
                    || arg1.starts_with("\u{0}link_en:"))
            {
                gs.ext_sheets.borrow_mut().remove(&arg1);
            } else if arg2.len() <= MAX_EXT_SHEET_BYTES {
                let mut map = gs.ext_sheets.borrow_mut();
                let existing_len = map.get(&arg1).map_or(0, String::len);
                let total_bytes: usize = map.values().map(String::len).sum();
                let new_total = total_bytes.saturating_sub(existing_len) + arg2.len();
                let within_count =
                    existing_len > 0 || map.contains_key(&arg1) || map.len() < MAX_EXT_SHEETS;
                if within_count && new_total <= MAX_EXT_SHEETS_TOTAL_BYTES {
                    map.insert(arg1, arg2);
                }
            }
            #[cfg(feature = "screenshot")]
            {
                gs.drop_layout();
            }
            "null".to_string()
        }
        "has_ext_sheet" => {
            if gs.ext_sheets.borrow().contains_key(&arg1) {
                "true".to_string()
            } else {
                "false".to_string()
            }
        }
        _ => {
            if let Some(res) = super::fonts::handle_font_dom_cmd(gs, _dom, cmd, &arg1, &arg2) {
                res
            } else {
                return Err((arg1, arg2));
            }
        }
    })
}

#[cfg(feature = "screenshot")]
fn is_svg_descendant(dom: &DomTree, nid: NodeId) -> bool {
    dom.with_node(nid, |n| {
        n.as_element().is_some_and(|e| {
            e.ns == diting_html5ever::ns!(svg) && !str::eq_ignore_ascii_case(&e.local, "svg")
        })
    })
    .unwrap_or(false)
}

#[cfg(feature = "screenshot")]
pub(super) fn layout_rect_vals(gs: &JsState, dom: &DomTree, nid: NodeId) -> Option<[f32; 4]> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    let read_rect = || {
        gs.layout_cache
            .borrow()
            .as_ref()
            .map(|(e, (m, _, styles, ..))| {
                if *e == epoch {
                    let r = m.get(&nid).copied();
                    let missing_borrowed = r.is_none()
                        && gs.layout_burst_borrowed.get()
                        && !styles.contains_key(&nid)
                        && dom.is_connected(nid);
                    (r, true, missing_borrowed)
                } else {
                    (None, false, false)
                }
            })
            .unwrap_or((None, false, false))
    };
    let (mut rect, mut has_epoch, mut missing_in_borrowed) = read_rect();
    // SVG descendant bounding boxes (`<rect>`, `<circle>`, `<path>`, …)
    // are populated by SVG compilation during paint collect — upgrade
    // lazily only when JS explicitly measures an SVG child.
    if rect.is_none() && !gs.layout_paint_ready.get() && is_svg_descendant(dom, nid) {
        ensure_paint_layout_run(gs, dom, epoch);
        (rect, has_epoch, missing_in_borrowed) = read_rect();
    }
    match rect {
        // Sticky v1: the border-box rect carries the scroll-dependent
        // shift so gBCR/offsetTop track the visual position (the
        // same in-flow + sticky pairing the paint side applies).
        // Plain elements read a zero entry — bytes unchanged.
        Some([x, y, w, h]) => {
            let sh = *sticky_shifts(gs, dom).get(&nid).unwrap_or(&[0.0, 0.0]);
            Some([x + sh[0], y + sh[1], w, h])
        }
        // A valid layout run for this epoch says the element has NO box
        // (display:none, detached, or composed-tree-hidden: an unslotted
        // light child / a slot element) — Chrome answers an all-zero DOMRect.
        // None stays reserved for an invalid nid, a failed layout run, or a
        // connected node inserted during a borrowed burst cooldown, where the
        // JS side falls back to the mock/CSS box estimator.
        None if has_epoch && !missing_in_borrowed => Some([0.0, 0.0, 0.0, 0.0]),
        None => None,
    }
}

/// `op_dom` family: layout geometry: rects, paint order, local geometry, event offsets.
pub(crate) fn dom_cmd_geometry(
    gs: &JsState,
    dom: &DomTree,
    cmd: &str,
    arg1: String,
    arg2: String,
) -> DomCmd {
    Ok(match cmd {
        "text_rects" | "elem_rects" => text_geom::run(gs, dom, cmd, &arg1, &arg2),
        #[cfg(feature = "screenshot")]
        "layout_rect" => match parse_nid(&arg1).and_then(|nid| layout_rect_vals(gs, dom, nid)) {
            Some(r) => fmt_f32_array(&r),
            None => "null".into(),
        },
        // Elements in paint order (ascending), from the same layout run as
        // `layout_rect`. Backs elementFromPoint: document order is not paint
        // order once positioned z-index siblings hoist out of it (obscura
        // #738). Boxless inline wrappers are absent — the JS side ranks
        // them with their nearest boxed ancestor.
        #[cfg(feature = "screenshot")]
        "paint_order" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("[]".into());
            }
            let epoch = dom.layout_epoch();
            ensure_layout_run(gs, dom, epoch);
            let order = gs
                .layout_cache
                .borrow()
                .as_ref()
                .and_then(
                    |(e, (_, o, ..))| {
                        if *e == epoch {
                            Some(o.clone())
                        } else {
                            None
                        }
                    },
                );
            let order = order.unwrap_or_default();
            let mut s = String::with_capacity(order.len() * 8 + 2);
            s.push('[');
            for (i, id) in order.iter().enumerate() {
                if i > 0 {
                    s.push(',');
                }
                s.push_str(&id.raw().to_string());
            }
            s.push(']');
            s
        }
        // Per-element LOCAL geometry (blitz #663 family): the pre-map
        // border box and the element's TOTAL accumulated paint map as
        // "[x,y,w,h,a,b,c,d,e,f]", or "null" for a boxless element or a
        // failed run. Backs offsetX/Y inverse mapping and exact-shape hit
        // testing — the JS side rejects hit points that fall inside the
        // element's axis-aligned bounding box but outside the true
        // transformed shape.
        #[cfg(feature = "screenshot")]
        "local_geom" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("null".into());
            }
            let nid = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("null".into()),
            };
            let epoch = dom.layout_epoch();
            ensure_layout_run(gs, dom, epoch);
            let mut geom = gs.layout_cache.borrow().as_ref().and_then(|(e, run)| {
                if *e == epoch {
                    run.4.get(&nid).copied()
                } else {
                    None
                }
            });
            if geom.is_none() && !gs.layout_paint_ready.get() && is_svg_descendant(dom, nid) {
                ensure_paint_layout_run(gs, dom, epoch);
                geom = gs.layout_cache.borrow().as_ref().and_then(|(e, run)| {
                    if *e == epoch {
                        run.4.get(&nid).copied()
                    } else {
                        None
                    }
                });
            }
            match geom {
                // Sticky v1: shift the border box and prepend the shift onto
                // the TOTAL map's e/f (T·M — a document-space translate, the
                // same fold the paint side composes into a bracket), so
                // offset inverse-mapping and exact-shape hit tests land on
                // the visual geometry.
                Some(([x, y, w, h], [a, b, c, d, e, f])) => {
                    let sh = *sticky_shifts(gs, dom).get(&nid).unwrap_or(&[0.0, 0.0]);
                    fmt_f32_array(&[x + sh[0], y + sh[1], w, h, a, b, c, d, e + sh[0], f + sh[1]])
                }
                None => "null".into(),
            }
        }
        // getBoundingClientRect / getClientRects inside a fabricated iframe
        // document (obscura #976): a sync-created contentDocument is an
        // orphan Rust DOM subtree the main run's rect map never covers, so
        // the main-document `layout_rect` answered all zeros. This sub-run
        // answers in the IFRAME'S OWN viewport (the 300x150 default box the
        // fabricated _IframeWindow publishes), matching Chrome — which
        // measures iframe-doc elements against the iframe's viewport with no
        // coordinate stitching into the host page. arg1 must belong to an
        // orphan subtree; the walk reaching the document node means a
        // main-document element was misrouted here (the JS side only calls
        // this through the iframe-doc marker) and gets "null".
        #[cfg(feature = "screenshot")]
        "iframe_layout_rect" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("null".into());
            }
            let nid = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("null".into()),
            };
            let mut root = nid;
            while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
                root = p;
            }
            if root == dom.document() {
                return Ok("null".into());
            }
            let (vw, vh) = parse_iframe_viewport(&arg2);
            let run = iframe_layout_run(gs, dom, root, vw, vh);
            match run.0.get(&nid) {
                Some(&[x, y, w, h]) => fmt_f32_array(&[x, y, w, h]),
                // A fresh run without the nid = boxless element in the iframe
                // doc (display:none, …) — the same all-zero DOMRect contract
                // the main-document `layout_rect` serves.
                None => "[0,0,0,0]".into(),
            }
        }
        // The event-coordinate surface (offsetX/Y inverse mapping, exact
        // hit shapes) inside a fabricated iframe document — same 10-tuple
        // wire format as `local_geom`, served from the iframe-subtree run.
        #[cfg(feature = "screenshot")]
        "iframe_local_geom" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("null".into());
            }
            let nid = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("null".into()),
            };
            let mut root = nid;
            while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
                root = p;
            }
            if root == dom.document() {
                return Ok("null".into());
            }
            let (vw, vh) = parse_iframe_viewport(&arg2);
            let run = iframe_layout_run(gs, dom, root, vw, vh);
            match run.4.get(&nid) {
                Some(&([x, y, w, h], [a, b, c, d, e, f])) => {
                    fmt_f32_array(&[x, y, w, h, a, b, c, d, e, f])
                }
                None => "null".into(),
            }
        }
        // Pre-transform content-box + affine paint matrix + border/padding inset
        // for an <iframe> host element in either the main document (arg2 == "")
        // or a parent iframe document (arg2 == "pw,ph"):
        // `[bx, by, cw, ch, a, b, c, d, ex, ey, shx, shy, bl_pl, bt_pt, fixed]`.
        #[cfg(feature = "screenshot")]
        "iframe_host_geom" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("null".into());
            }
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("null".into());
            };
            let mut root = nid;
            while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
                root = p;
            }
            let in_main = root == dom.document();
            let extract =
                |run: &super::layout_run::LayoutRun, sh: [f32; 2], fixed: f32| -> String {
                    let (box_rect, mat) = match run.4.get(&nid) {
                        Some(&(r, m)) => (r, m),
                        None => match run.0.get(&nid) {
                            Some(&r) => (r, [1.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
                            None => return "null".into(),
                        },
                    };
                    let [bx, by, bw, bh] = box_rect;
                    let [bt, br, bb, bl] = run.2.get(&nid).map(border_sides_px).unwrap_or([0.0; 4]);
                    let [pt, pr, pb, pl] =
                        run.2.get(&nid).map(padding_sides_px).unwrap_or([0.0; 4]);
                    let cw = (bw - bl - br - pl - pr).max(0.0);
                    let ch = (bh - bt - bb - pt - pb).max(0.0);
                    let [a, b, c, d, ex, ey] = mat;
                    fmt_f32_array(&[
                        bx,
                        by,
                        cw,
                        ch,
                        a,
                        b,
                        c,
                        d,
                        ex,
                        ey,
                        sh[0],
                        sh[1],
                        bl + pl,
                        bt + pt,
                        fixed,
                    ])
                };
            if in_main {
                let epoch = dom.layout_epoch();
                ensure_layout_run(gs, dom, epoch);
                let sh = *sticky_shifts(gs, dom).get(&nid).unwrap_or(&[0.0, 0.0]);
                let guard = gs.layout_cache.borrow();
                match guard.as_ref().filter(|(e, _)| *e == epoch) {
                    Some((_, run)) => {
                        let fixed = if is_in_viewport_fixed_subtree(dom, &run.2, nid) {
                            1.0
                        } else {
                            0.0
                        };
                        extract(run, sh, fixed)
                    }
                    None => "null".into(),
                }
            } else {
                let (pw, ph) = parse_iframe_viewport(&arg2);
                let run = iframe_layout_run(gs, dom, root, pw, ph);
                extract(&run, [0.0, 0.0], 0.0)
            }
        }
        // offsetX/offsetY for a hit at a document-space point (arg2
        // "docX,docY" — client + scroll) on element arg1 (blitz #663
        // family): the point inverse-maps through the element's TOTAL
        // accumulated map into its local space, minus the padding-edge
        // origin. Singular or non-finite maps answer "null"; the JS side
        // keeps its constructor defaults there.
        #[cfg(feature = "screenshot")]
        "event_offset" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("null".into());
            }
            let nid = match parse_nid(&arg1) {
                Some(id) => id,
                None => return Ok("null".into()),
            };
            let Some((px, py)) = arg2.split_once(',').and_then(|(xs, ys)| {
                let x = xs.trim().parse::<f32>().ok()?;
                let y = ys.trim().parse::<f32>().ok()?;
                Some((x, y))
            }) else {
                return Ok("null".into());
            };
            let epoch = dom.layout_epoch();
            ensure_layout_run(gs, dom, epoch);
            let guard = gs.layout_cache.borrow();
            let Some((_, run)) = guard.as_ref().filter(|(e, _)| *e == epoch) else {
                return Ok("null".into());
            };
            let Some(&([bx, by, _, _], [a, b, c, d, ex, ey])) = run.4.get(&nid) else {
                return Ok("null".into());
            };
            let det = a * d - b * c;
            if det.abs() < 1e-9 {
                return Ok("null".into());
            }
            let lx = (d * (px - ex) - c * (py - ey)) / det;
            let ly = (a * (py - ey) - b * (px - ex)) / det;
            if !lx.is_finite() || !ly.is_finite() {
                return Ok("null".into());
            }
            // Padding edge = border box origin + border + padding on each
            // axis. Px dominates click targets; percent/calc sides answer
            // 0 there (v1 boundary — those elements keep working, just
            // without the sub-box nudge).
            let edge = |len: &Option<diting_css::Length>| match len {
                Some(diting_css::Length::Px(v)) => *v,
                _ => 0.0,
            };
            if let Some(style) = run.2.get(&nid) {
                let ox = lx - bx - edge(&style.border_width.left) - edge(&style.padding.left);
                let oy = ly - by - edge(&style.border_width.top) - edge(&style.padding.top);
                format!("[{},{}]", ox, oy)
            } else {
                format!("[{},{}]", lx - bx, ly - by)
            }
        }
        #[cfg(feature = "screenshot")]
        "is_viewport_fixed" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("0".into());
            }
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("0".into());
            };
            let epoch = dom.layout_epoch();
            ensure_layout_run(gs, dom, epoch);
            let is_fixed = gs
                .layout_cache
                .borrow()
                .as_ref()
                .filter(|(e, _)| *e == epoch)
                .is_some_and(|(_, run)| is_in_viewport_fixed_subtree(dom, &run.2, nid));
            if is_fixed {
                "1".into()
            } else {
                "0".into()
            }
        }
        // CSSOM View §7.1 / §7.2 box metrics: `[clientTop, clientLeft, clientWidth,
        // clientHeight, offsetTop, offsetLeft]` from pre-transform layout geometry.
        #[cfg(feature = "screenshot")]
        "scrollbar_hit" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("null".into());
            }
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("null".into());
            };
            super::scrollbar_items::scrollbar_hit(gs, dom, nid, &arg2)
        }
        _ => return Err((arg1, arg2)),
    })
}

/// `op_dom` family: scroll containers, innerText, and mock-box hints.
#[cfg_attr(not(feature = "screenshot"), allow(unused_variables))] // only the null stubs remain
pub(crate) fn dom_cmd_scroll_style(
    gs: &JsState,
    dom: &DomTree,
    cmd: &str,
    arg1: String,
    arg2: String,
) -> DomCmd {
    Ok(match cmd {
        // Sticky v2: gate for the bootstrap's scrollTop/scrollLeft setters —
        // is this element a real scroll container the shift walk will
        // honor? "1"/"0"; bare builds answer "null" (falls through to the
        // catch-all below) and the JS side treats that as not-a-scroller.
        #[cfg(feature = "screenshot")]
        "is_scroll_container" => {
            if !gs.layout_policy.uses_real_layout() {
                return Ok("0".into());
            }
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("0".into());
            };
            let mut root = nid;
            while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
                root = p;
            }
            if root != dom.document() && !arg2.is_empty() {
                let (vw, vh) = parse_iframe_viewport(&arg2);
                let run = iframe_layout_run(gs, dom, root, vw, vh);
                return Ok(if is_element_scroller(dom, &run.0, &run.2, nid) {
                    "1".into()
                } else {
                    "0".into()
                });
            }
            let epoch = dom.layout_epoch();
            ensure_layout_run(gs, dom, epoch);
            let guard = gs.layout_cache.borrow();
            let Some((_, (rects, _, styles, _, _, _, _))) =
                guard.as_ref().filter(|(e, _)| *e == epoch)
            else {
                return Ok("0".into());
            };
            if is_element_scroller(dom, rects, styles, nid) {
                "1".into()
            } else {
                "0".into()
            }
        }
        // Whole-subtree innerText in one native walk. The JS getter keeps
        // its per-node walker as a fallback for a cold/invalid node, but the
        // fetch hot path no longer pays several bridge crossings per node.
        #[cfg(feature = "screenshot")]
        "inner_text" => {
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("null".into());
            };
            match super::inner_text::inner_text_native(gs, dom, nid) {
                Some(text) => serde_json::to_string(&text).unwrap_or_else(|_| "null".into()),
                None => "null".into(),
            }
        }
        // innerText's cascade read. The walk only consults display,
        // white-space, and text-transform; the full computed-style table
        // is a hundred properties plus used geometry, and building it once
        // per node held a GitHub-sized innerText past the fetch deadline.
        #[cfg(feature = "screenshot")]
        "inner_text_style" => {
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("null".into());
            };
            inner_text_style_json(gs, dom, nid)
        }
        // Compact Mock-layout width sizing hint from the cached CSS cascade:
        // returns an explicit CSS pixel width (e.g. "240"), "shrink" for
        // inline-level / boxless / multi-item horizontal flex-bar items,
        // "block" for viewport-spanning block containers, or "null".
        #[cfg(feature = "screenshot")]
        "mock_box_width" => {
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("null".into());
            };
            super::mock_box::mock_box_width_hint(gs, dom, nid)
        }
        #[cfg(feature = "screenshot")]
        "mock_offset_top" => {
            let Some(nid) = parse_nid(&arg1) else {
                return Ok("null".into());
            };
            super::mock_box::mock_offset_top(gs, dom, nid)
        }
        #[cfg(not(feature = "screenshot"))]
        "inner_text_style" | "mock_box_width" | "mock_offset_top" | "layout_rect"
        | "paint_order" | "local_geom" | "event_offset" | "iframe_layout_rect"
        | "iframe_local_geom" | "iframe_host_geom" | "scrollbar_hit" => "null".into(),
        _ => return Err((arg1, arg2)),
    })
}

#[cfg(feature = "screenshot")]
fn parse_json_f64_array<const N: usize>(raw: &str) -> Option<[f64; N]> {
    let s = raw.trim().strip_prefix('[')?.strip_suffix(']')?;
    let mut out = [0.0f64; N];
    let mut count = 0usize;
    for part in s.split(',') {
        if count >= N {
            return None;
        }
        let v = part.trim().parse::<f64>().ok()?;
        if !v.is_finite() {
            return None;
        }
        out[count] = v;
        count += 1;
    }
    (count == N).then_some(out)
}

#[cfg(feature = "screenshot")]
pub(super) fn client_offset_geom_vals(
    gs: &JsState,
    dom: &DomTree,
    nid: Option<NodeId>,
    arg2: &str,
) -> Option<[f64; 6]> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let nid = nid?;
    if let Some((op_s, ivp_s)) = arg2.split_once('@') {
        let raw = super::scrollbar_items::iframe_client_offset_geom(gs, dom, nid, op_s, ivp_s);
        return parse_json_f64_array::<6>(&raw);
    }
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    let shifts = sticky_shifts(gs, dom);
    let guard = gs.layout_cache.borrow();
    let (_, run) = guard.as_ref().filter(|(e, _)| *e == epoch)?;
    let box_rect = run
        .4
        .get(&nid)
        .map(|(r, _)| *r)
        .or_else(|| run.0.get(&nid).copied());
    let Some([bx, by, bw, bh]) = box_rect else {
        if gs.layout_burst_borrowed.get() && !run.2.contains_key(&nid) && dom.is_connected(nid) {
            return None;
        }
        return Some([0.0; 6]);
    };
    let scrolls = dom.scroll_offsets();
    let unscrolled_shift = |id: NodeId| -> [f32; 2] {
        let mut sh = shifts.get(&id).copied().unwrap_or([0.0, 0.0]);
        if !scrolls.is_empty() {
            let gated = {
                let mut g = false;
                let mut c = Some(id);
                while let Some(a) = c {
                    if run.2.get(&a).is_some_and(|s| {
                        s.position == Some(diting_css::PositionMode::Fixed)
                            || s.effective_transform().is_some()
                    }) {
                        g = true;
                        break;
                    }
                    c = dom.get_node(a).and_then(|nd| nd.parent);
                }
                g
            };
            if !gated {
                let mut cur = dom.get_node(id).and_then(|nd| nd.parent);
                while let Some(anc) = cur {
                    if let Some(o) = scrolls.get(&anc) {
                        if (o[0] != 0.0 || o[1] != 0.0)
                            && is_element_scroller(dom, &run.0, &run.2, anc)
                        {
                            sh[0] += o[0];
                            sh[1] += o[1];
                        }
                    }
                    cur = dom.get_node(anc).and_then(|nd| nd.parent);
                }
            }
        }
        sh
    };
    let sh = unscrolled_shift(nid);
    let (lx, ly) = (bx + sh[0], by + sh[1]);
    let style = run.2.get(&nid);
    let zoom = style
        .map(|s| s.zoom_accum)
        .filter(|z| z.is_finite() && *z > 0.0)
        .unwrap_or(1.0);
    let inv_z = if (zoom - 1.0).abs() > 1e-6 {
        1.0 / zoom
    } else {
        1.0
    };
    let (ct, cl, cw, ch) = match style {
        Some(st) if is_non_replaced_inline(dom, nid, st) => (0, 0, 0, 0),
        Some(st) => {
            let [bt, br, bb, bl] = border_sides_px(st);
            let [ut, ur, ub, ul] = st
                .used_scrollbar
                .map_or([0.0; 4], |u| [u.top, u.right, u.bottom, u.left]);
            (
                ((bt + ut) * inv_z).round() as i32,
                ((bl + ul) * inv_z).round() as i32,
                ((bw - bl - br - ul - ur).max(0.0) * inv_z).round() as i32,
                ((bh - bt - bb - ut - ub).max(0.0) * inv_z).round() as i32,
            )
        }
        None => (
            0,
            0,
            (bw.max(0.0) * inv_z).round() as i32,
            (bh.max(0.0) * inv_z).round() as i32,
        ),
    };
    let mut ox = 0.0f32;
    let mut oy = 0.0f32;
    if let Some(op_nid) = parse_nid(arg2) {
        let is_body = dom
            .with_node(op_nid, |n| {
                n.as_element()
                    .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("body"))
            })
            .unwrap_or(false);
        let op_pos = run.2.get(&op_nid).and_then(|s| s.position);
        let is_static_body =
            is_body && matches!(op_pos, None | Some(diting_css::PositionMode::Static));
        if !is_static_body {
            if let Some([px, py, _, _]) = run
                .4
                .get(&op_nid)
                .map(|(r, _)| *r)
                .or_else(|| run.0.get(&op_nid).copied())
            {
                let psh = unscrolled_shift(op_nid);
                if is_body {
                    ox = px + psh[0];
                    oy = py + psh[1];
                } else {
                    let [pbt, _, _, pbl] =
                        run.2.get(&op_nid).map(border_sides_px).unwrap_or([0.0; 4]);
                    ox = px + psh[0] + pbl;
                    oy = py + psh[1] + pbt;
                }
            }
        }
    }
    let ot = ((ly - oy) * inv_z).round() as i32;
    let ol = ((lx - ox) * inv_z).round() as i32;
    Some([
        f64::from(ct),
        f64::from(cl),
        f64::from(cw),
        f64::from(ch),
        f64::from(ot),
        f64::from(ol),
    ])
}

#[cfg(feature = "screenshot")]
pub(super) fn scroll_extent_vals(
    gs: &JsState,
    dom: &DomTree,
    nid: Option<NodeId>,
    arg2: &str,
) -> Option<[f64; 2]> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let nid = nid?;
    let mut root = nid;
    while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
        root = p;
    }
    if root != dom.document() && !arg2.is_empty() {
        let raw = super::scrollbar_items::iframe_scroll_extent(gs, dom, nid, root, arg2);
        return parse_json_f64_array::<2>(&raw);
    }
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    let guard = gs.layout_cache.borrow();
    let (_, (rects, _, styles, _items, _, _, _)) = guard.as_ref().filter(|(e, _)| *e == epoch)?;
    let &[ox, oy, ow, oh] = rects.get(&nid)?;
    let is_root = dom
        .with_node(nid, |n| {
            n.as_element()
                .map(|e| matches!(e.local.to_ascii_lowercase().as_str(), "html" | "body"))
        })
        .flatten()
        .unwrap_or(false);
    let [bt, br, bb, bl] = if !is_root {
        styles.get(&nid).map(border_sides_px).unwrap_or([0.0; 4])
    } else {
        [0.0; 4]
    };
    let reserved = styles
        .get(&nid)
        .and_then(|st| st.used_scrollbar)
        .filter(|_| !is_root)
        .unwrap_or_default();
    let origin_x = ox + bl + reserved.left;
    let origin_y = oy + bt + reserved.top;
    let mut max_w = (ow - bl - br - reserved.left - reserved.right).max(0.0);
    let mut max_h = (oh - bt - bb - reserved.top - reserved.bottom).max(0.0);
    let mut stack = dom.children(nid);
    while let Some(cur) = stack.pop() {
        if is_viewport_fixed(dom, styles, cur, nid) {
            continue;
        }
        stack.extend(dom.children(cur));
        if let Some(&[x, y, w, h]) = rects.get(&cur) {
            max_w = max_w.max((x + w - origin_x).max(0.0));
            max_h = max_h.max((y + h - origin_y).max(0.0));
        }
    }
    if is_root {
        let (mut vw, mut vh) = gs.viewport;
        let html = dom
            .children(dom.document())
            .into_iter()
            .find(|c| styles.contains_key(c));
        if let Some(u) = html
            .and_then(|h| styles.get(&h))
            .and_then(|st| st.used_scrollbar)
        {
            vw = (vw - u.left - u.right).max(0.0);
            vh = (vh - u.top - u.bottom).max(0.0);
        }
        max_w = max_w.max(vw);
        max_h = max_h.max(vh);
        let (ink_w, ink_h) = gs.layout_text_ink_extent.get();
        max_w = max_w.max(ink_w);
        max_h = max_h.max(ink_h);
    }
    Some([f64::from(max_w), f64::from(max_h)])
}

#[cfg(feature = "screenshot")]
pub(super) fn viewport_bars_vals(
    gs: &JsState,
    dom: &DomTree,
    nid: Option<NodeId>,
    arg2: &str,
) -> Option<[f64; 6]> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let nid = nid?;
    if gs.scrollbars_hidden.get() {
        return Some([0.0; 6]);
    }
    let mut root = nid;
    while let Some(p) = dom.get_node(root).and_then(|n| n.parent) {
        root = p;
    }
    let pack = |html: Option<NodeId>, styles: &HashMap<NodeId, diting_css::ComputedStyle>| {
        let u = html
            .and_then(|h| styles.get(&h))
            .and_then(|s| s.used_scrollbar)
            .unwrap_or_default();
        [
            f64::from(if u.vertical { u.thickness } else { 0.0 }),
            f64::from(if u.horizontal { u.thickness } else { 0.0 }),
            f64::from(u.left),
            f64::from(u.right),
            f64::from(u.top),
            f64::from(u.bottom),
        ]
    };
    let html_of = |styles: &HashMap<NodeId, diting_css::ComputedStyle>| {
        if styles.contains_key(&root) {
            Some(root)
        } else {
            dom.children(root)
                .into_iter()
                .find(|c| styles.contains_key(c))
        }
    };
    if root != dom.document() && !arg2.is_empty() {
        let (vw, vh) = parse_iframe_viewport(arg2);
        let run = iframe_layout_run(gs, dom, root, vw, vh);
        return Some(pack(html_of(&run.2), &run.2));
    }
    let epoch = dom.layout_epoch();
    ensure_layout_run(gs, dom, epoch);
    let guard = gs.layout_cache.borrow();
    let (_, run) = guard.as_ref().filter(|(e, _)| *e == epoch)?;
    Some(pack(html_of(&run.2), &run.2))
}

#[cfg(feature = "screenshot")]
pub(super) fn implicit_root_viewport_vals(gs: &JsState, dom: &DomTree) -> Option<(f64, f64)> {
    if !gs.layout_policy.uses_real_layout() {
        return None;
    }
    let (vw, vh) = gs.viewport;
    if !(vw.is_finite() && vw > 0.0 && vh.is_finite() && vh > 0.0) {
        return None;
    }
    let html_nid = dom.children(dom.document()).into_iter().find(|&c| {
        dom.with_node(c, |n| {
            n.as_element()
                .is_some_and(|e| e.local.as_str().eq_ignore_ascii_case("html"))
        })
        .unwrap_or(false)
    })?;
    let bars = viewport_bars_vals(gs, dom, Some(html_nid), "")?;
    Some((
        (f64::from(vw) - bars[0]).max(0.0),
        (f64::from(vh) - bars[1]).max(0.0),
    ))
}

/// Inline style string as an effective property map (lowercased names,
/// trimmed values, last declaration wins; colon-less garbage stays raw).
#[cfg(feature = "screenshot")]
pub(super) fn style_property_map(style: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for decl in diting_runtime::webidl::css_rules_parse_d1m::split_css_decls(style) {
        let (n, v) = decl.split_once(':').unwrap_or((decl.as_str(), ""));
        let n = n.trim().to_ascii_lowercase();
        if !n.is_empty() {
            map.insert(n, v.trim().to_string());
        }
    }
    map
}

/// Is a style-attribute write paint-only — every property whose effective
/// declaration differs (added, removed, or VALUE-changed) sits inside the
/// paint-only set {transform, opacity, translate, rotate, scale}? Those
/// feed no layout input, so the solve survives and only the collect half
/// re-runs. Anything else (padding, width, …) feeds the solve: a same-name
/// value rewrite used to pass a name-set diff vacuously and served the
/// stale solve (#220's two-rounds-different-heights); a missing side gets
/// the full drop.
#[cfg(feature = "screenshot")]
pub(crate) fn style_write_is_paint_only(old: Option<&str>, new: Option<&str>) -> bool {
    const PAINT_ONLY: [&str; 5] = ["transform", "opacity", "translate", "rotate", "scale"];
    let (Some(old), Some(new)) = (old, new) else {
        return false;
    };
    let old = style_property_map(old);
    let new = style_property_map(new);
    old.keys()
        .chain(new.keys())
        .all(|n| old.get(n) == new.get(n) || PAINT_ONLY.contains(&n.as_str()))
}

/// Can an attribute write never change computed style or layout on its own?
/// The inert set is focus/a11y/script hooks (obscura#983); the escape hatch
/// is the rule pool — a stylesheet selecting on the name (`[data-x]`)
/// disqualifies it. `None` for the pool means no layout run has happened
/// yet, so no cache exists to invalidate and skipping is free.
#[cfg(feature = "screenshot")]
pub(crate) fn attr_write_is_layout_inert(
    name: &str,
    selector_names: Option<&std::collections::HashSet<String>>,
) -> bool {
    let n = name.to_ascii_lowercase();
    let inert = matches!(
        n.as_str(),
        "tabindex" | "title" | "role" | "accesskey" | "draggable" | "spellcheck"
    ) || n.starts_with("data-")
        || n.starts_with("aria-");
    inert && !selector_names.is_some_and(|s| s.contains(n.as_str()))
}

#[cfg(feature = "screenshot")]
fn parse_custom_arg2(arg2: &str) -> (u8, Option<&str>) {
    let rest = arg2.strip_suffix("|style_only").unwrap_or(arg2);
    let (pseudo_raw, vp_override) = match rest.split_once("|vp=") {
        Some((p, vp)) => (p, Some(vp)),
        None => (rest, None),
    };
    let pseudo_kind = match pseudo_raw.trim().to_ascii_lowercase().as_str() {
        "" => 0u8,
        "::before" | ":before" => 1,
        "::after" | ":after" => 2,
        _ => 3,
    };
    (pseudo_kind, vp_override)
}

#[cfg(feature = "screenshot")]
fn with_style_for_custom_direct<R>(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    vp_override: Option<&str>,
    f: impl Fn(&diting_css::ComputedStyle, (f32, f32), bool) -> R,
) -> Option<R> {
    let mut tree_root = nid;
    while let Some(p) = dom.get_node(tree_root).and_then(|n| n.parent) {
        tree_root = p;
    }
    let is_iframe = vp_override.is_some() && !dom.is_connected(nid) && tree_root != dom.document();
    if is_iframe {
        let (vw, vh) = vp_override
            .map(parse_iframe_viewport)
            .unwrap_or((300.0, 150.0));
        let run = iframe_layout_run(gs, dom, tree_root, vw, vh);
        let style = run.2.get(&nid)?;
        return Some(f(style, (vw, vh), true));
    }
    let epoch = dom.layout_epoch();
    super::layout_run::ensure_styles_needed(gs, dom, epoch, Some(nid));
    let vp = gs.viewport;
    let layout_hit = {
        let lg = gs.layout_cache.borrow();
        lg.as_ref()
            .filter(|(e, _)| *e == epoch)
            .and_then(|(_, run)| run.2.get(&nid).map(|s| f(s, vp, false)))
    };
    if layout_hit.is_some() {
        return layout_hit;
    }
    let sg = gs.style_cache.borrow();
    sg.as_ref()
        .filter(|(e, _)| *e == epoch)
        .and_then(|(_, styles)| styles.get(&nid).map(|s| f(s, vp, false)))
}

#[cfg(feature = "screenshot")]
fn custom_font_ctx(
    s: &diting_css::ComputedStyle,
    fs: Option<f32>,
    vp: (f32, f32),
) -> diting_css::FontCtx {
    let z = if s.zoom_accum.is_finite() && s.zoom_accum > 0.0 {
        s.zoom_accum
    } else {
        1.0
    };
    let inv_z = if (z - 1.0).abs() > 1e-6 { 1.0 / z } else { 1.0 };
    diting_css::FontCtx {
        own: fs.map_or(16.0, |v| v * inv_z),
        root: 16.0,
        viewport_w: vp.0,
        viewport_h: vp.1,
    }
}

#[cfg(feature = "screenshot")]
pub(super) fn dom_custom_prop_for_impl(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    arg2: &str,
    prop: &str,
) -> String {
    if !prop.starts_with("--") || !dom.has_node(nid) {
        return String::new();
    }
    let (pseudo_kind, vp_override) = parse_custom_arg2(arg2);
    with_style_for_custom_direct(gs, dom, nid, vp_override, |s, vp, is_iframe| {
        let (custom, fs) = match pseudo_kind {
            1 => s
                .pseudos
                .as_ref()
                .and_then(|p| p.before.as_ref())
                .map_or((None, None), |ps| (Some(&ps.custom), ps.font_size)),
            2 => s
                .pseudos
                .as_ref()
                .and_then(|p| p.after.as_ref())
                .map_or((None, None), |ps| (Some(&ps.custom), ps.font_size)),
            0 => (Some(&s.custom), s.font_size),
            _ => (None, None),
        };
        if let Some(v) = custom.and_then(|c| c.get(prop)) {
            return v.clone();
        }
        if is_iframe {
            return String::new();
        }
        let fctx = custom_font_ctx(s, fs, vp);
        let sheet_guard = gs.sheet_parse_cache.borrow();
        let sheet_snap = sheet_guard.as_ref().map(|(_, p)| &p.3);
        let reg_guard = gs.registered_props.borrow();
        let _guard = diting_css::props::PropsScopeGuard::enter(sheet_snap, &reg_guard);
        diting_css::props::initial_with_fonts(prop, &fctx).unwrap_or_default()
    })
    .unwrap_or_default()
}

#[cfg(feature = "screenshot")]
pub(super) fn dom_custom_props_all_for_impl(
    gs: &JsState,
    dom: &DomTree,
    nid: NodeId,
    arg2: &str,
) -> Vec<(String, String)> {
    if !dom.has_node(nid) {
        return Vec::new();
    }
    let (pseudo_kind, vp_override) = parse_custom_arg2(arg2);
    with_style_for_custom_direct(gs, dom, nid, vp_override, |s, vp, is_iframe| {
        let (custom_opt, fs) = match pseudo_kind {
            1 => s
                .pseudos
                .as_ref()
                .and_then(|p| p.before.as_ref())
                .map_or((None, None), |ps| (Some(&ps.custom), ps.font_size)),
            2 => s
                .pseudos
                .as_ref()
                .and_then(|p| p.after.as_ref())
                .map_or((None, None), |ps| (Some(&ps.custom), ps.font_size)),
            0 => (Some(&s.custom), s.font_size),
            _ => (None, None),
        };
        let mut out = Vec::with_capacity(custom_opt.map_or(0, |c| c.len()));
        if let Some(custom) = custom_opt {
            for (k, v) in custom.iter() {
                out.push((k.clone(), v.clone()));
            }
        }
        if !is_iframe {
            let fctx = custom_font_ctx(s, fs, vp);
            let sheet_guard = gs.sheet_parse_cache.borrow();
            let sheet_snap = sheet_guard.as_ref().map(|(_, p)| &p.3);
            let reg_guard = gs.registered_props.borrow();
            let _guard = diting_css::props::PropsScopeGuard::enter(sheet_snap, &reg_guard);
            let empty_custom;
            let custom_ref = match custom_opt {
                Some(c) => c,
                None => {
                    empty_custom = diting_css::CustomProps::new();
                    &empty_custom
                }
            };
            for (k, v) in diting_css::props::missing_initials_with_fonts(custom_ref, &fctx) {
                out.push((k, v));
            }
        }
        out
    })
    .unwrap_or_default()
}

fn session_props_snapshot(
    gs: &JsState,
) -> (
    Option<diting_css::props::RegistrySnapshot>,
    Vec<super::state::RegisteredPropEntry>,
) {
    #[cfg(feature = "screenshot")]
    let sheet_snap = {
        if let Some(dom) = gs.dom.as_ref() {
            let epoch = dom.layout_epoch();
            super::layout_run::ensure_styles_needed(gs, dom, epoch, None);
        }
        gs.sheet_parse_cache
            .borrow()
            .as_ref()
            .map(|(_, parsed)| parsed.3.clone())
    };
    #[cfg(not(feature = "screenshot"))]
    let sheet_snap: Option<diting_css::props::RegistrySnapshot> = None;
    let reg_props = gs.registered_props.borrow().clone();
    (sheet_snap, reg_props)
}

pub(super) fn registered_prop_info_impl(
    gs: &JsState,
    name: &str,
) -> Option<(String, bool, String)> {
    let (sheet_snap, reg_props) = session_props_snapshot(gs);
    let _guard = diting_css::props::PropsScopeGuard::enter(sheet_snap.as_ref(), &reg_props);
    diting_css::props::registered_info(name)
        .map(|(syntax, inherits, initial)| (syntax, inherits, initial.unwrap_or_default()))
}

pub(super) fn registered_prop_names_impl(gs: &JsState) -> Vec<String> {
    let (sheet_snap, reg_props) = session_props_snapshot(gs);
    let _guard = diting_css::props::PropsScopeGuard::enter(sheet_snap.as_ref(), &reg_props);
    diting_css::props::registered_prop_names()
}
